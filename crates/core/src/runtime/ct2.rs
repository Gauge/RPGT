//! Supervise the CPU sidecar and exchange one bounded frame at a time.

use super::{platform, Storage, VerifiedDownload};
use anyhow::{bail, ensure, Context, Result};
use std::io::{BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(20);
const STARTUP: Duration = Duration::from_secs(120);
const MAX_ITEMS: usize = 32768;
const MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CTranslate2 translation cancelled")
    }
}

impl std::error::Error for Cancelled {}

pub(crate) struct Sidecar {
    executable: PathBuf,
    model: PathBuf,
    threads: usize,
    stopped: AtomicBool,
    process: Mutex<Option<Process>>,
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum Operation {
    Translate = b'T',
    Count = b'C',
}

enum Reply {
    Lines(Vec<String>),
    Count(u32),
}

struct Round {
    operation: Operation,
    bytes: Vec<u8>,
    rows: usize,
    reply: Sender<Result<Reply>>,
}

struct Process {
    child: Option<ProtectedChild>,
    requests: Option<Sender<Round>>,
    thread: Option<thread::JoinHandle<()>>,
}

struct ProtectedChild {
    child: Child,
    _job: platform::SidecarJob,
}

impl Drop for ProtectedChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const EXECUTABLE: &str = if cfg!(windows) {
    "rpgt-ct2.exe"
} else {
    "rpgt-ct2"
};

pub(super) fn installed_executable() -> Result<PathBuf> {
    let path = std::env::current_exe()?.with_file_name(EXECUTABLE);
    check_executable(path)
}

pub(super) fn check_executable(path: PathBuf) -> Result<PathBuf> {
    ensure!(
        path.is_file(),
        "{EXECUTABLE} is missing. Keep it beside the RPGT executable."
    );
    Ok(path)
}

impl Sidecar {
    pub(super) fn start(model: &VerifiedDownload, cancel: &AtomicBool) -> Result<Self> {
        ensure!(
            matches!(model.storage, Storage::ModelBundle(_)),
            "expected a verified model bundle"
        );
        let executable = installed_executable()?;
        let directory = model
            .path()
            .parent()
            .context("model bundle has no directory")?
            .to_owned();
        let sidecar = Self::new(executable, directory);
        sidecar.start_process(cancel)?;
        Ok(sidecar)
    }

    pub(crate) fn new(executable: PathBuf, model: PathBuf) -> Self {
        Self {
            executable,
            model,
            threads: thread::available_parallelism().map_or(1, |count| count.get().min(4)),
            stopped: AtomicBool::new(false),
            process: Mutex::new(None),
        }
    }

    fn cancelled(&self, cancel: &AtomicBool) -> Result<()> {
        if self.stopped.load(Relaxed) || cancel.load(Relaxed) {
            return Err(Cancelled.into());
        }
        Ok(())
    }

    pub(crate) fn health(&self) -> Result<()> {
        self.cancelled(&AtomicBool::new(false))?;
        match self.process.try_lock() {
            Ok(mut process) => {
                let active = process
                    .as_mut()
                    .context("CTranslate2 sidecar is not running")?;
                ensure!(
                    active.child_mut().try_wait()?.is_none(),
                    "CTranslate2 sidecar exited"
                );
                Ok(())
            }
            // The request or startup owns the only pipe while it is busy.
            Err(TryLockError::WouldBlock) => Ok(()),
            Err(TryLockError::Poisoned(_)) => bail!("CTranslate2 process lock was poisoned"),
        }
    }

    pub(super) fn start_process(&self, cancel: &AtomicBool) -> Result<()> {
        let mut process = self.process.lock().expect("CTranslate2 process");
        self.ensure_running(&mut process, cancel, STARTUP)
    }

    fn wait_for_process(
        &self,
        cancel: &AtomicBool,
        started: Instant,
        timeout: Duration,
    ) -> Result<MutexGuard<'_, Option<Process>>> {
        loop {
            self.cancelled(cancel)?;
            let remaining = timeout.saturating_sub(started.elapsed());
            ensure!(!remaining.is_zero(), "Timed out waiting for CTranslate2");
            match self.process.try_lock() {
                Ok(process) => return Ok(process),
                Err(TryLockError::WouldBlock) => thread::sleep(remaining.min(POLL)),
                Err(TryLockError::Poisoned(_)) => bail!("CTranslate2 process lock was poisoned"),
            }
        }
    }

    fn ensure_running(
        &self,
        process: &mut Option<Process>,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<()> {
        self.cancelled(cancel)?;
        if let Some(active) = process {
            if active.child_mut().try_wait()?.is_none() {
                return Ok(());
            }
            process.take();
        }
        ensure!(!timeout.is_zero(), "CTranslate2 sidecar is not running");
        let mut command = Command::new(&self.executable);
        command
            .current_dir(&self.model)
            .arg(self.threads.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let started = Instant::now();
        let (spawned, child) = mpsc::channel();
        let (ready, readiness) = mpsc::channel();
        let (requests, rounds) = mpsc::channel();
        // Linux ties the parent-death signal to the spawning thread, so the
        // pipe thread starts the child and stays alive for the session.
        let thread = thread::Builder::new()
            .name("ctranslate2-pipe".into())
            .spawn(move || {
                let (mut child, _job) = match platform::spawn_sidecar(&mut command) {
                    Ok(process) => process,
                    Err(error) => {
                        let _ = spawned.send(Err(error));
                        return;
                    }
                };
                let input = child.stdin.take().expect("piped CTranslate2 stdin");
                let output = child.stdout.take().expect("piped CTranslate2 stdout");
                if spawned.send(Ok(ProtectedChild { child, _job })).is_err() {
                    return;
                }
                let mut output = BufReader::new(output);
                let mut input = input;
                let mut hello = [0; 4];
                let status = output
                    .read_exact(&mut hello)
                    .context("read CTranslate2 startup handshake")
                    .and_then(|()| {
                        ensure!(&hello == b"RCT1", "incompatible CTranslate2 protocol");
                        Ok(())
                    });
                let healthy = status.is_ok();
                if ready.send(status).is_err() || !healthy {
                    return;
                }
                for round in rounds {
                    let result = exchange(&mut input, &mut output, &round);
                    let healthy = result.is_ok();
                    if round.reply.send(result).is_err() || !healthy {
                        break;
                    }
                }
            })?;
        let child = self.wait(&child, cancel, timeout)?;
        let active = Process {
            child: Some(child),
            requests: Some(requests),
            thread: Some(thread),
        };
        self.wait(
            &readiness,
            cancel,
            timeout.saturating_sub(started.elapsed()),
        )?;
        *process = Some(active);
        Ok(())
    }

    fn wait<T>(
        &self,
        rx: &Receiver<Result<T>>,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<T> {
        let start = Instant::now();
        loop {
            self.cancelled(cancel)?;
            let remaining = timeout.saturating_sub(start.elapsed());
            match rx.recv_timeout(remaining.min(POLL)) {
                Ok(result) => {
                    self.cancelled(cancel)?;
                    return result;
                }
                Err(RecvTimeoutError::Timeout) if !remaining.is_zero() => {}
                Err(RecvTimeoutError::Timeout) => bail!("Timed out waiting for CTranslate2"),
                Err(RecvTimeoutError::Disconnected) => bail!("CTranslate2 sidecar disconnected"),
            }
        }
    }

    fn request(
        &self,
        operation: Operation,
        lines: &[&str],
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<Reply> {
        let started = Instant::now();
        self.cancelled(cancel)?;
        ensure!(
            lines.len() <= MAX_ITEMS,
            "too many CTranslate2 input segments"
        );
        let total: usize = lines.iter().map(|line| line.len()).sum();
        ensure!(
            total <= MAX_BYTES,
            "CTranslate2 input exceeds its size limit"
        );
        let mut bytes = Vec::with_capacity(total + 5 + lines.len() * 4);
        bytes.push(operation as u8);
        bytes.extend((lines.len() as u32).to_le_bytes());
        for line in lines {
            bytes.extend((line.len() as u32).to_le_bytes());
            bytes.extend(line.as_bytes());
        }

        let mut process = self.wait_for_process(cancel, started, timeout)?;
        let remaining = timeout.saturating_sub(started.elapsed());
        self.ensure_running(&mut process, cancel, STARTUP.min(remaining))?;
        let (reply, response) = mpsc::channel();
        let result = (|| {
            process
                .as_ref()
                .and_then(|active| active.requests.as_ref())
                .context("CTranslate2 sidecar stopped")?
                .send(Round {
                    operation,
                    bytes,
                    rows: lines.len(),
                    reply,
                })
                .map_err(|_| anyhow::anyhow!("CTranslate2 sidecar disconnected"))?;
            self.wait(&response, cancel, timeout.saturating_sub(started.elapsed()))
        })();
        if result.is_err() {
            // An interrupted frame cannot be reused. Reap the process and start
            // it again when the next job requests a translation.
            process.take();
        }
        result
    }

    pub(crate) fn translate(
        &self,
        pieces: &[&str],
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<Vec<String>> {
        if pieces.is_empty() {
            self.cancelled(cancel)?;
            return Ok(Vec::new());
        }
        match self.request(Operation::Translate, pieces, cancel, timeout)? {
            Reply::Lines(lines) => Ok(lines),
            Reply::Count(_) => unreachable!("translation reply"),
        }
    }

    pub(crate) fn count(&self, pieces: &[&str], cancel: &AtomicBool) -> Result<u32> {
        match self.request(Operation::Count, pieces, cancel, Duration::from_secs(5))? {
            Reply::Count(count) => Ok(count),
            Reply::Lines(_) => unreachable!("token count reply"),
        }
    }

    pub(crate) fn shutdown(&self) -> Result<()> {
        self.stopped.store(true, Relaxed);
        self.process.lock().expect("CTranslate2 process").take();
        Ok(())
    }
}

fn exchange(input: &mut impl Write, output: &mut impl Read, round: &Round) -> Result<Reply> {
    input
        .write_all(&round.bytes)
        .context("write CTranslate2 request")?;
    input.flush()?;
    let count = read_uint(output).context("read CTranslate2 reply")?;
    if matches!(round.operation, Operation::Count) {
        return Ok(Reply::Count(count));
    }
    ensure!(
        count as usize == round.rows,
        "CTranslate2 returned a different number of segments"
    );
    let mut lines = Vec::with_capacity(round.rows);
    let mut remaining = MAX_BYTES;
    for _ in 0..count {
        let size = read_uint(output)? as usize;
        ensure!(
            size <= remaining,
            "CTranslate2 output exceeds its size limit"
        );
        remaining -= size;
        let mut bytes = vec![0; size];
        output.read_exact(&mut bytes)?;
        lines.push(String::from_utf8(bytes).context("CTranslate2 output is not UTF-8")?);
    }
    Ok(Reply::Lines(lines))
}

fn read_uint(output: &mut impl Read) -> std::io::Result<u32> {
    let mut bytes = [0; 4];
    output.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

impl Process {
    fn child_mut(&mut self) -> &mut Child {
        &mut self.child.as_mut().expect("active CTranslate2 child").child
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.requests.take();
        // The native engine does not expose a cancellation callback for beam
        // search. Closing the process also closes both pipes and unblocks I/O.
        drop(self.child.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::runtime::tests::TestHome;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn stopping_the_startup_handshake_reaps_the_sidecar() {
        let home = TestHome::new();
        let executable = home.path().join("sidecar");
        let pid_file = home.path().join("startup-pid");
        std::fs::write(
            &executable,
            "#!/bin/bash\nprintf '%s\\n' \"$$\" > startup-pid\n\
             IFS= read -r command\n",
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sidecar = Sidecar::new(executable, home.path().to_owned());
        let cancel = AtomicBool::new(false);
        let pid = thread::scope(|scope| {
            let starting = scope.spawn(|| sidecar.start_process(&cancel));
            let started = Instant::now();
            let pid = loop {
                if let Ok(text) = std::fs::read_to_string(&pid_file) {
                    if let Ok(pid) = text.trim().parse() {
                        break pid;
                    }
                }
                assert!(started.elapsed() < Duration::from_secs(15));
                thread::sleep(POLL);
            };
            cancel.store(true, Relaxed);
            assert!(starting.join().unwrap().unwrap_err().is::<Cancelled>());
            pid
        });
        assert!(platform::process_identity(pid).unwrap().is_none());
        assert!(sidecar.process.lock().unwrap().is_none());
    }
}
