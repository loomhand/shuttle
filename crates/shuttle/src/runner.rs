//! Scripts and GUI plans on the bundled Node runtime, each run in its own scratch directory with the desk API at hand.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use desk_core::args::parse;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::task::JoinSet;

pub(crate) const LEFT: &str = "; what it left: ";

const DEFAULT_TIMEOUT_S: u64 = 90;
const MAX_TIMEOUT_S: u64 = 110;
const MAX_OUTPUT: usize = 32 << 10;
const MAX_RESULT: u64 = 16 << 20;
const STDERR_TAIL: usize = 2 << 10;
const PIPE_GRACE: Duration = Duration::from_millis(500);
#[cfg(unix)]
const END_GRACE: Duration = Duration::from_secs(2);

type Captured = Arc<Mutex<Vec<u8>>>;

/// Runs modules on `node` with the runtime in `runtime`, calling back to `endpoint`, saving flows in `flows`, without the `key_vars`.
pub struct Runner {
    node: PathBuf,
    runtime: PathBuf,
    endpoint: String,
    flows: PathBuf,
    key_vars: Vec<String>,
    input: &'static str,
    android: bool,
    stop: watch::Sender<bool>,
}

impl Runner {
    pub fn new(
        node: PathBuf,
        runtime: PathBuf,
        endpoint: String,
        flows: PathBuf,
        key_vars: Vec<String>,
    ) -> Self {
        Self {
            node,
            runtime,
            endpoint,
            flows,
            key_vars,
            input: "foreground",
            android: false,
            stop: watch::Sender::new(false),
        }
    }

    /// Runs with `SHUTTLE_INPUT` set to `mode`: `background` and `auto` make `gui_plan` drive its target window without fronting it.
    pub fn input(mut self, mode: &'static str) -> Self {
        self.input = mode;
        self
    }

    pub fn android(mut self, on: bool) -> Self {
        self.android = on;
        self
    }

    /// Stops the run in flight and every run after it, until `halt(false)`.
    pub fn halt(&self, stopped: bool) {
        self.stop.send_replace(stopped);
    }

    /// The runner of a release install: Node and the runtime next to `exe`, or in the app bundle's Resources.
    pub fn beside(exe: &Path, endpoint: String, flows: PathBuf, key_vars: Vec<String>) -> Self {
        let dir = exe.parent().unwrap_or(Path::new("."));
        let node = dir.join(if cfg!(windows) { "node.exe" } else { "node" });
        let runtime = [dir.join("runtime"), dir.join("../Resources/runtime")]
            .into_iter()
            .find(|p| p.is_dir())
            .unwrap_or_else(|| dir.join("runtime"));
        Self::new(node, runtime, endpoint, flows, key_vars)
    }

    /// `script_run` for `agent`: one module, `code` or the absolute file `script`; its `main(params)` value comes back as `result`.
    pub async fn script(&self, args: Value, agent: &str) -> Result<Value, String> {
        self.plugin(&self.node, args, agent).await
    }

    /// `gui_plan` for `agent`: the plan executor of the runtime with `args`; its result comes back as is.
    pub async fn plan(&self, args: Value, agent: &str, caller: &str) -> Result<Value, String> {
        let env = [("SHUTTLE_AGENT", agent), ("SHUTTLE_CALLER", caller)];
        self.module_result("gui_plan", args, &env).await
    }

    /// The draft plan of a recording for `agent`: the runtime's draft builder with `args`.
    pub async fn draft(&self, args: Value, agent: &str) -> Result<Value, String> {
        self.module_result("draft", args, &[("SHUTTLE_AGENT", agent)])
            .await
    }

    /// A plugin tool's run for `agent`: `script_run`'s contract with the plugin's program `bin` in place of Node.
    pub async fn plugin(&self, bin: &Path, args: Value, agent: &str) -> Result<Value, String> {
        let a: ScriptArgs = parse(args)?;
        let scratch = scratch()?;
        let script = match (a.code, a.script) {
            (Some(code), None) => {
                let path = scratch.path().join("script.mts");
                write_private(&path, code.as_bytes())
                    .await
                    .map_err(|e| format!("write the script: {e}"))?;
                path
            }
            (None, Some(path)) if path.is_absolute() => path,
            (None, Some(path)) => {
                return Err(format!("script {} is not an absolute path", path.display()));
            }
            _ => return Err("pass code or script".to_owned()),
        };
        let params = a.params.unwrap_or_else(|| json!({}));
        let env = [("SHUTTLE_AGENT", agent)];
        self.run(bin, &script, &params, a.timeout_s, scratch.path(), &env)
            .await
    }

    async fn module_result(
        &self,
        name: &str,
        args: Value,
        env: &[(&str, &str)],
    ) -> Result<Value, String> {
        let timeout_s = args.get("timeout_s").and_then(Value::as_u64);
        let scratch = scratch()?;
        let mut report = self
            .run(
                &self.node,
                &self.module(name),
                &args,
                timeout_s,
                scratch.path(),
                env,
            )
            .await?;
        if !report["error"].is_null()
            && let Some(usage) = report.get_mut("usage").map(Value::take)
            && let Some(left) = report["result"].as_object_mut()
        {
            left.insert("usage".to_owned(), usage);
        }
        match report["error"]["message"].as_str() {
            Some(e) if report["result"].is_null() => Err(format!("{name}: {e}")),
            Some(e) => Err(format!("{name}: {e}{LEFT}{}", report["result"])),
            None => Ok(report["result"].take()),
        }
    }

    async fn run(
        &self,
        program: &Path,
        script: &Path,
        params: &Value,
        timeout_s: Option<u64>,
        scratch: &Path,
        env: &[(&str, &str)],
    ) -> Result<Value, String> {
        write_private(
            &scratch.join("params.json"),
            &serde_json::to_vec(params).map_err(|e| format!("encode params: {e}"))?,
        )
        .await
        .map_err(|e| format!("write params: {e}"))?;
        let timeout =
            Duration::from_secs(timeout_s.unwrap_or(DEFAULT_TIMEOUT_S).min(MAX_TIMEOUT_S));
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        let mut cmd = Command::new(program);
        cmd.arg(self.module("entry"))
            .current_dir(home.as_deref().map_or(scratch, Path::new))
            .env("SHUTTLE_SOCKET", &self.endpoint)
            .env("SHUTTLE_SCRIPT", script)
            .env("SHUTTLE_RUN", scratch)
            .env("SHUTTLE_FLOWS", &self.flows)
            .envs(env.iter().copied())
            .env("SHUTTLE_INPUT", self.input)
            .env(
                "SHUTTLE_DESK",
                if self.android { "android" } else { "native" },
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(cfg!(windows));
        for var in &self.key_vars {
            cmd.env_remove(var);
        }
        #[cfg(unix)]
        cmd.process_group(0);
        let started = Instant::now();
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("start {}: {e}", program.display()))?;
        #[cfg(unix)]
        let mut group = Group {
            pid: child.id(),
            termed: false,
        };
        #[cfg(windows)]
        let job = crate::job::Job::hold(child.raw_handle(), false)?;
        let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
            return Err("the script's pipes are missing".to_owned());
        };
        let (logs, stderr) = (Captured::default(), Captured::default());
        let mut pipes = JoinSet::new();
        pipes.spawn(capture(out, Arc::clone(&logs)));
        pipes.spawn(capture(err, Arc::clone(&stderr)));
        let mut stopped = self.stop.subscribe();
        let status = tokio::select! {
            s = tokio::time::timeout(timeout, child.wait()) => s.map_err(|_| Ended::Timeout),
            _ = stopped.wait_for(|s| *s) => Err(Ended::Stopped),
        };
        if status.is_err() {
            #[cfg(unix)]
            if let Some(pid) = child.id() {
                group.termed = true;
                let _ = tokio::join!(crate::end_group(pid, END_GRACE), child.wait());
            }
            #[cfg(windows)]
            {
                job.kill();
                let _ = child.kill().await;
            }
        } else {
            #[cfg(windows)]
            job.release();
        }
        #[cfg(unix)]
        {
            group.pid = None;
        }
        let drained = async { while pipes.join_next().await.is_some() {} };
        let _ = tokio::time::timeout(PIPE_GRACE, drained).await;
        drop(pipes);
        let mut report = json!({
            "duration_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        });
        let stderr = text(&stderr);
        report["logs"] = text(&logs).into();
        match status {
            Err(Ended::Stopped) => {
                report["error"] = json!({"kind": "stopped", "message": crate::STOPPED});
            }
            Err(Ended::Timeout) => {
                report["error"] = json!({"kind": "timeout", "message": format!("the run passed {}s and was stopped", timeout.as_secs())});
            }
            Ok(status) => {
                let status = status.map_err(|e| format!("wait for the script: {e}"))?;
                report["exit_code"] = status.code().into();
                if !status.success() {
                    let thrown = read_capped(&scratch.join("error.json")).await;
                    report["error"] = thrown
                        .ok()
                        .and_then(|raw| serde_json::from_slice(&raw).ok())
                        .unwrap_or_else(
                            || json!({"kind": "exit", "message": exited(program, status, &stderr)}),
                        );
                }
            }
        }
        report["stderr"] = stderr.into();
        let result = match read_capped(&scratch.join("result.json")).await {
            Ok(raw) => serde_json::from_slice(&raw)
                .unwrap_or_else(|_| String::from_utf8_lossy(&raw).into_owned().into()),
            Err(Some(len)) if report["error"].is_null() => {
                report["error"] = json!({"kind": "result_too_large", "message": format!("main returned {len} bytes of JSON, over the {MAX_RESULT}-byte cap; the run finished: return less (a Buffer becomes an array of numbers: return base64 or write a file)")});
                Value::Null
            }
            Err(_) => Value::Null,
        };
        report["result"] = result;
        if let Ok(raw) = tokio::fs::read(scratch.join("usage.json")).await
            && let Ok(usage) = serde_json::from_slice::<Value>(&raw)
        {
            report["usage"] = usage;
        }
        Ok(report)
    }

    fn module(&self, name: &str) -> PathBuf {
        let ext = if self.runtime.join("entry.mjs").is_file() {
            "mjs"
        } else {
            "mts"
        };
        self.runtime.join(format!("{name}.{ext}"))
    }
}

#[derive(Deserialize)]
struct ScriptArgs {
    code: Option<String>,
    script: Option<PathBuf>,
    params: Option<Value>,
    timeout_s: Option<u64>,
}

enum Ended {
    Timeout,
    Stopped,
}

/// A run's process group, ended when the run is dropped before it ends, as when its client closes the connection.
#[cfg(unix)]
struct Group {
    pid: Option<u32>,
    termed: bool,
}

#[cfg(unix)]
impl Drop for Group {
    fn drop(&mut self) {
        let Some(pid) = self.pid else {
            return;
        };
        if !self.termed {
            crate::signal_group(pid, libc::SIGTERM);
        }
        match tokio::runtime::Handle::try_current() {
            Ok(rt) if !self.termed => {
                crate::kill_later(&rt, pid, END_GRACE);
            }
            _ => {
                crate::signal_group(pid, libc::SIGKILL);
            }
        }
    }
}

fn scratch() -> Result<tempfile::TempDir, String> {
    #[cfg(unix)]
    let made = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir();
    #[cfg(not(unix))]
    let made = tempfile::tempdir();
    made.map_err(|e| format!("create a scratch directory: {e}"))
}

async fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut open = tokio::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    open.mode(0o600);
    let mut file = open.open(path).await?;
    file.write_all(bytes).await?;
    file.flush().await
}

async fn capture(mut r: impl AsyncRead + Unpin, into: Captured) {
    let mut chunk = [0u8; 8192];
    while let Ok(n) = r.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        let mut buf = crate::lock(&into);
        let room = MAX_OUTPUT.saturating_sub(buf.len());
        buf.extend_from_slice(&chunk[..n.min(room)]);
    }
}

/// Why a run that left no error of its own failed: its exit status and the end of its stderr, where Node prints an uncaught exception.
fn exited(program: &Path, status: std::process::ExitStatus, stderr: &str) -> String {
    let name = program.file_name().unwrap_or_default().to_string_lossy();
    let stderr = stderr.trim_end();
    if stderr.is_empty() {
        return format!("{name} exited with {status}");
    }
    let tail = &stderr[stderr.ceil_char_boundary(stderr.len().saturating_sub(STDERR_TAIL))..];
    format!("{name} exited with {status}; stderr: {tail}")
}

async fn read_capped(path: &Path) -> Result<Vec<u8>, Option<u64>> {
    let len = tokio::fs::metadata(path).await.map_err(|_| None)?.len();
    if len > MAX_RESULT {
        return Err(Some(len));
    }
    tokio::fs::read(path).await.map_err(|_| None)
}

fn text(captured: &Captured) -> String {
    let bytes = std::mem::take(&mut *crate::lock(captured));
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    const ON_TERM: &str = "import { writeFileSync } from 'node:fs'\nexport async function main({ marker }) { process.on('SIGTERM', () => { writeFileSync(marker, 'term'); process.exit(0) }); writeFileSync(`${marker}.ready`, ''); await new Promise((r) => setTimeout(r, 30000)) }";

    #[tokio::test]
    async fn a_run_knows_whether_desk_input_goes_in_the_background() {
        let dir = tempfile::tempdir().unwrap();
        let code = "export function main() { return process.env.SHUTTLE_INPUT }";
        let front = runner(dir.path());
        let report = front
            .script(json!({"code": code}), "run-test")
            .await
            .unwrap();
        assert_eq!(report["result"], "foreground", "{report}");
        let back = runner(dir.path()).input("background");
        let report = back
            .script(json!({"code": code}), "run-test")
            .await
            .unwrap();
        assert_eq!(report["result"], "background", "{report}");
    }

    #[tokio::test]
    async fn a_run_knows_whether_the_desk_drives_an_android_device() {
        let dir = tempfile::tempdir().unwrap();
        let code = "export function main() { return process.env.SHUTTLE_DESK }";
        for (on, want) in [(false, "native"), (true, "android")] {
            let report = runner(dir.path())
                .android(on)
                .script(json!({"code": code}), "run-test")
                .await
                .unwrap();
            assert_eq!(report["result"], want, "{report}");
        }
    }

    #[tokio::test]
    async fn a_script_main_returns_its_value_with_the_logs_and_the_desk_api_at_hand() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let code = "console.log('hi')\nexport function main({ n = 0 }) { return { n: n + 1, desk: globalThis.desk.here } }";
        let report = r
            .script(json!({"code": code, "params": {"n": 1}}), "run-test")
            .await
            .unwrap();
        assert_eq!(report["result"], json!({"n": 2, "desk": true}), "{report}");
        assert_eq!(report["logs"], "hi\n");
        assert_eq!(report["exit_code"], 0);
        assert!(report.get("error").is_none());
        let defaulted = r.script(json!({"code": code}), "run-test").await.unwrap();
        assert_eq!(defaulted["result"]["n"], 1, "{defaulted}");
    }

    #[tokio::test]
    async fn a_run_reports_the_model_usage_it_left_and_none_without_it() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let usage = json!({"vision-1": {"calls": 1, "input_tokens": 10, "output_tokens": 2, "cached_tokens": 0}});
        let code = format!(
            "import {{ writeFileSync }} from 'node:fs'\nexport function main() {{ writeFileSync(`${{process.env.SHUTTLE_RUN}}/usage.json`, '{usage}') }}"
        );
        let metered = r.script(json!({"code": code}), "run-test").await.unwrap();
        assert_eq!(metered["usage"], usage, "{metered}");
        let none = r
            .script(json!({"code": "export function main() {}"}), "run-test")
            .await
            .unwrap();
        assert!(none.get("usage").is_none(), "{none}");
    }

    #[tokio::test]
    async fn a_private_file_is_whole_on_disk_when_its_write_returns() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = vec![b'x'; 4 << 20];
        for i in 0..200 {
            let path = dir.path().join(format!("{i}.json"));
            write_private(&path, &bytes).await.unwrap();
            assert_eq!(std::fs::metadata(&path).unwrap().len(), 4 << 20, "file {i}");
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[tokio::test]
    async fn a_throwing_script_reports_its_error_and_a_slow_one_the_timeout_with_its_logs() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let thrown = r
            .script(
                json!({"code": "export function main() { throw new TypeError('nope') }"}),
                "run-test",
            )
            .await
            .unwrap();
        assert_eq!(thrown["error"]["kind"], "exception");
        let stack = thrown["error"]["message"].as_str().unwrap();
        assert!(stack.starts_with("TypeError: nope\n    at main"), "{stack}");
        let no_main = r
            .script(json!({"code": "export const x = 1"}), "run-test")
            .await
            .unwrap();
        assert_eq!(no_main["error"]["kind"], "no_main", "{no_main}");
        let broken = r
            .script(json!({"code": "export function main( {"}), "run-test")
            .await
            .unwrap();
        assert_eq!(broken["error"]["kind"], "import", "{broken}");
        assert!(broken["result"].is_null());
        let (_, slow) = once_ready(
            &r,
            |_| json!({"code": "console.log('started')\nexport async function main() { await new Promise((r) => setTimeout(r, 5000)) }", "timeout_s": 3}),
            |_, slow| slow["logs"] != "",
        )
        .await;
        assert_eq!(slow["logs"], "started\n", "{slow}");
        let relative = r
            .script(json!({"script": "x.mts"}), "run-test")
            .await
            .unwrap_err();
        assert_eq!(relative, "script x.mts is not an absolute path");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_timeout_stops_the_whole_process_group_and_keeps_the_logs_a_stray_pipe_holder_blocks()
    {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let code = "import { spawn } from 'node:child_process'\nconst same = spawn('sleep', ['30'], { stdio: 'inherit' })\nconst away = spawn('sleep', ['30'], { stdio: 'inherit', detached: true })\nconsole.log(`${same.pid} ${away.pid}`)\nexport async function main() { await new Promise((r) => setTimeout(r, 5000)) }";
        let (_, report) = once_ready(
            &r,
            |_| json!({"code": code, "timeout_s": 3}),
            |_, report| report["logs"] != "",
        )
        .await;
        let logs = report["logs"].as_str().unwrap().trim().to_owned();
        let (same, away) = logs.split_once(' ').unwrap();
        let gone = crate::until(40, || !alive(same)).await;
        let stray = alive(away);
        let _ = std::process::Command::new("kill")
            .args(["-9", away])
            .status();
        assert!(gone, "{same} outlived the timeout");
        assert!(
            stray,
            "the detached pipe holder is gone, so the test proves nothing"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_timeout_or_a_stop_sends_term_first_so_the_scripts_handler_runs() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let marker = |i: usize| dir.path().join(format!("timeout{i}"));
        let (i, _) = once_ready(
            &r,
            |i| json!({"code": ON_TERM, "params": {"marker": marker(i)}, "timeout_s": 2}),
            |i, _| marker(i).with_extension("ready").exists(),
        )
        .await;
        assert_eq!(std::fs::read_to_string(marker(i)).unwrap(), "term");
        let stop_marker = dir.path().join("stop");
        let stop_ready = dir.path().join("stop.ready");
        let args = json!({"code": ON_TERM, "params": {"marker": stop_marker}, "timeout_s": 30});
        let (report, ()) = tokio::join!(r.script(args, "run-test"), async {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !stop_ready.exists() {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .expect("the script never got ready");
            r.halt(true);
        });
        r.halt(false);
        let report = report.unwrap();
        assert_eq!(report["error"]["kind"], "stopped", "{report}");
        assert_eq!(std::fs::read_to_string(&stop_marker).unwrap(), "term");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_plan_stopped_at_its_timeout_reports_the_steps_it_left() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        std::fs::write(
            dir.path().join("gui_plan.mts"),
            "import { writeFileSync } from 'node:fs'\nexport async function main({ ready }) { writeFileSync(`${process.env.SHUTTLE_RUN}/usage.json`, '{\"m\":{\"calls\":2}}'); process.on('SIGTERM', () => { writeFileSync(`${process.env.SHUTTLE_RUN}/result.json`, '{\"done\":1}'); process.exit(1) }); writeFileSync(ready, ''); await new Promise((r) => setTimeout(r, 30000)) }\n",
        )
        .unwrap();
        for i in 0..5 {
            let ready = dir.path().join(format!("ready{i}"));
            let err = r
                .plan(
                    json!({"steps": [], "timeout_s": 2, "ready": ready}),
                    "run-test",
                    "",
                )
                .await
                .unwrap_err();
            assert!(
                err.starts_with("gui_plan: the run passed 2s and was stopped"),
                "{err}"
            );
            if ready.exists() {
                assert_eq!(
                    err,
                    "gui_plan: the run passed 2s and was stopped; what it left: {\"done\":1,\"usage\":{\"m\":{\"calls\":2}}}"
                );
                return;
            }
        }
        panic!("the plan was not ready before its timeout in 5 runs");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_that_ignores_term_is_killed_once_the_grace_has_passed() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let code = "process.on('SIGTERM', () => {})\nconsole.log(process.pid)\nexport async function main() { await new Promise((r) => setTimeout(r, 30000)) }";
        let (_, report) = once_ready(
            &r,
            |_| json!({"code": code, "timeout_s": 2}),
            |_, report| report["logs"] != "",
        )
        .await;
        let took = Duration::from_millis(report["duration_ms"].as_u64().unwrap());
        let limit = Duration::from_secs(2) + END_GRACE;
        assert!(
            took >= limit - Duration::from_millis(100) && took < Duration::from_secs(15),
            "{took:?}"
        );
        let pid = report["logs"].as_str().unwrap().trim().to_owned();
        assert!(!alive(&pid), "{pid} outlived the grace");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_dropped_during_its_grace_still_kills_a_script_that_ignores_term() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let code = "import { writeFileSync } from 'node:fs'\nexport async function main({ pid, termed }) { process.on('SIGTERM', () => writeFileSync(termed, '')); writeFileSync(pid, String(process.pid)); await new Promise((r) => setTimeout(r, 30000)) }";
        for i in 0..5 {
            let pid_file = dir.path().join(format!("pid{i}"));
            let termed = dir.path().join(format!("termed{i}"));
            let args = json!({"code": code, "params": {"pid": pid_file, "termed": termed}, "timeout_s": 2});
            if let Some(report) = dropped_after(&r, args, &termed).await {
                assert_eq!(report["error"]["kind"], "timeout", "{report}");
                assert!(!pid_file.exists(), "the run ended: {report}");
                continue;
            }
            let pid = std::fs::read_to_string(&pid_file).unwrap();
            let gone = crate::until(20, || !alive(&pid)).await;
            if !gone {
                let _ = std::process::Command::new("kill")
                    .args(["-9", pid.trim()])
                    .status();
            }
            assert!(gone, "{pid} outlived the run dropped during its grace");
            return;
        }
        panic!("the script was not ready before its timeout in 5 runs");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_dropped_run_lets_go_of_its_pipes_that_a_detached_child_still_holds() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let (ready, closed) = (dir.path().join("ready"), dir.path().join("closed"));
        let code = "import { spawn } from 'node:child_process'\nimport { writeFileSync } from 'node:fs'\nexport async function main({ ready, closed }) { spawn('sh', ['-c', `trap '' PIPE; while echo x; do sleep 0.05; done; : > ${closed}`], { stdio: 'inherit', detached: true }); writeFileSync(ready, ''); await new Promise((r) => setTimeout(r, 30000)) }";
        let args =
            json!({"code": code, "params": {"ready": ready, "closed": closed}, "timeout_s": 30});
        assert_eq!(dropped_after(&r, args, &ready).await, None);
        let gone = crate::until(60, || closed.exists()).await;
        assert!(
            gone,
            "the dropped run still reads the pipe of its detached child"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_whose_parent_is_gone_ends_itself() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let bin = dir.path().join("orphaning");
        crate::script(
            &bin,
            "#!/bin/sh\nnode \"$@\" &\necho $!\nwhile [ ! -e \"$SHUTTLE_RUN/ready\" ]; do sleep 0.05; done\n",
        )
        .unwrap();
        let code = "import { writeFileSync } from 'node:fs'\nexport async function main() { writeFileSync(`${process.env.SHUTTLE_RUN}/ready`, ''); await new Promise((r) => setTimeout(r, 30000)) }";
        let report = r
            .plugin(&bin, json!({"code": code}), "run-test")
            .await
            .unwrap();
        let pid = report["logs"].as_str().unwrap().trim().to_owned();
        assert!(!pid.is_empty(), "{report}");
        let gone = crate::until(60, || !alive(&pid)).await;
        if !gone {
            let _ = std::process::Command::new("kill")
                .args(["-9", &pid])
                .status();
        }
        assert!(gone, "{pid} outlived its parent");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_whose_client_goes_away_gets_term_first() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let marker = dir.path().join("dropped");
        let ready = dir.path().join("dropped.ready");
        let args = json!({"code": ON_TERM, "params": {"marker": marker}, "timeout_s": 30});
        assert_eq!(dropped_after(&r, args, &ready).await, None);
        let termed = crate::until(40, || {
            std::fs::read_to_string(&marker).is_ok_and(|m| m == "term")
        })
        .await;
        assert!(termed, "the dropped run got no TERM");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "needs a writable cgroupfs"]
    async fn a_timeout_spares_an_app_in_a_cgroup_of_its_own() {
        let own = std::fs::read_to_string("/proc/self/cgroup").unwrap();
        let own = own.trim().strip_prefix("0::").expect("cgroup v2");
        let scope = Path::new("/sys/fs/cgroup")
            .join(own.trim_start_matches('/'))
            .join(format!("shuttle-test-{}", std::process::id()));
        std::fs::create_dir(&scope).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let code = "import { spawn } from 'node:child_process'\nimport { writeFileSync } from 'node:fs'\nexport async function main({ pids }) { const app = spawn('sleep', ['30'], { stdio: 'ignore' }); const helper = spawn('sleep', ['30'], { stdio: 'ignore' }); writeFileSync(pids, `${app.pid} ${helper.pid}`); await new Promise((r) => setTimeout(r, 30000)) }";
        let moved = 'runs: {
            for i in 0..5 {
                let pids = dir.path().join(format!("pids{i}"));
                let args = json!({"code": code, "params": {"pids": pids}, "timeout_s": 5});
                let ended = std::cell::Cell::new(false);
                let (report, moved) = tokio::join!(
                    async {
                        let report = r.script(args, "run-test").await.unwrap();
                        ended.set(true);
                        report
                    },
                    async {
                        loop {
                            let late = ended.get();
                            match std::fs::read_to_string(&pids).ok().and_then(|p| {
                                p.split_once(' ').map(|(a, h)| (a.to_owned(), h.to_owned()))
                            }) {
                                Some((app, helper)) if !late => {
                                    return Some(
                                        std::fs::write(scope.join("cgroup.procs"), &app)
                                            .map(|()| (app, helper))
                                            .map_err(|e| e.to_string()),
                                    );
                                }
                                _ if late => return None,
                                _ => tokio::time::sleep(Duration::from_millis(10)).await,
                            }
                        }
                    }
                );
                assert_eq!(report["error"]["kind"], "timeout", "{report}");
                if let Some(moved) = moved {
                    break 'runs moved;
                }
            }
            panic!("the script wrote no pids before its timeout in 5 runs");
        };
        let mut checked = Err(String::new());
        if let Ok((app, helper)) = &moved {
            let gone = crate::until(40, || !alive(helper)).await;
            checked = Ok((alive(app), gone));
            let _ = std::process::Command::new("kill")
                .args(["-9", app])
                .status();
        }
        for _ in 0..40 {
            if std::fs::remove_dir(&scope).is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (kept, gone) = moved.and(checked).unwrap();
        assert!(gone, "the helper in the run's cgroup outlived the timeout");
        assert!(kept, "the app in its own cgroup died with the run");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_timeout_kills_the_run_with_the_process_it_started_first_and_a_finished_run_leaves_its_processes()
     {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let alive = |pid: &str| {
            let out = std::process::Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/NH"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).contains(pid)
        };
        let started = "import { spawn } from 'node:child_process'\nconst ping = spawn('ping', ['-n', '60', '127.0.0.1'], { stdio: 'ignore', detached: true })\nconsole.log(ping.pid)\n";
        let hung = format!(
            "{started}export async function main() {{ await new Promise((r) => setTimeout(r, 5000)) }}"
        );
        let (_, report) = once_ready(
            &r,
            |_| json!({"code": hung, "timeout_s": 2}),
            |_, report| report["logs"] != "",
        )
        .await;
        let pid = report["logs"].as_str().unwrap().trim().to_owned();
        let gone = crate::until(40, || !alive(&pid)).await;
        assert!(gone, "{pid} outlived the timeout");
        let done = format!("{started}export function main() {{ return 1 }}");
        let report = r.script(json!({"code": done}), "run-test").await.unwrap();
        assert_eq!(report["result"], 1, "{report}");
        let pid = report["logs"].as_str().unwrap().trim().to_owned();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let kept = alive(&pid);
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid])
            .output();
        assert!(kept, "{pid} died with a run that finished");
    }

    #[tokio::test]
    async fn a_run_that_dies_without_reporting_names_its_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let crash = "export function main() { setTimeout(() => { throw new Error('late boom') }, 0); return 1 }";
        let report = r.script(json!({"code": crash}), "run-test").await.unwrap();
        assert_eq!(report["error"]["kind"], "exit", "{report}");
        let message = report["error"]["message"].as_str().unwrap();
        assert!(message.starts_with("node exited with "), "{message}");
        assert!(message.contains("Error: late boom"), "{message}");
        std::fs::write(dir.path().join("gui_plan.mts"), crash).unwrap();
        let plan = r
            .plan(json!({"steps": []}), "run-test", "")
            .await
            .unwrap_err();
        assert!(plan.starts_with("gui_plan: node exited with "), "{plan}");
        assert!(plan.contains("Error: late boom"), "{plan}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_scratch_directory_and_the_params_are_the_users_alone() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let code = "import { existsSync, statSync } from 'node:fs'\nexport function main(p) { const run = process.env.SHUTTLE_RUN; return [run, statSync(run).mode & 0o777, statSync(`${run}/script.mts`).mode & 0o777, existsSync(`${run}/params.json`), p.word] }";
        let args = json!({"code": code, "params": {"word": "kept"}});
        let report = r.script(args, "run-test").await.unwrap();
        let run = report["result"][0].as_str().unwrap().to_owned();
        assert_eq!(
            report["result"],
            json!([run, 0o700, 0o600, false, "kept"]),
            "{report}"
        );
        assert!(!Path::new(&run).exists(), "{run}");
        let slow = "export async function main() { console.log(process.env.SHUTTLE_RUN); await new Promise(() => setTimeout(() => {}, 60000)) }";
        let (_, stopped) = once_ready(
            &r,
            |_| json!({"code": slow, "timeout_s": 2}),
            |_, stopped| stopped["logs"] != "",
        )
        .await;
        let run = stopped["logs"].as_str().unwrap().trim();
        assert!(!run.is_empty() && !Path::new(run).exists(), "{stopped}");
    }

    #[tokio::test]
    async fn a_runs_output_is_kept_up_to_its_cap() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let code = "export function main() { console.log('x'.repeat(100000)); return 1 }";
        let report = r.script(json!({"code": code}), "run-test").await.unwrap();
        assert_eq!(report["logs"].as_str().map(str::len), Some(MAX_OUTPUT));
    }

    #[tokio::test]
    async fn a_run_whose_result_passes_the_cap_keeps_its_logs_and_says_it_ran() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let code = "console.log('acted')\nexport function main() { return 'x'.repeat(17 << 20) }";
        let report = r.script(json!({"code": code}), "run-test").await.unwrap();
        assert_eq!(
            (report["error"]["kind"].as_str(), report["logs"].as_str()),
            (Some("result_too_large"), Some("acted\n")),
            "{}",
            report["error"]
        );
        assert!(report["result"].is_null());
        let message = report["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("the run finished") && message.contains("return less"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn a_packaged_runtime_runs_its_stripped_modules_and_keeps_the_sources_importable() {
        let dir = tempfile::tempdir().unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for e in std::fs::read_dir(root.join("runtime/lib")).unwrap() {
            let e = e.unwrap();
            std::fs::copy(e.path(), dir.path().join(e.file_name())).unwrap();
        }
        let built = std::process::Command::new("node")
            .arg(root.join("packaging/runtime.mjs"))
            .arg(dir.path())
            .arg(dir.path())
            .status()
            .unwrap();
        assert!(built.success());
        let mut names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "desk.mjs",
                "desk.mts",
                "draft.mjs",
                "draft.mts",
                "entry.mjs",
                "entry.mts",
                "gui_plan.mjs",
                "gui_plan.mts",
                "png.mjs",
                "png.mts"
            ]
        );
        let r = Runner::new(
            "node".into(),
            dir.path().to_path_buf(),
            "unused".into(),
            dir.path().join("flows"),
            Vec::new(),
        );
        let code = "import { basename } from 'node:path'\nimport { pathToFileURL } from 'node:url'\nexport async function main(p: { n: number }): Promise<unknown[]> {\n  const own = await import(pathToFileURL(process.argv[1]!.replace(/entry\\.mjs$/, 'desk.mts')).href)\n  return [p.n, basename(process.argv[1]!), typeof globalThis.desk.windows, typeof own.windows]\n}";
        let report = r
            .script(json!({"code": code, "params": {"n": 1}}), "run-test")
            .await
            .unwrap();
        assert_eq!(
            report["result"],
            json!([1, "entry.mjs", "function", "function"]),
            "{report}"
        );
        let plan = r.plan(json!({"steps": []}), "run-test", "").await.unwrap();
        assert_eq!(plan["error"], "pass steps, flow or find", "{plan}");
    }

    #[test]
    fn a_release_runner_finds_node_beside_the_exe_and_the_runtime_beside_it_or_in_the_bundle_resources()
     {
        let dir = tempfile::tempdir().unwrap();
        let node = if cfg!(windows) { "node.exe" } else { "node" };
        let found = |exe: &str| {
            let bin = dir.path().join(exe);
            std::fs::create_dir_all(&bin).unwrap();
            let r = Runner::beside(
                &bin.join("shuttle"),
                "unused".into(),
                dir.path().into(),
                Vec::new(),
            );
            assert_eq!(r.node, bin.join(node));
            r.runtime.canonicalize().unwrap()
        };
        for runtime in ["Resources/runtime", "flat/runtime"] {
            std::fs::create_dir_all(dir.path().join(runtime)).unwrap();
        }
        let resources = dir.path().join("Resources/runtime").canonicalize().unwrap();
        assert_eq!(found("MacOS"), resources);
        let flat = dir.path().join("flat/runtime").canonicalize().unwrap();
        assert_eq!(found("flat"), flat);
    }

    #[tokio::test]
    async fn a_plan_gets_the_daemon_socket_and_its_caller_and_no_hidden_variables() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path());
        let out = r
            .plan(
                json!({"steps": [{"app": "TextEdit"}, {"key": "cmd+n"}]}),
                "run-test",
                "mcp-a",
            )
            .await
            .unwrap();
        assert_eq!(
            out,
            json!({"ok": true, "steps": 2, "socket": "/tmp/desk.sock", "home": true, "caller": "mcp-a"})
        );
        let code = "export function main() { return process.env.SHUTTLE_CALLER ?? null }";
        let script = r.script(json!({"code": code}), "run-test").await.unwrap();
        assert_eq!(script["result"], Value::Null, "{script}");
    }

    fn runner(dir: &Path) -> Runner {
        let lib = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/lib/entry.mts");
        std::fs::copy(lib, dir.join("entry.mts")).unwrap();
        std::fs::write(dir.join("desk.mts"), "export const here = true\n").unwrap();
        std::fs::write(
            dir.join("gui_plan.mts"),
            "export async function main(p) { return { ok: true, steps: p.steps.length, socket: process.env.SHUTTLE_SOCKET, home: process.env.HOME === undefined && process.env.CARGO_PKG_NAME === undefined, caller: process.env.SHUTTLE_CALLER } }\n",
        )
        .unwrap();
        Runner::new(
            "node".into(),
            dir.to_path_buf(),
            "/tmp/desk.sock".into(),
            dir.join("flows"),
            vec!["HOME".into(), "CARGO_PKG_NAME".into()],
        )
    }

    async fn once_ready(
        r: &Runner,
        args: impl Fn(usize) -> Value,
        ready: impl Fn(usize, &Value) -> bool,
    ) -> (usize, Value) {
        let mut report = Value::Null;
        for i in 0..5 {
            report = r.script(args(i), "run-test").await.unwrap();
            assert_eq!(report["error"]["kind"], "timeout", "{report}");
            if ready(i, &report) {
                return (i, report);
            }
        }
        panic!("the script was not ready before its timeout in 5 runs: {report}");
    }

    #[cfg(unix)]
    async fn dropped_after(r: &Runner, args: Value, made: &Path) -> Option<Value> {
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                report = r.script(args, "run-test") => Some(report.unwrap()),
                () = async {
                    while !made.exists() {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                } => None,
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the script never made {}", made.display()))
    }

    #[cfg(unix)]
    fn alive(pid: &str) -> bool {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", pid.trim()])
            .output()
            .unwrap();
        let stat = String::from_utf8_lossy(&out.stdout);
        !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
    }
}
