//! The bundled cua-driver: the daemon starts it on its own socket once it holds its endpoint, restarts it when it exits, and stops it when the daemon exits; on Linux the apps it launched into scopes of their own outlive it.

#[cfg(unix)]
use std::os::unix::fs::FileTypeExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use shuttle_desk::server;
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::{Backoff, Running, home, log};

const TELEMETRY: &str = "CUA_DRIVER_RS_TELEMETRY_ENABLED";
const UPDATE_CHECK: &str = "CUA_DRIVER_RS_UPDATE_CHECK";
const DRIVER_EMBEDDED: &str = "CUA_DRIVER_EMBEDDED";
const CONSENT_ALERT: &str = "CUA_DRIVER_ALLOW_CAPTURE_CONSENT_ALERT";
const WINDOW_WATCH: &str = "CUA_DRIVER_WINDOW_CHANGE_TIMEOUT_MS";
const WINDOW_WATCH_MS: &str = "50";
const REMOVE_MASTERS: &str = "CUA_DRIVER_RS_REMOVE_MPX_MASTERS";
const GLIDE_MS: &str = "1";
#[cfg(target_os = "macos")]
const DRIVER_ENV: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "PATH",
    "TMPDIR",
    "LANG",
    "TZ",
    "__CF_USER_TEXT_ENCODING",
    "SSH_AUTH_SOCK",
];
#[cfg(target_os = "macos")]
const DRIVER_ENV_PREFIXES: &[&str] = &["LC_", "CUA_DRIVER_"];
const LISTEN_WAIT: Duration = Duration::from_secs(10);
const STOP_WAIT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(100);
const LISTEN_POLL: Duration = Duration::from_millis(10);

/// A cua-driver this daemon runs.
pub struct Bundled {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Bundled {
    /// Starts the cua-driver beside `exe` at `endpoint` after it stops one a killed daemon left; none when no driver is bundled.
    pub async fn start(
        exe: &Path,
        endpoint: &str,
        overlay: bool,
        embedded: bool,
        foreground: bool,
        key_vars: &[String],
    ) -> Result<Option<Self>, String> {
        let bin = exe.with_file_name(if cfg!(windows) {
            "cua-driver.exe"
        } else {
            "cua-driver"
        });
        if !bin.is_file() {
            return Ok(None);
        }
        if !overlay && cfg!(target_os = "macos") {
            log(
                "[driver] overlay = false has no effect on macOS: front-window tracking needs the overlay",
            );
        }
        let proc = Proc {
            bin,
            endpoint: endpoint.to_owned(),
            pid_file: pid_file(endpoint)?,
            overlay: overlay || cfg!(target_os = "macos"),
            embedded,
            watch: foreground && cfg!(target_os = "macos"),
            key_vars: key_vars.to_vec(),
        };
        if server::connect(endpoint).await.is_ok() {
            proc.stop_stale().await?;
        }
        let running = proc.spawn().await?;
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(proc.supervise(running, stopped));
        Ok(Some(Self { stop, task }))
    }

    /// Asks the driver to exit and waits for it, killing it when it does not.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

struct Proc {
    bin: PathBuf,
    endpoint: String,
    pid_file: PathBuf,
    overlay: bool,
    embedded: bool,
    watch: bool,
    key_vars: Vec<String>,
}

impl Proc {
    async fn spawn(&self) -> Result<Running, String> {
        #[cfg(unix)]
        clear_stale(&self.endpoint).await;
        let mut running = Running::spawn(&mut self.command(), true)?;
        let mut waited = Duration::ZERO;
        while server::connect(&self.endpoint).await.is_err() {
            if let Ok(Some(status)) = running.child.try_wait() {
                return Err(format!(
                    "cua-driver exited with {status} before it listened at {}",
                    self.endpoint
                ));
            }
            if waited >= LISTEN_WAIT {
                return Err(format!(
                    "cua-driver did not listen at {} within {LISTEN_WAIT:?}",
                    self.endpoint
                ));
            }
            tokio::time::sleep(LISTEN_POLL).await;
            waited += LISTEN_POLL;
        }
        Ok(running)
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        #[cfg(target_os = "macos")]
        cmd.env_clear().envs(std::env::vars_os().filter(|(k, _)| {
            k.to_str().is_some_and(|k| {
                DRIVER_ENV.contains(&k) || DRIVER_ENV_PREFIXES.iter().any(|p| k.starts_with(p))
            })
        }));
        cmd.args(["serve", "--socket", &self.endpoint, "--pid-file"])
            .arg(&self.pid_file)
            .args(["--glide-ms", GLIDE_MS])
            .args((!self.overlay).then_some("--no-overlay"))
            .env(TELEMETRY, "false")
            .env(UPDATE_CHECK, "false")
            .envs(self.embedded.then_some((DRIVER_EMBEDDED, "1")))
            .envs(self.watch.then_some((WINDOW_WATCH, WINDOW_WATCH_MS)))
            .envs((!self.embedded && cfg!(target_os = "macos")).then_some((CONSENT_ALERT, "1")))
            .envs(cfg!(target_os = "linux").then_some((REMOVE_MASTERS, "1")))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for var in &self.key_vars {
            cmd.env_remove(var);
        }
        cmd
    }

    async fn supervise(self, first: Running, mut stopped: oneshot::Receiver<()>) {
        let mut backoff = Backoff::default();
        let mut started = Instant::now();
        let mut running = Some(first);
        loop {
            if let Some(mut r) = running.take() {
                tokio::select! {
                    _ = &mut stopped => {
                        self.request_stop().await;
                        if tokio::time::timeout(STOP_WAIT, r.child.wait()).await.is_err() {
                            let _ = r.child.kill().await;
                        }
                        return;
                    }
                    status = r.child.wait() => log(format_args!("cua-driver exited with {status:?}; starting it again")),
                }
            }
            let delay = backoff.after(started.elapsed());
            tokio::select! {
                _ = &mut stopped => {
                    self.request_stop().await;
                    return;
                }
                spawned = async {
                    tokio::time::sleep(delay).await;
                    self.spawn().await
                } => {
                    started = Instant::now();
                    running = spawned.map_err(log).ok();
                }
            }
        }
    }

    async fn request_stop(&self) {
        let _ = tokio::time::timeout(STOP_WAIT, self.stop_command().status()).await;
    }

    fn stop_command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.args(["stop", "--socket", &self.endpoint])
            .env(TELEMETRY, "false")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for var in &self.key_vars {
            cmd.env_remove(var);
        }
        cmd
    }

    async fn stop_stale(&self) -> Result<(), String> {
        self.request_stop().await;
        let mut waited = Duration::ZERO;
        while server::connect(&self.endpoint).await.is_ok() {
            if waited >= STOP_WAIT {
                return Err(format!(
                    "a cua-driver an earlier daemon left at {} does not stop",
                    self.endpoint
                ));
            }
            tokio::time::sleep(POLL).await;
            waited += POLL;
        }
        Ok(())
    }
}

/// The socket of the driver the daemon at `desk` runs: beside the desk socket, or a pipe named after the desk pipe on Windows.
pub fn endpoint(desk: &str) -> String {
    if cfg!(windows) {
        format!("{desk}-driver")
    } else {
        Path::new(desk)
            .with_file_name("driver.sock")
            .to_string_lossy()
            .into_owned()
    }
}

#[cfg(unix)]
async fn clear_stale(endpoint: &str) {
    let socket = std::fs::symlink_metadata(endpoint).is_ok_and(|m| m.file_type().is_socket());
    if socket
        && server::connect(endpoint)
            .await
            .is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused)
    {
        let _ = std::fs::remove_file(endpoint);
    }
}

fn pid_file(endpoint: &str) -> Result<PathBuf, String> {
    if !cfg!(windows) {
        return Ok(Path::new(endpoint).with_extension("pid"));
    }
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join(home());
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let pipe = endpoint.rsplit('\\').next().unwrap_or(endpoint);
    Ok(dir.join(format!("{pipe}.pid")))
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use shuttle_models::config::DEFAULT_KEY_ENV;

    use super::*;
    use crate::NAME;

    const FAKE: &str = r#"#!/usr/bin/env python3
import os, socket, sys, time
args = dict(zip(sys.argv[2::2], sys.argv[3::2]))
if sys.argv[1] == "stop":
    if os.path.exists(args["--socket"] + ".hang"):
        time.sleep(30)
    pid = int(open(args["--socket"] + ".fake-pid").read())
    os.kill(pid, 15)
    sys.exit(0)
child = os.fork()
if child:
    os.waitpid(child, 0)
    sys.exit(0)
open(args["--socket"] + ".fake-pid", "w").write(str(os.getpid()))
open(args["--socket"] + ".argv", "w").write(" ".join(sys.argv[1:]))
open(args["--pid-file"], "w").write(str(os.getpid()))
if os.path.exists(args["--socket"] + ".slow"):
    time.sleep(3)
if os.environ.get("CUA_DRIVER_EMBEDDED") == "1" and os.path.exists(args["--socket"]):
    sys.exit(4)
open(args["--socket"] + ".env", "w").write(os.environ.get("CUA_DRIVER_EMBEDDED", ""))
open(args["--socket"] + ".watch", "w").write(os.environ.get("CUA_DRIVER_WINDOW_CHANGE_TIMEOUT_MS", ""))
open(args["--socket"] + ".consent", "w").write(os.environ.get("CUA_DRIVER_ALLOW_CAPTURE_CONSENT_ALERT", ""))
open(args["--socket"] + ".masters", "w").write(os.environ.get("CUA_DRIVER_RS_REMOVE_MPX_MASTERS", ""))
open(args["--socket"] + ".environ", "w").write("\n".join(os.environ))
if os.path.exists(args["--socket"]):
    os.remove(args["--socket"])
s = socket.socket(socket.AF_UNIX)
s.bind(args["--socket"])
s.listen(8)
while True:
    s.accept()[0].close()
"#;

    const FAILING: &str = r#"#!/usr/bin/env python3
import os, socket, sys
args = dict(zip(sys.argv[2::2], sys.argv[3::2]))
if sys.argv[1] == "stop":
    sys.exit(0)
sock = args["--socket"]
with open(sock + ".starts", "a") as f:
    f.write("x")
if os.path.exists(sock + ".fail"):
    sys.exit(3)
open(sock + ".fake-pid", "w").write(str(os.getpid()))
if os.path.exists(sock):
    os.remove(sock)
s = socket.socket(socket.AF_UNIX)
s.bind(sock)
s.listen(8)
while True:
    s.accept()[0].close()
"#;

    #[test]
    fn the_driver_and_its_stop_start_without_the_model_key_http_token_telemetry_or_update_check() {
        let key_vars = [DEFAULT_KEY_ENV, crate::http::TOKEN_ENV, "MY_KEY"];
        let proc = Proc {
            bin: "/bin/true".into(),
            endpoint: "driver.sock".into(),
            pid_file: "driver.pid".into(),
            overlay: true,
            embedded: false,
            watch: false,
            key_vars: key_vars.map(str::to_owned).to_vec(),
        };
        let telemetry = std::ffi::OsStr::new(TELEMETRY);
        for (cmd, cleared) in [
            (proc.command(), cfg!(target_os = "macos")),
            (proc.stop_command(), false),
        ] {
            let envs = || cmd.as_std().get_envs();
            assert!(
                key_vars.iter().all(|var| if cleared {
                    envs().all(|(k, _)| k != *var)
                } else {
                    envs().any(|(k, v)| k == *var && v.is_none())
                }) && envs().any(|(k, v)| k == telemetry && v == Some("false".as_ref())),
                "{:?} {:?}",
                cmd.as_std().get_args().collect::<Vec<_>>(),
                cmd.as_std().get_envs().collect::<Vec<_>>()
            );
        }
        let update = std::ffi::OsStr::new(UPDATE_CHECK);
        assert!(
            proc.command()
                .as_std()
                .get_envs()
                .any(|(k, v)| k == update && v == Some("false".as_ref()))
        );
    }

    #[tokio::test]
    async fn no_bundled_driver_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint(&dir.path().join("desk.sock").to_string_lossy());
        let started =
            Bundled::start(&dir.path().join(NAME), &endpoint, true, false, false, &[]).await;
        assert!(matches!(started, Ok(None)));
    }

    #[tokio::test]
    async fn the_driver_listens_on_its_own_socket_comes_back_after_it_dies_and_stops_with_the_daemon()
     {
        let (_dir, endpoint, driver) = started(FAKE, true).await;
        assert!(server::connect(&endpoint).await.is_ok());
        let first = pid(&endpoint).unwrap();
        // SAFETY: the pid is the fake driver this test started.
        unsafe { libc::kill(first, libc::SIGKILL) };
        assert!(gone(first).await);
        let mut second = first;
        for _ in 0..100 {
            tokio::time::sleep(POLL).await;
            second = pid(&endpoint).unwrap_or(first);
            if second != first && server::connect(&endpoint).await.is_ok() {
                break;
            }
        }
        driver.stop().await;
        assert_ne!(second, first, "the driver came back");
        assert!(gone(second).await, "the driver stopped with the daemon");
    }

    #[tokio::test]
    async fn a_driver_that_keeps_failing_is_started_again_less_and_less_often() {
        let (_dir, endpoint, driver) = started(FAILING, true).await;
        std::fs::write(format!("{endpoint}.fail"), "").unwrap();
        let first = pid(&endpoint).unwrap();
        std::process::Command::new("kill")
            .args(["-9", &first.to_string()])
            .status()
            .unwrap();
        tokio::time::sleep(Duration::from_millis(4500)).await;
        let starts = std::fs::read_to_string(format!("{endpoint}.starts"))
            .unwrap_or_default()
            .len();
        driver.stop().await;
        assert!(
            (2..=3).contains(&starts),
            "{starts} starts in 4.5 s after the first one died"
        );
    }

    #[tokio::test]
    async fn the_driver_draws_its_cursor_and_glides_it_in_one_millisecond() {
        let (_dir, endpoint, driver) = started(FAKE, true).await;
        let argv = std::fs::read_to_string(format!("{endpoint}.argv")).unwrap_or_default();
        driver.stop().await;
        assert!(argv.contains("--glide-ms 1"), "{argv}");
        assert!(!argv.contains("--no-overlay"), "{argv}");
    }

    #[tokio::test]
    async fn with_the_overlay_off_the_driver_starts_without_its_cursor_except_on_macos() {
        let (_dir, endpoint, driver) = started(FAKE, false).await;
        let argv = std::fs::read_to_string(format!("{endpoint}.argv")).unwrap_or_default();
        driver.stop().await;
        assert_eq!(
            argv.contains("--no-overlay"),
            !cfg!(target_os = "macos"),
            "{argv}"
        );
    }

    #[tokio::test]
    async fn foreground_input_bounds_the_window_watch_of_the_macos_driver() {
        let dir = tempfile::tempdir().unwrap();
        let exe = fake(dir.path(), FAKE).unwrap();
        let bounded = if cfg!(target_os = "macos") { "50" } else { "" };
        for (foreground, want) in [(true, bounded), (false, "")] {
            let sock = dir.path().join(format!("{foreground}.sock"));
            let endpoint = endpoint(&sock.to_string_lossy());
            let driver = Bundled::start(&exe, &endpoint, true, false, foreground, &[])
                .await
                .unwrap()
                .unwrap();
            let watch = std::fs::read_to_string(format!("{endpoint}.watch")).unwrap_or_default();
            driver.stop().await;
            assert_eq!(watch, want, "foreground {foreground}");
        }
    }

    #[tokio::test]
    async fn only_a_macos_driver_shuttle_owns_may_raise_the_capture_consent_alert() {
        let dir = tempfile::tempdir().unwrap();
        let exe = fake(dir.path(), FAKE).unwrap();
        let own = if cfg!(target_os = "macos") { "1" } else { "" };
        for (embedded, want) in [(false, own), (true, "")] {
            let sock = dir.path().join(format!("{embedded}.sock"));
            let endpoint = endpoint(&sock.to_string_lossy());
            let driver = Bundled::start(&exe, &endpoint, true, embedded, false, &[])
                .await
                .unwrap()
                .unwrap();
            let consent =
                std::fs::read_to_string(format!("{endpoint}.consent")).unwrap_or_default();
            driver.stop().await;
            assert_eq!(consent, want, "embedded {embedded}");
        }
    }

    #[tokio::test]
    async fn a_linux_driver_removes_its_mpx_masters_whether_shuttle_owns_it_or_not() {
        let dir = tempfile::tempdir().unwrap();
        let exe = fake(dir.path(), FAKE).unwrap();
        let want = if cfg!(target_os = "linux") { "1" } else { "" };
        for embedded in [false, true] {
            let sock = dir.path().join(format!("{embedded}.sock"));
            let endpoint = endpoint(&sock.to_string_lossy());
            let driver = Bundled::start(&exe, &endpoint, true, embedded, false, &[])
                .await
                .unwrap()
                .unwrap();
            let masters =
                std::fs::read_to_string(format!("{endpoint}.masters")).unwrap_or_default();
            driver.stop().await;
            assert_eq!(masters, want, "embedded {embedded}");
        }
    }

    #[tokio::test]
    async fn a_macos_driver_gets_only_the_allowed_variables_and_its_own() {
        assert!(std::env::var_os("CARGO_PKG_NAME").is_some());
        let (_dir, endpoint, driver) = started(FAKE, true).await;
        let environ = std::fs::read_to_string(format!("{endpoint}.environ")).unwrap_or_default();
        driver.stop().await;
        let names: Vec<&str> = environ.lines().collect();
        assert!(
            names.contains(&"HOME") && names.contains(&"PATH") && names.contains(&TELEMETRY),
            "{names:?}"
        );
        assert_eq!(
            names.contains(&"CARGO_PKG_NAME"),
            !cfg!(target_os = "macos"),
            "{names:?}"
        );
    }

    #[tokio::test]
    async fn a_stop_the_driver_never_answers_still_leaves_no_driver() {
        let (_dir, endpoint, driver) = started(FAKE, true).await;
        let server = pid(&endpoint).unwrap();
        std::fs::write(format!("{endpoint}.hang"), "").unwrap();
        driver.stop().await;
        assert!(gone(server).await, "the forked driver outlived the daemon");
    }

    #[tokio::test]
    async fn a_stop_while_the_driver_restarts_leaves_no_half_started_driver() {
        let (_dir, endpoint, driver) = started(FAKE, true).await;
        let first = pid(&endpoint).unwrap();
        std::fs::write(format!("{endpoint}.slow"), "").unwrap();
        std::fs::write(format!("{endpoint}.hang"), "").unwrap();
        // SAFETY: the pid is the fake driver this test started.
        unsafe { libc::kill(first, libc::SIGKILL) };
        let mut second = first;
        for _ in 0..50 {
            tokio::time::sleep(POLL).await;
            second = pid(&endpoint).unwrap_or(first);
            if second != first {
                break;
            }
        }
        driver.stop().await;
        assert_ne!(second, first, "the driver was restarting");
        assert!(
            gone(second).await,
            "the half-started driver outlived the daemon"
        );
    }

    #[tokio::test]
    async fn a_driver_a_killed_daemon_left_is_stopped_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let exe = fake(dir.path(), FAKE).unwrap();
        let endpoint = endpoint(&dir.path().join("desk.sock").to_string_lossy());
        let mut left = std::process::Command::new(exe.with_file_name("cua-driver"))
            .args(["serve", "--socket", &endpoint, "--pid-file"])
            .arg(pid_file(&endpoint).unwrap())
            .spawn()
            .unwrap();
        while server::connect(&endpoint).await.is_err() {
            tokio::time::sleep(POLL).await;
        }
        let stale = pid(&endpoint).unwrap();
        let driver = Bundled::start(&exe, &endpoint, true, false, false, &[])
            .await
            .unwrap()
            .unwrap();
        let _ = left.wait();
        let stopped = gone(stale).await;
        let replaced = pid(&endpoint) != Some(stale) && server::connect(&endpoint).await.is_ok();
        driver.stop().await;
        assert!(
            stopped && replaced,
            "stopped {stopped}, replaced {replaced}"
        );
    }

    #[tokio::test]
    async fn a_driver_that_exits_before_it_listens_fails_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let exe = fake(dir.path(), "#!/bin/sh\nexit 3\n").unwrap();
        let endpoint = endpoint(&dir.path().join("desk.sock").to_string_lossy());
        let err = Bundled::start(&exe, &endpoint, true, false, false, &[])
            .await
            .err()
            .unwrap_or_default();
        assert!(
            err.contains("exited with") && err.contains("before it listened"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn an_embedded_driver_starts_and_restarts_over_the_socket_a_dead_driver_left() {
        let dir = tempfile::tempdir().unwrap();
        let exe = fake(dir.path(), FAKE).unwrap();
        let endpoint = endpoint(&dir.path().join("desk.sock").to_string_lossy());
        tokio::net::UnixSocket::new_stream()
            .unwrap()
            .bind(&endpoint)
            .unwrap();
        let driver = Bundled::start(&exe, &endpoint, true, true, false, &[])
            .await
            .unwrap()
            .unwrap();
        let env = std::fs::read_to_string(format!("{endpoint}.env")).unwrap_or_default();
        let first = pid(&endpoint).unwrap();
        // SAFETY: the pid is the fake driver this test started.
        unsafe { libc::kill(first, libc::SIGKILL) };
        assert!(gone(first).await);
        let mut back = false;
        for _ in 0..100 {
            tokio::time::sleep(POLL).await;
            if pid(&endpoint).is_some_and(|p| p != first)
                && server::connect(&endpoint).await.is_ok()
            {
                back = true;
                break;
            }
        }
        driver.stop().await;
        assert_eq!(env, "1");
        assert!(
            back,
            "the embedded driver came back over the socket it left"
        );
    }

    #[tokio::test]
    async fn only_a_socket_that_refuses_a_connect_is_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live.sock").to_string_lossy().into_owned();
        let dead = dir.path().join("dead.sock").to_string_lossy().into_owned();
        let missing = dir
            .path()
            .join("missing.sock")
            .to_string_lossy()
            .into_owned();
        let file = dir.path().join("file.sock").to_string_lossy().into_owned();
        let link = dir.path().join("link.sock").to_string_lossy().into_owned();
        let _listener = std::os::unix::net::UnixListener::bind(&live).unwrap();
        tokio::net::UnixSocket::new_stream()
            .unwrap()
            .bind(&dead)
            .unwrap();
        std::fs::write(&file, "").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        for socket in [&live, &dead, &missing, &file, &link] {
            clear_stale(socket).await;
        }
        assert!(Path::new(&live).exists());
        assert!(!Path::new(&dead).exists());
        assert!(!Path::new(&missing).exists());
        assert!(Path::new(&file).exists());
        assert!(std::fs::symlink_metadata(&link).is_ok());
    }

    fn fake(dir: &Path, script: &str) -> std::io::Result<PathBuf> {
        crate::script(&dir.join("cua-driver"), script)?;
        Ok(dir.join(NAME))
    }

    fn pid(endpoint: &str) -> Option<i32> {
        std::fs::read_to_string(format!("{endpoint}.fake-pid"))
            .ok()?
            .parse()
            .ok()
    }

    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    async fn gone(pid: i32) -> bool {
        crate::until(100, || !alive(pid)).await
    }

    async fn started(script: &str, overlay: bool) -> (tempfile::TempDir, String, Bundled) {
        let dir = tempfile::tempdir().unwrap();
        let exe = fake(dir.path(), script).unwrap();
        let endpoint = endpoint(&dir.path().join("desk.sock").to_string_lossy());
        let driver = Bundled::start(&exe, &endpoint, overlay, false, false, &[])
            .await
            .unwrap()
            .unwrap();
        (dir, endpoint, driver)
    }
}
