//! The `usage` summary: the coding agents' token use from their own local logs, and the daemon's ledger of its tool calls, which keeps no arguments and no output.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher, RandomState};
use std::io::{BufRead, BufReader, Read, Write as _};
use std::ops::{AddAssign, RangeInclusive};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use desk_core::wire::{Call, Output};
use ruzstd::decoding::StreamingDecoder;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::log;
use crate::runner::LEFT;

const LEDGER: &str = "ledger.jsonl";
const LEDGER_OLD: &str = "ledger.jsonl.1";
const SALT: &str = "salt";
const LEDGER_CAP: u64 = 1 << 20;
const QUEUE: usize = 256;
const DEFAULT_DAYS: i64 = 7;
const MAX_DAYS: i64 = 30;
const MAX_OFFSET_MIN: i64 = 14 * 60;
const DAY_SECS: i64 = 86_400;
const TOP_PROJECTS: usize = 20;
const CLAUDE_ASSISTANT: &str = r#""type":"assistant""#;
const CLAUDE_SYNTHETIC: &str = "<synthetic>";
const CODEX_KINDS: [&str; 3] = [r#""token_count""#, r#""turn_context""#, r#""session_meta""#];

static SALT_MADE: Mutex<()> = Mutex::new(());

/// The daemon's ledger of answered calls in its own directory, written by a thread of its own so that no reply waits for it.
pub struct Ledger {
    dir: PathBuf,
    home: Option<PathBuf>,
    tx: SyncSender<Entry>,
}

impl Ledger {
    /// The ledger in `dir`, which also holds the salt of the project ids; the agents' logs are under `home`, and none are read without one.
    pub fn open(dir: PathBuf, home: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let at = dir.clone();
        let spawned = std::thread::Builder::new()
            .name("usage-ledger".to_owned())
            .spawn(move || keep(&at, &rx));
        if let Err(e) = spawned {
            log(format!("start the usage ledger: {e}"));
        }
        Self { dir, home, tx }
    }

    /// Queues `entry`; a full queue drops it.
    pub fn add(&self, entry: Entry) {
        let _ = self.tx.try_send(entry);
    }

    /// The usage summary `args` asks for, read on a blocking thread.
    pub async fn report(&self, args: Value) -> Result<Value, String> {
        let (dir, home) = (self.dir.clone(), self.home.clone());
        tokio::task::spawn_blocking(move || report(&args, &dir, home.as_deref(), SystemTime::now()))
            .await
            .map_err(|e| format!("usage: {e}"))?
    }
}

/// One answered call as the ledger keeps it: its tool, its client and the size of its reply.
#[derive(Deserialize, Serialize)]
pub struct Entry {
    at: i64,
    tool: String,
    client: String,
    ms: u64,
    ok: bool,
    bytes: u64,
    images: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    steps: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replay: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    escalated: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_tokens: Option<u64>,
    #[serde(skip)]
    start: u64,
}

impl Entry {
    /// The entry of `call` as it starts; a plan also notes whether it replays a flow.
    pub fn new(call: &Call) -> Self {
        Self {
            at: unix(SystemTime::now()),
            tool: call.tool.clone(),
            client: client(&call.agent_id).to_owned(),
            ms: 0,
            ok: false,
            bytes: 0,
            images: 0,
            steps: None,
            replay: (call.tool == "gui_plan").then(|| call.args["flow"].is_string()),
            escalated: None,
            model_tokens: None,
            start: if call.tool == "gui_plan" {
                call.args["start"].as_u64().unwrap_or(0)
            } else {
                0
            },
        }
    }

    /// Completes the entry with `out`, the reply that took `took`; a plan adds its steps done, whether it escalated and its model tokens.
    pub fn finish(&mut self, out: &Output, took: Duration) {
        self.ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
        self.ok = !out.is_error;
        let image = out.image_b64.as_ref().map_or(0, String::len);
        self.bytes = (out.text.len() + image) as u64;
        self.images = u64::from(out.image_b64.is_some());
        if self.replay.is_some() {
            let plan = |text: &str| serde_json::from_str::<Plan>(text).ok();
            let text = out.text.as_str();
            let plan = plan(text)
                .or_else(|| {
                    text.match_indices(LEFT)
                        .find_map(|(i, _)| plan(&text[i + LEFT.len()..]))
                })
                .unwrap_or_default();
            self.steps = plan.done.map(|d| d.saturating_sub(self.start));
            self.escalated = Some(plan.escalate.is_some());
            self.model_tokens = Some(plan.usage.values().fold(0u64, |n, u| {
                n.saturating_add(u.input_tokens)
                    .saturating_add(u.output_tokens)
            }));
        }
    }
}

#[derive(Default, Deserialize)]
struct Plan {
    done: Option<u64>,
    escalate: Option<IgnoredAny>,
    #[serde(default)]
    usage: HashMap<String, ModelUse>,
}

#[derive(Deserialize)]
struct ModelUse {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
}

/// The days a report covers: from the local midnight `days - 1` days before today, in a zone `offset` seconds east of UTC.
struct Window {
    start: i64,
    offset: i64,
}

impl Window {
    fn new(days: i64, offset_min: i64, now: SystemTime) -> Self {
        let offset = offset_min * 60;
        let today = (unix(now) + offset).div_euclid(DAY_SECS);
        Self {
            start: (today - days + 1) * DAY_SECS - offset,
            offset,
        }
    }

    fn holds(&self, at: i64) -> bool {
        at >= self.start
    }

    fn day(&self, at: i64) -> String {
        date((at + self.offset).div_euclid(DAY_SECS))
    }

    fn touched(&self, path: &Path) -> bool {
        std::fs::metadata(path)
            .and_then(|m| m.modified())
            .is_ok_and(|t| self.holds(unix(t)))
    }
}

#[derive(Clone, Copy, Default, Serialize)]
struct Tokens {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
}

impl Tokens {
    fn total(self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }

    fn below(self, before: Self) -> bool {
        self.input < before.input
            || self.output < before.output
            || self.cache_read < before.cache_read
            || self.cache_write < before.cache_write
    }

    fn since(self, before: Self) -> Self {
        Self {
            input: self.input.saturating_sub(before.input),
            output: self.output.saturating_sub(before.output),
            cache_read: self.cache_read.saturating_sub(before.cache_read),
            cache_write: self.cache_write.saturating_sub(before.cache_write),
        }
    }
}

impl AddAssign for Tokens {
    fn add_assign(&mut self, other: Self) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
    }
}

#[derive(Default)]
struct Bucket {
    tokens: Tokens,
    sessions: HashSet<u64>,
}

impl AddAssign<(Tokens, u64)> for Bucket {
    fn add_assign(&mut self, (tokens, session): (Tokens, u64)) {
        self.tokens += tokens;
        self.sessions.insert(session);
    }
}

#[derive(Default)]
struct Tally {
    days: BTreeMap<(String, String), Bucket>,
    projects: BTreeMap<String, Bucket>,
}

impl Tally {
    fn add(&mut self, day: String, model: &str, project: String, session: u64, tokens: Tokens) {
        *self.days.entry((day, model.to_owned())).or_default() += (tokens, session);
        *self.projects.entry(project).or_default() += (tokens, session);
    }

    fn json(self) -> Value {
        let days: Vec<DayRow> = self
            .days
            .into_iter()
            .map(|((day, model), b)| DayRow {
                day,
                model,
                tokens: b.tokens,
                sessions: b.sessions.len(),
            })
            .collect();
        let row = |(project, b): (String, Bucket)| ProjectRow {
            project,
            tokens: b.tokens,
            sessions: b.sessions.len(),
        };
        let mut ranked: Vec<(String, Bucket)> = self.projects.into_iter().collect();
        ranked.sort_by_key(|(_, b)| std::cmp::Reverse(b.tokens.total()));
        let rest = ranked.split_off(ranked.len().min(TOP_PROJECTS));
        let mut projects: Vec<ProjectRow> = ranked.into_iter().map(row).collect();
        if !rest.is_empty() {
            let mut other = Bucket::default();
            for (_, b) in rest {
                other.tokens += b.tokens;
                other.sessions.extend(b.sessions);
            }
            projects.push(row(("other".to_owned(), other)));
        }
        json!({"days": days, "projects": projects})
    }
}

#[derive(Serialize)]
struct DayRow {
    day: String,
    model: String,
    #[serde(flatten)]
    tokens: Tokens,
    sessions: usize,
}

#[derive(Serialize)]
struct ProjectRow {
    project: String,
    #[serde(flatten)]
    tokens: Tokens,
    sessions: usize,
}

#[derive(Default, Serialize)]
struct Calls {
    calls: u64,
    errors: u64,
    ms: u64,
    bytes: u64,
    images: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    steps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replays: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    escalations: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_tokens: Option<u64>,
}

#[derive(Serialize)]
struct ToolRow {
    tool: String,
    client: String,
    #[serde(flatten)]
    calls: Calls,
}

#[derive(Deserialize)]
struct ClaudeLine<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    timestamp: Cow<'a, str>,
    #[serde(rename = "requestId", default, borrow)]
    request_id: Option<Cow<'a, str>>,
    #[serde(rename = "sessionId", default, borrow)]
    session_id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    cwd: Option<Cow<'a, str>>,
    #[serde(borrow)]
    message: ClaudeMessage<'a>,
}

#[derive(Deserialize)]
struct ClaudeMessage<'a> {
    #[serde(default, borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    model: Option<Cow<'a, str>>,
    usage: Option<ClaudeUsage>,
}

#[derive(Deserialize)]
struct ClaudeUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct CodexLine<'a> {
    #[serde(borrow)]
    timestamp: Cow<'a, str>,
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    payload: CodexPayload<'a>,
}

#[derive(Deserialize)]
struct CodexPayload<'a> {
    #[serde(rename = "type", default, borrow)]
    kind: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    cwd: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    model: Option<Cow<'a, str>>,
    #[serde(default)]
    info: Option<CodexInfo>,
    #[serde(default)]
    rate_limits: Option<RateLimits>,
}

#[derive(Deserialize)]
struct CodexInfo {
    total_token_usage: Option<CodexTokens>,
    last_token_usage: Option<CodexTokens>,
}

/// Codex's cumulative tokens of a session, where `input_tokens` includes the cached and the cache-write ones.
#[derive(Deserialize)]
struct CodexTokens {
    input_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    cache_write_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

impl CodexTokens {
    fn tokens(&self) -> Tokens {
        let cached = self.cached_input_tokens.unwrap_or(0);
        let written = self.cache_write_input_tokens.unwrap_or(0);
        Tokens {
            input: self
                .input_tokens
                .unwrap_or(0)
                .saturating_sub(cached)
                .saturating_sub(written),
            output: self.output_tokens.unwrap_or(0),
            cache_read: cached,
            cache_write: written,
        }
    }
}

#[derive(Deserialize, Serialize)]
struct RateLimits {
    #[serde(default, skip_serializing)]
    limit_id: Option<String>,
    primary: Option<Limit>,
    secondary: Option<Limit>,
}

#[derive(Deserialize, Serialize)]
struct Limit {
    #[serde(skip_serializing_if = "Option::is_none")]
    used_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_minutes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resets_at: Option<i64>,
}

/// The summary of `args`: `days` (1 to 30, default 7) up to `now` in the zone `tz_offset_min` minutes east of UTC, with the ledger and the salt in `dir`.
fn report(args: &Value, dir: &Path, home: Option<&Path>, now: SystemTime) -> Result<Value, String> {
    let days = int(args, "days", DEFAULT_DAYS, 1..=MAX_DAYS)?;
    let offset = int(args, "tz_offset_min", 0, -MAX_OFFSET_MIN..=MAX_OFFSET_MIN)?;
    let w = Window::new(days, offset, now);
    let salt = salt(dir)?;
    let mut out = json!({"since": w.day(w.start), "days": days, "tz_offset_min": offset});
    if let Some(home) = home {
        out["agents"] = agents(
            &w,
            &salt,
            &home.join(".claude/projects"),
            &home.join(".codex/sessions"),
        );
    }
    let (tools, since) = tools(dir, &w);
    out["tools"] = tools;
    out["tools_since"] = since.into();
    Ok(out)
}

fn agents(w: &Window, salt: &str, claude_dir: &Path, codex_dir: &Path) -> Value {
    let (codex_tally, limits) = codex(codex_dir, w, salt);
    let mut codex = codex_tally.json();
    if let Some((_, limits)) = limits {
        codex["rate_limits"] = json!(limits);
    }
    let mut out = json!({});
    out["claude-code"] = claude(claude_dir, w, salt).json();
    out["codex"] = codex;
    out
}

/// Claude Code's assistant messages under `root`; a request it wrote more than once counts once.
fn claude(root: &Path, w: &Window, salt: &str) -> Tally {
    let mut tally = Tally::default();
    let mut seen = HashSet::new();
    let keys = RandomState::new();
    for path in files(root, w, |n| n.ends_with(".jsonl")) {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        lines(BufReader::new(file), |line| {
            if !line.contains(CLAUDE_ASSISTANT) {
                return;
            }
            let Ok(l) = serde_json::from_str::<ClaudeLine>(line) else {
                return;
            };
            let (Some(u), Some(at)) = (&l.message.usage, epoch(&l.timestamp)) else {
                return;
            };
            let model = l.message.model.as_deref().unwrap_or("unknown");
            if l.kind != "assistant" || model == CLAUDE_SYNTHETIC || !w.holds(at) {
                return;
            }
            if let (Some(id), Some(request)) = (&l.message.id, &l.request_id)
                && !seen.insert(keys.hash_one((id, request)))
            {
                return;
            }
            let tokens = Tokens {
                input: u.input_tokens.unwrap_or(0),
                output: u.output_tokens.unwrap_or(0),
                cache_read: u.cache_read_input_tokens.unwrap_or(0),
                cache_write: u.cache_creation_input_tokens.unwrap_or(0),
            };
            tally.add(
                w.day(at),
                model,
                project(salt, l.cwd.as_deref().unwrap_or_default()),
                keys.hash_one(l.session_id.as_deref().unwrap_or_default()),
                tokens,
            );
        });
    }
    tally
}

/// Codex's sessions under `root`, each a file of cumulative counts: each count adds what its total grew since the one before, or its last turn at a file's first count and after a total goes down, on its day and to the model of its turn; and the latest rate limits.
fn codex(root: &Path, w: &Window, salt: &str) -> (Tally, Option<(i64, RateLimits)>) {
    let mut tally = Tally::default();
    let mut limits: Option<(i64, RateLimits)> = None;
    let rollout =
        |n: &str| n.starts_with("rollout-") && (n.ends_with(".jsonl") || n.ends_with(".jsonl.zst"));
    for (session, path) in (0u64..).zip(files(root, w, rollout)) {
        let Some(reader) = open(&path) else {
            continue;
        };
        let mut model = String::from("unknown");
        let mut cwd = String::new();
        let mut before: Option<Tokens> = None;
        lines(BufReader::new(reader), |line| {
            if !CODEX_KINDS.iter().any(|k| line.contains(k)) {
                return;
            }
            let Ok(l) = serde_json::from_str::<CodexLine>(line) else {
                return;
            };
            let p = l.payload;
            match (l.kind.as_ref(), p.kind.as_deref()) {
                ("session_meta", _) | ("turn_context", _) => {
                    if let Some(c) = p.cwd {
                        cwd = c.into_owned();
                    }
                    if let Some(m) = p.model {
                        model = m.into_owned();
                    }
                }
                ("event_msg", Some("token_count")) => {
                    let Some(at) = epoch(&l.timestamp) else {
                        return;
                    };
                    if let Some(r) = p.rate_limits
                        && r.limit_id.as_deref() == Some("codex")
                        && r.primary.is_some()
                        && limits.as_ref().is_none_or(|(t, _)| *t <= at)
                    {
                        limits = Some((at, r));
                    }
                    let Some(info) = p.info else {
                        return;
                    };
                    let Some(total) = info.total_token_usage.as_ref().map(CodexTokens::tokens)
                    else {
                        return;
                    };
                    let grew = match before {
                        Some(b) if !total.below(b) => total.since(b),
                        _ => info
                            .last_token_usage
                            .as_ref()
                            .map(CodexTokens::tokens)
                            .unwrap_or_default(),
                    };
                    before = Some(total);
                    if w.holds(at) {
                        tally.add(w.day(at), &model, project(salt, &cwd), session, grew);
                    }
                }
                _ => {}
            }
        });
    }
    (tally, limits)
}

fn tools(dir: &Path, w: &Window) -> (Value, Option<i64>) {
    let mut rows: BTreeMap<(String, String), Calls> = BTreeMap::new();
    let mut since: Option<i64> = None;
    for name in [LEDGER_OLD, LEDGER] {
        let Ok(file) = File::open(dir.join(name)) else {
            continue;
        };
        lines(BufReader::new(file), |line| {
            let Ok(e) = serde_json::from_str::<Entry>(line) else {
                return;
            };
            since = Some(since.map_or(e.at, |s| s.min(e.at)));
            if !w.holds(e.at) {
                return;
            }
            let c = rows.entry((e.tool, e.client)).or_default();
            let add = |sum: &mut u64, n: u64| *sum = sum.saturating_add(n);
            add(&mut c.calls, 1);
            add(&mut c.errors, u64::from(!e.ok));
            add(&mut c.ms, e.ms);
            add(&mut c.bytes, e.bytes);
            add(&mut c.images, e.images);
            if let Some(s) = e.steps {
                add(c.steps.get_or_insert(0), s);
            }
            if let Some(r) = e.replay {
                add(c.replays.get_or_insert(0), u64::from(r));
            }
            if let Some(x) = e.escalated {
                add(c.escalations.get_or_insert(0), u64::from(x));
            }
            if let Some(t) = e.model_tokens {
                add(c.model_tokens.get_or_insert(0), t);
            }
        });
    }
    let rows: Vec<ToolRow> = rows
        .into_iter()
        .map(|((tool, client), calls)| ToolRow {
            tool,
            client,
            calls,
        })
        .collect();
    (json!(rows), since)
}

/// The client an `agent_id` names: an MCP session's client name without its nonce, else the id's first word.
fn client(agent: &str) -> &str {
    match agent.strip_prefix("mcp-") {
        Some(rest) => rest.rsplit_once('-').map_or("mcp", |(name, _)| name),
        None => agent.split('-').next().unwrap_or_default(),
    }
}

/// The opaque id of the project at `cwd`: a hash under this install's salt, which no path can be read back from.
fn project(salt: &str, cwd: &str) -> String {
    let mut h = DefaultHasher::new();
    salt.hash(&mut h);
    cwd.hash(&mut h);
    format!("{:012x}", h.finish() >> 16)
}

fn salt(dir: &Path) -> Result<String, String> {
    let _made = crate::lock(&SALT_MADE);
    let path = dir.join(SALT);
    if let Ok(s) = std::fs::read_to_string(&path)
        && s.len() == 32
    {
        return Ok(s);
    }
    crate::private_dir(dir).map_err(|e| {
        log(format!("usage: {e}"));
        "usage: the usage directory could not be made".to_owned()
    })?;
    let half = || RandomState::new().hash_one(());
    let s = format!("{:016x}{:016x}", half(), half());
    crate::write_private(&path, s.as_bytes())
        .map_err(|e| format!("usage: write the salt: {}", e.kind()))?;
    Ok(s)
}

fn keep(dir: &Path, rx: &Receiver<Entry>) {
    if let Err(e) = crate::private_dir(dir) {
        log(format!("usage ledger: {e}"));
        return;
    }
    let path = dir.join(LEDGER);
    for entry in rx {
        if let Err(e) = append(&path, &entry) {
            log(format!("usage ledger: write {}: {e}", path.display()));
        }
    }
}

/// Appends `entry` to the ledger at `path`, which first moves to `ledger.jsonl.1` once it is past the cap.
fn append(path: &Path, entry: &Entry) -> std::io::Result<()> {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LEDGER_CAP) {
        std::fs::rename(path, path.with_file_name(LEDGER_OLD))?;
    }
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    let mut open = std::fs::OpenOptions::new();
    open.append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    open.open(path)?.write_all(&line)
}

fn files(root: &Path, w: &Window, wanted: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else {
                continue;
            };
            let path = e.path();
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file()
                && e.file_name().to_str().is_some_and(&wanted)
                && w.touched(&path)
            {
                found.push(path);
            }
        }
    }
    found
}

fn open(path: &Path) -> Option<Box<dyn Read>> {
    let file = BufReader::new(File::open(path).ok()?);
    if path.extension().is_some_and(|x| x == "zst") {
        Some(Box::new(StreamingDecoder::new(file).ok()?))
    } else {
        Some(Box::new(file))
    }
}

/// Calls `each` with every line of `reader` that is UTF-8, until the end or the first read error.
fn lines(mut reader: impl BufRead, mut each: impl FnMut(&str)) {
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                if let Ok(line) = std::str::from_utf8(&buf) {
                    each(line);
                }
            }
        }
    }
}

fn int(args: &Value, key: &str, default: i64, range: RangeInclusive<i64>) -> Result<i64, String> {
    match &args[key] {
        Value::Null => Ok(default),
        v => v.as_i64().filter(|n| range.contains(n)).ok_or_else(|| {
            format!(
                "usage: {key} is an integer from {} to {}",
                range.start(),
                range.end()
            )
        }),
    }
}

fn unix(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// The UTC seconds of an ISO 8601 time such as `2026-12-08T10:09:17.540Z`; its fraction and zone are not read.
fn epoch(ts: &str) -> Option<i64> {
    let n = |from: usize, to: usize| ts.get(from..to)?.parse::<i64>().ok();
    let days = days_from_civil(n(0, 4)?, n(5, 7)?, n(8, 10)?);
    Some(days * DAY_SECS + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)?)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn date(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: &str = "2026-12-08";

    #[test]
    fn a_claude_request_written_several_times_counts_once_across_its_session_and_subagent_files() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("projects");
        let first = claude_line("msg_1", "req_1", "08T09:00:00", 10, 100, 1000, 50);
        write(
            &root.join("-work-a/s1.jsonl"),
            &[
                first.clone(),
                first.clone(),
                json!({"type": "user", "timestamp": "2026-12-08T09:00:00.000Z", "message": {"role": "user", "content": "hi"}}).to_string(),
                "{\"type\":\"assistant\", broken".to_owned(),
                first.clone(),
                claude_line("msg_2", "req_2", "08T10:00:00", 1, 2, 3, 4),
                claude_line("msg_s", "req_s", "08T10:30:00", 0, 0, 0, 0)
                    .replace("claude-test", CLAUDE_SYNTHETIC),
            ],
        );
        write(
            &root.join("-work-a/s1/subagents/agent-1.jsonl"),
            &[
                first,
                claude_line("msg_3", "req_3", "08T11:00:00", 5, 6, 7, 8),
            ],
        );
        let tally = claude(&root, &window(7, 0), "salt").json();
        assert_eq!(
            tally["days"],
            json!([{"day": DAY, "model": "claude-test", "input": 16, "output": 108, "cache_read": 1010, "cache_write": 62, "sessions": 1}])
        );
    }

    #[test]
    fn a_codex_session_counts_its_last_cumulative_total_once_on_the_days_it_grew() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("sessions");
        let lines = [
            json!({"timestamp": "2026-12-07T23:00:00.000Z", "type": "session_meta", "payload": {"id": "x", "cwd": "/work/b"}}),
            json!({"timestamp": "2026-12-07T23:00:01.000Z", "type": "turn_context", "payload": {"model": "gpt-test", "cwd": "/work/b"}}),
            token_count("07T23:30:00", [100, 40, 10, 5], [100, 40, 10, 5], None),
            token_count("08T01:00:00", [100, 40, 10, 5], [100, 40, 10, 5], None),
            json!({"timestamp": "2026-12-08T01:00:01.000Z", "type": "event_msg", "payload": {"type": "token_count", "info": null, "rate_limits": null}}),
            token_count(
                "08T02:00:00",
                [300, 140, 30, 7],
                [200, 100, 20, 2],
                Some(42.0),
            ),
        ];
        let plain: Vec<String> = lines.iter().map(Value::to_string).collect();
        write(&root.join("2026/12/07/rollout-a.jsonl"), &plain);
        let packed = ruzstd::encoding::compress_to_vec(
            plain.join("\n").as_bytes(),
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        let zst = root.join("2026/12/07/rollout-b.jsonl.zst");
        std::fs::write(&zst, packed).unwrap();
        let (tally, limits) = codex(&root, &window(7, 0), "salt");
        let rows = tally.json();
        assert_eq!(
            rows["days"],
            json!([
                {"day": "2026-12-07", "model": "gpt-test", "input": 110, "output": 20, "cache_read": 80, "cache_write": 10, "sessions": 2},
                {"day": DAY, "model": "gpt-test", "input": 196, "output": 40, "cache_read": 200, "cache_write": 4, "sessions": 2}
            ])
        );
        let sent: u64 = rows["days"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                ["input", "cache_read", "cache_write"]
                    .map(|k| r[k].as_u64().unwrap())
                    .iter()
                    .sum::<u64>()
            })
            .sum();
        assert_eq!(sent, 2 * 300);
        assert_eq!(
            json!(limits.unwrap().1),
            json!({"primary": {"used_percent": 42.0, "window_minutes": 10080}, "secondary": null})
        );
    }

    #[test]
    fn a_forked_codex_session_counts_its_own_turns_and_not_the_total_it_carried_in() {
        let rows = codex_rows(&[
            token_count("08T01:00:00", [1000, 0, 100, 0], [10, 0, 1, 0], None),
            token_count("08T02:00:00", [1020, 0, 102, 0], [20, 0, 2, 0], None),
        ]);
        assert_eq!(
            (&rows[0]["input"], &rows[0]["output"]),
            (&json!(30), &json!(3))
        );
    }

    #[test]
    fn a_codex_total_that_goes_down_still_counts_each_turn_after_it() {
        let rows = codex_rows(&[
            token_count("08T01:00:00", [1000, 0, 0, 0], [1000, 0, 0, 0], None),
            token_count("08T02:00:00", [500, 0, 0, 0], [500, 0, 0, 0], None),
            token_count("08T03:00:00", [600, 0, 0, 0], [100, 0, 0, 0], None),
        ]);
        assert_eq!(rows[0]["input"], 1600);
    }

    #[test]
    fn a_codex_count_splits_its_input_so_that_no_token_counts_twice() {
        let total = [6_741_473, 4_210_894, 67_298, 634_894];
        let rows = codex_rows(&[token_count("08T01:00:00", total, total, None)]);
        let sum: u64 = ["input", "output", "cache_read", "cache_write"]
            .map(|k| rows[0][k].as_u64().unwrap())
            .iter()
            .sum();
        assert_eq!(sum, 6_808_771);
    }

    #[test]
    fn only_the_codex_rate_limits_with_a_primary_window_are_reported() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("sessions");
        let limits = |at: &str, id: &str, primary: Value| {
            json!({"timestamp": format!("2026-12-08T{at}.000Z"), "type": "event_msg", "payload": {"type": "token_count", "info": null, "rate_limits": {"limit_id": id, "primary": primary, "secondary": null}}}).to_string()
        };
        write(
            &root.join("2026/12/08/rollout-x.jsonl"),
            &[
                limits("01:00:00", "codex", json!({"used_percent": 42.0})),
                limits("02:00:00", "premium", json!({"used_percent": 99.0})),
                limits("03:00:00", "codex", Value::Null),
            ],
        );
        let (_, kept) = codex(&root, &window(7, 0), "s");
        assert_eq!(
            json!(kept.unwrap().1),
            json!({"primary": {"used_percent": 42.0}, "secondary": null})
        );
    }

    #[test]
    fn a_project_is_an_opaque_id_under_the_installs_salt_and_no_path_of_it_shows() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("projects");
        let cwd = "/Users/someone/secret-project";
        let mut line: Value =
            serde_json::from_str(&claude_line("m", "r", "08T09:00:00", 1, 1, 1, 1)).unwrap();
        line["cwd"] = cwd.into();
        write(
            &root.join("-Users-someone-secret-project/s.jsonl"),
            &[line.to_string()],
        );
        let state = home.path().join("state");
        let salt = salt(&state).unwrap();
        assert_eq!(salt, super::salt(&state).unwrap());
        let shown = agents(&window(7, 0), &salt, &root, &home.path().join("none")).to_string();
        let id = project(&salt, cwd);
        assert!(shown.contains(&format!("\"project\":\"{id}\"")), "{shown}");
        assert!(
            !shown.contains("someone") && !shown.contains("secret"),
            "{shown}"
        );
        assert_eq!(id.len(), 12);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()), "{id}");
        assert_ne!(id, project("another salt", cwd));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(state.join(SALT))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn the_window_starts_at_local_midnight_and_skips_files_last_written_before_it() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("projects");
        write(
            &root.join("p/late.jsonl"),
            &[
                claude_line("m1", "r1", "01T23:30:00", 1, 0, 0, 0),
                claude_line("m2", "r2", "02T00:30:00", 2, 0, 0, 0),
            ],
        );
        let stale = root.join("p/stale.jsonl");
        write(
            &stale,
            &[claude_line("m3", "r3", "08T09:00:00", 4, 0, 0, 0)],
        );
        File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(at("2026-11-01T00:00:00Z"))
            .unwrap();
        let utc = claude(&root, &window(7, 0), "s").json();
        assert_eq!(
            utc["days"],
            json!([{"day": "2026-12-02", "model": "claude-test", "input": 2, "output": 0, "cache_read": 0, "cache_write": 0, "sessions": 1}])
        );
        let east = claude(&root, &window(7, 60), "s").json();
        assert_eq!(east["days"][0]["day"], "2026-12-02");
        assert_eq!(east["days"][0]["input"], 3);
        assert_eq!(
            claude(&root, &window(7, -60), "s").json()["days"],
            json!([])
        );
        assert_eq!(claude(&root, &window(1, 0), "s").json()["days"], json!([]));
    }

    #[test]
    fn a_plan_that_stopped_counts_the_steps_and_model_tokens_it_left() {
        let mut entry = Entry::new(&Call {
            agent_id: "mcp-claude-code-1".into(),
            tool: "gui_plan".into(),
            args: json!({"steps": []}),
        });
        let left = json!({"done": 1, "usage": {"m": {"calls": 2, "input_tokens": 40, "output_tokens": 2}}});
        let noted = json!({"done": 1, "trace": [{"note": "x; what it left: y"}], "usage": {"m": {"input_tokens": 40, "output_tokens": 2}}});
        for text in [
            format!("gui_plan: the run passed 2s and was stopped; what it left: {left}"),
            format!("gui_plan: the run passed 2s and was stopped; what it left: {noted}"),
            format!("gui_plan: step 2 said \"; what it left: \" and stopped; what it left: {left}"),
        ] {
            entry.finish(&Output::error(text.clone()), Duration::ZERO);
            assert_eq!(
                (entry.ok, entry.steps, entry.model_tokens),
                (false, Some(1), Some(42)),
                "{text}"
            );
        }
    }

    #[test]
    fn a_plan_resumed_at_a_step_counts_only_the_steps_it_ran() {
        let mut entry = Entry::new(&Call {
            agent_id: "mcp-claude-code-1".into(),
            tool: "gui_plan".into(),
            args: json!({"steps": [], "start": 3}),
        });
        for (done, steps) in [(5, 2), (0, 0)] {
            entry.finish(
                &Output::text(json!({"ok": true, "done": done}).to_string()),
                Duration::ZERO,
            );
            assert_eq!(entry.steps, Some(steps), "done {done}");
        }
    }

    #[test]
    fn a_plan_that_hands_a_step_back_counts_an_escalation_and_no_error() {
        let mut entry = Entry::new(&Call {
            agent_id: "mcp-claude-code-1".into(),
            tool: "gui_plan".into(),
            args: json!({"steps": []}),
        });
        for (reply, escalated) in [
            (
                json!({"ok": false, "done": 1, "escalate": {"step": 1, "reason": "x"}}),
                true,
            ),
            (json!({"ok": true, "done": 2}), false),
        ] {
            entry.finish(&Output::text(reply.to_string()), Duration::ZERO);
            assert_eq!(
                (entry.ok, entry.escalated),
                (true, Some(escalated)),
                "{reply}"
            );
        }
    }

    #[test]
    fn calls_that_make_the_salt_at_once_all_get_the_same_salt() {
        let dir = tempfile::tempdir().unwrap();
        let salts: HashSet<String> = std::thread::scope(|s| {
            let calls: Vec<_> = (0..8)
                .map(|_| s.spawn(|| salt(dir.path()).unwrap()))
                .collect();
            calls.into_iter().map(|c| c.join().unwrap()).collect()
        });
        assert_eq!(salts.len(), 1);
    }

    #[test]
    fn a_ledger_line_keeps_the_calls_shape_and_none_of_its_arguments_or_output() {
        let call = Call {
            agent_id: "mcp-claude-code-1a2b3c4d".into(),
            tool: "gui_plan".into(),
            args: json!({"flow": "login", "params": {"password": "hunter2"}}),
        };
        let mut entry = Entry::new(&call);
        let report = json!({"ok": true, "done": 3, "trace": ["typed hunter2"], "usage": {"m": {"calls": 2, "input_tokens": 100, "output_tokens": 20, "cached_tokens": 50}}});
        entry.finish(
            &Output::text(report.to_string()),
            Duration::from_millis(1500),
        );
        let line = serde_json::to_value(&entry).unwrap();
        let keys: Vec<&str> = line
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys.len(), 11, "{line}");
        assert_eq!(line["tool"], "gui_plan");
        assert_eq!(line["client"], "claude-code");
        assert_eq!(line["ms"], 1500);
        assert_eq!(line["ok"], true);
        assert_eq!(line["bytes"], report.to_string().len());
        assert_eq!(line["steps"], 3);
        assert_eq!(line["replay"], true);
        assert_eq!(line["escalated"], false);
        assert_eq!(line["model_tokens"], 120);
        assert!(!line.to_string().contains("hunter2"), "{line}");
        let mut click = Entry::new(&Call {
            agent_id: "mcp-http-0123456789abcdef".into(),
            tool: "desk_shot".into(),
            args: json!({"window": "Secret Doc"}),
        });
        let shot = Output {
            text: "{\"title\":\"Secret Doc\"}".into(),
            is_error: true,
            image_b64: Some("iVBOR".into()),
        };
        click.finish(&shot, Duration::ZERO);
        let line = serde_json::to_value(&click).unwrap();
        assert_eq!(
            line.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["at", "tool", "client", "ms", "ok", "bytes", "images"]
        );
        assert_eq!(line["client"], "http");
        assert_eq!(line["images"], 1);
        assert_eq!(line["ok"], false);
        assert!(!line.to_string().contains("Secret"), "{line}");
    }

    #[test]
    fn projects_past_the_top_twenty_by_tokens_sum_into_one_other_row() {
        let mut tally = Tally::default();
        let tokens = |n: u64| Tokens {
            input: n,
            output: n,
            ..Tokens::default()
        };
        for n in 1..=25u64 {
            tally.add(DAY.to_owned(), "m", format!("p{n:02}"), n, tokens(n));
        }
        tally.add(DAY.to_owned(), "m", "p01".to_owned(), 2, tokens(0));
        let projects = tally.json()["projects"].take();
        let rows = projects.as_array().unwrap();
        assert_eq!(rows.len(), TOP_PROJECTS + 1);
        assert_eq!(rows[0]["project"], "p25");
        assert_eq!(rows[TOP_PROJECTS - 1]["project"], "p06");
        assert_eq!(
            rows[TOP_PROJECTS],
            json!({"project": "other", "input": 15, "output": 15, "cache_read": 0, "cache_write": 0, "sessions": 5})
        );
    }

    #[test]
    fn a_client_is_the_mcp_client_name_without_its_nonce() {
        assert_eq!(client("mcp-claude-code-1a2b3c4d"), "claude-code");
        assert_eq!(client("mcp-codex-mcp-client-0badf00d"), "codex-mcp-client");
        assert_eq!(client("mcp-1a2b3c4d"), "mcp");
        assert_eq!(client("user"), "user");
        assert_eq!(client("box-agent-7"), "box");
    }

    #[test]
    fn the_ledger_moves_aside_past_its_cap_and_the_report_reads_both_files_within_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LEDGER);
        let now = unix(at("2026-12-08T12:00:00Z"));
        let line = |tool: &str, at: i64, ok: bool| {
            json!({"at": at, "tool": tool, "client": "claude-code", "ms": 10, "ok": ok, "bytes": 100, "images": 1}).to_string()
        };
        let mut old = vec![line("desk_click", now - 30 * DAY_SECS, true)];
        let filler = line("desk_click", now - 60, false);
        while old.iter().map(|l| l.len() + 1).sum::<usize>() as u64 <= LEDGER_CAP {
            old.push(filler.clone());
        }
        write(&path, &old);
        let mut plan = Entry::new(&Call {
            agent_id: "mcp-claude-code-1".into(),
            tool: "gui_plan".into(),
            args: json!({"steps": []}),
        });
        plan.at = now;
        plan.finish(
            &Output::text(
                json!({"done": 2, "usage": {"m": {"input_tokens": 7, "output_tokens": 3}}})
                    .to_string(),
            ),
            Duration::from_millis(5),
        );
        append(&path, &plan).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
        assert_eq!(
            std::fs::read_to_string(dir.path().join(LEDGER_OLD))
                .unwrap()
                .lines()
                .count(),
            old.len()
        );
        assert_eq!(tools(&dir.path().join("none"), &window(7, 0)).1, None);
        let (rows, since) = tools(dir.path(), &window(7, 0));
        assert_eq!(since, Some(now - 30 * DAY_SECS));
        let clicks = old.len() as u64 - 1;
        assert_eq!(
            rows,
            json!([
                {"tool": "desk_click", "client": "claude-code", "calls": clicks, "errors": clicks, "ms": clicks * 10, "bytes": clicks * 100, "images": clicks},
                {"tool": "gui_plan", "client": "claude-code", "calls": 1, "errors": 0, "ms": 5, "bytes": plan.bytes, "images": 0, "steps": 2, "replays": 0, "escalations": 0, "model_tokens": 10}
            ])
        );
    }

    #[tokio::test]
    async fn the_ledger_writes_each_entry_on_its_own_thread_into_a_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(dir.path().join("usage"), Some(dir.path().to_owned()));
        let call = Call {
            agent_id: "mcp-claude-code-1".into(),
            tool: "desk_windows".into(),
            args: json!({}),
        };
        ledger.add(Entry::new(&call));
        ledger.add(Entry::new(&call));
        let path = dir.path().join("usage").join(LEDGER);
        let read = || std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            crate::until(40, || read().lines().count() == 2).await,
            "{}",
            read()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    #[ignore = "a microbench: cargo test -p shuttle --release ledger_cost -- --ignored --nocapture"]
    fn ledger_cost() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(dir.path().join("usage"), None);
        let trace: Vec<Value> = (0..40)
            .map(|i| json!({"i": i, "op": "click", "ms": 120, "window": "A Window", "how": "ax"}))
            .collect();
        let report = json!({"ok": true, "done": 12, "trace": trace, "usage": {"m": {"input_tokens": 9000, "output_tokens": 300}}});
        let cases = [
            (
                "desk_click",
                json!({"x": 1, "y": 2}),
                Output::text("{\"ok\":true}"),
            ),
            (
                "gui_plan",
                json!({"flow": "x"}),
                Output::text(report.to_string()),
            ),
        ];
        for (tool, args, out) in cases {
            let call = Call {
                agent_id: "mcp-claude-code-1a2b3c4d".into(),
                tool: tool.into(),
                args,
            };
            let mut ns: Vec<u128> = (0..3000)
                .map(|_| {
                    let t = std::time::Instant::now();
                    let mut e = Entry::new(&call);
                    e.finish(&out, Duration::from_millis(3));
                    ledger.add(e);
                    let took = t.elapsed().as_nanos();
                    std::thread::sleep(Duration::from_micros(100));
                    took
                })
                .collect();
            ns.sort_unstable();
            eprintln!("{tool}: p50 {} ns, p99 {} ns", ns[1500], ns[2970]);
        }
    }

    #[test]
    fn without_a_home_the_report_reads_no_agent_logs() {
        let dir = tempfile::tempdir().unwrap();
        let out = report(&json!({}), dir.path(), None, at("2026-12-08T12:00:00Z")).unwrap();
        assert!(out.get("agents").is_none(), "{out}");
        assert_eq!(out["tools"], json!([]));
    }

    #[test]
    fn a_salt_that_cannot_be_kept_fails_without_naming_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("private-name");
        std::fs::write(&blocker, "").unwrap();
        let e = salt(&blocker.join("usage")).unwrap_err();
        assert!(!e.contains("private-name") && !e.contains('/'), "{e}");
        let taken = dir.path().join("private-dir");
        std::fs::create_dir_all(taken.join(SALT)).unwrap();
        let e = salt(&taken).unwrap_err();
        assert!(!e.contains("private-dir") && !e.contains('/'), "{e}");
    }

    #[test]
    fn days_and_the_offset_outside_their_range_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let now = at("2026-12-08T12:00:00Z");
        for args in [
            json!({"days": 0}),
            json!({"days": 31}),
            json!({"tz_offset_min": 900}),
            json!({"days": "7"}),
        ] {
            assert!(
                report(&args, dir.path(), Some(dir.path()), now).is_err(),
                "{args}"
            );
        }
    }

    #[test]
    fn a_date_round_trips_through_its_day_number() {
        for day in ["1970-01-01", "2000-02-29", "2026-12-08", "2100-03-01"] {
            let secs = epoch(&format!("{day}T00:00:00Z")).unwrap();
            assert_eq!(secs % DAY_SECS, 0);
            assert_eq!(date(secs / DAY_SECS), day);
        }
        assert_eq!(epoch("2026-12-08T10:09:17.540Z"), Some(1_796_724_557));
    }

    fn window(days: i64, offset_min: i64) -> Window {
        Window::new(days, offset_min, at("2026-12-08T12:00:00Z"))
    }

    fn at(ts: &str) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(epoch(ts).unwrap() as u64)
    }

    fn write(path: &Path, lines: &[String]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lines.join("\n") + "\n").unwrap();
    }

    fn claude_line(
        id: &str,
        request: &str,
        at: &str,
        input: u64,
        output: u64,
        read: u64,
        made: u64,
    ) -> String {
        json!({
            "type": "assistant",
            "timestamp": format!("2026-12-{at}.000Z"),
            "requestId": request,
            "sessionId": "session-1",
            "cwd": "/work/a",
            "message": {"id": id, "model": "claude-test", "content": [{"type": "text", "text": "hello"}], "usage": {"input_tokens": input, "output_tokens": output, "cache_read_input_tokens": read, "cache_creation_input_tokens": made}}
        })
        .to_string()
    }

    fn codex_rows(lines: &[Value]) -> Value {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("sessions");
        let mut all = vec![json!({"timestamp": "2026-12-08T00:00:00.000Z", "type": "turn_context", "payload": {"model": "gpt-test", "cwd": "/w"}}).to_string()];
        all.extend(lines.iter().map(Value::to_string));
        write(&root.join("2026/12/08/rollout-x.jsonl"), &all);
        codex(&root, &window(7, 0), "s").0.json()["days"].take()
    }

    fn token_count(at: &str, total: [u64; 4], last: [u64; 4], used: Option<f64>) -> Value {
        let limits = used.map(|u| json!({"limit_id": "codex", "primary": {"used_percent": u, "window_minutes": 10080}, "secondary": null, "plan_type": "pro"}));
        let counts = |[input, cached, output, made]: [u64; 4]| json!({"input_tokens": input, "cached_input_tokens": cached, "cache_write_input_tokens": made, "output_tokens": output, "total_tokens": input + output});
        json!({
            "timestamp": format!("2026-12-{at}.000Z"),
            "type": "event_msg",
            "payload": {"type": "token_count", "info": {"total_token_usage": counts(total), "last_token_usage": counts(last)}, "rate_limits": limits}
        })
    }
}
