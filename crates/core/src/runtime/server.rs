//! Managed `llama-server` process supervisor for Self Host translation.
//!
//! Owns `Server`, `ServerConfig`, `SlotSizing`, and `ManagedCapacity`, handling
//! loopback startup, health checks, VRAM/RAM slot sizing, restarts, and cleanup.
//! Docs: `docs/local-hosting.md`.

use super::download::{lock, managed_directory, ManagedLock};
use super::{platform, Backend, Build, Device, DownloadProgress, Storage, VerifiedDownload};
use crate::activity::{self, ActivityKind, AppEvent, Severity};
use crate::harness::{parallel_slots, ModelSlots, RamPressure, SlotHardware};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const LISTEN_HOST: Ipv4Addr = Ipv4Addr::LOCALHOST;
const POLL_INTERVAL: Duration = Duration::from_millis(100);
// The 0.8B model reached 8,929 MiB RSS with llama.cpp b12627's default
// 8,192 MiB prompt cache. RPGT sends independent batches, so 256 MiB bounds
// RAM use without reserving gigabytes for cross-request prompt reuse.
const PROMPT_CACHE_MIB: u32 = 256;
// Headroom subtracted alongside a model's recorded one-slot VRAM before
// starting directly at multiple slots, covering driver and allocator variance
// across GPUs so one-step sizing never exceeds a two-step probe.
const ONE_SLOT_VRAM_MARGIN: u64 = 256 << 20;

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct TestMemory(Arc<dyn Fn() -> (Option<u64>, Option<u64>) + Send + Sync>);

#[cfg(test)]
impl std::fmt::Debug for TestMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TestMemory(..)")
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SlotSizing {
    pub(crate) ram_bytes: Option<u64>,
    pub(crate) kv_bytes: u64,
    /// Recorded one-slot GPU footprint from the catalogue; when present, the
    /// supervisor sizes slots before the first spawn instead of probing at 1.
    pub(crate) one_slot_vram_bytes: Option<u64>,
    pub(crate) host_ram_bytes_per_slot: Option<u64>,
    pub(crate) widths: Vec<usize>,
    pub(crate) cuda_uuid: Option<String>,
    pub(crate) vram_cap: Option<u64>,
    /// Graphics memory left free: less when the game renders on another GPU.
    pub(crate) vram_reserve: u64,
    #[cfg(test)]
    pub(crate) test_memory: Option<TestMemory>,
}

impl SlotSizing {
    fn hardware(&self) -> SlotHardware {
        #[cfg(test)]
        let (free, available_ram_bytes) = match &self.test_memory {
            Some(probe) => (probe.0)(),
            None => (
                self.cuda_uuid.as_deref().and_then(platform::available_vram),
                platform::available_ram(),
            ),
        };
        #[cfg(not(test))]
        let (free, available_ram_bytes) = (
            self.cuda_uuid.as_deref().and_then(platform::available_vram),
            platform::available_ram(),
        );
        let available_vram_bytes = match (free, self.vram_cap) {
            (Some(free), Some(cap)) => Some(free.saturating_sub(cap)),
            _ => free,
        };
        SlotHardware {
            self_host: true,
            on_gpu: self.cuda_uuid.is_some(),
            available_vram_bytes,
            total_ram_bytes: self.ram_bytes,
            available_ram_bytes,
            latency_rising: false,
            vram_reserve_bytes: self.vram_reserve,
        }
    }

    fn model(&self) -> ModelSlots<'_> {
        ModelSlots {
            kv_bytes_per_slot: self.kv_bytes,
            host_ram_bytes_per_slot: self.host_ram_bytes_per_slot,
            proven_counts: &self.widths,
        }
    }

    fn fit(&self, hardware: &SlotHardware) -> (usize, Option<String>) {
        let model = self.model();
        let slots = parallel_slots(hardware, &model);
        let vram_slots = model.vram_slots(hardware);
        let note = (slots < vram_slots)
            .then(|| ram_limit_note(slots, vram_slots, hardware.known_free_ram()));
        (slots, note)
    }

    fn pre_start_fit(&self, hardware: &SlotHardware) -> Option<(usize, Option<String>)> {
        let one_slot = self.one_slot_vram_bytes?;
        let budget = one_slot.saturating_add(ONE_SLOT_VRAM_MARGIN);
        let estimated = SlotHardware {
            available_vram_bytes: hardware
                .available_vram_bytes
                .map(|free| free.saturating_sub(budget)),
            ..*hardware
        };
        Some(self.fit(&estimated))
    }
}

fn ram_limit_note(slots: usize, available_slots: usize, free_ram: Option<u64>) -> String {
    let detail = match free_ram {
        Some(bytes) => format!("low free memory ({:.1} GB free)", bytes as f64 / 1e9),
        None => "free memory could not be measured".to_owned(),
    };
    format!("Using {slots} of {available_slots} parallel requests: {detail}.")
}

#[derive(Default)]
struct SlotMemory {
    pressure: RamPressure,
    limit: Option<String>,
}

pub(crate) struct ManagedCapacity {
    slots: AtomicUsize,
    sizing: Option<SlotSizing>,
    memory: Mutex<SlotMemory>,
    release_extra: AtomicBool,
    status: Status,
}

impl ManagedCapacity {
    pub(crate) fn widths(&self) -> Vec<usize> {
        let max = self.max();
        self.sizing.as_ref().map_or_else(
            || (1..=max).collect(),
            |sizing| {
                sizing
                    .widths
                    .iter()
                    .copied()
                    .filter(|width| *width <= max)
                    .collect()
            },
        )
    }

    pub(crate) fn max(&self) -> usize {
        self.slots.load(Relaxed)
    }

    pub(crate) fn slot_memory_limit(&self) -> Option<String> {
        self.memory.lock().expect("slot memory").limit.clone()
    }

    pub(crate) fn memory_needs_attention(&self) -> bool {
        if self.max() <= 1 {
            return false;
        }
        self.sizing.as_ref().is_some_and(|sizing| {
            let hardware = sizing.hardware();
            hardware.below_vram_reserve()
                || hardware
                    .known_free_ram()
                    .is_some_and(|free| free < sizing.model().ram_reserve(self.max()))
        })
    }

    pub(crate) fn release_if_under_pressure(&self) -> Result<Option<String>> {
        let Some(sizing) = &self.sizing else {
            return Ok(None);
        };
        let current = self.max();
        if current <= 1 {
            return Ok(None);
        }
        let hardware = sizing.hardware();
        let low_ram = self.memory.lock().expect("slot memory").pressure.observe(
            hardware.known_free_ram(),
            sizing.model().ram_reserve(current),
        );
        if hardware.below_vram_reserve() {
            self.release_extra_slots()?;
            return Ok(Some(
                "Released the extra server slots because graphics memory is low.".into(),
            ));
        }
        let Some(free) = low_ram else {
            return Ok(None);
        };
        self.release_extra_slots()?;
        let note = ram_limit_note(1, current, Some(free));
        self.memory.lock().expect("slot memory").limit = Some(note.clone());
        activity::slot_memory_limit(&note);
        Ok(Some(note))
    }

    fn release_extra_slots(&self) -> Result<()> {
        let (lock, changed) = &*self.status;
        let status = lock.lock().expect("server state");
        if matches!(*status, State::Ready(_)) && self.max() > 1 {
            self.release_extra.store(true, Relaxed);
        }
        let (status, _) = changed
            .wait_timeout_while(status, Duration::from_secs(120), |state| {
                matches!(state, State::Starting)
                    || (matches!(state, State::Ready(_)) && self.release_extra.load(Relaxed))
            })
            .expect("server state");
        ensure!(
            matches!(*status, State::Ready(_)) && self.max() == 1,
            "managed server did not return to one slot after memory pressure"
        );
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub context: u32,
    pub no_context_shift: bool,
    pub kv_unified: bool,
    /// None offloads all layers on a GPU. The CPU backend always uses zero.
    pub gpu_layers: Option<u32>,
    pub parallel: u16,
    pub max_restarts: u8,
    pub startup_timeout: Duration,
}

impl ServerConfig {
    /// Total `--ctx-size` passed to llama-server across all slots.
    /// Unified-KV profiles share one pool across slots and keep at least
    /// 4,096 tokens so a 1-slot CPU/Vulkan/low-VRAM run still fits long lines.
    pub(crate) fn total_context(&self) -> u32 {
        let base = self.context.saturating_mul(u32::from(self.parallel));
        if self.kv_unified {
            base.max(4096)
        } else {
            base
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            context: 4096,
            no_context_shift: false,
            kv_unified: false,
            gpu_layers: None,
            parallel: 1,
            max_restarts: 2,
            startup_timeout: Duration::from_secs(120),
        }
    }
}

enum State {
    Starting,
    Ready(u16),
    Failed(String),
    Stopped,
}

type Status = Arc<(Mutex<State>, Condvar)>;

/// A job owns this guard. Dropping it stops and reaps its server.
pub struct Server {
    status: Status,
    stop: Sender<()>,
    thread: Option<JoinHandle<Result<()>>>,
    pub(crate) capacity: Arc<ManagedCapacity>,
}

struct SessionFiles {
    directory: PathBuf,
    journal: PathBuf,
    lock: ManagedLock,
}

impl SessionFiles {
    fn open(app_dir: &Path) -> Result<Self> {
        let directory = managed_directory(app_dir, Storage::Runtime)?;
        let lock = lock(&directory.join(".server.lock"))?;
        let journal = directory.join("llama-server.pid.json");
        cleanup_orphan(&journal)?;
        Ok(Self {
            directory,
            journal,
            lock,
        })
    }
}

impl Server {
    /// Install the build for the selected device and start a verified model.
    pub fn start(
        app_dir: &Path,
        model: VerifiedDownload,
        device: Device,
        config: ServerConfig,
        progress: impl FnMut(DownloadProgress) -> ControlFlow<()>,
    ) -> Result<Self> {
        Self::start_sized(
            app_dir,
            model,
            device,
            config,
            None,
            &AtomicBool::new(false),
            progress,
        )
    }

    pub(crate) fn start_sized(
        app_dir: &Path,
        model: VerifiedDownload,
        device: Device,
        config: ServerConfig,
        sizing: Option<SlotSizing>,
        cancel: &AtomicBool,
        progress: impl FnMut(DownloadProgress) -> ControlFlow<()>,
    ) -> Result<Self> {
        ensure!(
            model.storage == Storage::Models,
            "managed server requires a verified model"
        );
        let session = SessionFiles::open(app_dir)?;
        let executable = Build::for_device(device.backend)?.install(app_dir, progress)?;
        Self::start_from_paths_sized(
            session,
            executable,
            model.path().to_owned(),
            device,
            config,
            sizing,
            cancel,
        )
    }

    /// Start a GGUF the user added. Its path, size and modification time were
    /// checked against the record made when it was added.
    pub(crate) fn start_user_sized(
        app_dir: &Path,
        model: &Path,
        device: Device,
        config: ServerConfig,
        sizing: Option<SlotSizing>,
        cancel: &AtomicBool,
        progress: impl FnMut(DownloadProgress) -> ControlFlow<()>,
    ) -> Result<Self> {
        let session = SessionFiles::open(app_dir)?;
        let executable = Build::for_device(device.backend)?.install(app_dir, progress)?;
        Self::start_from_paths_sized(
            session,
            executable,
            model.to_owned(),
            device,
            config,
            sizing,
            cancel,
        )
    }

    #[cfg(any(test, target_os = "linux"))]
    pub(super) fn start_fixture(
        home: &Path,
        executable: PathBuf,
        model: PathBuf,
        config: ServerConfig,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        Self::start_from_paths_sized(
            SessionFiles::open(home)?,
            executable,
            model,
            super::Hardware::default().select(true),
            config,
            None,
            cancel,
        )
    }

    #[cfg(all(test, target_os = "linux"))]
    fn start_from_paths(
        session: SessionFiles,
        executable: PathBuf,
        model: PathBuf,
        device: Device,
        config: ServerConfig,
    ) -> Result<Self> {
        Self::start_from_paths_sized(
            session,
            executable,
            model,
            device,
            config,
            None,
            &AtomicBool::new(false),
        )
    }

    fn start_from_paths_sized(
        session: SessionFiles,
        executable: PathBuf,
        model: PathBuf,
        device: Device,
        config: ServerConfig,
        sizing: Option<SlotSizing>,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        if cancel.load(Relaxed) {
            return Err(crate::llm::TranslationStopped.into());
        }
        ensure!(
            config.context > 0
                && config.parallel > 0
                && config
                    .context
                    .checked_mul(u32::from(config.parallel))
                    .is_some(),
            "context and parallel slots must be positive"
        );
        ensure!(
            !config.startup_timeout.is_zero(),
            "server startup timeout must be positive"
        );
        let SessionFiles {
            directory,
            journal,
            lock: session_lock,
        } = session;
        let mut log = platform::open_managed(&directory.join("llama-server.log"), true, true)?;
        writeln!(
            log,
            "[v1] Starting managed llama-server ({})",
            device.backend
        )?;
        if let Some(reason) = device.cpu_reason {
            writeln!(log, "[v1] CPU selected ({reason})")?;
        }

        let timeout = config
            .startup_timeout
            .saturating_add(Duration::from_secs(2));
        let sizing =
            sizing.filter(|_| config.gpu_layers.is_none() && device.backend == Backend::Cuda);
        let attempts = u32::from(config.max_restarts) + if sizing.is_some() { 3 } else { 1 };
        let status = Arc::new((Mutex::new(State::Starting), Condvar::new()));
        let capacity = Arc::new(ManagedCapacity {
            slots: AtomicUsize::new(usize::from(config.parallel)),
            sizing,
            memory: Mutex::new(SlotMemory::default()),
            release_extra: AtomicBool::new(false),
            status: Arc::clone(&status),
        });
        let (stop, stopped) = mpsc::channel();
        let ready = Arc::clone(&status);
        let manager = Supervisor {
            executable,
            model,
            device,
            config,
            journal,
            log,
            stopped,
            capacity: Arc::clone(&capacity),
        };
        let supervise = move || {
            let result = manager.run(&ready);
            drop(session_lock);
            set_state(
                &ready,
                match &result {
                    Ok(()) => State::Stopped,
                    Err(error) => State::Failed(format!("{error:#}")),
                },
            );
            result
        };
        #[cfg(test)]
        let supervise = activity::inherit_test_session(supervise);
        let thread = thread::Builder::new()
            .name("rpgt-llama-server".into())
            .spawn(supervise)?;
        let server = Self {
            status,
            stop,
            thread: Some(thread),
            capacity,
        };
        // On cancellation the guard drops here, stopping and reaping the
        // supervisor's still-loading process before the call returns.
        server.wait_for_endpoint(timeout.saturating_mul(attempts), Some(cancel))?;
        Ok(server)
    }

    /// Wait for the current process, including a restart, to pass /health.
    /// The initial random port remains stable once it has been reported ready.
    pub fn endpoint(&self, timeout: Duration) -> Result<String> {
        self.wait_for_endpoint(timeout, None)
    }

    fn wait_for_endpoint(&self, timeout: Duration, cancel: Option<&AtomicBool>) -> Result<String> {
        let (lock, changed) = &*self.status;
        let started = Instant::now();
        let mut state = lock.lock().expect("server state");
        while matches!(*state, State::Starting) {
            if cancel.is_some_and(|cancel| cancel.load(Relaxed)) {
                return Err(crate::llm::TranslationStopped.into());
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                break;
            }
            let wait = cancel.map_or(remaining, |_| remaining.min(POLL_INTERVAL));
            (state, _) = changed.wait_timeout(state, wait).expect("server state");
        }
        match &*state {
            State::Ready(port) => Ok(base_url(*port)),
            State::Starting => bail!("timed out waiting for managed llama-server"),
            State::Stopped => bail!("managed llama-server is stopped"),
            State::Failed(error) => bail!("{error}"),
        }
    }

    /// Stop a server even while a translation still holds its endpoint handle.
    pub(super) fn shutdown(&self) -> Result<()> {
        // The receiver is disconnected if the supervisor already exited.
        let _ = self.stop.send(());
        let (lock, changed) = &*self.status;
        let state = changed
            .wait_while(lock.lock().expect("server state"), |state| {
                matches!(state, State::Starting | State::Ready(_))
            })
            .expect("server state");
        if let State::Failed(error) = &*state {
            bail!("{error}");
        }
        Ok(())
    }

    pub fn stop(mut self) -> Result<()> {
        self.join()
    }

    fn join(&mut self) -> Result<()> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        // A disconnected channel means the supervisor has already exited.
        let _ = self.stop.send(());
        thread
            .join()
            .map_err(|_| anyhow::anyhow!("managed server supervisor panicked"))?
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Err(error) = self.join() {
            eprintln!("Managed llama-server: {error:#}");
        }
    }
}

fn set_state(status: &Status, state: State) {
    *status.0.lock().expect("server state") = state;
    status.1.notify_all();
}

fn base_url(port: u16) -> String {
    format!("http://{LISTEN_HOST}:{port}")
}

struct Supervisor {
    executable: PathBuf,
    model: PathBuf,
    device: Device,
    config: ServerConfig,
    journal: PathBuf,
    log: File,
    stopped: Receiver<()>,
    capacity: Arc<ManagedCapacity>,
}

enum StartupSizing<'a> {
    ProbeAfterOneSlot(&'a SlotSizing),
    VerifyAfterDirectStart(&'a SlotSizing),
}

impl Supervisor {
    fn run(mut self, status: &Status) -> Result<()> {
        let mut stable_port = None;
        let mut sizing = if let Some(sizing) = self.capacity.sizing.as_ref() {
            if let Some(one_slot) = sizing.one_slot_vram_bytes {
                let hardware = sizing.hardware();
                let (slots, ram_limit) = sizing
                    .pre_start_fit(&hardware)
                    .expect("one_slot_vram_bytes was checked");
                let slots = u16::try_from(slots).context("managed slot count")?;
                writeln!(
                    &self.log,
                    "[v1] Slot sizing before loading the model: {slots} selected, free VRAM {} MiB, free RAM {} MiB, {} MiB one-slot VRAM, {} MiB safety margin, {} MiB KV per slot, {} MiB VRAM reserve",
                    show_mib(hardware.available_vram_bytes),
                    show_mib(hardware.available_ram_bytes),
                    one_slot >> 20,
                    ONE_SLOT_VRAM_MARGIN >> 20,
                    sizing.kv_bytes >> 20,
                    sizing.vram_reserve >> 20,
                )?;
                if let Some(note) = &ram_limit {
                    writeln!(&self.log, "[v1] {note}")?;
                }
                self.capacity.memory.lock().expect("slot memory").limit = ram_limit;
                self.config.parallel = slots;
                (slots > 1).then_some(StartupSizing::VerifyAfterDirectStart(sizing))
            } else {
                Some(StartupSizing::ProbeAfterOneSlot(sizing))
            }
        } else {
            None
        };
        let mut restart = 0;
        loop {
            if self.stop_requested(Duration::ZERO) {
                return Ok(());
            }
            let port = match stable_port {
                Some(port) => port,
                None => TcpListener::bind((LISTEN_HOST, 0))?.local_addr()?.port(),
            };
            let error = match self.serve(port, status, &mut stable_port, sizing.take()) {
                Ok(Some(slots)) => {
                    self.config.parallel = slots;
                    continue;
                }
                Ok(None) => return Ok(()),
                Err(error) => error,
            };
            set_state(status, State::Starting);
            writeln!(self.log, "[v1] {error:#}")?;
            if self.journal.try_exists()? {
                if activity::session().is_some() {
                    activity::problem(
                        None,
                        Severity::Error,
                        &format!("{error:#}"),
                        "stopping because server cleanup failed",
                    );
                }
                return Err(error).context("could not clean up the failed llama-server");
            }
            if self.config.parallel > 1 && self.capacity.sizing.is_some() {
                writeln!(
                    self.log,
                    "[v1] Falling back to one slot after a parallel server failure"
                )?;
                self.config.parallel = 1;
                self.capacity.slots.store(1, Relaxed);
                self.capacity.memory.lock().expect("slot memory").limit = None;
                activity::problem(
                    None,
                    Severity::Warning,
                    &format!("{error:#}"),
                    "restarting managed server with one slot",
                );
                continue;
            }
            if restart == self.config.max_restarts {
                if activity::session().is_some() {
                    activity::problem(
                        None,
                        Severity::Error,
                        &format!("{error:#}"),
                        "stopping after exhausting managed server restarts",
                    );
                }
                return Err(error).context(format!("managed llama-server exhausted {restart} restarts; see runtime/llama-server.log"));
            }
            if self.stop_requested(POLL_INTERVAL) {
                return Ok(());
            }
            if activity::session().is_some() {
                activity::problem(
                    None,
                    Severity::Warning,
                    &format!("{error:#}"),
                    &format!(
                        "restarting managed server (attempt {} of {})",
                        restart + 1,
                        self.config.max_restarts
                    ),
                );
            }
            restart += 1;
        }
    }

    fn serve(
        &self,
        port: u16,
        status: &Status,
        stable_port: &mut Option<u16>,
        sizing: Option<StartupSizing<'_>>,
    ) -> Result<Option<u16>> {
        let started = Instant::now();
        let mut child = self.spawn(port)?;
        let mut announced = false;
        let result = (|| {
            let pid = child.child.id();
            let identity = platform::process_identity(pid)?
                .context("server exited before its identity could be recorded")?;
            let record = ProcessRecord {
                version: 1,
                pid,
                identity,
            };
            crate::config::atomic_write(&self.journal, &serde_json::to_vec(&record)?)?;

            let ready = self.wait_for_health(&mut child, port)?;
            if ready {
                match sizing {
                    Some(StartupSizing::ProbeAfterOneSlot(sizing)) => {
                        let hardware = sizing.hardware();
                        let (slots, ram_limit) = sizing.fit(&hardware);
                        let slots = u16::try_from(slots).context("managed slot count")?;
                        writeln!(
                            &self.log,
                            "[v1] Slot sizing after loading the model: {slots} selected, free VRAM {} MiB, free RAM {} MiB, {} MiB KV per slot, {} MiB VRAM reserve",
                            show_mib(hardware.available_vram_bytes),
                            show_mib(hardware.available_ram_bytes),
                            sizing.kv_bytes >> 20,
                            sizing.vram_reserve >> 20,
                        )?;
                        if let Some(note) = &ram_limit {
                            writeln!(&self.log, "[v1] {note}")?;
                        }
                        self.capacity.memory.lock().expect("slot memory").limit = ram_limit;
                        if slots > self.config.parallel {
                            return Ok(Some(slots));
                        }
                    }
                    Some(StartupSizing::VerifyAfterDirectStart(sizing)) => {
                        let hardware = sizing.hardware();
                        if hardware.below_vram_reserve() {
                            let detail = format!(
                                "Free VRAM after loading {} slots ({} MiB) is below the {} MiB reserve.",
                                self.config.parallel,
                                show_mib(hardware.available_vram_bytes),
                                sizing.vram_reserve >> 20,
                            );
                            writeln!(&self.log, "[v1] {detail} Falling back to one slot.")?;
                            self.capacity.slots.store(1, Relaxed);
                            self.capacity.memory.lock().expect("slot memory").limit = None;
                            activity::problem(
                                None,
                                Severity::Warning,
                                &detail,
                                "restarting managed server with one slot",
                            );
                            return Ok(Some(1));
                        }
                    }
                    None => {}
                }
                self.capacity
                    .slots
                    .store(usize::from(self.config.parallel), Relaxed);
                self.capacity.release_extra.store(false, Relaxed);
                writeln!(
                    &self.log,
                    "[v1] Managed llama-server ready after {:.3}s",
                    started.elapsed().as_secs_f64()
                )?;
                *stable_port = Some(port);
                activity::emit(None, || {
                    ActivityKind::App(AppEvent::ServerStarted {
                        port,
                        backend: self.device.backend.to_string(),
                        slots: Some(self.config.parallel),
                    })
                });
                announced = true;
                set_state(status, State::Ready(port));
                loop {
                    if self.stop_requested(POLL_INTERVAL) {
                        break;
                    }
                    if self.capacity.release_extra.load(Relaxed) {
                        writeln!(
                            &self.log,
                            "[v1] Releasing extra slots after memory pressure"
                        )?;
                        return Ok(Some(1));
                    }
                    if let Some(exit) = child.child.try_wait()? {
                        bail!("llama-server exited ({exit})");
                    }
                }
            }
            Ok(None)
        })();
        set_state(status, State::Starting);
        child.stop().context("stopping managed llama-server")?;
        if announced {
            activity::emit(None, || ActivityKind::App(AppEvent::ServerStopped { port }));
        }
        remove_journal(&self.journal)?;
        if result.is_err() {
            self.capacity.release_extra.store(false, Relaxed);
        }
        result
    }

    fn wait_for_health(&self, child: &mut Running, port: u16) -> Result<bool> {
        let started = Instant::now();
        let agent = crate::http::loopback(crate::http::LoopbackOpts {
            timeout_global: Some(Duration::from_secs(1)),
            ..Default::default()
        });
        let health = format!("{}/health", base_url(port));
        loop {
            if let Some(exit) = child.child.try_wait()? {
                #[cfg(target_os = "windows")]
                if exit.code() == Some(platform::DLL_NOT_FOUND) {
                    crate::requirements::request_vc_prompt();
                    bail!("{} ({exit})", platform::VC_RUNTIME_FAILED);
                }
                bail!("llama-server exited before becoming healthy ({exit})");
            }
            if platform::owns_listener(child.child.id(), port)? {
                if let Ok(mut response) = agent.get(&health).call() {
                    let body = response
                        .body_mut()
                        .with_config()
                        .limit(4096)
                        .read_json::<serde_json::Value>();
                    if response.status().as_u16() == 200
                        && body.is_ok_and(|body| body["status"] == "ok")
                        && child.child.try_wait()?.is_none()
                        && platform::owns_listener(child.child.id(), port)?
                    {
                        return Ok(true);
                    }
                }
            }
            ensure!(
                started.elapsed() < self.config.startup_timeout,
                "llama-server did not pass /health within {:?}",
                self.config.startup_timeout
            );
            if self.stop_requested(POLL_INTERVAL) {
                return Ok(false);
            }
        }
    }

    fn spawn(&self, port: u16) -> Result<Running> {
        let gpu_layers = match (self.device.backend, self.config.gpu_layers) {
            (Backend::Cpu, _) => "0".to_owned(),
            (_, Some(layers)) => layers.to_string(),
            (_, None) => "all".to_owned(),
        };
        let prompt_cache_mib = PROMPT_CACHE_MIB;
        #[cfg(debug_assertions)]
        let prompt_cache_mib = std::env::var("RPGMRT_BENCH_PROMPT_CACHE_MIB")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|value| *value <= 8192)
            .unwrap_or(prompt_cache_mib);
        let context_shift = if self.config.no_context_shift {
            " --no-context-shift"
        } else {
            ""
        };
        let kv_unified = if self.config.parallel > 1 && self.config.kv_unified {
            " --kv-unified"
        } else {
            ""
        };
        let total_ctx = self.config.total_context();
        writeln!(
            &self.log,
            "[v1] Managed llama-server arguments: --ctx-size {} --n-gpu-layers {} --parallel {} --cache-ram {}{context_shift}{kv_unified}",
            total_ctx, gpu_layers, self.config.parallel, prompt_cache_mib
        )?;
        let mut cmd = Command::new(&self.executable);
        let directory = self
            .executable
            .parent()
            .context("server executable has no directory")?;
        cmd.current_dir(directory)
            .args([
                "--host",
                &LISTEN_HOST.to_string(),
                "--port",
                &port.to_string(),
            ])
            .arg("--model")
            .arg(&self.model)
            .args([
                "--ctx-size",
                &total_ctx.to_string(),
                "--n-gpu-layers",
                &gpu_layers,
            ])
            .args(["--parallel", &self.config.parallel.to_string(), "--no-ui"])
            .args(["--cache-ram", &prompt_cache_mib.to_string()])
            .stdin(Stdio::null())
            .stdout(self.log.try_clone()?)
            .stderr(self.log.try_clone()?);
        if let Some(selector) = &self.device.selector {
            // Each visibility mask exposes the selected physical GPU as
            // logical device zero. Require it so a GPU build cannot silently
            // use the CPU if the selected backend did not load.
            match self.device.backend {
                Backend::Cuda => cmd
                    .env("CUDA_VISIBLE_DEVICES", selector)
                    .args(["--device", "CUDA0"]),
                Backend::Vulkan => cmd
                    .env("GGML_VK_VISIBLE_DEVICES", selector)
                    .args(["--device", "Vulkan0"]),
                Backend::Cpu => &mut cmd,
            };
        }
        if self.config.parallel > 1 {
            cmd.arg("--cont-batching");
            if self.config.kv_unified {
                cmd.arg("--kv-unified");
            }
        }
        if self.config.no_context_shift {
            cmd.arg("--no-context-shift");
        }
        let (child, job) = platform::spawn_server(&mut cmd, directory)?;
        Ok(Running {
            child,
            _job: Some(job),
        })
    }

    fn stop_requested(&self, duration: Duration) -> bool {
        !matches!(
            self.stopped.recv_timeout(duration),
            Err(RecvTimeoutError::Timeout)
        )
    }
}

fn show_mib(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "unknown".into(), |bytes| (bytes >> 20).to_string())
}

struct Running {
    child: Child,
    // Keep the Windows job alive through child cleanup.
    _job: Option<platform::ServerJob>,
}

impl Running {
    fn stop(&mut self) -> Result<ExitStatus> {
        if let Some(status) = self.child.try_wait()? {
            return Ok(status);
        }
        if let Err(error) = self.child.kill() {
            return self.child.try_wait()?.ok_or_else(|| error.into());
        }
        Ok(self.child.wait()?)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            eprintln!(
                "Could not stop managed llama-server {}: {error:#}",
                self.child.id()
            );
        }
    }
}

#[derive(Serialize, Deserialize)]
struct ProcessRecord {
    version: u64,
    pid: u32,
    identity: String,
}

fn cleanup_orphan(journal: &Path) -> Result<()> {
    let file = match platform::open_managed(journal, false, false) {
        Ok(file) => file,
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(())
        }
        Err(e) => return Err(e).context("reading managed server PID record"),
    };
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 4096,
        "managed server PID record is too large"
    );
    let record: ProcessRecord =
        crate::config::parse_versioned(&bytes, "managed server PID record", 1)?;
    platform::stop_orphan(record.pid, &record.identity)
        .with_context(|| format!("cleaning up managed server PID {}", record.pid))?;
    remove_journal(journal)
}

fn remove_journal(journal: &Path) -> Result<()> {
    match fs::remove_file(journal) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).context("removing managed server PID record"),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;

#[cfg(test)]
mod sizing_tests;

#[cfg(all(test, windows))]
mod windows_tests;
