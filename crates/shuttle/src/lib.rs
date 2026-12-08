//! shuttle: a local computer-use host that agents call over MCP, on stdio or HTTP, to drive this desktop.

pub mod android;
pub mod cli;
pub mod daemon;
pub mod driver;
#[cfg(any(target_os = "macos", windows, test))]
pub mod hotkey;
pub mod http;
#[cfg(windows)]
mod job;
#[cfg(target_os = "macos")]
pub mod mac;
pub mod mcp;
pub mod plugins;
pub mod proxy;
pub mod record;
pub mod runner;
pub mod services;
#[cfg(target_os = "macos")]
mod tap;
pub mod tools;
pub mod usage;
#[cfg(windows)]
pub mod win;

use std::fmt::Display;
use std::io::Write as _;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::process::{Child, Command};

/// The program name in usage lines, endpoints and the MCP server info.
pub const NAME: &str = "shuttle";
/// The namespace of shuttle's directories and Windows global names, so another `shuttle` does not collide.
pub const VENDOR: &str = "loomhand";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The answer to every call while the user has stopped shuttle.
pub const STOPPED: &str = "stopped by the user: run `shuttle resume` to go on";
/// The environment variable whose value `1` tells `serve` and `mcp` that a host app owns the daemon, its driver and their permissions.
pub const EMBEDDED: &str = "SHUTTLE_EMBEDDED";

const FIRST_DELAY: Duration = Duration::from_secs(1);
const MAX_DELAY: Duration = Duration::from_secs(30);
#[cfg(unix)]
const GROUP_POLL: Duration = Duration::from_millis(20);

#[cfg(unix)]
static ENDING: AtomicBool = AtomicBool::new(false);
#[cfg(unix)]
static GRACED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// A child that leads its own process group, whose other members die with it.
pub(crate) struct Running {
    pub(crate) child: Child,
    #[cfg(unix)]
    group: Option<u32>,
    #[cfg(windows)]
    pub(crate) job: crate::job::Job,
}

impl Running {
    /// On Windows the child goes into a job that ends its whole tree with it, or with `alone` the child but not the apps it starts.
    pub(crate) fn spawn(cmd: &mut Command, alone: bool) -> Result<Self, String> {
        #[cfg(not(windows))]
        let _ = alone;
        cmd.kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let child = cmd
            .spawn()
            .map_err(|e| format!("start {}: {e}", cmd.as_std().get_program().display()))?;
        Ok(Self {
            #[cfg(unix)]
            group: child.id(),
            #[cfg(windows)]
            job: crate::job::Job::hold(child.raw_handle(), alone)?,
            child,
        })
    }
}

#[cfg(unix)]
impl Drop for Running {
    fn drop(&mut self) {
        if let Some(g) = self.group {
            crate::signal_group(g, libc::SIGKILL);
        }
    }
}

pub(crate) struct Backoff(Duration);

impl Default for Backoff {
    fn default() -> Self {
        Self(FIRST_DELAY)
    }
}

impl Backoff {
    pub(crate) fn after(&mut self, ran: Duration) -> Duration {
        if ran >= MAX_DELAY {
            self.0 = FIRST_DELAY;
        }
        let wait = self.0;
        self.0 = (self.0 * 2).min(MAX_DELAY);
        wait
    }
}

/// Shuttle's directory under a config or cache root: `loomhand/shuttle`.
pub fn home() -> PathBuf {
    Path::new(VENDOR).join(NAME)
}

pub fn embedded() -> bool {
    std::env::var(EMBEDDED).is_ok_and(|v| v == "1")
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn log(line: impl Display) {
    let _ = writeln!(std::io::stderr(), "{NAME}: {line}");
}

#[cfg(unix)]
pub(crate) fn private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .and_then(|()| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)))
        .map_err(|e| format!("create {}: {e}", dir.display()))
}

#[cfg(not(unix))]
pub(crate) fn private_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))
}

pub(crate) fn write_private(path: &Path, body: &[u8]) -> std::io::Result<()> {
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    open.open(path)?.write_all(body)
}

/// Sends `sig` to the live members of the group `group` leads that share this process's cgroup; how many it reached.
#[cfg(target_os = "linux")]
pub(crate) fn signal_group(group: u32, sig: libc::c_int) -> usize {
    let cgroup = |p: &str| std::fs::read_to_string(format!("/proc/{p}/cgroup")).ok();
    let own = cgroup("self");
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return 0;
    };
    let mut reached = 0;
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(p) = name
            .to_str()
            .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        let in_group = std::fs::read_to_string(format!("/proc/{p}/stat")).is_ok_and(|stat| {
            let mut fields = stat
                .rsplit_once(')')
                .map(|(_, rest)| rest.split_whitespace())
                .into_iter()
                .flatten();
            fields.next() != Some("Z")
                && fields.nth(1).and_then(|g| g.parse::<u32>().ok()) == Some(group)
        });
        if in_group
            && cgroup(p) == own
            && let Ok(pid) = p.parse::<libc::pid_t>()
        {
            // SAFETY: kill takes no pointers; `pid` names one process of the group.
            if unsafe { libc::kill(pid, sig) } == 0 {
                reached += 1;
            }
        }
    }
    reached
}

/// Sends `sig` to the group `group` leads; 1 when it reached a process, so signal 0 tells whether one is left.
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn signal_group(group: u32, sig: libc::c_int) -> usize {
    signal_tree(group, sig)
}

/// Ends the group `group` leads: TERM, then KILL whatever is left after `grace`.
#[cfg(unix)]
pub(crate) async fn end_group(group: u32, grace: Duration) {
    if signal_group(group, libc::SIGTERM) == 0 {
        return;
    }
    kill_after(grace, |sig| signal_group(group, sig)).await;
}

#[cfg(unix)]
pub(crate) async fn end_process(pid: u32, grace: Duration) -> bool {
    if signal_tree(pid, libc::SIGTERM) > 0 {
        kill_after(grace, |sig| signal_tree(pid, sig)).await;
        return true;
    }
    if signal_pid(pid, libc::SIGTERM) == 0 {
        return false;
    }
    kill_after(grace, |sig| signal_pid(pid, sig)).await;
    true
}

#[cfg(unix)]
pub(crate) fn kill_later(rt: &tokio::runtime::Handle, group: u32, grace: Duration) {
    {
        let mut graced = lock(&GRACED);
        if ENDING.load(Ordering::Relaxed) {
            drop(graced);
            signal_group(group, libc::SIGKILL);
            return;
        }
        graced.push(group);
    }
    rt.spawn(async move {
        kill_after(grace, move |sig| signal_group(group, sig)).await;
        lock(&GRACED).retain(|g| *g != group);
    });
}

#[cfg(unix)]
pub(crate) fn kill_graced() {
    ENDING.store(true, Ordering::Relaxed);
    let graced = std::mem::take(&mut *lock(&GRACED));
    for group in graced {
        signal_group(group, libc::SIGKILL);
    }
}

#[cfg(unix)]
pub(crate) fn signal_pid(pid: u32, sig: libc::c_int) -> usize {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return 0;
    };
    // SAFETY: kill takes no pointers; `pid` names one process.
    usize::from(unsafe { libc::kill(pid, sig) } == 0)
}

#[cfg(unix)]
fn signal_tree(group: u32, sig: libc::c_int) -> usize {
    let Ok(pid) = libc::pid_t::try_from(group) else {
        return 0;
    };
    // SAFETY: kill takes no pointers; the negative pid names the process group the child leads.
    usize::from(unsafe { libc::kill(-pid, sig) } == 0)
}

/// KILLs whatever `signal` still reaches once `grace` has passed, or nothing once it reaches no process.
#[cfg(unix)]
async fn kill_after(grace: Duration, signal: impl Fn(libc::c_int) -> usize) {
    let deadline = tokio::time::Instant::now() + grace;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(GROUP_POLL).await;
        if signal(0) == 0 {
            return;
        }
    }
    signal(libc::SIGKILL);
}

#[cfg(test)]
pub(crate) async fn until(tries: u32, mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..tries {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[cfg(test)]
#[cfg(unix)]
pub(crate) fn one_call_daemon(
    endpoint: &str,
) -> (
    tokio::sync::oneshot::Receiver<String>,
    tokio::sync::oneshot::Receiver<()>,
) {
    use tokio::io::AsyncReadExt;

    let daemon = tokio::net::UnixListener::bind(endpoint).unwrap();
    let (got, got_call) = tokio::sync::oneshot::channel();
    let (shut, closed) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut conn, _) = daemon.accept().await.unwrap();
        let call: desk_core::wire::Call = desk_core::wire::read_frame(&mut conn).await.unwrap();
        let _ = got.send(call.tool);
        let mut rest = Vec::new();
        let _ = conn.read_to_end(&mut rest).await;
        let _ = shut.send(());
    });
    (got_call, closed)
}

#[cfg(test)]
#[cfg(unix)]
pub(crate) fn script(path: &Path, body: &str) -> std::io::Result<()> {
    let made = std::process::Command::new("/bin/sh")
        .args(["-c", r#"printf '%s' "$1" > "$0" && chmod 755 "$0""#])
        .arg(path)
        .arg(body)
        .status()?;
    if made.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "write {}: {made}",
            path.display()
        )))
    }
}
