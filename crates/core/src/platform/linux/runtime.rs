#[path = "hardware.rs"]
mod hardware;
pub(crate) use hardware::display_gpu_pci_ids;
pub(crate) use hardware::{available_ram, available_vram, detect_hardware, gpu_available_vram};

use anyhow::{ensure, Context, Result};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{open, statvfs, unlinkat, AtFlags, Mode, OFlags};
use rustix::io::Errno;
use rustix::process::{
    getpid, getppid, pidfd_open, pidfd_send_signal, set_parent_process_death_signal, Pid,
    PidfdFlags, Signal,
};
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

pub(crate) fn free_space(path: &Path) -> Result<u64> {
    let info = statvfs(path)?;
    Ok(info.f_bavail.saturating_mul(info.f_frsize))
}

pub(crate) fn open_managed(path: &Path, append: bool, create: bool) -> Result<File> {
    let mut flags = OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    flags |= if append || create {
        OFlags::RDWR
    } else {
        OFlags::RDONLY
    };
    if append {
        flags |= OFlags::APPEND;
    }
    if create {
        flags |= OFlags::CREATE;
    }
    let file = File::from(open(path, flags, Mode::RUSR | Mode::WUSR).map_err(io::Error::from)?);
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "managed file must be a regular file without hard links: {}",
        path.display()
    );
    Ok(file)
}

pub(crate) fn remove_file_in(dir: &Path, name: &str) -> Result<()> {
    let dir = open(
        dir,
        OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    match unlinkat(dir, name, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Bind the child to the thread that starts and supervises it.
fn protect_child(command: &mut Command) {
    let parent = getpid();
    // SAFETY: the child runs only syscalls and constructs an OS error if the
    // parent exited before PR_SET_PDEATHSIG could take effect.
    unsafe {
        command.pre_exec(move || {
            set_parent_process_death_signal(Some(Signal::KILL))?;
            if getppid() != Some(parent) {
                return Err(Errno::SRCH.into());
            }
            Ok(())
        });
    }
}

pub(crate) fn process_identity(pid: u32) -> Result<Option<String>> {
    let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    // comm is parenthesized and can itself contain spaces and parentheses.
    let (_, fields) = stat
        .rsplit_once(')')
        .ok_or_else(|| anyhow::anyhow!("invalid /proc process record"))?;
    let start = fields
        .split_whitespace()
        .nth(19)
        .ok_or_else(|| anyhow::anyhow!("missing process start time"))?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    Ok(Some(format!("{}:{start}", boot.trim())))
}

pub(crate) fn stop_orphan(pid: u32, identity: &str) -> Result<()> {
    let raw_pid = i32::try_from(pid)?;
    ensure!(raw_pid > 1, "invalid managed server PID");
    let pidfd = match pidfd_open(
        Pid::from_raw(raw_pid).expect("positive PID"),
        PidfdFlags::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::SRCH) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if process_identity(pid)?.as_deref() != Some(identity) {
        return Ok(());
    }
    // The pidfd targets the process opened above, even if its PID is reused.
    match pidfd_send_signal(&pidfd, Signal::KILL) {
        Ok(()) => {}
        Err(Errno::SRCH) => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    let mut fds = [PollFd::new(&pidfd, PollFlags::IN)];
    let ready = poll(
        &mut fds,
        Some(&Timespec {
            tv_sec: 5,
            tv_nsec: 0,
        }),
    )?;
    ensure!(
        ready > 0 && fds[0].revents().contains(PollFlags::IN),
        "orphaned server {pid} did not stop"
    );
    Ok(())
}

/// A successful health reply must come from the child even if another process
/// claimed the port during the interval between reserving it and spawning.
pub(crate) fn owns_listener(pid: u32, port: u16) -> Result<bool> {
    match find_listener(pid, port) {
        Ok(owns) => Ok(owns),
        // The process can disappear between try_wait and inspecting the socket.
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).context("checking the managed server's listening socket"),
    }
}

fn find_listener(pid: u32, port: u16) -> io::Result<bool> {
    let table = fs::read_to_string(format!("/proc/{pid}/net/tcp"))?;
    let addr = format!("0100007F:{port:04X}");
    let inode = table.lines().skip(1).find_map(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        (fields.get(1) == Some(&addr.as_str()) && fields.get(3) == Some(&"0A"))
            .then(|| fields.get(9).copied())
            .flatten()
    });
    let Some(inode) = inode else { return Ok(false) };
    let socket = format!("socket:[{inode}]");
    for fd in fs::read_dir(format!("/proc/{pid}/fd"))? {
        match fs::read_link(fd?.path()) {
            Ok(path) if path == Path::new(&socket) => return Ok(true),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

pub(crate) struct ServerJob;

pub(crate) fn spawn_server(
    command: &mut Command,
    library_dir: &Path,
) -> Result<(std::process::Child, ServerJob)> {
    command.env("LD_LIBRARY_PATH", library_dir);
    protect_child(command);
    Ok((
        command.spawn().context("launching llama-server")?,
        ServerJob,
    ))
}

pub(crate) type SidecarJob = ServerJob;

pub(crate) fn spawn_sidecar(command: &mut Command) -> Result<(std::process::Child, SidecarJob)> {
    protect_child(command);
    Ok((command.spawn().context("launching CTranslate2")?, ServerJob))
}
pub(crate) fn interface_ipv4() -> std::io::Result<Vec<std::net::Ipv4Addr>> {
    use std::net::Ipv4Addr;
    let mut head = std::ptr::null_mut();
    // getifaddrs owns the linked list until freeifaddrs. Each non-null
    // AF_INET address points to a sockaddr_in in that allocation.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut addresses = Vec::new();
        let mut next = head;
        while let Some(interface) = next.as_ref() {
            next = interface.ifa_next;
            if interface.ifa_flags & libc::IFF_UP as libc::c_uint == 0 {
                continue;
            }
            if let Some(addr) = interface.ifa_addr.as_ref() {
                if i32::from(addr.sa_family) == libc::AF_INET {
                    let addr = &*interface.ifa_addr.cast::<libc::sockaddr_in>();
                    addresses.push(Ipv4Addr::from(addr.sin_addr.s_addr.to_ne_bytes()));
                }
            }
        }
        libc::freeifaddrs(head);
        Ok(addresses)
    }
}

#[cfg(test)]
mod sidecar_tests {
    use super::*;
    use crate::runtime::tests::TestHome;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    const PID_FILE: &str = "RPGMRT_TEST_SIDECAR_PID_FILE";

    #[test]
    fn sidecar_parent_fixture() {
        let Some(path) = std::env::var_os(PID_FILE) else {
            return;
        };
        let (mut child, _job) = spawn_sidecar(
            Command::new("sleep")
                .arg("120")
                .stdin(Stdio::null())
                .stdout(Stdio::null()),
        )
        .unwrap();
        fs::write(path, child.id().to_string()).unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn linux_sidecar_dies_with_its_parent() {
        let home = TestHome::new();
        let path = home.path().join("child-pid");
        let mut parent = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "--test-threads=1",
                "platform::linux::runtime::sidecar_tests::sidecar_parent_fixture",
            ])
            .env(PID_FILE, &path)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let pid = loop {
            if let Some(pid) = fs::read_to_string(&path)
                .ok()
                .and_then(|pid| pid.parse::<i32>().ok())
            {
                break Pid::from_raw(pid).unwrap();
            }
            if Instant::now() >= deadline {
                let _ = parent.kill();
                let _ = parent.wait();
                panic!("sidecar fixture did not start");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let pidfd = pidfd_open(pid, PidfdFlags::empty()).unwrap();
        parent.kill().unwrap();
        parent.wait().unwrap();
        let mut fds = [PollFd::new(&pidfd, PollFlags::IN)];
        let stopped = poll(
            &mut fds,
            Some(&Timespec {
                tv_sec: 3,
                tv_nsec: 0,
            }),
        )
        .unwrap();
        if stopped == 0 {
            let _ = pidfd_send_signal(&pidfd, Signal::KILL);
        }
        assert!(stopped > 0 && fds[0].revents().contains(PollFlags::IN));
    }
}
