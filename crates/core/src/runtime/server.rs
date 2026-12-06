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

    #[cfg(any(test, all(feature = "gui-test-support", target_os = "linux")))]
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
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(1)))
            .build()
            .new_agent();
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
mod tests {
    use super::*;
    use crate::runtime::tests::TestHome;
    use rustix::net::{
        bind, listen, socket, sockopt::set_socket_reuseaddr, AddressFamily, SocketType,
    };
    use std::io::{BufRead, BufReader};
    use std::net::{SocketAddrV4, TcpStream};
    use std::os::unix::fs::PermissionsExt;

    fn config() -> ServerConfig {
        ServerConfig {
            startup_timeout: Duration::from_secs(15),
            ..ServerConfig::default()
        }
    }

    fn cpu() -> Device {
        crate::runtime::Hardware::default().select(true)
    }

    fn fake(home: &TestHome, device: &Device, config: &ServerConfig) -> PathBuf {
        let backend = device.backend;
        // The script uses exec so the HTTP listener keeps the PID owned by the
        // supervisor. Positional arguments check exactly what the manager sent.
        let executable = home.path().join("fake-llama");
        let context = config.context * u32::from(config.parallel);
        let slots = config.parallel;
        let (layers, device_check, argument_count) = match backend {
            Backend::Cuda | Backend::Vulkan => {
                let (key, logical) = if backend == Backend::Cuda {
                    ("CUDA_VISIBLE_DEVICES", "CUDA0")
                } else {
                    ("GGML_VK_VISIBLE_DEVICES", "Vulkan0")
                };
                let selector = device.selector.as_deref().unwrap();
                (
                    "all",
                    format!(
                        "[ \"${{16}} ${{17}}\" = '--device {logical}' ]
[ \"${key}\" = '{selector}' ]"
                    ),
                    17,
                )
            }
            Backend::Cpu => ("0", String::new(), 15),
        };
        let continuous = if slots > 1 {
            format!("[ \"${{{}}}\" = '--cont-batching' ]", argument_count + 1)
        } else {
            String::new()
        };
        let shift_flag_count = usize::from(config.no_context_shift);
        let argument_count = argument_count + usize::from(slots > 1) + shift_flag_count;
        let context_shift = if config.no_context_shift {
            "for last do :; done\n[ \"$last\" = '--no-context-shift' ]"
        } else {
            ""
        };
        let allow_restart = if slots > 1 && backend == Backend::Cpu {
            format!(
                "if [ \"${{12}}\" = 1 ]; then\n[ \"$8\" = {} ]\n[ \"$#\" = {} ]\nelse\n",
                config.context,
                15 + shift_flag_count
            )
        } else {
            String::new()
        };
        let end_restart = if allow_restart.is_empty() { "" } else { "fi" };
        let script = format!(
            "#!/bin/sh\n\
             set -eu\n\
             {allow_restart}\n\
             [ \"$1 $2 $3 $5 $7 $8 $9 ${{10}} ${{11}} ${{12}} ${{13}}\" = '--host 127.0.0.1 --port --model --ctx-size {context} --n-gpu-layers {layers} --parallel {slots} --no-ui' ]\n\
             [ \"${{14}} ${{15}}\" = '--cache-ram 256' ]\n\
             {continuous}\n\
             {device_check}\n\
             [ \"$#\" = {argument_count} ]\n\
             {end_restart}\n\
             {context_shift}\n\
             [ -f \"$6\" ]\n\
             export RPGMRT_HOME='{}' RPGMRT_FAKE_PORT=\"$4\"\n\
             exec '{}' --ignored --exact --test-threads=1 runtime::server::tests::fake_llama_server --nocapture\n",
            home.path().display(),
            std::env::current_exe().unwrap().display(),
        );
        fs::write(&executable, script).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        executable
    }

    fn start_fake(home: &TestHome, config: ServerConfig) -> Result<Server> {
        start_fake_on(home, config, cpu())
    }

    fn start_fake_on(home: &TestHome, config: ServerConfig, device: Device) -> Result<Server> {
        let program = fake(home, &device, &config);
        let model = home.path().join("test.gguf");
        fs::write(&model, b"synthetic model").unwrap();
        Server::start_from_paths(
            SessionFiles::open(home.path())?,
            program,
            model,
            device,
            config,
        )
    }

    fn journal(home: &TestHome) -> PathBuf {
        home.path().join("runtime/llama-server.pid.json")
    }

    #[test]
    fn managed_qwen_passes_the_profile_context_shift_setting_to_llama_server() {
        let home = TestHome::new();
        let entry = crate::runtime::catalogue_model("qwen3-8-27b").unwrap();
        let config = ServerConfig {
            no_context_shift: true,
            ..config()
        };
        let program = fake(&home, &cpu(), &config);
        let managed = super::super::ManagedModel::start_fixture(
            home.path(),
            entry,
            &program,
            &AtomicBool::new(false),
        )
        .expect("managed Qwen starts with --no-context-shift");
        assert!(managed.endpoint(Duration::ZERO).is_ok());
        let log = fs::read_to_string(home.path().join("runtime/llama-server.log")).unwrap();
        assert!(log.contains("--cache-ram 256 --no-context-shift"));
    }

    #[test]
    fn reports_the_ram_limit_only_when_vram_could_fit_more_slots() {
        let sizing = SlotSizing {
            ram_bytes: Some(16 << 30),
            kv_bytes: 192 << 20,
            one_slot_vram_bytes: None,
            host_ram_bytes_per_slot: None,
            widths: vec![1, 2, 4],
            cuda_uuid: None,
            vram_cap: None,
            vram_reserve: crate::harness::SHARED_VRAM_RESERVE,
            test_memory: None,
        };
        let mut hardware = SlotHardware {
            self_host: true,
            on_gpu: true,
            available_vram_bytes: Some(3 << 30),
            total_ram_bytes: sizing.ram_bytes,
            available_ram_bytes: Some(4608 << 20),
            latency_rising: false,
            vram_reserve_bytes: sizing.vram_reserve,
        };
        let (slots, note) = sizing.fit(&hardware);
        assert_eq!(slots, 2);
        let note = note.unwrap();
        assert_eq!(
            note,
            "Using 2 of 4 parallel requests: low free memory (4.8 GB free)."
        );
        activity::with_test_session(|log| {
            activity::slot_memory_limit(&note);
            assert!(log.poll(Default::default(), 1).events[0]
                .to_string()
                .ends_with(&note));
        });
        hardware.available_vram_bytes = Some((2 << 30) + sizing.kv_bytes);
        assert_eq!(sizing.fit(&hardware), (2, None));
        hardware.available_ram_bytes = None;
        assert_eq!(
            sizing.fit(&hardware),
            (
                1,
                Some("Using 1 of 2 parallel requests: free memory could not be measured.".into())
            )
        );
    }

    #[test]
    fn gives_each_parallel_slot_the_full_profile_context() {
        let home = TestHome::new();
        let server = start_fake(
            &home,
            ServerConfig {
                parallel: 4,
                ..config()
            },
        )
        .unwrap();
        assert_eq!(server.capacity.widths(), [1, 2, 3, 4]);
        let port = server.endpoint(Duration::ZERO).unwrap();
        server.capacity.release_extra_slots().unwrap();
        assert_eq!(server.capacity.widths(), [1]);
        assert_eq!(server.endpoint(Duration::ZERO).unwrap(), port);
        server.stop().unwrap();
        assert!(!journal(&home).exists());
    }

    fn read_pid(home: &TestHome) -> Option<u32> {
        let bytes = fs::read(journal(home)).ok()?;
        let row: ProcessRecord = serde_json::from_slice(&bytes).unwrap();
        Some(row.pid)
    }

    fn wait_until(mut predicate: impl FnMut() -> bool) {
        let started = Instant::now();
        while !predicate() {
            assert!(
                started.elapsed() < Duration::from_secs(15),
                "supervisor state did not change"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn port(endpoint: &str) -> u16 {
        endpoint
            .strip_prefix("http://127.0.0.1:")
            .unwrap()
            .parse()
            .unwrap()
    }

    #[test]
    fn gpu_visibility_and_logical_device_reach_the_server_command() {
        let mut hardware = crate::runtime::Hardware::preview("desktop");
        for backend in [Backend::Cuda, Backend::Vulkan] {
            let home = TestHome::new();
            if backend == Backend::Vulkan {
                hardware.gpus[0].cuda_uuid = None;
                hardware.gpus[0].vulkan_index = Some(3);
            }
            let device = hardware.select(false);
            assert_eq!(device.backend, backend);
            let server = start_fake_on(&home, config(), device).unwrap();
            assert!(server.endpoint(Duration::ZERO).is_ok());
        }
    }

    #[test]
    fn serves_only_after_health_and_stops_on_drop() {
        let home = TestHome::new();
        let server = start_fake(&home, config()).unwrap();
        let endpoint = server.endpoint(Duration::ZERO).unwrap();
        let pid = read_pid(&home).unwrap();
        assert!(platform::owns_listener(pid, port(&endpoint)).unwrap());
        assert!(start_fake(&home, config())
            .err()
            .unwrap()
            .to_string()
            .contains("managed resource"));
        let log = fs::read_to_string(home.path().join("runtime/llama-server.log")).unwrap();
        assert!(log.contains("health warming up"));
        assert!(log.contains("health ready"));

        drop(server);
        assert!(!journal(&home).exists());
        assert!(platform::process_identity(pid).unwrap().is_none());
        assert!(TcpStream::connect((LISTEN_HOST, port(&endpoint))).is_err());
    }

    #[test]
    fn activity_records_successful_server_lifecycle() {
        let home = TestHome::new();
        activity::with_test_session(|activity| {
            let cursor = activity.poll(Default::default(), usize::MAX).next;
            let server = start_fake(&home, config()).unwrap();
            let port = port(&server.endpoint(Duration::ZERO).unwrap());
            server.stop().unwrap();
            let kinds: Vec<_> = activity
            .poll(cursor, usize::MAX).events.into_iter().filter(|event| {
                matches!(&event.kind,
                    ActivityKind::App(AppEvent::ServerStarted { port: actual, .. } | AppEvent::ServerStopped { port: actual })
                        if *actual == port)
            }).collect();
            assert_eq!(kinds.len(), 2);
            assert!(
                matches!(&kinds[0].kind, ActivityKind::App(AppEvent::ServerStarted { backend, .. }) if backend == "CPU")
            );
            assert!(matches!(
                &kinds[1].kind,
                ActivityKind::App(AppEvent::ServerStopped { .. })
            ));
        });
    }

    #[test]
    fn restarts_same_endpoint_then_caps_crashes() {
        let home = TestHome::new();
        let server = start_fake(
            &home,
            ServerConfig {
                max_restarts: 1,
                ..config()
            },
        )
        .unwrap();
        let endpoint = server.endpoint(Duration::ZERO).unwrap();
        let pid = read_pid(&home).unwrap();
        fs::write(home.path().join("crash"), "").unwrap();

        wait_until(|| read_pid(&home).is_some_and(|restart| restart != pid));
        assert_eq!(server.endpoint(Duration::from_secs(5)).unwrap(), endpoint);
        let restarted = read_pid(&home).unwrap();
        assert!(platform::process_identity(pid).unwrap().is_none());
        fs::write(home.path().join("crash"), "").unwrap();

        wait_until(|| matches!(*server.status.0.lock().unwrap(), State::Failed(_)));
        let error = server.stop().unwrap_err();
        assert!(
            error.to_string().contains("exhausted 1 restarts"),
            "{error:#}"
        );
        assert!(platform::process_identity(restarted).unwrap().is_none());
        assert!(!journal(&home).exists());
    }

    #[test]
    fn a_session_can_start_again_after_the_server_exhausts_its_restarts() {
        let home = TestHome::new();
        let program = fake(&home, &cpu(), &config());
        let session = super::super::ManagedSession::with_fake_server(program);
        let hardware = super::super::Hardware::default();
        let ensure = || {
            session.ensure(home.path(), "index-translate-2b", &hardware, true, |_| {
                ControlFlow::Continue(())
            })
        };
        let first = ensure().unwrap();
        fs::write(home.path().join("crash"), "").unwrap();
        wait_until(|| {
            first
                .endpoint(Duration::ZERO)
                .is_err_and(|error| error.to_string().contains("exhausted 0 restarts"))
        });
        let recovered = ensure().unwrap();
        assert!(!Arc::ptr_eq(&first, &recovered));
        assert!(recovered.endpoint(Duration::ZERO).is_ok());
        session.stop().unwrap();
        assert!(!journal(&home).exists());
    }

    #[test]
    fn stopping_cold_start_reaps_the_server_and_ready_sessions_remain_reusable() {
        let home = TestHome::new();
        let hold = home.path().join("hold-startup");
        fs::write(&hold, "").unwrap();
        let program = fake(&home, &cpu(), &config());
        let session = super::super::ManagedSession::with_fake_server(program);
        let hardware = super::super::Hardware::default();
        let cancel = AtomicBool::new(false);
        let ensure = || {
            session.ensure_cancellable(
                home.path(),
                "index-translate-2b",
                &hardware,
                true,
                &cancel,
                |_| ControlFlow::Continue(()),
            )
        };
        let pid = thread::scope(|scope| {
            let starting = scope.spawn(ensure);
            wait_until(|| read_pid(&home).is_some());
            let pid = read_pid(&home).unwrap();
            cancel.store(true, Relaxed);
            let error = starting.join().unwrap().err().expect("loading must stop");
            assert!(crate::llm::stopped(&error), "{error:#}");
            pid
        });
        assert!(platform::process_identity(pid).unwrap().is_none());
        assert!(!journal(&home).exists());
        assert!(session.active_model_id().is_none());

        fs::remove_file(hold).unwrap();
        cancel.store(false, Relaxed);
        let ready = ensure().unwrap();
        cancel.store(true, Relaxed);
        let reused = ensure().unwrap();
        assert!(Arc::ptr_eq(&ready, &reused));
        session.stop().unwrap();
    }

    #[test]
    fn stops_an_orphan_only_when_its_process_identity_matches() {
        let home = TestHome::new();
        fs::create_dir(home.path().join("runtime")).unwrap();
        let cmd = Command::new("/bin/sleep")
            .arg("30")
            .env("RPGMRT_HOME", home.path())
            .spawn()
            .unwrap();
        let mut unrelated = Running {
            child: cmd,
            _job: None,
        };
        let pid = unrelated.child.id();
        let identity = platform::process_identity(pid).unwrap().unwrap();

        let record = ProcessRecord {
            version: 1,
            pid,
            identity: "stale boot or start time".into(),
        };
        fs::write(journal(&home), serde_json::to_vec(&record).unwrap()).unwrap();
        cleanup_orphan(&journal(&home)).unwrap();
        assert!(unrelated.child.try_wait().unwrap().is_none());
        assert!(!journal(&home).exists());

        let record = ProcessRecord { identity, ..record };
        fs::write(journal(&home), serde_json::to_vec(&record).unwrap()).unwrap();
        let managed = start_fake(&home, config()).unwrap();
        assert!(unrelated.child.try_wait().unwrap().is_some());
        assert_ne!(read_pid(&home), Some(pid));
        managed.stop().unwrap();
    }

    fn recording_fake(home: &TestHome, record_path: &Path, fail_parallel: bool) -> PathBuf {
        let executable = home.path().join("recording-fake-llama");
        let fail_block = if fail_parallel {
            "if [ \"$parallel\" -gt 1 ]; then\n  exit 1\nfi\n"
        } else {
            ""
        };
        let script = format!(
            "#!/bin/sh\n\
             set -eu\n\
             port=''\n\
             parallel=''\n\
             while [ \"$#\" -gt 0 ]; do\n\
               case \"$1\" in\n\
                 --port) port=\"$2\"; shift 2 ;;\n\
                 --parallel) parallel=\"$2\"; shift 2 ;;\n\
                 *) shift ;;\n\
               esac\n\
             done\n\
             printf '%s\\n' \"$parallel\" >> '{}'\n\
             {fail_block}\
             export RPGMRT_HOME='{}' RPGMRT_FAKE_PORT=\"$port\"\n\
             exec '{}' --ignored --exact --test-threads=1 runtime::server::tests::fake_llama_server --nocapture\n",
            record_path.display(),
            home.path().display(),
            std::env::current_exe().unwrap().display(),
        );
        fs::write(&executable, script).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        executable
    }

    fn read_recorded_parallels(record_path: &Path) -> Vec<u16> {
        fs::read_to_string(record_path)
            .unwrap()
            .lines()
            .map(|line| line.parse::<u16>().unwrap())
            .collect()
    }

    fn plamo_cuda_sizing(
        probe: impl Fn() -> (Option<u64>, Option<u64>) + Send + Sync + 'static,
    ) -> (Device, SlotSizing) {
        let hardware = crate::runtime::Hardware::preview("desktop");
        let device = hardware.select(false);
        assert_eq!(device.backend, Backend::Cuda);
        let entry = crate::runtime::catalogue_model("plamo-3-translate-0-8b").unwrap();
        let profile = crate::runtime::prompt_profile(&entry.prompt_profile).unwrap();
        let (parallel, sizing) =
            super::super::catalogue::server_slots(entry, profile, &hardware, &device);
        assert_eq!(parallel, 1);
        let mut sizing = sizing.expect("PLaMo 0.8B on CUDA has slot sizing");
        assert_eq!(sizing.one_slot_vram_bytes, Some(692 << 20));
        sizing.test_memory = Some(TestMemory(Arc::new(probe)));
        (device, sizing)
    }

    #[test]
    fn catalogue_model_with_recorded_one_slot_vram_starts_once_at_parallel_slots() {
        let home = TestHome::new();
        let record = home.path().join("invocations.log");
        let program = recording_fake(&home, &record, false);
        let model = home.path().join("plamo.gguf");
        fs::write(&model, b"synthetic model").unwrap();
        let (device, sizing) = plamo_cuda_sizing(|| (Some(8 << 30), Some(16 << 30)));

        let server = Server::start_from_paths_sized(
            SessionFiles::open(home.path()).unwrap(),
            program,
            model,
            device,
            config(),
            Some(sizing),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(server.capacity.max(), 24);
        assert_eq!(read_recorded_parallels(&record), vec![24]);
        server.stop().unwrap();
    }

    #[test]
    fn model_without_recorded_one_slot_vram_keeps_two_step_start() {
        let home = TestHome::new();
        let record = home.path().join("invocations.log");
        let program = recording_fake(&home, &record, false);
        let model = home.path().join("user.gguf");
        fs::write(&model, b"synthetic model").unwrap();
        let (device, mut sizing) = plamo_cuda_sizing(|| (Some(8 << 30), Some(16 << 30)));
        sizing.one_slot_vram_bytes = None;

        let server = Server::start_from_paths_sized(
            SessionFiles::open(home.path()).unwrap(),
            program,
            model,
            device,
            config(),
            Some(sizing),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(server.capacity.max(), 24);
        assert_eq!(read_recorded_parallels(&record), vec![1, 24]);
        server.stop().unwrap();
    }

    #[test]
    fn failed_or_memory_short_direct_start_falls_back_to_one_slot() {
        // Case 1: the direct multi-slot process fails to start (e.g. OOM).
        {
            let home = TestHome::new();
            let record = home.path().join("invocations-fail.log");
            let program = recording_fake(&home, &record, true);
            let model = home.path().join("plamo.gguf");
            fs::write(&model, b"synthetic model").unwrap();
            let (device, sizing) = plamo_cuda_sizing(|| (Some(8 << 30), Some(16 << 30)));

            let server = Server::start_from_paths_sized(
                SessionFiles::open(home.path()).unwrap(),
                program,
                model,
                device,
                config(),
                Some(sizing),
                &AtomicBool::new(false),
            )
            .unwrap();
            assert_eq!(server.capacity.max(), 1);
            assert_eq!(read_recorded_parallels(&record), vec![24, 1]);
            server.stop().unwrap();
        }

        // Case 2: the direct multi-slot start becomes healthy, but post-load
        // free VRAM is below the reserve.
        {
            let home = TestHome::new();
            let record = home.path().join("invocations-short.log");
            let program = recording_fake(&home, &record, false);
            let model = home.path().join("plamo.gguf");
            fs::write(&model, b"synthetic model").unwrap();
            let calls = Arc::new(AtomicUsize::new(0));
            let calls_probe = Arc::clone(&calls);
            let (device, sizing) = plamo_cuda_sizing(move || {
                let n = calls_probe.fetch_add(1, Relaxed);
                if n == 0 {
                    // Plenty of free VRAM before starting -> chooses 24 slots.
                    (Some(8 << 30), Some(16 << 30))
                } else {
                    // Below SHARED_VRAM_RESERVE (2 GiB) after loading.
                    (Some(256 << 20), Some(16 << 30))
                }
            });

            let server = Server::start_from_paths_sized(
                SessionFiles::open(home.path()).unwrap(),
                program,
                model,
                device,
                config(),
                Some(sizing),
                &AtomicBool::new(false),
            )
            .unwrap();
            assert_eq!(server.capacity.max(), 1);
            assert_eq!(read_recorded_parallels(&record), vec![24, 1]);
            server.stop().unwrap();
        }
    }

    #[test]
    #[ignore = "launched as the managed sidecar by the lifecycle tests"]
    fn fake_llama_server() {
        let port = std::env::var("RPGMRT_FAKE_PORT")
            .unwrap()
            .parse::<u16>()
            .unwrap();
        let home = PathBuf::from(std::env::var_os("RPGMRT_HOME").unwrap());
        let socket = socket(AddressFamily::INET, SocketType::STREAM, None).unwrap();
        set_socket_reuseaddr(&socket, true).unwrap();
        bind(&socket, &SocketAddrV4::new(LISTEN_HOST, port)).unwrap();
        listen(&socket, 8).unwrap();
        let socket = TcpListener::from(socket);
        socket.set_nonblocking(true).unwrap();
        let mut first = true;
        loop {
            if fs::remove_file(home.join("crash")).is_ok() {
                std::process::exit(42);
            }
            let (mut stream, _) = match socket.accept() {
                Ok(conn) => conn,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut line = String::new();
            let Ok(read) = BufReader::new(&stream).read_line(&mut line) else {
                continue;
            };
            if read == 0 {
                continue;
            }
            assert!(line.starts_with("GET /health "));
            let (status, body) = if first || home.join("hold-startup").exists() {
                println!("health warming up");
                first = false;
                ("503 Service Unavailable", r#"{"status":"loading model"}"#)
            } else {
                println!("health ready");
                ("200 OK", r#"{"status":"ok"}"#)
            };
            let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    }

    #[test]
    fn only_plamo_08b_enables_unified_kv_in_the_catalogue() {
        for entry in crate::runtime::catalogue_models().unwrap() {
            let profile = crate::runtime::prompt_profile(&entry.prompt_profile).unwrap();
            if entry.id == "plamo-3-translate-0-8b" {
                assert!(profile.kv_unified);
                assert_eq!(profile.context_budget_tokens, 1024);
            } else {
                assert!(!profile.kv_unified, "unexpected kv_unified on {}", entry.id);
            }
        }
    }

    #[test]
    fn plamo_long_line_over_1024_tokens_succeeds_with_unified_kv_on_context_enforcing_server() {
        let home = TestHome::new();
        let program = home.path().join("fake-ctx-enforcing-llama-server");
        let script = format!(
            "#!/bin/sh\n\
             set -eu\n\
             port=''\n\
             prev=''\n\
             for arg in \"$@\"; do\n\
               if [ \"$prev\" = '--port' ]; then port=\"$arg\"; fi\n\
               prev=\"$arg\"\n\
             done\n\
             export RPGMRT_FAKE_PORT=\"$port\" RPGMRT_FAKE_ARGS=\"$*\"\n\
             exec '{}' --ignored --exact runtime::server::tests::fake_context_enforcing_llama_server --nocapture\n",
            std::env::current_exe().unwrap().display(),
        );
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();

        let entry = crate::runtime::catalogue_model("plamo-3-translate-0-8b").unwrap();
        let profile = crate::runtime::prompt_profile(&entry.prompt_profile).unwrap();
        let model = home.path().join("plamo.gguf");
        fs::write(&model, b"synthetic model").unwrap();
        let (device, sizing) = plamo_cuda_sizing(|| (Some(8 << 30), Some(16 << 30)));
        let cfg_server = ServerConfig {
            context: profile.context_budget_tokens,
            no_context_shift: profile.no_context_shift,
            kv_unified: profile.kv_unified,
            ..config()
        };
        let server = Server::start_from_paths_sized(
            SessionFiles::open(home.path()).unwrap(),
            program,
            model,
            device,
            cfg_server,
            Some(sizing),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(server.capacity.max(), 24);

        let endpoint = server.endpoint(Duration::from_secs(5)).unwrap();
        let mut app_cfg = crate::config::defaults();
        app_cfg.insert(
            crate::config::TRANSLATOR_KEY.into(),
            crate::config::Translator::Managed("plamo-3-translate-0-8b").setting(),
        );
        let llm = crate::llm::Llm::with_prompt_profile(
            &app_cfg,
            &endpoint,
            &entry.download.file_name,
            profile,
            &mut |_| {},
        )
        .unwrap();

        // Single line whose prompt exceeds the 1,024-token per-slot share (1,200 Japanese chars).
        let long_line = "これは長い日本語の文章です。".repeat(86);
        assert!(long_line.chars().count() > 1024);
        let translated = llm
            .translate_single(&long_line, "Japanese", "English", None)
            .expect("long line > 1024 tokens must translate when unified KV is enabled");
        assert!(
            translated.contains("This is a long translated sentence."),
            "unexpected translation: {translated}"
        );

        let log = fs::read_to_string(home.path().join("runtime/llama-server.log")).unwrap();
        assert!(log.contains("--ctx-size 24576"));
        assert!(log.contains("--kv-unified"));
        server.stop().unwrap();
    }

    #[test]
    #[ignore = "launched as the context-enforcing fake llama-server"]
    fn fake_context_enforcing_llama_server() {
        let port = std::env::var("RPGMRT_FAKE_PORT")
            .unwrap()
            .parse::<u16>()
            .unwrap();
        let args: Vec<String> = std::env::var("RPGMRT_FAKE_ARGS")
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let mut ctx_size: usize = 4096;
        let mut parallel: usize = 1;
        let mut kv_unified = false;
        let mut idx = 0;
        while idx < args.len() {
            match args[idx].as_str() {
                "--ctx-size" if idx + 1 < args.len() => {
                    ctx_size = args[idx + 1].parse().unwrap();
                    idx += 2;
                }
                "--parallel" if idx + 1 < args.len() => {
                    parallel = args[idx + 1].parse().unwrap();
                    idx += 2;
                }
                "--kv-unified" => {
                    kv_unified = true;
                    idx += 1;
                }
                _ => idx += 1,
            }
        }
        // Mirror llama-server b12627: without --kv-unified each slot is capped at ctx_size / parallel;
        // with --kv-unified a single slot can use up to ctx_size from the shared KV pool.
        let slot_limit = if kv_unified {
            ctx_size
        } else {
            ctx_size / parallel.max(1)
        };

        let socket = socket(AddressFamily::INET, SocketType::STREAM, None).unwrap();
        set_socket_reuseaddr(&socket, true).unwrap();
        bind(&socket, &SocketAddrV4::new(LISTEN_HOST, port)).unwrap();
        listen(&socket, 8).unwrap();
        let socket = TcpListener::from(socket);
        loop {
            let (mut stream, _) = socket.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut req_line = String::new();
            if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                continue;
            }
            let mut content_len = 0usize;
            loop {
                let mut hdr = String::new();
                if reader.read_line(&mut hdr).unwrap_or(0) == 0 || hdr == "\r\n" || hdr == "\n" {
                    break;
                }
                if let Some((k, v)) = hdr.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            let mut body_buf = vec![0u8; content_len];
            if content_len > 0 {
                use std::io::Read;
                reader.read_exact(&mut body_buf).unwrap();
            }
            let (status, resp) = if req_line.starts_with("GET /health ") {
                ("200 OK", r#"{"status":"ok"}"#.to_owned())
            } else if req_line.starts_with("POST /tokenize ") {
                let v: serde_json::Value = serde_json::from_slice(&body_buf).unwrap();
                let count = v["content"].as_str().unwrap_or("").chars().count();
                let tokens = vec![1u32; count];
                (
                    "200 OK",
                    serde_json::json!({ "tokens": tokens }).to_string(),
                )
            } else if req_line.starts_with("POST /v1/chat/completions ") {
                let v: serde_json::Value = serde_json::from_slice(&body_buf).unwrap();
                let prompt_tokens: usize = v["messages"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|m| m["content"].as_str())
                            .map(|s| s.chars().count())
                            .sum()
                    })
                    .unwrap_or(0);
                if prompt_tokens > slot_limit {
                    (
                        "400 Bad Request",
                        serde_json::json!({
                            "error": {
                                "code": 400,
                                "message": format!(
                                    "request ({prompt_tokens} tokens) exceeds the available context size ({slot_limit} tokens)"
                                ),
                                "type": "exceed_context_size_error"
                            }
                        })
                        .to_string(),
                    )
                } else {
                    let reply = "This is a long translated sentence. ".repeat(10);
                    (
                        "200 OK",
                        serde_json::json!({
                            "choices": [{
                                "message": { "role": "assistant", "content": reply.trim() },
                                "finish_reason": "stop"
                            }],
                            "usage": {
                                "prompt_tokens": prompt_tokens,
                                "completion_tokens": 70,
                                "total_tokens": prompt_tokens + 70
                            }
                        })
                        .to_string(),
                    )
                }
            } else {
                ("404 Not Found", "{}".to_owned())
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                resp.len()
            )
            .unwrap();
        }
    }
}

#[cfg(test)]
mod sizing_tests {
    use super::*;
    use crate::harness::{SEPARATE_VRAM_RESERVE, SHARED_VRAM_RESERVE};

    #[test]
    fn one_step_slot_count_never_exceeds_two_step_across_vram_table() {
        const MIB: u64 = 1 << 20;
        let base_vram_mib = [
            0u64, 512, 1024, 1536, 2048, 2560, 3072, 4096, 5120, 6144, 7168, 7852, 8192, 10240,
            12288, 16384, 24576,
        ];
        let mut checked_models = 0;

        for entry in crate::runtime::catalogue_models().unwrap() {
            let Some(speed) = &entry.speed else {
                continue;
            };
            let profile = crate::runtime::prompt_profile(&entry.prompt_profile).unwrap();
            let Some(conc) = &profile.concurrency else {
                continue;
            };
            checked_models += 1;
            let one_slot = speed.one_slot_vram_mib * MIB;
            let kv = conc.kv_mib_per_slot * MIB;

            for reserve in [SHARED_VRAM_RESERVE, SEPARATE_VRAM_RESERVE] {
                let sizing = SlotSizing {
                    ram_bytes: Some(32 << 30),
                    kv_bytes: kv,
                    one_slot_vram_bytes: Some(one_slot),
                    host_ram_bytes_per_slot: conc.host_ram_bytes_per_slot(),
                    widths: conc.cuda_slots.clone(),
                    cuda_uuid: Some("GPU-test".into()),
                    vram_cap: None,
                    vram_reserve: reserve,
                    test_memory: None,
                };

                let mut table: Vec<Option<u64>> = vec![None];
                table.extend(base_vram_mib.iter().map(|mib| Some(mib * MIB)));
                for &w in &conc.cuda_slots {
                    let extra_kv = (w.saturating_sub(1) as u64) * kv;
                    for exact in [
                        one_slot.saturating_add(reserve).saturating_add(extra_kv),
                        one_slot
                            .saturating_add(ONE_SLOT_VRAM_MARGIN)
                            .saturating_add(reserve)
                            .saturating_add(extra_kv),
                    ] {
                        table.push(Some(exact.saturating_sub(1)));
                        table.push(Some(exact));
                        table.push(Some(exact.saturating_add(1)));
                    }
                }

                for pre_vram in table {
                    let hw = |vram| SlotHardware {
                        self_host: true,
                        on_gpu: true,
                        available_vram_bytes: vram,
                        total_ram_bytes: sizing.ram_bytes,
                        available_ram_bytes: Some(24 << 30),
                        latency_rising: false,
                        vram_reserve_bytes: reserve,
                    };
                    let (one_step, _) = sizing
                        .pre_start_fit(&hw(pre_vram))
                        .expect("recorded one_slot_vram_mib enables one-step sizing");
                    let post_one_slot_vram = pre_vram.map(|v| v.saturating_sub(one_slot));
                    let (two_step, _) = sizing.fit(&hw(post_one_slot_vram));
                    assert!(
                        one_step <= two_step,
                        "model={} reserve={} MiB pre_vram={:?}: one_step={} > two_step={}",
                        entry.id,
                        reserve >> 20,
                        pre_vram.map(|v| v >> 20),
                        one_step,
                        two_step,
                    );
                }

                // Sanity check: with ample VRAM, one-step still reaches the
                // model's maximum proven slot count (not trivially 1).
                let max_width = conc.cuda_slots.iter().copied().max().unwrap_or(1);
                let (ample, _) = sizing
                    .pre_start_fit(&SlotHardware {
                        self_host: true,
                        on_gpu: true,
                        available_vram_bytes: Some(24 << 30),
                        total_ram_bytes: sizing.ram_bytes,
                        available_ram_bytes: Some(24 << 30),
                        latency_rising: false,
                        vram_reserve_bytes: reserve,
                    })
                    .unwrap();
                assert_eq!(ample, max_width, "model={}", entry.id);
            }
        }
        assert!(checked_models >= 4, "expected catalogue CUDA models");
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use crate::platform::tests::TestDir;

    #[test]
    fn retries_when_windows_removes_the_server_executable() {
        let home = TestDir::new();
        let error = Server::start_fixture(
            &home.0,
            home.0.join("llama-server.exe"),
            home.0.join("fixture.gguf"),
            ServerConfig {
                max_restarts: 1,
                ..Default::default()
            },
            &AtomicBool::new(false),
        )
        .err()
        .expect("a missing server must fail");
        let message = format!("{error:#}");
        assert!(
            message.contains("Antivirus") && message.contains("exhausted 1 restarts"),
            "{message}"
        );
        let log = fs::read_to_string(home.0.join("runtime/llama-server.log")).unwrap();
        assert_eq!(
            log.matches("Windows could not open llama-server.exe")
                .count(),
            2,
            "{log}"
        );
    }
}
