//! The desk calls of GUI plans and scripts on Android: windows and element trees from the UI server, input through the UI server and adb.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use desk_core::args::{
    ActArgs, AtArgs, ClickArgs, FindArgs, IdArgs, KeyArgs, LaunchArgs, ReadArgs, ShotArgs,
    SnapArgs, TypeArgs, WaitArgs, WindowArgs, parse,
};
use desk_core::shot::{crop_png, png_size};
use desk_core::text::{
    MAX_FOUND, NAME_CHARS, Named, READ_TAIL, cut_read, matches, ms, one_line, quote,
};
use desk_core::window::{self, Window};
use desk_core::wire::{CHOOSER_WINDOWS, OK, Output};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::adb::{Android, is_package};

const APPLICATION: i64 = 1;
const INPUT_METHOD: i64 = 2;
const PID_BASE: u32 = 1 << 22;
const FOCUS_WAIT: Duration = Duration::from_secs(5);
const FOCUS_POLL: Duration = Duration::from_millis(100);
const SWITCH_POLLS: u32 = 10;
const SCROLL_TRIES: u32 = 6;
const SCROLL_MS: u32 = 600;
const SCROLL_SETTLE: Duration = Duration::from_millis(400);
const MIN_SPAN: i32 = 8;
const MIN_SWIPE: i32 = 48;
const WAIT_MAX: Duration = Duration::from_secs(5);
const WAIT_POLL: Duration = Duration::from_millis(10);
const UNSETTLED: &str = "the device lists no window in front at this moment, as while a window opens or closes, so the input was refused: retry once the screen settles";
const FRONT_BY_PID: &str = "input on a device reaches only the front window, so send it with pid alone, which reaches the one of them in front";
const FRONT_BY_ITS_PID: &str = "input on a device reaches only the front window, so send it with the window's pid from desk windows alone, which reaches the one of them in front";
const STILL_LISTED: &str = "the window was sent the back key and is still listed 1 s later, while the device lists no window in front: read the window list before closing again";
const BACK_SENT: &str = "the window was sent the back key and left the window list";
const KEYBOARD_SENT: &str =
    "only the back key that hides the keyboard was sent, and the window left the window list";
const STILL_OPEN: &str = "the window was sent the back key and is still open in front 1 s later, so a popup may have taken the key, or the app keeps the window open on back: read the window list before closing again";

/// One element of a window as the desk and computer_state show it.
#[derive(Debug)]
pub(crate) struct Node {
    path: String,
    parent: i64,
    depth: usize,
    role: &'static str,
    name: String,
    description: String,
    value: Option<String>,
    states: Vec<&'static str>,
    bounds: [i32; 4],
    /// Whether any of the element is on the screen; a list keeps rows next to the shown ones.
    visible: bool,
    /// The part of the screen that every list or page scrolling the element shows, as `[x, y, w, h]`.
    scroller: Option<[i32; 4]>,
}

impl Node {
    /// The computer_state line of the element as `[i]`.
    pub(crate) fn line(&self, i: usize) -> String {
        let (x, y) = self.center();
        let mut line = format!("[{i}] {} {:?} at {x},{y}", self.role, self.name);
        for s in self.states.iter().filter(|s| **s != "showing") {
            let _ = write!(line, " {s}");
        }
        if let Some(v) = self.value.as_deref().filter(|v| !v.is_empty()) {
            let _ = write!(line, " value {v:?}");
        }
        line
    }

    pub(crate) fn center(&self) -> (i32, i32) {
        let [x, y, w, h] = self.bounds;
        (x + w / 2, y + h / 2)
    }

    /// Whether the name, description or value contains lowercase `q`, ignoring their case.
    pub(crate) fn mentions(&self, q: &str) -> bool {
        [self.name.as_str(), self.description.as_str()]
            .into_iter()
            .chain(self.value.as_deref())
            .any(|t| t.to_lowercase().contains(q))
    }

    /// The part of the element that shows: its bounds cut to its list and the screen; none when nothing shows.
    fn shown(&self, (screen_w, screen_h): (i32, i32)) -> Option<[i32; 4]> {
        let [x, y, w, h] = self.bounds;
        let (mut left, mut top) = (x.max(0), y.max(0));
        let (mut right, mut bottom) = ((x + w).min(screen_w), (y + h).min(screen_h));
        if let Some([sx, sy, sw, sh]) = self.scroller {
            (left, top) = (left.max(sx), top.max(sy));
            (right, bottom) = (right.min(sx + sw), bottom.min(sy + sh));
        }
        (right > left && bottom > top).then_some([left, top, right - left, bottom - top])
    }

    fn id(&self, app: &str) -> String {
        format!("{app}:{}:{}:{}", self.path, self.role, self.name)
    }

    fn json(&self, i: usize, app: &str) -> Value {
        let mut v = json!({"ref": i});
        v["id"] = self.id(app).into();
        v["parent"] = self.parent.into();
        v["depth"] = self.depth.into();
        v["role"] = self.role.into();
        v["name"] = self.name.as_str().into();
        v["states"] = self.states.as_slice().into();
        v["bounds"] = self.bounds.as_slice().into();
        if let Some(value) = &self.value {
            v["value"] = value.as_str().into();
        }
        if !self.description.is_empty() {
            v["description"] = self.description.as_str().into();
        }
        v
    }
}

impl Named for Node {
    fn name(&self) -> &str {
        &self.name
    }

    fn role(&self) -> &str {
        self.role
    }
}

/// An Android window the desk lists: an app's activity or dialog, titled `<title> - <package>`.
#[derive(Debug, Default)]
pub(crate) struct Frame {
    id: String,
    package: String,
    title: String,
    dialog: bool,
    system: bool,
    pid: u32,
    active: bool,
    guessed: bool,
    bounds: [i32; 4],
    covers: Vec<[i32; 4]>,
    screen: (i32, i32),
    keyboard: bool,
}

impl Frame {
    pub(crate) fn window(&self) -> &str {
        &self.id
    }

    pub(crate) fn screen(&self) -> (i32, i32) {
        self.screen
    }

    pub(crate) fn settled(&self) -> Result<(), String> {
        if self.guessed {
            Err(UNSETTLED.to_owned())
        } else {
            Ok(())
        }
    }

    /// Whether a window above this one covers screen point `(x, y)`.
    pub(crate) fn covered(&self, (x, y): (i32, i32)) -> bool {
        self.covers
            .iter()
            .any(|&[cx, cy, cw, ch]| (cx..cx + cw).contains(&x) && (cy..cy + ch).contains(&y))
    }

    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "title": self.title,
            "role": if self.dialog { "dialog" } else { "frame" },
            "pid": self.pid,
            "active": self.active,
        })
    }

    fn span(&self, x: i32, top: i32, bottom: i32) -> Option<(i32, i32)> {
        if !(0..self.screen.0).contains(&x) {
            return None;
        }
        let mut open = vec![(top.max(0), bottom.min(self.screen.1))];
        for &[cx, cy, cw, ch] in &self.covers {
            if (cx..cx + cw).contains(&x) {
                open = open
                    .into_iter()
                    .flat_map(|(a, b)| [(a, b.min(cy)), (a.max(cy + ch), b)])
                    .filter(|(a, b)| b > a)
                    .collect();
            }
        }
        open.into_iter()
            .filter(|(a, b)| b - a >= MIN_SPAN)
            .max_by_key(|(a, b)| b - a)
    }

    /// The part of element `n` a tap reaches: its shown part, less what a bar or keyboard covers at its middle column.
    fn reach(&self, n: &Node) -> Option<[i32; 4]> {
        let [x, y, w, h] = n.shown(self.screen).filter(|_| n.visible)?;
        let (top, bottom) = self.span(x + w / 2, y, y + h)?;
        Some([x, top, w, bottom - top])
    }

    /// Where a tap reaches element `n`: the middle of that part.
    fn tap_at(&self, n: &Node) -> Option<(i32, i32)> {
        let [x, y, w, h] = self.reach(n)?;
        Some((x + w / 2, y + h / 2))
    }

    fn swipe(&self, [sx, sy, sw, sh]: [i32; 4], target: i32) -> Option<(i32, i32, i32)> {
        let x = sx + sw / 2;
        let (top, bottom) = self
            .span(x, sy, sy + sh)
            .filter(|(top, bottom)| bottom - top >= MIN_SWIPE)?;
        let (low, high) = (top + (bottom - top) * 3 / 4, top + (bottom - top) / 4);
        Some(if target >= top + (bottom - top) / 2 {
            (x, low, high)
        } else {
            (x, high, low)
        })
    }
}

impl Window for Frame {
    fn title(&self) -> &str {
        &self.title
    }

    fn active(&self) -> bool {
        self.active
    }

    fn pid(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn focusable(&self) -> bool {
        true
    }
}

#[derive(Deserialize)]
struct WindowInfo {
    id: i64,
    #[serde(rename = "type")]
    kind: i64,
    title: String,
    package: String,
    active: bool,
    focused: bool,
    layer: i64,
    bounds: [i32; 4],
}

#[derive(Default)]
struct Raw<'a> {
    path: Cow<'a, str>,
    class: Cow<'a, str>,
    text: Cow<'a, str>,
    desc: Cow<'a, str>,
    hint: Cow<'a, str>,
    showing_hint: bool,
    clickable: bool,
    checkable: bool,
    checked: bool,
    editable: bool,
    password: bool,
    enabled: bool,
    focused: bool,
    selected: bool,
    scrollable: bool,
    visible: bool,
    rect: Rect,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

pub async fn run(android: &Android, verb: &str, args: Value) -> Result<Output, String> {
    if matches!(verb, "desk_key" | "desk_type" | "desk_click") && args.get("app").is_some() {
        return Err("a device names its window by window or pid, not app".to_owned());
    }
    let text = match verb {
        "desk_windows" => {
            Value::Array(frames(android).await?.iter().map(Frame::json).collect()).to_string()
        }
        "desk_wait" => {
            let a: WaitArgs = parse(args)?;
            wait_for(a.since, Duration::from_millis(a.timeout_ms), || async {
                Ok(Value::Array(
                    frames(android).await?.iter().map(Frame::json).collect(),
                ))
            })
            .await?
            .to_string()
        }
        "desk_snapshot" => snapshot(android, parse(args)?).await?,
        "desk_find" => find(android, parse(args)?).await?,
        "desk_read" => read(android, parse(args)?).await?,
        "desk_press" => press(android, &parse::<IdArgs>(args)?.id).await?,
        "desk_act" => {
            let a: ActArgs = parse(args)?;
            match a.action.as_str() {
                "click" | "action" | "select" | "focus" => press(android, &a.id).await?,
                other => {
                    return Err(format!(
                        "unknown action {other}; use click, action, select or focus"
                    ));
                }
            }
        }
        "desk_at" => at(android, parse(args)?).await?,
        "desk_key" => {
            let a: KeyArgs = parse(args)?;
            let times = a.times()?;
            let mut pin = None;
            for sent in 0..times {
                let partly = |e: String| match sent {
                    0 => e,
                    _ => format!(
                        "{sent} of {times} presses were sent, then this stopped the rest: {e}"
                    ),
                };
                pin = in_front(android, a.window.as_deref(), a.pid, pin)
                    .await
                    .map_err(partly)?;
                android.keys(&a.keys).await.map_err(partly)?;
            }
            OK.to_owned()
        }
        "desk_type" => {
            let a: TypeArgs = parse(args)?;
            if a.chooser {
                return Err(CHOOSER_WINDOWS.to_owned());
            }
            let pin = std::sync::Mutex::new(None);
            let (typed, protected) = android
                .type_text(&a.text, None, || async {
                    let pinned = pin.lock().ok().and_then(|p| *p);
                    let id = in_front(android, a.window.as_deref(), a.pid, pinned).await?;
                    if let Ok(mut p) = pin.lock() {
                        *p = id;
                    }
                    Ok(id)
                })
                .await?;
            let mut out = json!({"ok": true, "chars": a.text.chars().count(), "typed": typed});
            if protected {
                out["protected"] = true.into();
            }
            out.to_string()
        }
        "desk_click" => click(android, parse(args)?).await?,
        "desk_focus" => focus(android, parse(args)?).await?,
        "desk_close" => {
            let a: WindowArgs = parse(args)?;
            let frame = named(frames(android).await?, &a)?;
            if !frame.active {
                return Err(format!(
                    "{} is not in front, and back closes only the front window",
                    frame.title
                ));
            }
            let hidden = if frame.keyboard {
                hide_keyboard(android, &frame).await?
            } else {
                None
            };
            let stayed = match hidden {
                Some(stayed) => stayed,
                None => {
                    android.keys("back").await.map_err(|e| {
                        if frame.keyboard {
                            format!("{e}; a back key had hidden the keyboard before it")
                        } else {
                            e
                        }
                    })?;
                    still_open(android, &frame).await?
                }
            };
            let mut out = json!({"ok": true});
            out["title"] = frame.title.into();
            if let Some(note) = stayed {
                out["unverified"] = note.into();
            }
            out.to_string()
        }
        "desk_launch" => {
            let a = parse::<LaunchArgs>(args)?;
            if !a.args.is_empty() {
                return Err("a device launch takes no args".to_owned());
            }
            let mut out = json!({"ok": true});
            out["launched"] = android.launch(&a.app).await?.into();
            out.to_string()
        }
        "desk_screen" => {
            let (width, height) = screen(android).await?;
            json!({"width": width, "height": height}).to_string()
        }
        "desk_shot" => return shot(android, parse(args)?).await,
        other => return Err(format!("unknown desk tool {other}")),
    };
    Ok(Output::text(text))
}

/// The elements of a UI server dump that a tap reaches in `frame`, each with the bounds of that part.
pub(crate) fn elements(xml: &str, frame: &Frame) -> Vec<Node> {
    nodes(&Frame::default(), &raws(xml))
        .into_iter()
        .skip(1)
        .filter_map(|n| {
            Some(Node {
                bounds: frame.reach(&n)?,
                ..n
            })
        })
        .collect()
}

/// Whether a dump is of the window `front`; a dump without a window id, or a front frame without one, is not told apart.
pub(crate) fn same_window(xml: &str, front: &Frame) -> bool {
    front.window().is_empty()
        || attributes(xml)
            .find(|&(key, _)| key == "window")
            .is_none_or(|(_, w)| unescape(w) == front.window())
}

/// The front window with the system windows over it; with none listed, a bare frame of the screen.
pub(crate) async fn front(android: &Android) -> Result<Frame, String> {
    let frames = frames(android).await?;
    match frames.into_iter().find(|f| f.active) {
        Some(frame) => Ok(frame),
        None => Ok(Frame {
            screen: screen(android).await?,
            ..Frame::default()
        }),
    }
}

pub(crate) async fn screen(android: &Android) -> Result<(i32, i32), String> {
    Ok(turned(
        android.natural().await?,
        &window_list(android).await?,
    ))
}

/// The listed windows, the front one active; an activity switch lists none for a moment, which this waits out.
async fn frames(android: &Android) -> Result<Vec<Frame>, String> {
    let mut shown = Vec::new();
    for _ in 0..SWITCH_POLLS {
        shown = frames_now(android).await?;
        if !shown.is_empty() {
            break;
        }
        tokio::time::sleep(FOCUS_POLL).await;
    }
    Ok(shown)
}

async fn frames_now(android: &Android) -> Result<Vec<Frame>, String> {
    let natural = android.natural().await?;
    let list = window_list(android).await?;
    let screen = turned(natural, &list);
    Ok(frames_of(list, screen))
}

async fn window_list(android: &Android) -> Result<Vec<WindowInfo>, String> {
    serde_json::from_str(android.windows().await?.trim())
        .map_err(|e| format!("decode windows: {e}"))
}

fn turned((w, h): (i32, i32), list: &[WindowInfo]) -> (i32, i32) {
    let (right, bottom) = list.iter().fold((0, 0), |(r, b), win| {
        (r.max(win.bounds[2]), b.max(win.bounds[3]))
    });
    if (right > w || bottom > h) && right <= h && bottom <= w {
        (h, w)
    } else {
        (w, h)
    }
}

fn frames_of(list: Vec<WindowInfo>, screen: (i32, i32)) -> Vec<Frame> {
    let layers: Vec<(i64, [i32; 4])> = list.iter().map(|w| (w.layer, w.bounds)).collect();
    let keyboard = list.iter().any(|w| w.kind == INPUT_METHOD);
    let guessed = !list.iter().any(|w| w.active);
    let shown = listed(list);
    let alone = shown.len() == 1;
    shown
        .into_iter()
        .map(|w| {
            let covers = layers
                .iter()
                .filter(|(layer, _)| *layer > w.layer)
                .map(|&(_, [l, t, r, b])| [l, t, r - l, b - t])
                .collect();
            Frame {
                covers,
                keyboard,
                guessed,
                ..frame(w, alone, screen)
            }
        })
        .collect()
}

fn listed(list: Vec<WindowInfo>) -> Vec<WindowInfo> {
    let fronted = list.iter().any(|w| w.active);
    let mut shown: Vec<WindowInfo> = list
        .into_iter()
        .filter(|w| !w.package.is_empty() && (w.kind == APPLICATION || w.active))
        .collect();
    if !fronted && let Some(w) = shown.iter_mut().max_by_key(|w| (w.focused, w.layer)) {
        w.active = true;
    }
    shown
}

/// A window short of the screen is a dialog; alone, it is one only when inset on every side, unlike an activity in a transition.
fn frame(w: WindowInfo, alone: bool, screen: (i32, i32)) -> Frame {
    let [l, t, r, b] = w.bounds;
    let bounds = [l, t, r - l, b - t];
    let inset = l > 0 && t > 0 && r < screen.0 && b < screen.1;
    let full = fills(bounds, screen) || (alone && !inset);
    let title = if w.title.trim().is_empty() || w.title == w.package {
        w.package.clone()
    } else {
        format!("{} - {}", w.title.trim(), w.package)
    };
    Frame {
        id: w.id.to_string(),
        pid: package_pid(&w.package),
        package: w.package,
        title,
        dialog: !full,
        system: w.kind != APPLICATION,
        active: w.active,
        bounds,
        screen,
        ..Frame::default()
    }
}

fn fills([_, _, w, h]: [i32; 4], (sw, sh): (i32, i32)) -> bool {
    w >= sw && h >= sh * 9 / 10
}

/// A stable stand-in pid for an Android package, above Linux's pid range so it names no host process.
fn package_pid(package: &str) -> u32 {
    let hash = package.bytes().fold(2_166_136_261u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(16_777_619)
    });
    PID_BASE + hash % PID_BASE
}

async fn picked(
    android: &Android,
    id: Option<&str>,
    title: Option<&str>,
    pid: Option<u32>,
) -> Result<Frame, String> {
    let frames = frames(android).await?;
    match id {
        Some(id) => frames
            .into_iter()
            .find(|f| f.id == id)
            .ok_or_else(|| format!("no window {id}")),
        None => window::pick(frames, title, pid),
    }
}

/// The front window of package `app` with its nodes.
async fn app_tree(android: &Android, app: &str) -> Result<(Frame, Vec<Node>), String> {
    let frame = frames(android)
        .await?
        .into_iter()
        .filter(|f| f.package == app)
        .min_by_key(|f| !f.active)
        .ok_or_else(|| format!("no window of {app}"))?;
    let nodes = dumped(android, &frame).await?;
    Ok((frame, nodes))
}

async fn dumped(android: &Android, frame: &Frame) -> Result<Vec<Node>, String> {
    match dump(android, frame).await? {
        (nodes, true) => Ok(nodes),
        (_, false) => Err(format!(
            "no accessibility answer from window {:?}: it closed or its app is busy; take a new snapshot",
            frame.title
        )),
    }
}

async fn dump(android: &Android, frame: &Frame) -> Result<(Vec<Node>, bool), String> {
    let xml = android.tree(&frame.id).await?;
    let raws = raws(&xml);
    Ok((nodes(frame, &raws), !raws.is_empty()))
}

fn raws(xml: &str) -> Vec<Raw<'_>> {
    xml.split("<node ").skip(1).filter_map(raw).collect()
}

fn raw(node: &str) -> Option<Raw<'_>> {
    let mut r = Raw {
        enabled: true,
        visible: true,
        ..Raw::default()
    };
    let mut rect = None;
    for (key, value) in attributes(node) {
        let on = value == "true";
        match key {
            "path" => r.path = unescape(value),
            "class" => r.class = unescape(value),
            "text" => r.text = unescape(value),
            "content-desc" => r.desc = unescape(value),
            "hint" => r.hint = unescape(value),
            "showing-hint" => r.showing_hint = on,
            "clickable" | "long-clickable" => r.clickable |= on,
            "checkable" => r.checkable = on,
            "checked" => r.checked = on,
            "editable" => r.editable = on,
            "password" => r.password = on,
            "enabled" => r.enabled = value != "false",
            "focused" => r.focused = on,
            "selected" => r.selected = on,
            "scrollable" => r.scrollable = on,
            "visible" => r.visible = value != "false",
            "bounds" => rect = bounds(&unescape(value)),
            _ => {}
        }
    }
    Some(Raw { rect: rect?, ..r })
}

/// The `key="value"` pairs of a tag up to its first `>`, with the values still escaped.
fn attributes(tag: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut rest = tag.split_once('>').map_or(tag, |(head, _)| head);
    std::iter::from_fn(move || {
        let (key, after) = rest.split_once("=\"")?;
        let (value, next) = after.split_once('"')?;
        rest = next;
        Some((key.rsplit(' ').next().unwrap_or(key), value))
    })
}

fn unescape(value: &str) -> Cow<'_, str> {
    if !value.contains('&') {
        return Cow::Borrowed(value);
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';') else { break };
        let entity = &rest[1..end];
        let ch = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            _ => entity
                .strip_prefix('#')
                .and_then(|d| d.parse().ok())
                .and_then(char::from_u32),
        };
        if let Some(c) = ch {
            out.push(c);
            rest = &rest[end + 1..];
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// `[l,t][r,b]` of a dump node.
fn bounds(value: &str) -> Option<Rect> {
    let nums: Vec<i32> = value
        .split(|c: char| !c.is_ascii_digit() && c != '-')
        .filter(|s| !s.is_empty())
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let [left, top, right, bottom] = <[i32; 4]>::try_from(nums).ok()?;
    Some(Rect {
        left,
        top,
        right,
        bottom,
    })
}

/// The window, then each element that shows text or takes input; a toggle in a checkable row is the row.
fn nodes(frame: &Frame, raws: &[Raw<'_>]) -> Vec<Node> {
    let mut out = vec![Node {
        path: "w".to_owned(),
        parent: -1,
        depth: 0,
        role: if frame.dialog { "dialog" } else { "frame" },
        name: frame.title.clone(),
        description: String::new(),
        value: None,
        states: vec!["showing", "active"],
        bounds: frame.bounds,
        visible: true,
        scroller: None,
    }];
    let hidden = behind_drawers(raws);
    let mut listed: Vec<(usize, usize)> = Vec::new();
    for (i, r) in raws.iter().enumerate() {
        let interactive = r.clickable || r.checkable || r.editable;
        let own: &str = if r.editable || r.password {
            &r.hint
        } else {
            &r.text
        };
        if !interactive && r.text.is_empty() && r.desc.is_empty() {
            continue;
        }
        let up = listed
            .iter()
            .rev()
            .find(|(raw, _)| under(&r.path, &raws[*raw].path))
            .copied();
        if r.checkable && up.is_some_and(|(raw, _)| raws[raw].checkable) {
            continue;
        }
        let mut name: &str = if own.is_empty() { &r.desc } else { own };
        let mut description = String::new();
        if name.is_empty() && interactive {
            let mut labels = labels_of(raws, i);
            if let Some(first) = labels.next() {
                name = first;
                description = labels.next().unwrap_or_default().to_owned();
            }
        }
        let name = match up {
            Some((_, at)) if name.is_empty() && r.checkable => out[at].name.clone(),
            _ => one_line(name),
        };
        let behind = hidden.iter().any(|h| r.path == *h || under(&r.path, h));
        let mut states = vec!["showing"];
        if behind {
            states.push("covered");
        }
        if !r.enabled {
            states.push("disabled");
        }
        if r.checked {
            states.push("checked");
        }
        if r.focused {
            states.push("focused");
        }
        if r.selected {
            states.push("selected");
        }
        if r.password {
            states.push("protected");
        }
        let value = (r.editable && !r.password).then(|| {
            if r.showing_hint {
                String::new()
            } else {
                r.text.to_string()
            }
        });
        let (parent, depth) = up.map_or((0, 1), |(_, at)| (at as i64, out[at].depth + 1));
        listed.push((i, out.len()));
        out.push(Node {
            path: r.path.to_string(),
            parent,
            depth,
            role: role(r),
            name,
            description,
            value,
            states,
            bounds: xywh(r.rect),
            visible: r.visible && !behind,
            scroller: (!behind).then(|| viewport(raws, &r.path)).flatten(),
        });
    }
    out
}

fn viewport(raws: &[Raw<'_>], path: &str) -> Option<[i32; 4]> {
    raws.iter()
        .filter(|a| a.scrollable && under(path, &a.path))
        .map(|a| a.rect)
        .reduce(|a, b| Rect {
            left: a.left.max(b.left),
            top: a.top.max(b.top),
            right: a.right.min(b.right),
            bottom: a.bottom.min(b.bottom),
        })
        .map(|r| {
            xywh(Rect {
                right: r.right.max(r.left),
                bottom: r.bottom.max(r.top),
                ..r
            })
        })
}

fn behind_drawers<'a>(raws: &'a [Raw<'a>]) -> Vec<&'a str> {
    let mut out = Vec::new();
    for layout in raws.iter().filter(|r| r.class.ends_with("DrawerLayout")) {
        let width = layout.rect.right - layout.rect.left;
        let kids = || {
            raws.iter().filter(|r| {
                r.path
                    .strip_prefix(&*layout.path)
                    .and_then(|rest| rest.strip_prefix('.'))
                    .is_some_and(|rest| !rest.contains('.'))
            })
        };
        let open = |r: &Raw<'_>| r.visible && (1..width).contains(&(r.rect.right - r.rect.left));
        if kids().any(open) {
            out.extend(kids().filter(|r| !open(r)).map(|r| &*r.path));
        }
    }
    out
}

fn under(path: &str, ancestor: &str) -> bool {
    path.strip_prefix(ancestor)
        .is_some_and(|rest| rest.starts_with('.'))
}

fn xywh(r: Rect) -> [i32; 4] {
    [r.left, r.top, r.right - r.left, r.bottom - r.top]
}

/// The texts of the descendants of raw node `i` in screen-reader order: a row's title, then its summary.
fn labels_of<'r>(raws: &'r [Raw<'_>], i: usize) -> impl Iterator<Item = &'r str> {
    raws.iter()
        .filter(move |r| !r.password && under(&r.path, &raws[i].path))
        .map(|r| if r.text.is_empty() { &r.desc } else { &r.text })
        .map(Cow::as_ref)
        .filter(|t| !t.is_empty())
}

fn role(r: &Raw<'_>) -> &'static str {
    let class = r.class.rsplit('.').next().unwrap_or_default();
    match class {
        c if c.contains("Switch") => "switch",
        "CheckBox" | "CheckedTextView" => "checkbox",
        "ToggleButton" => "togglebutton",
        "RadioButton" => "radio",
        "Spinner" => "combobox",
        "SeekBar" | "RatingBar" => "slider",
        c if r.editable || c.contains("EditText") || c.contains("AutoCompleteTextView") => {
            "textbox"
        }
        "Button" | "ImageButton" => "button",
        _ if r.checkable => "checkbox",
        _ if r.clickable => "button",
        "ImageView" => "img",
        _ if r.scrollable => "list",
        _ => "text",
    }
}

async fn snapshot(android: &Android, a: SnapArgs) -> Result<String, String> {
    let started = Instant::now();
    let frame = picked(android, a.id.as_deref(), a.window.as_deref(), a.pid).await?;
    let (nodes, answered) = dump(android, &frame).await?;
    let mut out = json!({});
    out["window"] = frame.json();
    out["ms"] = ms(started.elapsed().as_micros());
    out["truncated"] = (!answered).into();
    if a.text {
        out["text"] = outline(&nodes, &frame.package, a.max_chars.unwrap_or(NAME_CHARS)).into();
    } else {
        out["nodes"] = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| n.json(i, &frame.package))
            .collect();
    }
    Ok(out.to_string())
}

fn outline(nodes: &[Node], app: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for n in nodes {
        let _ = write!(out, "{:indent$}- {}", "", n.role, indent = 2 * n.depth);
        if !n.name.is_empty() {
            let _ = write!(out, " \"{}\"", quote(&n.name, max_chars));
        }
        for s in ["disabled", "checked"] {
            if n.states.contains(&s) {
                let _ = write!(out, " [{s}]");
            }
        }
        let _ = write!(out, " [id={}]", n.id(app));
        if let Some(v) = n.value.as_deref().filter(|v| !v.is_empty()) {
            let _ = write!(out, ": \"{}\"", quote(v, max_chars));
        }
        out.push('\n');
    }
    out
}

async fn find(android: &Android, a: FindArgs) -> Result<String, String> {
    let frame = picked(android, None, a.window.as_deref(), a.pid).await?;
    let nodes = dumped(android, &frame).await?;
    let found: Vec<Value> = matches(&nodes, &a.name, a.role.as_deref())
        .into_iter()
        .take(MAX_FOUND)
        .map(|i| nodes[i].json(i, &frame.package))
        .collect();
    let mut out = json!({});
    out["window"] = frame.json();
    out["found"] = Value::Array(found);
    Ok(out.to_string())
}

/// The node of id `package:path:role:name` in the app's front window: at that path, else the first shown of that role and name.
async fn node(android: &Android, id: &str) -> Result<(Frame, Node), String> {
    let mut parts = id.splitn(4, ':');
    let (Some(app), Some(path), Some(role), Some(name)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(format!("bad element id {id}"));
    };
    let (frame, mut nodes) = app_tree(android, app).await?;
    let i = nodes
        .iter()
        .position(|n| n.path == path && n.role == role && n.name == name)
        .or_else(|| unique(&nodes, role, name))
        .ok_or_else(|| format!("element {id} is gone or not unique; read the window again"))?;
    Ok((frame, nodes.swap_remove(i)))
}

fn unique(nodes: &[Node], role: &str, name: &str) -> Option<usize> {
    let mut hits = (0..nodes.len()).filter(|&i| nodes[i].role == role && nodes[i].name == name);
    let first = hits.next()?;
    hits.next().is_none().then_some(first)
}

async fn read(android: &Android, a: ReadArgs) -> Result<String, String> {
    if a.tail && !a.text {
        return Err(READ_TAIL.to_owned());
    }
    let (frame, node) = node(android, &a.id).await?;
    Ok(read_out(node, &frame.package, a.text, a.tail).to_string())
}

fn read_out(mut node: Node, app: &str, text: bool, tail: bool) -> Value {
    node.parent = -1;
    let truncated = text && cut_read(&mut node.value, tail);
    let mut out = node.json(0, app);
    if truncated {
        out["truncated"] = true.into();
    }
    out
}

/// Taps an element, after scrolling its list until it shows.
async fn press(android: &Android, id: &str) -> Result<String, String> {
    let (mut frame, mut node) = node(android, id).await?;
    frame.settled()?;
    if node.states.contains(&"covered") {
        return Err(format!(
            "element {id} is behind an open drawer; close it first"
        ));
    }
    let mut sent = None;
    let stopped = |sent: Option<&str>, e: String| match sent {
        Some(what) => {
            format!("the list of element {id} was {what}, then this stopped the tap: {e}")
        }
        None => e,
    };
    let mut ask = true;
    for tries in 0..=SCROLL_TRIES {
        if let Some((x, y)) = frame.tap_at(&node) {
            android.tap((x, y)).await.map_err(|e| match sent {
                Some(what) => format!("{e}; the list of element {id} was {what} before it"),
                None => e,
            })?;
            return Ok(json!({"ok": true, "how": "click", "x": x, "y": y}).to_string());
        }
        let Some([sx, sy, sw, sh]) = node.scroller.filter(|_| tries < SCROLL_TRIES) else {
            break;
        };
        if ask {
            ask = false;
            if android.show(&frame.id, &node.path).await {
                sent = Some("asked to scroll it into view");
                let (refreshed, mut nodes) = app_tree(android, &frame.package)
                    .await
                    .map_err(|e| stopped(sent, e))?;
                refreshed.settled().map_err(|e| stopped(sent, e))?;
                frame = refreshed;
                if let Some(i) = unique(&nodes, node.role, &node.name) {
                    let next = nodes.swap_remove(i);
                    let moved = next.bounds != node.bounds || frame.tap_at(&next).is_some();
                    node = next;
                    if moved {
                        continue;
                    }
                }
            }
        }
        let (cx, from, to) = frame
            .swipe([sx, sy, sw, sh], node.bounds[1])
            .ok_or_else(|| {
                stopped(
                    sent,
                    format!("element {id} is off the screen, and its list is covered"),
                )
            })?;
        android
            .swipe((cx, from), (cx, to), SCROLL_MS)
            .await
            .map_err(|e| stopped(sent, e))?;
        sent = Some("scrolled");
        tokio::time::sleep(SCROLL_SETTLE).await;
        let (refreshed, mut nodes) = app_tree(android, &frame.package)
            .await
            .map_err(|e| stopped(sent, e))?;
        refreshed.settled().map_err(|e| stopped(sent, e))?;
        frame = refreshed;
        let i = unique(&nodes, node.role, &node.name).ok_or_else(|| {
            stopped(
                sent,
                format!("element {id} is gone or not unique after a scroll; read the window again"),
            )
        })?;
        node = nodes.swap_remove(i);
    }
    let why = if node.visible && node.shown(frame.screen).is_some() {
        "is covered by another window"
    } else {
        "is off the screen"
    };
    Err(stopped(sent, format!("element {id} {why}")))
}

/// The innermost element at a screen point, with its ancestors.
async fn at(android: &Android, a: AtArgs) -> Result<String, String> {
    let frame = picked(android, None, a.window.as_deref(), a.pid).await?;
    let nodes = dumped(android, &frame).await?;
    let open = !frame.covered((a.x, a.y));
    let inside = |n: &Node| {
        open && n
            .shown(frame.screen)
            .filter(|_| n.visible)
            .is_some_and(|[x, y, w, h]| a.x >= x && a.x < x + w && a.y >= y && a.y < y + h)
    };
    let Some((i, hit)) = nodes
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, n)| inside(n))
        .max_by_key(|(i, n)| (n.depth, *i))
    else {
        let mut out = json!({"found": null});
        out["window"] = frame.json();
        return Ok(out.to_string());
    };
    let mut path = Vec::new();
    let mut p = hit.parent;
    while p >= 0 {
        let n = &nodes[p as usize];
        let id = if p == 0 {
            Cow::Borrowed(frame.id.as_str())
        } else {
            Cow::Owned(n.id(&frame.package))
        };
        path.push(json!({"id": id, "role": n.role, "name": n.name}));
        p = n.parent;
    }
    let mut out = json!({});
    out["found"] = hit.json(i, &frame.package);
    out["path"] = Value::Array(path);
    out["pid"] = frame.pid.into();
    Ok(out.to_string())
}

async fn click(android: &Android, a: ClickArgs) -> Result<String, String> {
    if let Some(button) = a.button.as_deref().filter(|b| *b != "left") {
        return Err(format!("a tap on a device has no {button} button"));
    }
    if a.modifiers.as_ref().is_some_and(|m| !m.is_empty()) {
        return Err("a tap on a device takes no modifier keys".to_owned());
    }
    in_front(android, a.window.as_deref(), a.pid, None).await?;
    android
        .taps((a.x as i32, a.y as i32), a.count.unwrap_or(1))
        .await?;
    Ok(OK.to_owned())
}

async fn in_front(
    android: &Android,
    window: Option<&str>,
    pid: Option<u32>,
    pinned: Option<i64>,
) -> Result<Option<i64>, String> {
    if window.is_none() && pid.is_none() {
        return Ok(None);
    }
    front_id(frames(android).await?, window, pid, pinned)
}

fn front_id(
    frames: Vec<Frame>,
    window: Option<&str>,
    pid: Option<u32>,
    pinned: Option<i64>,
) -> Result<Option<i64>, String> {
    let frame = match pinned {
        Some(id) => frames
            .into_iter()
            .find(|f| f.id.parse() == Ok(id))
            .ok_or_else(|| {
                format!(
                    "the window {} the call began in is gone",
                    window.unwrap_or("of the process")
                )
            })?,
        None => match window {
            Some(want) => {
                let way_out = if pid.is_some() {
                    FRONT_BY_PID
                } else {
                    FRONT_BY_ITS_PID
                };
                window::pick_input(frames, want, pid, way_out)?
            }
            None => window::pick(frames, None, pid)?,
        },
    };
    frame.settled()?;
    if frame.active {
        Ok(frame.id.parse().ok())
    } else {
        Err(format!(
            "{} is not in front, and input on a device reaches only the front window",
            frame.title
        ))
    }
}

fn named(frames: Vec<Frame>, a: &WindowArgs) -> Result<Frame, String> {
    let frame = match a.id.as_deref() {
        Some(id) => window::pick_id(frames, id, &a.window, a.pid, |f| f.id.as_str()),
        None => window::pick_input(frames, &a.window, a.pid, window::BY_ID),
    }?;
    frame.settled()?;
    Ok(frame)
}

async fn hide_keyboard(android: &Android, frame: &Frame) -> Result<Option<Option<String>>, String> {
    android.keys("back").await?;
    let mut gone = None;
    for _ in 0..SWITCH_POLLS {
        tokio::time::sleep(FOCUS_POLL).await;
        let frames = frames_now(android).await.map_err(|e| {
            format!("{e}, after a back key to hide the keyboard, so no closing back was sent")
        })?;
        let Some(own) = frames.iter().find(|f| f.id == frame.id) else {
            match unverified(frames, frame, KEYBOARD_SENT) {
                None => return Ok(Some(None)),
                note => gone = note,
            }
            continue;
        };
        gone = None;
        if own.keyboard || own.guessed {
            continue;
        }
        if own.active {
            return Ok(None);
        }
        return Err(format!(
            "{} left the front after a back key to hide the keyboard, so no closing back was sent",
            frame.title
        ));
    }
    match gone {
        Some(note) => Ok(Some(Some(note))),
        None => Err(format!(
            "the keyboard stayed up after a back key, so {} was not closed",
            frame.title
        )),
    }
}

fn unverified(frames: Vec<Frame>, closing: &Frame, sent: &str) -> Option<String> {
    match frames.into_iter().find(|f| f.active && !f.guessed) {
        Some(f) if !f.system && (f.package != closing.package || fills(f.bounds, f.screen)) => None,
        Some(f) => Some(format!(
            "{sent}, but {:?} came to the front, not another app, so it may still be open: read the window list before closing again",
            f.title
        )),
        None => Some(format!(
            "{sent} with no window in front, so it may still be open: read the window list before closing again"
        )),
    }
}

async fn still_open(android: &Android, closing: &Frame) -> Result<Option<String>, String> {
    let (mut active, mut front, mut gone) = (true, None, None);
    for _ in 0..SWITCH_POLLS {
        tokio::time::sleep(FOCUS_POLL).await;
        let frames = frames_now(android)
            .await
            .map_err(|e| format!("{e}; the closing back key was sent before it"))?;
        let Some(own) = frames.iter().find(|f| f.id == closing.id) else {
            match unverified(frames, closing, BACK_SENT) {
                None => return Ok(None),
                note => gone = note,
            }
            continue;
        };
        (active, gone) = (own.active && !own.guessed, None);
        front = frames
            .into_iter()
            .find(|f| f.active && !f.guessed && f.id != closing.id);
    }
    if gone.is_some() {
        return Ok(gone);
    }
    Ok(Some(match (active, front) {
        (true, _) => STILL_OPEN.to_owned(),
        (false, Some(f)) => format!(
            "the window was sent the back key and is still open behind {:?}, which came to the front: read that window before closing again",
            f.title
        ),
        (false, None) => STILL_LISTED.to_owned(),
    }))
}

/// The window `window` names, which must be in front; a package name without a window starts its app.
async fn focus(android: &Android, a: WindowArgs) -> Result<String, String> {
    let frame = match named(frames(android).await?, &a) {
        Ok(f) => f,
        Err(e) if a.id.is_none() && is_package(&a.window) && e.starts_with("no window") => {
            android.launch(&a.window).await?;
            let end = Instant::now() + FOCUS_WAIT;
            loop {
                let frames = frames(android).await?;
                if let Some(f) = frames
                    .into_iter()
                    .find(|f| f.active && !f.guessed && f.title.ends_with(&a.window))
                {
                    break f;
                }
                if Instant::now() > end {
                    return Err(format!("no window of {} after its launch", a.window));
                }
                tokio::time::sleep(FOCUS_POLL).await;
            }
        }
        Err(e) => return Err(e),
    };
    if !frame.active {
        return Err(format!(
            "{} is not in front, and a device brings a window to the front only by launching its app",
            frame.title
        ));
    }
    let mut out = json!({"ok": true});
    out["title"] = frame.title.into();
    out["pid"] = frame.pid.into();
    Ok(out.to_string())
}

/// A PNG of a screen rectangle, the whole screen by default.
async fn shot(android: &Android, a: ShotArgs) -> Result<Output, String> {
    if a.window.is_some() {
        return Err(
            "a device shot takes no window: shoot the screen or a rectangle of it".to_owned(),
        );
    }
    let png = android.screenshot().await?;
    let (iw, ih) = png_size(&png).ok_or("the screenshot is not a PNG")?;
    let rect = [
        a.x.unwrap_or(0.0),
        a.y.unwrap_or(0.0),
        a.w.unwrap_or(f64::from(iw)),
        a.h.unwrap_or(f64::from(ih)),
    ];
    let (w, h, png) = if rect[0] <= 0.0
        && rect[1] <= 0.0
        && rect[0] + rect[2] >= f64::from(iw)
        && rect[1] + rect[3] >= f64::from(ih)
    {
        (iw, ih, png)
    } else {
        crop_png(&png, rect, 1.0, None)?
    };
    let out = json!({"ok": true, "width": w, "height": h});
    Ok(Output {
        text: out.to_string(),
        image_b64: Some(B64.encode(&png)),
        ..Output::default()
    })
}

/// Lists the windows until they differ from `since` or `limit` of wall time passes, list reads included, 5 s at most.
async fn wait_for<F, Fut>(since: Value, limit: Duration, mut read: F) -> Result<Value, String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    let started = tokio::time::Instant::now();
    let limit = limit.min(WAIT_MAX);
    let mut last = Duration::ZERO;
    loop {
        tokio::time::sleep(
            last.max(WAIT_POLL)
                .min(limit.saturating_sub(started.elapsed())),
        )
        .await;
        let at = tokio::time::Instant::now();
        let windows = read().await?;
        last = at.elapsed();
        let same = windows == since;
        if !same || started.elapsed() >= limit {
            let mut out = json!({"changed": !same});
            out["windows"] = windows;
            return Ok(out);
        }
    }
}

#[cfg(test)]
mod tests {
    use desk_core::text::READ_CHARS;

    use super::*;

    const REDROID: (i32, i32) = (720, 1280);
    const DUMP: &str = r#"<hierarchy><node text="" class="android.widget.FrameLayout" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0" bounds="[0,0][720,1280]" /><node text="" class="android.widget.LinearLayout" content-desc="" hint="" showing-hint="false" checkable="true" checked="true" clickable="true" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0" bounds="[0,300][720,400]" /><node text="Dark theme" class="android.widget.TextView" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.0" bounds="[40,320][400,380]" /><node text="" class="android.widget.Switch" content-desc="" hint="" showing-hint="false" checkable="true" checked="true" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.1" bounds="[600,320][680,380]" /><node text="Search…" class="android.widget.EditText" content-desc="" hint="Search…" showing-hint="true" checkable="false" checked="false" clickable="true" long-clickable="false" editable="true" password="false" enabled="false" focused="true" selected="false" scrollable="false" visible="true" path="0.1" bounds="[40,100][680,180]" /><node text="gone" class="android.widget.TextView" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="false" path="0.2" bounds="[0,0][0,0]" /></hierarchy>"#;
    const DISCARD_DUMP: &str = r#"<hierarchy window="475"><node text="" class="android.widget.FrameLayout" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0" bounds="[18,480][702,752]" /><node text="" class="android.widget.LinearLayout" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0" bounds="[50,512][670,720]" /><node text="" class="android.widget.FrameLayout" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.0" bounds="[50,512][670,720]" /><node text="" class="android.widget.FrameLayout" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.0.0" bounds="[50,512][670,720]" /><node text="" class="android.widget.FrameLayout" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.0.0.0" bounds="[50,512][670,720]" /><node text="" class="androidx.appcompat.widget.LinearLayoutCompat" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.0.0.0.0" bounds="[50,512][670,720]" /><node text="" class="android.widget.FrameLayout" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.0.0.0.0.0" bounds="[50,512][670,608]" /><node text="" class="android.widget.ScrollView" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.0.0.0.0.0.0" bounds="[50,512][670,591]" /><node text="" class="android.widget.LinearLayout" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.0.0.0.0.0.0.0" bounds="[50,512][670,591]" /><node text="" class="android.view.View" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.0.0.0.0.0.0.0.0" bounds="[50,512][670,548]" /><node text="Discard changes?" class="android.widget.TextView" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.0.0.0.0.0.0.0.1" bounds="[50,548][670,591]" /><node text="" class="android.widget.ScrollView" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="true" selected="false" scrollable="false" visible="true" path="0.0.0.0.0.0.1" bounds="[50,608][670,720]" /><node text="" class="android.widget.LinearLayout" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.0.0.0.0.1.0" bounds="[50,608][670,720]" /><node text="CANCEL" class="android.widget.Button" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="true" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.0.0.0.0.1.0.0" bounds="[328,616][482,712]" /><node text="DISCARD" class="android.widget.Button" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="true" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0.0.0.0.0.1.0.1" bounds="[482,616][646,712]" /></hierarchy>"#;

    #[test]
    fn a_text_read_keeps_its_head_or_with_tail_its_end_and_says_when_it_was_cut() {
        let field = |value: &str| Node {
            path: "0.1".into(),
            parent: 3,
            depth: 1,
            role: "textbox",
            name: String::new(),
            description: String::new(),
            value: Some(value.to_owned()),
            states: vec!["showing"],
            bounds: [0, 0, 10, 10],
            visible: true,
            scroller: None,
        };
        let long = format!("{}中🙂end", "a".repeat(READ_CHARS));
        let end = format!("{}中🙂end", "a".repeat(READ_CHARS - 5));
        let head = "a".repeat(READ_CHARS);
        for (value, text, tail, want, cut) in [
            (&long, true, true, &end, true),
            (&long, true, false, &head, true),
            (&long, false, false, &long, false),
            (&head, true, true, &head, false),
        ] {
            let out = read_out(field(value), "com.app", text, tail);
            assert!(out["value"] == want.as_str(), "{text} {tail}");
            assert_eq!(out.get("truncated").is_some(), cut, "{text} {tail}");
            assert_eq!(out["parent"], -1);
        }
    }

    #[test]
    fn input_by_a_page_title_goes_nowhere_while_only_a_dialog_of_its_app_is_listed() {
        let dialog = WindowInfo {
            id: 30,
            title: "Device name".into(),
            ..window([18, 435, 702, 797])
        };
        let frames = frames_of(vec![bar(18, 3, 1, [0, 0, 720, 48]), dialog], REDROID);
        assert_eq!(
            front_id(frames, Some("About phone - com.android.settings"), None, None),
            Err("no window titled \"About phone - com.android.settings\", so nothing was sent; \"Device name - com.android.settings\" of the same app is in front: name it to send there".to_owned())
        );
    }

    #[test]
    fn input_by_a_title_two_windows_share_names_the_pid_alone_as_the_way_out() {
        let twins = || {
            frames_of(
                vec![
                    window([0, 0, 720, 1280]),
                    WindowInfo {
                        id: 9,
                        active: false,
                        focused: false,
                        ..window([0, 0, 720, 1280])
                    },
                ],
                REDROID,
            )
        };
        let title = "Settings - com.android.settings";
        let refused = |ending: &str| {
            Err(format!(
                "2 windows match the title \"{title}\", so nothing was sent: {ending}"
            ))
        };
        let pid = package_pid("com.android.settings");
        assert_eq!(
            front_id(twins(), Some(title), None, None),
            refused(FRONT_BY_ITS_PID)
        );
        assert_eq!(
            front_id(twins(), Some(title), Some(pid), None),
            refused(FRONT_BY_PID)
        );
        assert_eq!(front_id(twins(), None, Some(pid), None), Ok(Some(7)));
    }

    #[test]
    fn focus_or_close_by_id_takes_that_one_of_two_same_titled_windows() {
        let twins = || {
            frames_of(
                vec![
                    window([0, 0, 720, 1280]),
                    WindowInfo {
                        id: 9,
                        active: false,
                        focused: false,
                        ..window([0, 0, 720, 1280])
                    },
                ],
                REDROID,
            )
        };
        let args = |id: Option<&str>| WindowArgs {
            window: "Settings - com.android.settings".into(),
            pid: None,
            id: id.map(str::to_owned),
        };
        assert_eq!(
            named(twins(), &args(Some("9"))).map(|f| f.id),
            Ok("9".to_owned())
        );
        assert_eq!(
            named(twins(), &args(Some("5"))).map(|f| f.id),
            Err("no window id \"5\" in the window list, so nothing was sent".to_owned())
        );
        assert_eq!(
            named(twins(), &args(None)).map(|f| f.id),
            Err("2 windows match the title \"Settings - com.android.settings\", so nothing was sent: pass the window's id from desk windows".to_owned())
        );
    }

    #[test]
    fn input_is_refused_while_the_window_list_marks_no_window_in_front() {
        let page = || WindowInfo {
            title: "About phone".into(),
            ..window([0, 0, 720, 1280])
        };
        let opening = || WindowInfo {
            active: false,
            focused: false,
            ..page()
        };
        let named = Some("About phone - com.android.settings");
        let settled = frames_of(vec![bar(18, 3, 1, [0, 0, 720, 48]), page()], REDROID);
        assert_eq!(front_id(settled, named, None, None), Ok(Some(7)));
        for pinned in [None, Some(7)] {
            let switching = frames_of(vec![bar(18, 3, 1, [0, 0, 720, 48]), opening()], REDROID);
            assert_eq!(
                front_id(switching, named, None, pinned),
                Err("the device lists no window in front at this moment, as while a window opens or closes, so the input was refused: retry once the screen settles".to_owned()),
                "{pinned:?}"
            );
        }
    }

    #[test]
    fn an_active_system_window_is_in_front_of_the_apps() {
        let app = |active| WindowInfo {
            active,
            ..window([0, 0, 720, 1280])
        };
        let shade = WindowInfo {
            id: 9,
            kind: 3,
            title: "Notification shade".into(),
            package: "com.android.systemui".into(),
            ..app(true)
        };
        let shown = listed(vec![app(false), shade]);
        assert_eq!(
            shown.iter().map(|w| (w.id, w.active)).collect::<Vec<_>>(),
            [(7, false), (9, true)]
        );
        let shown = listed(vec![app(false)]);
        assert!(
            shown[0].active,
            "without an active window the top app is in front"
        );
        let unread = WindowInfo {
            id: 8,
            package: String::new(),
            ..app(true)
        };
        let shown = listed(vec![app(false), unread]);
        assert_eq!(
            shown.iter().map(|w| (w.id, w.active)).collect::<Vec<_>>(),
            [(7, false)],
            "an active window with no readable root keeps the app behind it out of the front"
        );
    }

    #[test]
    fn a_tap_under_the_navigation_or_status_bar_does_not_reach_the_app() {
        let frames = frames_of(
            vec![
                bar(5, 3, 2, [0, 1184, 720, 1280]),
                bar(1, 3, 1, [0, 0, 720, 48]),
                window([0, 0, 720, 1280]),
            ],
            REDROID,
        );
        assert_eq!(frames.len(), 1);
        let settings = &frames[0];
        assert_eq!(settings.covers, [[0, 1184, 720, 96], [0, 0, 720, 48]]);
        assert_eq!(settings.span(360, 700, 826), Some((700, 826)));
        assert_eq!(
            settings.span(360, 1224, 1248),
            None,
            "the navigation bar takes the tap"
        );
        assert_eq!(
            settings.span(360, 10, 40),
            None,
            "the status bar takes the tap"
        );
        assert_eq!(settings.span(360, 1300, 1340), None);
        assert_eq!(settings.span(800, 700, 826), None);
        assert_eq!(
            settings.span(360, 1144, 1224),
            Some((1144, 1184)),
            "a button partly under the bar is tapped in its open part"
        );
        assert_eq!(
            settings.span(360, 600, 1280),
            Some((600, 1184)),
            "a list's swipe stays above the bar"
        );
        let ime = bar(9, 2, 3, [0, 700, 720, 1184]);
        let typing = frames_of(
            vec![
                ime,
                bar(5, 3, 2, [0, 1184, 720, 1280]),
                window([0, 0, 720, 1280]),
            ],
            REDROID,
        );
        assert_eq!(
            typing[0].span(360, 760, 820),
            None,
            "the keyboard covers the field"
        );
        let closed = frames_of(
            vec![
                bar(5, 3, 2, [0, 1184, 720, 1280]),
                window([0, 0, 720, 1280]),
            ],
            REDROID,
        );
        assert_eq!(
            closed[0].span(360, 760, 820),
            Some((760, 820)),
            "a refreshed frame without the keyboard"
        );
    }

    #[test]
    fn the_screen_turns_only_when_the_windows_fit_it_turned() {
        assert_eq!(turned(REDROID, &[window([0, 0, 720, 1280])]), REDROID);
        assert_eq!(turned(REDROID, &[window([0, 0, 1280, 720])]), (1280, 720));
        assert_eq!(turned(REDROID, &[window([0, 0, 1400, 1280])]), REDROID);
        assert_eq!(turned(REDROID, &[]), REDROID);
    }

    #[test]
    fn a_dump_is_told_from_the_front_window_by_its_id() {
        let front = frames_of(vec![window([0, 0, 720, 1280])], REDROID).remove(0);
        assert_eq!(front.window(), "7");
        assert!(same_window(r#"<hierarchy window="7"><node />"#, &front));
        assert!(!same_window(r#"<hierarchy window="9"><node />"#, &front));
        assert!(same_window("<hierarchy><node />", &front));
        assert!(same_window(r#"<hierarchy window="9">"#, &Frame::default()));
    }

    #[test]
    fn a_saved_point_is_covered_once_the_keyboard_is_up() {
        let closed = frames_of(
            vec![
                bar(5, 3, 2, [0, 1184, 720, 1280]),
                window([0, 0, 720, 1280]),
            ],
            REDROID,
        );
        let typing = frames_of(
            vec![
                bar(9, 2, 3, [0, 700, 720, 1184]),
                bar(5, 3, 2, [0, 1184, 720, 1280]),
                window([0, 0, 720, 1280]),
            ],
            REDROID,
        );
        assert!(!closed[0].covered((360, 760)));
        assert!(typing[0].covered((360, 760)));
        assert!(typing[0].covered((360, 1200)));
        assert!(!typing[0].covered((360, 699)));
        assert!(!typing[0].covered((720, 760)));
    }

    #[test]
    fn another_app_window_above_covers_the_front_window() {
        let pip = WindowInfo {
            id: 8,
            title: "Video".into(),
            package: "com.example.video".into(),
            active: false,
            focused: false,
            layer: 5,
            ..window([400, 900, 700, 1180])
        };
        let frames = frames_of(vec![pip, window([0, 0, 720, 1280])], REDROID);
        let front = frames.iter().find(|f| f.active).unwrap();
        assert!(front.covered((500, 1000)));
        assert!(!front.covered((100, 1000)));
        assert!(
            !frames
                .iter()
                .find(|f| !f.active)
                .unwrap()
                .covered((500, 1000))
        );
    }

    #[test]
    fn a_list_swipe_runs_in_its_open_band_and_needs_room() {
        let phone = frames_of(
            vec![
                bar(5, 3, 2, [0, 1184, 720, 1280]),
                window([0, 0, 720, 1280]),
            ],
            REDROID,
        );
        assert_eq!(
            phone[0].swipe([0, 600, 720, 680], 1224),
            Some((360, 1038, 746))
        );
        assert_eq!(
            phone[0].swipe([0, 600, 720, 680], 610),
            Some((360, 746, 1038))
        );
        let typing = frames_of(
            vec![
                bar(9, 2, 3, [0, 0, 720, 1000]),
                bar(5, 3, 2, [0, 1008, 720, 1280]),
                window([0, 0, 720, 1280]),
            ],
            REDROID,
        );
        assert_eq!(typing[0].span(360, 600, 1280), Some((1000, 1008)));
        assert_eq!(
            typing[0].swipe([0, 600, 720, 680], 1224),
            None,
            "an 8 px band is no swipe"
        );
    }

    #[test]
    fn a_stale_element_matches_only_a_unique_role_and_name() {
        let nodes = nodes(&settings(), &raws(DUMP));
        assert_eq!(unique(&nodes, "textbox", "Search…"), Some(3));
        assert_eq!(unique(&nodes, "text", "Dark theme"), Some(2));
        assert_eq!(unique(&nodes, "button", "Search…"), None);
        let mut twice = nodes;
        twice.extend(super::nodes(&settings(), &raws(DUMP)));
        assert_eq!(unique(&twice, "text", "Dark theme"), None);
    }

    #[test]
    fn a_password_field_is_protected_and_holds_no_value() {
        let field = |password: &str| {
            format!(
                r#"<hierarchy><node text="hunter2" class="android.widget.EditText" content-desc="" hint="Password" showing-hint="false" checkable="false" checked="false" clickable="true" long-clickable="false" editable="true" password="{password}" enabled="true" focused="true" selected="false" scrollable="false" visible="true" path="0" bounds="[40,100][680,180]" /></hierarchy>"#
            )
        };
        let secret = field("true");
        let nodes = nodes(&settings(), &raws(&secret));
        assert_eq!(nodes[1].name, "Password");
        assert!(
            nodes[1].states.contains(&"protected"),
            "{:?}",
            nodes[1].states
        );
        assert_eq!(nodes[1].value, None);
        assert!(
            !nodes[1]
                .json(1, "com.android.settings")
                .to_string()
                .contains("hunter2")
        );
        let plain = field("false");
        let nodes = super::nodes(&settings(), &raws(&plain));
        assert!(!nodes[1].states.contains(&"protected"));
        assert_eq!(nodes[1].value.as_deref(), Some("hunter2"));
    }

    #[test]
    fn a_password_text_names_neither_its_row_nor_itself() {
        let row = |password: &str| {
            format!(
                r#"<hierarchy><node text="" class="android.widget.LinearLayout" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="true" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0" bounds="[0,100][720,200]" /><node text="hunter2" class="android.widget.EditText" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="true" password="{password}" enabled="true" focused="true" selected="false" scrollable="false" visible="true" path="0.0" bounds="[40,110][680,190]" /><node text="hunter2" class="android.widget.TextView" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="true" long-clickable="false" editable="false" password="{password}" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="1" bounds="[0,300][720,400]" /></hierarchy>"#
            )
        };
        let secret = row("true");
        let names: Vec<String> = nodes(&settings(), &raws(&secret))
            .into_iter()
            .map(|n| n.name)
            .collect();
        assert!(!names.iter().any(|n| n.contains("hunter2")), "{names:?}");
        let plain = row("false");
        let names: Vec<String> = nodes(&settings(), &raws(&plain))
            .into_iter()
            .map(|n| n.name)
            .collect();
        assert_eq!(names[1], "hunter2", "{names:?}");
        assert_eq!(names.last().map(String::as_str), Some("hunter2"));
    }

    #[test]
    fn a_window_is_titled_with_its_package() {
        let f = settings();
        assert_eq!(f.title, "Settings - com.android.settings");
        assert!(!f.dialog);
        assert!(f.pid >= PID_BASE);
        assert_eq!(f.pid, package_pid("com.android.settings"));
        assert!(frame(window([40, 400, 680, 900]), false, REDROID).dialog);
    }

    #[test]
    fn a_lone_window_inset_on_every_side_is_a_dialog() {
        let discard = r#"[{"id":465,"type":3,"layer":2,"title":"Navigation bar","package":"com.android.launcher3","active":false,"focused":false,"bounds":[0,1184,720,1280]},{"id":471,"type":3,"layer":1,"title":"","package":"com.android.systemui","active":false,"focused":false,"bounds":[0,0,720,48]},{"id":475,"type":1,"layer":0,"title":"","package":"com.android.contacts","active":true,"focused":true,"bounds":[18,480,702,752]}]"#;
        let frames = frames_of(serde_json::from_str(discard).unwrap(), REDROID);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].json()["role"], "dialog", "{:?}", frames[0]);
        let nodes = nodes(&frames[0], &raws(DISCARD_DUMP));
        assert_eq!(nodes[0].role, "dialog");
        let names: Vec<&str> = nodes.iter().map(|n| n.name.as_str()).collect();
        assert!(
            names.contains(&"CANCEL") && names.contains(&"DISCARD"),
            "{names:?}"
        );
        for list in [
            r#"[{"id":432,"type":3,"layer":2,"title":"Navigation bar","package":"com.android.launcher3","active":false,"focused":false,"bounds":[0,1184,720,1280]},{"id":434,"type":3,"layer":1,"title":"","package":"com.android.systemui","active":false,"focused":false,"bounds":[0,0,720,48]},{"id":438,"type":1,"layer":0,"title":"","package":"com.android.contacts","active":true,"focused":true,"bounds":[18,404,702,827]}]"#,
            r#"[{"id":5,"type":3,"layer":2,"title":"Navigation bar","package":"com.android.launcher3","active":false,"focused":false,"bounds":[0,1184,720,1280]},{"id":4,"type":3,"layer":1,"title":"","package":"com.android.systemui","active":false,"focused":false,"bounds":[0,0,720,48]},{"id":10,"type":1,"layer":0,"title":"Device name","package":"com.android.settings","active":true,"focused":true,"bounds":[18,435,702,797]}]"#,
            r#"[{"id":53,"type":3,"layer":3,"title":"Navigation bar","package":"com.android.launcher3","active":false,"focused":false,"bounds":[0,1184,720,1280]},{"id":50,"type":3,"layer":2,"title":"","package":"com.android.systemui","active":false,"focused":false,"bounds":[0,0,720,48]},{"id":51,"type":2,"layer":1,"title":"","package":"com.android.inputmethod.latin","active":false,"focused":false,"bounds":[0,658,720,1184]},{"id":102,"type":1,"layer":0,"title":"New folder","package":"com.android.documentsui","active":true,"focused":true,"bounds":[18,129,702,577]}]"#,
            r#"[{"id":53,"type":3,"layer":2,"title":"Navigation bar","package":"com.android.launcher3","active":false,"focused":false,"bounds":[0,1184,720,1280]},{"id":50,"type":3,"layer":1,"title":"","package":"com.android.systemui","active":false,"focused":false,"bounds":[0,0,720,48]},{"id":101,"type":1,"layer":0,"title":"Popup Window","package":"com.android.documentsui","active":true,"focused":true,"bounds":[320,144,712,720]}]"#,
        ] {
            let frames = frames_of(serde_json::from_str(list).unwrap(), REDROID);
            assert_eq!(frames.len(), 1, "{list}");
            assert_eq!(frames[0].json()["role"], "dialog", "{list}");
        }
    }

    #[test]
    fn a_lone_window_at_an_edge_of_the_screen_is_a_frame() {
        for bounds in [
            [0, 0, 720, 700],
            [0, 0, 600, 1100],
            [0, 300, 720, 1280],
            [0, 48, 720, 1184],
            [200, 0, 720, 1280],
            [0, 0, 520, 1280],
        ] {
            let frames = frames_of(
                vec![bar(18, 3, 1, [0, 0, 720, 48]), window(bounds)],
                REDROID,
            );
            assert_eq!(frames.len(), 1, "{bounds:?}");
            assert_eq!(frames[0].json()["role"], "frame", "{bounds:?}");
        }
        let system = r#"[{"id":430,"type":3,"layer":1,"title":"Navigation bar","package":"com.android.launcher3","active":false,"focused":false,"bounds":[0,1184,720,1280]},{"id":438,"type":3,"layer":0,"title":"","package":"com.android.systemui","active":true,"focused":true,"bounds":[0,274,720,909]}]"#;
        let frames = frames_of(serde_json::from_str(system).unwrap(), REDROID);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].json()["role"], "frame");
    }

    #[test]
    fn nodes_list_the_row_as_one_named_checkbox_and_a_field_by_its_hint() {
        let nodes = nodes(&settings(), &raws(DUMP));
        let shown: Vec<(&str, &str, i64, usize, Vec<&str>)> = nodes
            .iter()
            .map(|n| (n.role, n.name.as_str(), n.parent, n.depth, n.states.clone()))
            .collect();
        assert_eq!(
            shown,
            [
                (
                    "frame",
                    "Settings - com.android.settings",
                    -1,
                    0,
                    vec!["showing", "active"]
                ),
                ("checkbox", "Dark theme", 0, 1, vec!["showing", "checked"]),
                ("text", "Dark theme", 1, 2, vec!["showing"]),
                (
                    "textbox",
                    "Search…",
                    0,
                    1,
                    vec!["showing", "disabled", "focused"]
                ),
                ("text", "gone", 0, 1, vec!["showing"]),
            ]
        );
        assert!(nodes[1].visible && !nodes[4].visible);
        assert_eq!(nodes[3].value.as_deref(), Some(""));
        assert_eq!(nodes[1].center(), (360, 350));
        assert_eq!(
            nodes[1].json(1, "com.android.settings")["id"],
            "com.android.settings:0.0:checkbox:Dark theme",
            "an element id is its app, path, role and name"
        );
    }

    #[test]
    fn an_open_drawer_hides_the_layout_behind_it() {
        let drawer = |visible: bool, bounds: &str, item: &str| {
            format!(
                r#"<hierarchy><node text="" class="androidx.drawerlayout.widget.DrawerLayout" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0" bounds="[0,0][720,1280]" /><node text="" class="android.widget.FrameLayout" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="true" path="0.0" bounds="[0,0][720,1280]" />{}<node text="" class="com.google.android.material.navigation.NavigationView" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="false" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="false" visible="{visible}" path="0.1" bounds="{bounds}" />{}</hierarchy>"#,
                row("0.0.0", false, "[100,800][620,890]"),
                row("0.1.0", false, item),
            )
        };
        let names = |dump: &str| -> Vec<String> {
            elements(dump, &settings())
                .into_iter()
                .map(|n| n.name)
                .collect()
        };
        assert_eq!(
            names(&drawer(true, "[0,0][640,1280]", "[0,200][640,300]")),
            ["0.1.0"]
        );
        assert_eq!(
            names(&drawer(false, "[-640,0][0,1280]", "[-640,200][0,300]")),
            ["0.0.0"]
        );
        let open = drawer(true, "[0,0][640,1280]", "[0,200][640,300]");
        let all = nodes(&settings(), &raws(&open));
        let hidden = all.iter().find(|n| n.name == "0.0.0").unwrap();
        assert!(hidden.states.contains(&"covered") && hidden.scroller.is_none());
    }

    #[test]
    fn computer_state_lists_the_shown_elements() {
        let lines: Vec<String> = elements(DUMP, &settings())
            .iter()
            .enumerate()
            .map(|(i, e)| e.line(i))
            .collect();
        assert_eq!(
            lines,
            [
                "[0] checkbox \"Dark theme\" at 360,350 checked",
                "[1] text \"Dark theme\" at 220,350",
                "[2] textbox \"Search…\" at 360,140 disabled focused",
            ]
        );
        let shown = elements(DUMP, &settings());
        assert!(shown[0].mentions("dark") && !shown[0].mentions("search"));
    }

    #[test]
    fn a_tap_on_a_row_under_the_toolbar_lands_in_its_shown_part() {
        let frame = settings();
        let dump = list_dump();
        assert_eq!(
            tap_of(&frame, &dump, "0.0.0"),
            Some((360, 230)),
            "the raw centre y 180 is the toolbar's"
        );
        assert_eq!(
            tap_of(&frame, &dump, "0.0.1"),
            Some((360, 340)),
            "a row in full is tapped at its centre"
        );
        assert_eq!(
            tap_of(&frame, &dump, "0.0.2"),
            None,
            "a row clipped away is off the screen"
        );
    }

    #[test]
    fn computer_state_points_into_the_shown_part_and_drops_clipped_rows() {
        let lines: Vec<String> = elements(&list_dump(), &settings())
            .iter()
            .enumerate()
            .map(|(i, e)| e.line(i))
            .collect();
        assert_eq!(
            lines,
            [
                "[0] button \"0.0\" at 360,692",
                "[1] button \"0.0.0\" at 360,230",
                "[2] button \"0.0.1\" at 360,340",
            ]
        );
    }

    #[test]
    fn a_row_in_a_nested_list_is_cut_to_every_viewport() {
        let dump = format!(
            "<hierarchy>{}{}{}{}</hierarchy>",
            row("0.0", true, "[0,160][720,1000]"),
            row("0.0.0", true, "[0,900][720,1100]"),
            row("0.0.0.0", false, "[100,950][300,1050]"),
            row("0.0.0.1", false, "[100,1010][300,1090]"),
        );
        let frame = settings();
        assert_eq!(
            tap_of(&frame, &dump, "0.0.0.0"),
            Some((200, 975)),
            "the outer list ends above the row's lower half"
        );
        assert_eq!(
            tap_of(&frame, &dump, "0.0.0.1"),
            None,
            "a row below the outer viewport is off the screen"
        );
    }

    #[test]
    fn computer_state_points_above_the_navigation_bar_and_the_keyboard() {
        let dump = format!(
            "<hierarchy>{}{}{}{}</hierarchy>",
            row("0.0", true, "[0,160][720,1280]"),
            row("0.0.0", false, "[0,1134][720,1280]"),
            row("0.0.1", false, "[0,1190][720,1280]"),
            row("0.0.2", false, "[0,600][720,700]"),
        );
        let lines = |frames: Vec<Frame>| -> Vec<String> {
            elements(&dump, &frames[0])
                .iter()
                .enumerate()
                .map(|(i, e)| e.line(i))
                .collect()
        };
        let closed = lines(frames_of(
            vec![
                bar(5, 3, 2, [0, 1184, 720, 1280]),
                window([0, 0, 720, 1280]),
            ],
            REDROID,
        ));
        assert_eq!(
            closed,
            [
                "[0] button \"0.0\" at 360,672",
                "[1] button \"0.0.0\" at 360,1159",
                "[2] button \"0.0.2\" at 360,650",
            ],
            "a row cut by the navigation bar is tapped above it; one under it is gone"
        );
        let typing = lines(frames_of(
            vec![
                bar(9, 2, 3, [0, 640, 720, 1184]),
                bar(5, 3, 2, [0, 1184, 720, 1280]),
                window([0, 0, 720, 1280]),
            ],
            REDROID,
        ));
        assert_eq!(
            typing,
            [
                "[0] button \"0.0\" at 360,400",
                "[1] button \"0.0.2\" at 360,620",
            ],
            "the keyboard takes the lower rows and cuts the list's reach"
        );
    }

    #[test]
    fn a_row_without_a_list_is_cut_to_the_screen_only() {
        let dump = format!(
            "<hierarchy>{}{}</hierarchy>",
            row("0.0", false, "[0,1200][720,1360]"),
            row("0.1", false, "[0,1300][720,1400]"),
        );
        let frame = settings();
        assert_eq!(tap_of(&frame, &dump, "0.0"), Some((360, 1240)));
        assert_eq!(tap_of(&frame, &dump, "0.1"), None);
    }

    #[test]
    fn bounds_and_entities_parse() {
        assert_eq!(
            bounds("[1,2][3,4]"),
            Some(Rect {
                left: 1,
                top: 2,
                right: 3,
                bottom: 4
            })
        );
        assert_eq!(bounds("[1,2]"), None);
        assert_eq!(
            unescape("a&lt;b&gt;&quot;&#10;&#20320;&bogus"),
            "a<b>\"\n\u{4f60}&bogus"
        );
    }

    #[test]
    fn a_png_header_gives_its_size_and_crop_reads_rgb_and_rgba_alike() {
        let encode = |color, channels: usize| {
            let data: Vec<u8> = (0..3 * 2 * channels).map(|i| i as u8 + 1).collect();
            let mut out = Vec::new();
            let mut enc = png::Encoder::new(&mut out, 3, 2);
            enc.set_color(color);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(&data).unwrap();
            out
        };
        let rgba = encode(png::ColorType::Rgba, 4);
        let rgb = encode(png::ColorType::Rgb, 3);
        assert_eq!(png_size(&rgba), Some((3, 2)));
        assert_eq!(png_size(&rgb), Some((3, 2)));
        assert_eq!(png_size(b"not a png at all, but long enough"), None);
        let pixels = |png: &[u8]| {
            let (_, _, cut) = crop_png(png, [0.0, 0.0, 3.0, 2.0], 1.0, None).unwrap();
            let mut dec = png::Decoder::new(std::io::Cursor::new(cut))
                .read_info()
                .unwrap();
            let mut buf = vec![0; dec.output_buffer_size().unwrap()];
            dec.next_frame(&mut buf).unwrap();
            buf
        };
        let from_rgba: Vec<u8> = (0..6)
            .flat_map(|i| [i * 4 + 1, i * 4 + 2, i * 4 + 3])
            .collect();
        assert_eq!(pixels(&rgba), from_rgba);
        assert_eq!(pixels(&rgb), (1..=18).collect::<Vec<u8>>());
    }

    #[tokio::test(start_paused = true)]
    async fn a_zero_timeout_reads_the_list_once_at_once() {
        let since = json!([{"title": "Settings"}]);
        let lists = std::cell::Cell::new(0);
        let started = tokio::time::Instant::now();
        let out = wait_for(since.clone(), Duration::ZERO, || {
            lists.set(lists.get() + 1);
            let since = since.clone();
            async move { Ok(since) }
        })
        .await
        .unwrap();
        assert_eq!(out["changed"], false);
        assert_eq!(lists.get(), 1);
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn after_a_slow_first_read_the_last_read_starts_at_the_deadline() {
        let since = json!([{"title": "Settings"}]);
        let lists = std::cell::Cell::new(0);
        let started = tokio::time::Instant::now();
        let out = wait_for(since.clone(), Duration::from_millis(150), || {
            lists.set(lists.get() + 1);
            let slow = lists.get() == 1;
            let since = since.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(if slow { 100 } else { 1 })).await;
                Ok(since)
            }
        })
        .await
        .unwrap();
        assert_eq!(out["changed"], false);
        assert_eq!(lists.get(), 2);
        assert_eq!(started.elapsed(), Duration::from_millis(151));
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_whose_lists_take_a_millisecond_ends_at_its_timeout_in_wall_time() {
        let since = json!([{"title": "Settings"}]);
        let started = tokio::time::Instant::now();
        let out = wait_for(since.clone(), Duration::from_millis(480), || {
            let since = since.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(1)).await;
                Ok(since)
            }
        })
        .await
        .unwrap();
        let t = started.elapsed();
        assert_eq!(out["changed"], false);
        assert!(
            t >= Duration::from_millis(480) && t <= Duration::from_millis(491),
            "{t:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_cap_holds_for_a_longer_timeout() {
        let since = json!([]);
        let started = tokio::time::Instant::now();
        let out = wait_for(since.clone(), Duration::from_secs(60), || {
            let since = since.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(400)).await;
                Ok(since)
            }
        })
        .await
        .unwrap();
        let t = started.elapsed();
        assert_eq!(out["changed"], false);
        assert!(
            t >= WAIT_MAX && t < WAIT_MAX + Duration::from_millis(401),
            "{t:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_first_read_longer_than_the_timeout_is_the_only_read() {
        let since = json!([{"title": "Settings"}]);
        let lists = std::cell::Cell::new(0);
        let started = tokio::time::Instant::now();
        let out = wait_for(since.clone(), Duration::from_millis(150), || {
            lists.set(lists.get() + 1);
            let since = since.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                Ok(since)
            }
        })
        .await
        .unwrap();
        assert_eq!(out["changed"], false);
        assert_eq!(lists.get(), 1);
        assert_eq!(started.elapsed(), Duration::from_millis(310));
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_on_the_read_at_the_deadline_is_reported() {
        let since = json!([{"title": "Settings"}]);
        let after = json!([{"title": "Settings"}, {"title": "Wi-Fi"}]);
        let started = tokio::time::Instant::now();
        let out = wait_for(since.clone(), Duration::from_millis(150), || {
            let list = if started.elapsed() >= Duration::from_millis(150) {
                after.clone()
            } else {
                since.clone()
            };
            async move {
                tokio::time::sleep(Duration::from_millis(1)).await;
                Ok(list)
            }
        })
        .await
        .unwrap();
        assert_eq!(out["changed"], true);
        assert_eq!(out["windows"], after);
        assert_eq!(started.elapsed(), Duration::from_millis(151));
    }

    #[tokio::test]
    async fn a_launch_with_args_and_input_naming_an_app_are_refused_before_the_device() {
        let android = Android::new(crate::adb::Device {
            adb: "/nonexistent/adb".into(),
            serial: None,
            ui_jar: "/u.jar".into(),
            scrcpy_jar: "/s.jar".into(),
            su: None,
            key_vars: Vec::new(),
        });
        let launch = json!({"app": "com.android.settings", "args": ["https://example.test"]});
        let err = run(&android, "desk_launch", launch).await.unwrap_err();
        assert_eq!(err, "a device launch takes no args");
        for (verb, args) in [
            ("desk_key", json!({"keys": "enter", "app": "Settings"})),
            ("desk_type", json!({"text": "hi", "app": "Settings"})),
            ("desk_click", json!({"x": 10, "y": 20, "app": "Settings"})),
        ] {
            let err = run(&android, verb, args).await.unwrap_err();
            assert_eq!(
                err, "a device names its window by window or pid, not app",
                "{verb}"
            );
        }
    }

    fn window(bounds: [i32; 4]) -> WindowInfo {
        WindowInfo {
            id: 7,
            kind: APPLICATION,
            title: "Settings".into(),
            package: "com.android.settings".into(),
            active: true,
            focused: true,
            layer: 0,
            bounds,
        }
    }

    fn settings() -> Frame {
        frame(window([0, 0, 720, 1280]), false, REDROID)
    }

    fn bar(id: i64, kind: i64, layer: i64, bounds: [i32; 4]) -> WindowInfo {
        WindowInfo {
            id,
            kind,
            title: String::new(),
            package: "com.android.systemui".into(),
            active: false,
            focused: false,
            layer,
            bounds,
        }
    }

    fn row(path: &str, scrollable: bool, bounds: &str) -> String {
        format!(
            r#"<node text="{path}" class="android.widget.TextView" content-desc="" hint="" showing-hint="false" checkable="false" checked="false" clickable="true" long-clickable="false" editable="false" password="false" enabled="true" focused="false" selected="false" scrollable="{scrollable}" visible="true" path="{path}" bounds="{bounds}" />"#
        )
    }

    fn list_dump() -> String {
        format!(
            "<hierarchy>{}{}{}{}</hierarchy>",
            row("0.0", true, "[0,200][720,1184]"),
            row("0.0.0", false, "[0,100][720,260]"),
            row("0.0.1", false, "[0,260][720,420]"),
            row("0.0.2", false, "[0,1200][720,1360]"),
        )
    }

    fn tap_of(frame: &Frame, dump: &str, name: &str) -> Option<(i32, i32)> {
        let nodes = nodes(frame, &raws(dump));
        frame.tap_at(nodes.iter().find(|n| n.name == name).unwrap())
    }
}
