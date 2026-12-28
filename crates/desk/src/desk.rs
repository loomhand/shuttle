//! The desk calls: snapshots and element actions through the OS backend; input, windows, launch and capture through cua-driver.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use desk_core::args::{
    ActArgs, AtArgs, ClickArgs, DragArgs, FindArgs, Focus, IdArgs, KeyArgs, LaunchArgs, ReadArgs,
    ScrollArgs, ShotArgs, SnapArgs, StillArgs, TypeArgs, WaitArgs, WebArgs, WindowArgs, parse,
};
use desk_core::diff::{Baselines, SINCE_TEXT};
use desk_core::shot::{OFF_SCREEN, crop_png, rgb_png};
use desk_core::text::{MAX_FOUND, NAME_CHARS, READ_CHARS, READ_TAIL, cut_read, matches, ms, quote};
use desk_core::window::{self, TITLE_TIERS, title_matches};
use desk_core::wire::{CHOOSER_WINDOWS, OK, Output, into_password_field};
use serde_json::{Map, Value, json};

use crate::allow::{Allow, app_key, frame_of};
use crate::auto;
use crate::computer::{click_owner, launched_window, own_popup_front, window_pid};
use crate::driver::{
    CAPTURE_SESSION, DESKTOP_NEVER_READ, INPUT_TOOLS, Input, WINDOW_SESSION, background, desktop,
    image_of, text_of,
};
use crate::keys::{Os, hid_plus, key_names, keystroke, press_request, x_keysym};
use crate::lock;
use crate::model::{APP_LAYERS, Access, Act, Capture, Extras, Frame, Modal, Node};
use crate::press::{ACT_UNCONFIRMED, Press, cover_at, hit_centre, plan_press};
use crate::still::{Frame as StillFrame, Watch};
use crate::worker::{Cancel, Deferred, Worker};

pub const TURN_WAIT: Duration = Duration::from_secs(15);
/// The verbs a vision agent drives the screen with, which the Linux X11, macOS and Windows desks answer.
pub const COMPUTER_VERBS: [&str; 6] = [
    "desk_computer_state",
    "desk_computer_act",
    "desk_computer_end",
    "desk_computer_scale",
    "desk_look",
    "desk_title_at",
];
pub const ACTIONS: [&str; 10] = [
    "desk_press",
    "desk_act",
    "desk_key",
    "desk_type",
    "desk_click",
    "desk_scroll",
    "desk_drag",
    "desk_focus",
    "desk_close",
    "desk_launch",
];

pub(crate) const BACKGROUND_TARGET: &str =
    "background input needs its target window: pass window or pid";
pub(crate) const BACKGROUND_DESKTOP: &str = "background input: this window takes no pointer input without the foreground, and background input never brings a window to the front";
pub(crate) const BACKGROUND_NO_WINDOW: &str = "background input: no window under the point";
pub(crate) const BACKGROUND_ELEMENT: &str = "background input: the element's own window could not be found, and background input never clicks a window that covers it";
pub(crate) const BACKGROUND_TWINS: &str = "background input: the element's own window is ambiguous (same or no title, and no single frame match), and background input never guesses which window to click";
pub(crate) const BACKGROUND_UIA: &str = "background input: on Windows UI Automation focuses, selects or runs an element only by bringing its window to the front; click it in its window, or use input = \"foreground\"";
pub(crate) const BACKGROUND_TERMINAL: &str = "background input: Windows Terminal drops every key while another window is in front and its terminal holds no keyboard focus, and background input never brings a window to the front; bring it to the front, or use input = \"foreground\"";
pub(crate) const CALL_LIMIT: Duration = Duration::from_secs(3);
pub(crate) const RAISE_WAIT: Duration = Duration::from_millis(500);
pub(crate) const WAIT_POLL: Duration = Duration::from_millis(10);
pub(crate) const BUSY: &str = "desk busy: a previous action is still running";
pub(crate) const CLOSE_UNANSWERED: &str = "the app was sent the close and did not answer within 500 ms, so the window may still be closing, be asking to save, or not respond: read the window list before closing again";
pub(crate) const WINDOW_GONE: &str = "(0x80070578)";
#[cfg(target_os = "linux")]
pub(crate) const TYPER: Typer = crate::xtest::type_mapped;
#[cfg(not(target_os = "linux"))]
pub(crate) const TYPER: Typer = |_, _, _| Ok(false);
#[cfg(target_os = "linux")]
pub(crate) const HAND: Hand = crate::xtest::hand;
#[cfg(not(target_os = "linux"))]
pub(crate) const HAND: Hand = |_, _| Ok(false);
#[cfg(target_os = "linux")]
pub(crate) const GRAB_CHECK: GrabCheck = crate::xtest::check_grab;
#[cfg(not(target_os = "linux"))]
pub(crate) const GRAB_CHECK: GrabCheck = |_| Ok(());

const APP_INPUT: [&str; 5] = [
    "desk_key",
    "desk_type",
    "desk_click",
    "desk_scroll",
    "desk_drag",
];

const TREE_LIMIT: Duration = Duration::from_secs(10);
const WAIT_MAX: Duration = Duration::from_secs(5);
const WAIT_CHECK: Duration = Duration::from_millis(100);
const RETURN_SETTLE: Duration = Duration::from_millis(100);
const WHEEL_SETTLE: Duration = Duration::from_millis(250);
const ANSWER_WAIT: Duration = Duration::from_secs(2);

const FRAME_BORDER: f64 = 16.0;
const TITLE_BAR: f64 = 48.0;

const OTHER_DISPLAY: &str =
    "; name the window with `window` to capture a window on another display";
const OUTSIDE_WINDOW: &str = "the point is outside the window the call's pid or app picks, so nothing was sent: name the window the point is in, or leave pid and app out to reach the window under the point";
const NO_WINDOW_UNDER: &str =
    "no window under the point, and the app allowlist admits only windows";
const NAME_REFUSED: [&str; 2] = [
    "No installed macOS app found for name",
    "matches several installed macOS apps",
];
const NO_WINDOW_AT: &str = "no app window at the point; name one with window or pid";
const NO_WINDOWSERVER_CONNECTION: &str = "SLPSPostEventRecordTo returned 1002";
const WINDOW_NEVER_READ: &str = "window_never_read";
const NOT_ORDINARY: &str = "not an ordinary layer-0 window";
const RAISED_BEHIND: &str = "the window is one its app keeps on top of others, and its app did not come to the front, so nothing was sent";
const BEHIND_SENT: &str = "the window's app did not come to the front before the input, which may only have brought it there: confirm its effect by a read-back";
const RAISED_UNFOCUSED: &str = "the window is one its app keeps on top of others, and its app came to the front with the focus outside it, so nothing was sent: click a field in the window, then send the input with neither window nor pid";

const COVERED: &str = "covers the point, so the click went in the background to the window under it and did not move the pointer: confirm its effect by a read-back";
const LAUNCH_FLAGS: &str = "the app allowlist admits no launch argument that starts with - (or / on Windows), since a flag can make an allowed app start another program";
const ACT_CLICK_MISSED: &str = "a hit test at the element's center finds no part of it, as when it is hidden, off the screen or another element covers it, so nothing was clicked: press it with desk press";
const COVERED_NO_CLICK: &str = "another app's window covers the point and this window takes no click of its own, so nothing was clicked: bring the window to the front, then click again";
const COVER_UNCHECKED_NO_CLICK: &str = "the point could not be checked for another app's window and this window takes no click of its own, so nothing was clicked: bring the window to the front, then click again";
const COVER_UNKNOWN: &str = "the point could not be checked for another app's window on top, so the click went in the background to the window under it and did not move the pointer: confirm its effect by a read-back";
const ACTION_FROZE: &str = ". If it stopped answering right after an accessibility action (a press that answered how \"action\" or timed out, or an act with action), the GTK 3 app may be waiting in a modal dialog that action opened, and it answers no accessibility call until that dialog closes: close the dialog by a click at the point of its title-bar close button on a screenshot, since desk close and {close: true} cannot reach it while its app does not answer, and send the app no key or text: a key deadlocks it for good, and then only killing it and launching it again helps";
const ANOTHER_SPACE: &str = "accessibility does not reach it there, so a snapshot or an element action needs it on the current Space; background key, type, click, scroll and drag reach it by its title or pid";
const UNSEEN_SENT: &str = "the app may not repaint a window nobody sees, so the input may have taken effect even if a screenshot looks unchanged: do not send it again, and confirm its effect by a read-back you can trust or by asking the user";
const UNSEEN_TYPED: &str = "the app may not repaint a window nobody sees, so the text may be there even if a screenshot looks unchanged: do not type it again, and before you submit it with Return or Send, confirm that it is there by a read-back you can trust or by asking the user";

const SCREEN_COPY: &str = "this image is a copy of the screen where the window is, so a window that covers it can show in it";

const MASK_TRIES: usize = 3;
const FOCUS_THEN_FRONT: &str = "bring that window to the front with desk focus and its id from desk windows, then send the input with neither window nor pid";
const FOCUS_THEN_PID: &str = "bring that window to the front with desk focus and its id from desk windows, then send the input with pid alone";
const OUTSIDE_SHOT: &str = "the point is outside the named window's shot image, so nothing was sent: pass pixels of that window's shot, or leave window out to pass desk coordinates";
const RESIZED_SINCE_SHOT: &str = "the window's size in pixels changed since its last shot, as after a resize or a move to a display of another scale, so the point may now be on another part of it and nothing was sent: take its shot again and pass pixels of that shot";
const WINDOW_OFF_SCREEN: &str = "the window is partly or wholly off the screen, or on another display, so its screenshot could not be masked to the app allowlist; move it onto the screen";
const WINDOW_NOT_SHOWN: &str = "the window is not on the screen where the window list places it: it moved, or it is minimized or hidden, so its screenshot could not be masked to the app allowlist; take it again once the window shows";
const WINDOWS_MOVING: &str = "the windows kept changing while the screenshot was taken, so it could not be masked to the app allowlist; take it again";

const EFFECTS: [&str; 4] = ["confirmed", "unverifiable", "partial", "suspected_noop"];

const SCROLL_POINT: &str = "scroll needs both x and y, or neither";
const SCROLL_AMOUNT: u32 = 3;

const STILL_TIMEOUT: Duration = Duration::from_millis(600);
const STILL_MAX: Duration = Duration::from_secs(5);
const STILL_HOLD: Duration = Duration::from_millis(40);
const STILL_POLL: Duration = Duration::from_millis(10);
const STILL_EDGE: u32 = 320;

const RUN_CHARS: usize = 8;
const TYPE_SETTLE: Duration = Duration::from_millis(100);
const TYPE_POLL: Duration = Duration::from_millis(10);
const TYPE_TAIL: usize = 16;
const MAC_TYPE_DELAY_MS: u64 = 0;
const CHROMIUM_TYPE_DELAY_MS: u64 = 1;
const TERMINAL: &str = "terminal emulator";
const PROTOCOL_TAGS: [&str; 10] = [
    "text",
    "parameter",
    "invoke",
    "function_calls",
    "function_call",
    "tool_use",
    "tool_call",
    "antml:parameter",
    "antml:invoke",
    "antml:function_calls",
];

const CHOOSER_ELEMENTS: u32 = 3000;
const CHOOSER_FIELD: [&str; 1] = ["File name"];
const CHOOSER_BUTTONS: [&str; 2] = ["Save", "Open"];
const CHOOSER_FOREGROUND: &str = "chooser: true sets a file name with background input only, so nothing was sent: with foreground input, type the name into the focused field";
const CHOOSER_LINE: &str = "a file name holds no line break, so nothing was sent";
const CHOOSER_NO_FIELD: &str =
    "cua-driver lists no File name edit field in the window, so nothing was sent";
const CHOOSER_NO_BUTTON: &str =
    "cua-driver lists no Save or Open button in the window, so nothing was sent";
const CHOOSER_UNREAD: &str = "cua-driver set the File name field and did not read the same name back, so nothing more was sent: read the dialog before sending anything";

const FIELD_ROLES: [&str; 2] = ["textbox", "searchbox"];
const FOCUS_UNREAD: &str = "type refused, nothing was typed: the keyboard focus cannot be read in this window, so the text could go into another field than the one clicked; confirm the focused field in a screenshot, then call type again with focus: \"unverified\"";

const LOCKED_TOOLS: [&str; 2] = ["type_text", "press_key"];
const LOCKED_SCREEN: &str = "shuttle cannot reach the lock screen: [desk] locked_input reaches only the window that had the focus before the lock, never the lock screen's password field; unlock over Screen Sharing or at the machine";
const FOCUS_UNKNOWN: &str = "focus unverified: accessibility shows no focused text field in the app, so which field took the text is unknown: confirm it in a screenshot before you press Return or Send";

tokio::task_local! {
    static FOREGROUND: bool;
    static SENT: Cell<usize>;
    static EFFECT: RefCell<Option<Value>>;
    static SCALE: Cell<Option<f64>>;
    pub(crate) static HUMAN: bool;
    pub(crate) static HAND_TURN: RefCell<Weak<tokio::sync::OwnedMutexGuard<u64>>>;
}

pub(crate) type Turn = Arc<tokio::sync::OwnedMutexGuard<u64>>;
/// Types a line on the core keyboard, at a person's pace when asked; false leaves the line to the driver.
pub(crate) type Typer = fn(&str, bool, &AtomicBool) -> Result<bool, String>;
/// Sends a gesture at a person's pace; false when it pressed nothing and leaves the press to the driver.
pub(crate) type Hand = fn(Gesture, &AtomicBool) -> Result<bool, String>;
pub(crate) type GrabCheck = fn(Option<(i64, i64)>) -> Result<(), String>;

#[derive(Debug, PartialEq)]
pub(crate) enum Gesture {
    /// The pointer to a desktop point along a person's path, and the clicks to press there.
    Point((f64, f64), Option<Clicks>),
    /// Keysyms pressed in order and released in reverse.
    Keys(Vec<u32>),
}

#[derive(Debug, PartialEq)]
pub(crate) struct Clicks {
    pub(crate) button: u8,
    pub(crate) count: u32,
    /// Keysyms held during the clicks.
    pub(crate) modifiers: Vec<u32>,
}

/// The desk of one OS: `B` reads and acts on elements, `D` sends input.
pub struct Desk<B, D> {
    access: Worker<B>,
    driver: D,
    os: Os,
    acting: Arc<tokio::sync::Mutex<u64>>,
    turn_wait: Duration,
    reads: std::sync::Mutex<HashMap<(i64, i64), Read>>,
    shot_size: std::sync::Mutex<HashMap<(i64, i64), [f64; 2]>>,
    session: tokio::sync::Mutex<()>,
    allow: Allow,
    overlay: bool,
    background: bool,
    auto: bool,
    locked_input: bool,
    unseen: std::sync::Mutex<HashMap<(i64, i64), Unseen>>,
    clicked: std::sync::Mutex<Option<Clicked>>,
    plain_click: std::sync::Mutex<Option<(f64, f64)>>,
    webs: std::sync::Mutex<HashMap<u32, Held>>,
    bases: std::sync::Mutex<Baselines>,
    typer: Typer,
    hand: Hand,
    grab: GrabCheck,
    #[cfg(test)]
    skew: Arc<std::sync::atomic::AtomicU64>,
}

impl<B: Access + 'static, D: Input + Sync> Desk<B, D> {
    /// A desk whose backend `open` makes on its worker thread.
    pub fn new(open: fn() -> Result<B, String>, driver: D, os: Os) -> Self {
        Self {
            access: Worker::new(open),
            driver,
            os,
            acting: Arc::new(tokio::sync::Mutex::new(0)),
            turn_wait: TURN_WAIT,
            reads: std::sync::Mutex::new(HashMap::new()),
            shot_size: std::sync::Mutex::new(HashMap::new()),
            session: tokio::sync::Mutex::new(()),
            allow: Allow::default(),
            overlay: true,
            background: false,
            auto: false,
            locked_input: false,
            unseen: std::sync::Mutex::new(HashMap::new()),
            clicked: std::sync::Mutex::new(None),
            plain_click: std::sync::Mutex::new(None),
            webs: std::sync::Mutex::new(HashMap::new()),
            bases: std::sync::Mutex::new(Baselines::default()),
            typer: TYPER,
            hand: HAND,
            grab: GRAB_CHECK,
            #[cfg(test)]
            skew: Arc::default(),
        }
    }

    /// Limits the desk calls to windows of `apps`, matched by app name, executable or macOS bundle name, case-insensitive; empty allows every app.
    pub fn allow(mut self, apps: &[String]) -> Self {
        self.allow = Allow(apps.iter().map(|a| app_key(a)).collect());
        self
    }

    /// Whether the driver may show its cursor overlay, which a shot read by the backend must leave out; true unless the driver runs without it.
    pub fn overlay(mut self, shown: bool) -> Self {
        self.overlay = shown;
        self
    }

    /// Whether input goes to its target window without raising it or moving the pointer, refusing what cannot.
    pub fn background(mut self, on: bool) -> Self {
        self.background = on;
        self
    }

    pub fn turn(&self) -> Arc<tokio::sync::Mutex<u64>> {
        Arc::clone(&self.acting)
    }

    /// Whether a background action refused before any input runs once more in the foreground.
    pub fn auto(mut self, on: bool) -> Self {
        self.auto = on;
        self
    }

    /// Whether background keys and typing on macOS may reach their window while the screen is locked, unverified.
    pub fn locked_input(mut self, on: bool) -> Self {
        self.locked_input = on;
        self
    }

    /// Runs desk call `tool`, a `desk_<verb>`; actions run one at a time, until their backend calls end, reads alongside them.
    pub async fn run(&self, tool: &str, args: Value) -> Result<Output, String> {
        let human = match args.get("human") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("human: expected a boolean".to_owned()),
        };
        if !ACTIONS.contains(&tool) {
            return HUMAN.scope(human, self.run_one(tool, args)).await;
        }
        let run = EFFECT.scope(RefCell::new(None), async {
            let out = self.run_one(tool, args).await?;
            Ok(EFFECT.with(|seen| with_effect(out, seen.borrow_mut().take())))
        });
        HUMAN
            .scope(human, HAND_TURN.scope(RefCell::new(Weak::new()), run))
            .await
    }

    async fn run_one(&self, tool: &str, mut args: Value) -> Result<Output, String> {
        if APP_INPUT.contains(&tool) {
            self.app_target(&mut args).await?;
        }
        let turn = if ACTIONS.contains(&tool) {
            self.check_mode(&args)?;
            let mut turn = tokio::time::timeout(self.turn_wait, self.acting.clone().lock_owned())
                .await
                .map_err(|_| BUSY.to_owned())?;
            *turn += 1;
            if tool != "desk_type" {
                *lock(&self.clicked) = None;
                *lock(&self.plain_click) = None;
            }
            let turn = Arc::new(turn);
            hold_for_hand(&turn);
            Some(turn)
        } else {
            None
        };
        let foreground = self.auto && args["delivery_mode"] == "foreground";
        if !self.allow.is_open() {
            FOREGROUND
                .scope(foreground, self.admit(tool, &args))
                .await?;
        }
        let scale = Cell::new(None);
        if self.auto && !foreground && auto::VERBS.contains(&tool) {
            return SCALE
                .scope(scale, self.auto_run(tool, args, turn))
                .await
                .map_err(|e| at_lock(self.os, e));
        }
        let run = FOREGROUND.scope(foreground, self.dispatch(tool, args, turn));
        SCALE
            .scope(scale, run)
            .await
            .map_err(|e| at_lock(self.os, e))
    }

    pub fn release(&self, holder: &str) {
        lock(&self.bases).release(holder);
        let pids: Vec<u32> = lock(&self.webs).keys().copied().collect();
        for pid in pids.into_iter().filter(|&p| self.release_one(p, holder)) {
            self.access.post(move |b| drop(b.web(pid, false)));
        }
    }

    #[cfg(test)]
    fn with_typer(mut self, typer: Typer) -> Self {
        self.typer = typer;
        self
    }

    #[cfg(test)]
    fn with_hand(mut self, hand: Hand) -> Self {
        self.hand = hand;
        self
    }

    #[cfg(test)]
    fn with_grab(mut self, grab: GrabCheck) -> Self {
        self.grab = grab;
        self
    }

    /// Turns an input call's `app` into the `pid` of that app's window.
    async fn app_target(&self, args: &mut Value) -> Result<(), String> {
        let Some(app) = args.as_object_mut().and_then(|a| a.remove("app")) else {
            return Ok(());
        };
        let app = app.as_str().unwrap_or_default();
        if args["pid"].is_u64() {
            return Ok(());
        }
        let key = app_key(app);
        let listed = self.listed().await?;
        let names = |name: &Option<String>| name.as_deref().is_some_and(|a| app_key(a) == key);
        let pid = listed
            .iter()
            .find(|f| names(&f.app))
            .or_else(|| listed.iter().find(|f| names(&f.bundle)))
            .and_then(|f| f.pid)
            .ok_or_else(|| {
                format!("app {app:?} has no window to take the input, so nothing was sent")
            })?;
        args["pid"] = pid.into();
        Ok(())
    }

    fn check_mode(&self, args: &Value) -> Result<(), String> {
        let input = if self.background {
            "background"
        } else {
            "foreground"
        };
        match args["delivery_mode"].as_str() {
            Some(mode) if mode != input && !(self.auto && mode == "foreground") => Err(format!(
                "delivery_mode {mode:?} refused, nothing was sent: this desk sends input in the {input}, as the user's [desk] input setting says, and a call cannot change that"
            )),
            _ => Ok(()),
        }
    }

    async fn auto_run(
        &self,
        tool: &str,
        args: Value,
        turn: Option<Turn>,
    ) -> Result<Output, String> {
        let mut refused = None;
        let chooser = tool == "desk_type" && args["chooser"] == true;
        if !(tool == "desk_drag" && self.os == Os::Windows) {
            let tried = SENT.scope(Cell::new(0), async {
                let out = self.dispatch(tool, args.clone(), turn.clone()).await;
                (out, SENT.with(Cell::get))
            });
            match tried.await {
                (Err(e), 0) if !chooser && auto::pre_send(tool, self.os, &e) => refused = Some(e),
                (out, _) => return out,
            }
        }
        if !self.front_target(tool, &args).await?
            && let Some(e) = refused
        {
            return Err(e);
        }
        let out = FOREGROUND
            .scope(true, self.dispatch(tool, args, turn))
            .await?;
        Ok(with_effect(out, Some(json!({"input": "foreground"}))))
    }

    /// Brings the window of an auto action to the front before the foreground runs it; false when the action names none.
    async fn front_target(&self, tool: &str, args: &Value) -> Result<bool, String> {
        let (window, pid, id) = if let Some(id) = args["id"]
            .as_str()
            .filter(|_| tool == "desk_press" || tool == "desk_act")
        {
            let id = id.to_owned();
            self.access
                .run(CALL_LIMIT, (), move |b| {
                    let pid = b.pid_of(&id)?;
                    let root = b.ancestors(&id)?.into_iter().next().unwrap_or(id);
                    let frame = pid
                        .map(|p| b.frames_of(p))
                        .transpose()?
                        .and_then(|fs| fs.into_iter().find(|f| f.id == root));
                    Ok(match frame {
                        Some(f) => (Some(f.title), pid, Some(f.id)),
                        None => (None, pid, None),
                    })
                })
                .await?
        } else {
            let pid = args["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
            (args["window"].as_str().map(str::to_owned), pid, None)
        };
        if window.is_none() && pid.is_none() {
            return Ok(false);
        }
        if matches!(tool, "desk_key" | "desk_type")
            || (tool == "desk_scroll" && args["x"].is_null())
        {
            return Ok(true);
        }
        let Some(window) = window else {
            return Ok(!matches!(tool, "desk_press" | "desk_act"));
        };
        match self.focus(WindowArgs { window, pid, id }, None).await {
            Err(e) if e != RAISED_UNFOCUSED => Err(e),
            _ => Ok(true),
        }
    }

    async fn dispatch(
        &self,
        tool: &str,
        args: Value,
        turn: Option<Turn>,
    ) -> Result<Output, String> {
        if ACTIONS.contains(&tool) && !matches!(tool, "desk_key" | "desk_type") {
            let _ = self.check_grab(None).await;
        }
        let text = match tool {
            "desk_windows" => self.windows().await?,
            "desk_wait" => self.wait(parse(args)?).await?,
            "desk_snapshot" => self.snapshot(parse(args)?).await?,
            "desk_find" => self.find(parse(args)?).await?,
            "desk_read" => self.read(parse(args)?).await?,
            "desk_press" => self.press(parse::<IdArgs>(args)?.id, turn).await?,
            "desk_act" => self.act(parse(args)?, turn).await?,
            "desk_at" => self.at(parse(args)?).await?,
            "desk_key" => self.key(parse(args)?).await?,
            "desk_type" => self.type_text(parse(args)?, turn).await?,
            "desk_click" => self.click(parse(args)?, turn).await?,
            "desk_scroll" => self.scroll(parse(args)?).await?,
            "desk_drag" => self.drag(parse(args)?).await?,
            "desk_still" => self.still(parse(args)?).await?,
            "desk_focus" => self.focus(parse(args)?, Some(window::BY_ID)).await?,
            "desk_unanswered" => self.unanswered().await?,
            "desk_close" => self.close(parse(args)?, turn).await?,
            "desk_web" => self.web(parse(args)?).await?,
            "desk_launch" => {
                let a = parse::<LaunchArgs>(args)?;
                if a.args.is_empty()
                    && self.os != Os::Mac
                    && let Some(raised) = self.raise_running(&a.app).await?
                {
                    return Ok(Output::text(raised));
                }
                let mut req = json!({"name": launch_name(&a.app)});
                if !a.args.is_empty() {
                    if self.os != Os::Mac {
                        req["additional_arguments"] = a.args.into();
                    } else if a.args.iter().any(|s| s.starts_with('-')) {
                        req["creates_new_application_instance"] = true.into();
                        req["additional_arguments"] = a.args.into();
                    } else {
                        req["urls"] = a.args.into();
                    }
                }
                let retry = (self.os == Os::Mac).then(|| req.clone());
                let v = match (self.call("launch_app", req).await, retry) {
                    (Err(e), Some(mut req)) if NAME_REFUSED.iter().any(|m| e.contains(m)) => {
                        let app = a.app;
                        let named = self
                            .access
                            .run(CALL_LIMIT, (), move |b| b.bundle_name(&app))
                            .await?
                            .ok_or(e)?;
                        req["name"] = named.into();
                        self.call("launch_app", req).await?
                    }
                    (v, _) => v?,
                };
                let mut out = json!({"ok": true});
                out["launched"] = text_of(&v).into();
                if self.os == Os::Mac {
                    out["background"] = true.into();
                    if let Some(pid) = v["structuredContent"]["pid"].as_i64() {
                        out["pid"] = pid.into();
                    }
                }
                if self.os == Os::Linux {
                    let shown = launched_window(&v);
                    out["scoped"] = adopt(v).await.into();
                    if let Some(w) = shown.filter(|_| !self.bg())
                        && let Value::String(launched) = &mut out["launched"]
                    {
                        launched.truncate(launched.trim_end_matches('.').len());
                        if let Err(e) = self.check_grab(Some(w)).await {
                            return Err(format!("{launched}; its window was not raised: {e}"));
                        }
                        match self.raise(Some(w)).await {
                            Ok(_) => launched.push_str("; brought its window to the front"),
                            Err(e) => {
                                let _ = write!(launched, "; its window was not raised: {e}");
                            }
                        }
                    }
                }
                out.to_string()
            }
            "desk_shot" => return self.shot(parse(args)?).await,
            "desk_screen" => {
                let mut v = self.call("get_desktop_state", display_only()).await?;
                let mut size = v["structuredContent"].take();
                if self.os == Os::Mac
                    && let Some(k) = size["scale_factor"].as_f64().filter(|k| *k > 0.0)
                {
                    for side in ["width", "height"] {
                        if let Some(n) = size[side].as_f64() {
                            size[side] = ((n * k).round() as i64).into();
                        }
                    }
                }
                size.to_string()
            }
            other => return Err(format!("unknown desk tool {other}")),
        };
        Ok(Output::text(text))
    }

    fn bg(&self) -> bool {
        self.background && !FOREGROUND.try_with(|f| *f).unwrap_or(false)
    }

    async fn call(&self, tool: &str, mut args: Value) -> Result<Value, String> {
        let window = args["session"] == WINDOW_SESSION;
        if self.os == Os::Mac && window && INPUT_TOOLS.contains(&tool) {
            args["post_action_wait"] = "none".into();
        }
        if self.os == Os::Linux && window && tool != "get_window_state" {
            lock(&self.reads).clear();
        }
        if INPUT_TOOLS.contains(&tool) {
            *lock(&self.plain_click) = None;
        }
        let human = match human_gesture(tool, &args).filter(|_| self.os == Os::Linux) {
            Some(g) => match &g.0 {
                Gesture::Point(at, Some(_)) => {
                    let at = *at;
                    self.driver.spaced(at, human_press(self.hand, g)).await?
                }
                _ => human_press(self.hand, g).await?,
            },
            None => None,
        };
        let out = match human {
            Some(out) => out,
            None => self.driver.call(tool, args).await.map_err(|e| {
                if window && e.contains(WINDOW_NEVER_READ) {
                    lock(&self.reads).clear();
                }
                let kept = match tool {
                    "get_window_state" | "list_windows" => {
                        e.find(tool).map_or(0, |at| at + tool.len())
                    }
                    _ => 0,
                };
                let (head, rest) = e.split_at(kept);
                let rest = rest
                    .replace("get_window_state", "desk snapshot")
                    .replace("list_windows", "desk windows");
                format!("{head}{rest}")
            })?,
        };
        if INPUT_TOOLS.contains(&tool) {
            let _ = SENT.try_with(|n| n.set(n.get() + 1));
            let _ = EFFECT.try_with(|seen| weakest(&mut seen.borrow_mut(), &out));
        }
        Ok(out)
    }

    async fn unanswered(&self) -> Result<String, String> {
        let allow = self.allow.clone();
        let front = self
            .access
            .run(CALL_LIMIT, (), move |b| {
                Ok(b.unanswered().filter(|f| allow.admits_frame(f)))
            })
            .await?;
        serde_json::to_string(&front).map_err(|e| format!("encode unanswered: {e}"))
    }

    async fn raise_running(&self, app: &str) -> Result<Option<String>, String> {
        let frames = self.listed().await?;
        let Some(w) = frames.iter().find(|f| {
            !f.shell
                && !f.title.trim().is_empty()
                && f.app.as_deref().is_some_and(|name| runs_app(name, app))
        }) else {
            return Ok(None);
        };
        let front = WindowArgs {
            window: w.title.clone(),
            pid: w.pid,
            id: Some(w.id.clone()),
        };
        if self.focus(front, Some(window::BY_ID)).await.is_err() {
            let Ok((f, _, _)) = self.pick_window(Some(&w.title), w.pid).await else {
                return Ok(None);
            };
            let (Ok(id), Some(pid)) = (f.id.parse::<i64>(), f.pid) else {
                return Ok(None);
            };
            self.check_grab(Some((pid.into(), id))).await?;
            if self.raise(Some((pid.into(), id))).await.is_err() {
                return Ok(None);
            }
        }
        let launched = format!("{app} is already running; brought its window to the front");
        let out = json!({"ok": true, "launched": launched, "running": true, "title": w.title, "pid": w.pid});
        Ok(Some(out.to_string()))
    }

    async fn windows(&self) -> Result<String, String> {
        let frames = self.listed().await?;
        serde_json::to_string(&frames).map_err(|e| format!("encode windows: {e}"))
    }

    async fn listed(&self) -> Result<Vec<Frame>, String> {
        let (allow, background) = (self.allow.clone(), self.bg());
        self.access
            .run(CALL_LIMIT, (), move |b| {
                let mut frames = shown(b, background)?;
                frames.retain(|f| allow.admits_frame(f));
                frames.sort_by_key(|f| !f.active);
                let modals = b.modals();
                let named = |f: &Frame, m: &Modal| f.pid == m.pid && f.title == m.title;
                let stray: Vec<&Modal> = modals
                    .iter()
                    .filter(|m| m.title.is_empty() || !frames.iter().any(|f| named(f, m)))
                    .collect();
                let shells = b.shells();
                for f in &mut frames {
                    f.shell = f.pid.is_some_and(|p| shells.contains(&p));
                    let own = modals.iter().find(|m| named(f, m));
                    let alert = |m: &&Modal| f.role == "alert" && f.pid == m.pid;
                    f.modal = own.and_then(|m| m.place.clone());
                    f.blocks = own
                        .or_else(|| stray.iter().copied().find(alert))
                        .map(|m| m.owner.clone());
                }
                Ok(frames)
            })
            .await
    }

    /// Waits until the window list differs from `since` or `timeout_ms` of wall time passes, list reads included.
    async fn wait(&self, a: WaitArgs) -> Result<String, String> {
        let limit = Duration::from_millis(a.timeout_ms).min(WAIT_MAX);
        let since = match a.since {
            Value::Array(ws) => Some(
                ws.into_iter()
                    .filter(|w| {
                        self.allow.admits(w["app"].as_str())
                            || self.allow.admits(w["bundle"].as_str())
                    })
                    .collect::<Value>(),
            ),
            _ => None,
        };
        let started = self.now();
        let mut last = Duration::ZERO;
        let _ended = Deferred(&self.access, B::end_hint);
        let mut hint = self.access.run(CALL_LIMIT, (), |b| Ok(b.hint())).await?;
        let mut checked = self.now();
        loop {
            tokio::time::sleep(WAIT_POLL.min(limit.saturating_sub(self.now() - started))).await;
            let now = self.access.run(CALL_LIMIT, (), |b| Ok(b.hint())).await?;
            let over = self.now() - started >= limit;
            let moved = now.is_some() && now != hint;
            let due = self.now() - checked >= last.max(now.map_or(Duration::ZERO, |_| WAIT_CHECK));
            if !over && !moved && !due {
                continue;
            }
            hint = now;
            let at = self.now();
            let frames = self.listed().await?;
            last = self.now() - at;
            checked = self.now();
            let windows =
                serde_json::to_value(&frames).map_err(|e| format!("encode windows: {e}"))?;
            let same = since.as_ref() == Some(&windows);
            if !same || self.now() - started >= limit {
                let mut out = json!({"changed": !same});
                out["windows"] = windows;
                return Ok(out.to_string());
            }
        }
    }

    #[cfg(not(test))]
    fn now(&self) -> Instant {
        Instant::now()
    }

    #[cfg(test)]
    fn now(&self) -> Instant {
        Instant::now() + Duration::from_millis(self.skew.load(std::sync::atomic::Ordering::Relaxed))
    }

    async fn admit(&self, tool: &str, args: &Value) -> Result<(), String> {
        let id = match tool {
            "desk_launch" => {
                let flagged = args["args"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|s| s.as_str().is_some_and(|s| self.flag(s))));
                if flagged {
                    return Err(LAUNCH_FLAGS.to_owned());
                }
                return self.allow.check(args["app"].as_str());
            }
            "desk_read" | "desk_press" | "desk_act" => {
                Some(args["id"].as_str().ok_or("no element id")?.to_owned())
            }
            "desk_key" | "desk_type" if !self.bg() => None,
            _ => return Ok(()),
        };
        let allow = self.allow.clone();
        self.access
            .run(CALL_LIMIT, (), move |b| match id {
                Some(id) => {
                    let pid = b.pid_of(&id)?;
                    check_process(b, &allow, pid)
                }
                None => allow.pick(b.frames()?, None, None).map(drop),
            })
            .await
    }

    async fn snapshot(&self, a: SnapArgs) -> Result<String, String> {
        if a.since && a.text {
            return Err(SINCE_TEXT.to_owned());
        }
        let started = Instant::now();
        let extras = Extras {
            values: true,
            bounds: a.bounds.unwrap_or(true),
            keys: a.keys,
            menus: a.menus,
            urls: a.urls && !a.text,
            ..Extras::default()
        };
        let (window, pid, id) = (a.window, a.pid, a.id);
        let (allow, background, os) = (self.allow.clone(), self.bg() && !self.auto, self.os);
        let (tree, found, rivals) = self
            .access
            .run(TREE_LIMIT, (), move |b| {
                b.evict();
                let listed = frames(b, pid, &allow)?;
                let (frame, rivals) = pick_id_or_title(
                    b,
                    &allow,
                    background,
                    listed,
                    id.as_deref(),
                    window.as_deref(),
                    pid,
                )?;
                let frame = live(frame, os)?;
                let found = started.elapsed().as_micros();
                Ok((b.tree(&frame, extras)?, found, rivals))
            })
            .await?;
        let mut phases = Map::new();
        phases.insert("frames".into(), ms(found));
        for (name, us) in &tree.phases {
            phases.insert((*name).into(), ms(*us));
        }
        let mut out = json!({
            "window": tree.frame,
            "ms": ms(started.elapsed().as_micros()),
            "truncated": tree.truncated,
        });
        out["phases"] = Value::Object(phases);
        if rivals > 1 {
            out["matches"] = rivals.into();
        }
        if a.text {
            out["text"] = outline(&tree.nodes, a.max_chars.unwrap_or(NAME_CHARS)).into();
        } else {
            let nodes = tree
                .nodes
                .into_iter()
                .enumerate()
                .map(|(i, n)| n.into_json(i));
            if a.since {
                return lock(&self.bases).answer(&a.holder, &tree.frame.id, &out, nodes.collect());
            }
            out["nodes"] = nodes.collect();
        }
        Ok(out.to_string())
    }

    async fn find(&self, a: FindArgs) -> Result<String, String> {
        let extras = Extras {
            values: true,
            bounds: true,
            menus: true,
            urls: a.urls,
            ..Extras::default()
        };
        let (window, pid, id) = (a.window, a.pid, a.id);
        let (allow, background, os) = (self.allow.clone(), self.bg() && !self.auto, self.os);
        let (mut tree, rivals) = self
            .access
            .run(TREE_LIMIT, (), move |b| {
                b.evict();
                let listed = frames(b, pid, &allow)?;
                let (frame, rivals) = pick_id_or_title(
                    b,
                    &allow,
                    background,
                    listed,
                    id.as_deref(),
                    window.as_deref(),
                    pid,
                )?;
                Ok((b.tree(&live(frame, os)?, extras)?, rivals))
            })
            .await?;
        let found: Vec<Value> = matches(&tree.nodes, &a.name, a.role.as_deref())
            .into_iter()
            .take(MAX_FOUND)
            .map(|i| std::mem::take(&mut tree.nodes[i]).into_json(i))
            .collect();
        let mut out = json!({"window": tree.frame});
        out["found"] = Value::Array(found);
        if rivals > 1 {
            out["matches"] = rivals.into();
        }
        Ok(out.to_string())
    }

    async fn read(&self, a: ReadArgs) -> Result<String, String> {
        if a.tail && !a.text {
            return Err(READ_TAIL.to_owned());
        }
        let extras = Extras {
            values: true,
            bounds: true,
            keys: true,
            urls: true,
            tail: a.tail,
            ..Extras::default()
        };
        let (text, tail) = (a.text, a.tail);
        let chars = if text { READ_CHARS + 1 } else { NAME_CHARS };
        let (mut node, (url, dom_id)) = self
            .access
            .run(CALL_LIMIT, (), move |b| {
                let node = b.node(&a.id, extras, chars)?;
                let web = if a.web {
                    b.web_of(&a.id)?
                } else {
                    (None, None)
                };
                Ok((node, web))
            })
            .await?;
        let truncated = text && (cut_read(&mut node.value, tail) | node.truncated);
        let mut out = node.into_json(0);
        if truncated {
            out["truncated"] = true.into();
        }
        if let Some(url) = url {
            out["url"] = url.into();
        }
        if let Some(dom_id) = dom_id {
            out["dom_id"] = dom_id.into();
        }
        Ok(out.to_string())
    }

    async fn web(&self, a: WebArgs) -> Result<String, String> {
        let held = lock(&self.webs).get(&a.pid).map(|h| h.was);
        let was = match (a.on, held) {
            (true, Some(was)) => was,
            (false, Some(was)) if !self.release_one(a.pid, &a.holder) => was,
            (on, held) => {
                let (allow, pid) = (self.allow.clone(), a.pid);
                let was = self
                    .access
                    .run(CALL_LIMIT, (), move |b| {
                        check_process(b, &allow, Some(pid))?;
                        b.web(pid, on)
                    })
                    .await?;
                held.unwrap_or(was)
            }
        };
        if a.on {
            let mut webs = lock(&self.webs);
            let h = webs
                .entry(a.pid)
                .and_modify(|h| h.was &= was)
                .or_insert_with(|| Held {
                    was,
                    holders: HashSet::new(),
                });
            h.holders.insert(a.holder);
        }
        Ok(json!({"ok": true, "was": was}).to_string())
    }

    fn release_one(&self, pid: u32, holder: &str) -> bool {
        let mut webs = lock(&self.webs);
        let Some(h) = webs.get_mut(&pid) else {
            return false;
        };
        h.holders.remove(holder);
        let last = h.holders.is_empty() && !h.was;
        if h.holders.is_empty() {
            webs.remove(&pid);
        }
        last
    }

    async fn press(&self, id: String, turn: Option<Turn>) -> Result<String, String> {
        let (os, background) = (self.os, self.bg());
        let pressed = id.clone();
        let planned = self
            .access
            .run(TREE_LIMIT, turn.clone(), move |b| {
                plan_press(b, &pressed, os, background)
            })
            .await;
        let press = match planned {
            Err(e) if e == ACT_UNCONFIRMED => {
                return Ok(json!({"ok": true, "how": "action", "unverified": e}).to_string());
            }
            planned => planned?,
        };
        match press {
            Press::Selected => Ok(json!({"ok": true, "how": "select"}).to_string()),
            Press::Acted(ok) => Ok(json!({"ok": ok, "how": "action"}).to_string()),
            Press::Click(x, y) => {
                let note = self.click_element(id, (x, y), turn).await?;
                let mut out = json!({"ok": true, "how": "click", "x": x, "y": y});
                if let Some(note) = note {
                    out["unverified"] = note.into();
                }
                Ok(out.to_string())
            }
        }
    }

    async fn act(&self, a: ActArgs, turn: Option<Turn>) -> Result<String, String> {
        let act = match a.action.as_str() {
            "focus" | "select" | "action" if self.bg() && self.os == Os::Windows => {
                return Err(BACKGROUND_UIA.to_owned());
            }
            "action" => Act::Action,
            "select" => Act::Select,
            "focus" => Act::Focus,
            "click" => {
                let id = a.id.clone();
                let (os, bg) = (self.os, self.bg());
                let (x, y) = self
                    .access
                    .run(CALL_LIMIT, turn.clone(), move |b| {
                        Ok(hit_centre(b, &id, os, bg)?.ok_or(ACT_CLICK_MISSED)?)
                    })
                    .await?;
                let note = self.click_element(a.id, (x, y), turn).await?;
                return Ok(ok_with(note));
            }
            other => {
                return Err(format!(
                    "unknown action {other}; use click, action, select or focus"
                ));
            }
        };
        let took = self
            .access
            .run(CALL_LIMIT, turn, move |b| b.act(&a.id, act))
            .await;
        match took {
            Err(e) if e == ACT_UNCONFIRMED => Ok(ok_with(Some(e))),
            took => Ok(json!({"ok": took?}).to_string()),
        }
    }

    async fn at(&self, mut a: AtArgs) -> Result<String, String> {
        let under = a.window.is_none() && a.pid.is_none();
        let mut number = None;
        if under {
            let scale = self.scale().await?;
            let point = (f64::from(a.x) / scale, f64::from(a.y) / scale);
            let top = self.top_at(point).await?.ok_or(NO_WINDOW_AT)?;
            a.window = top["title"].as_str().map(str::to_owned);
            a.pid = top["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
            number = top["window_id"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok());
        }
        let (allow, background, os) = (self.allow.clone(), self.bg() && !self.auto, self.os);
        let uia = under && os == Os::Windows;
        self.access
            .run(CALL_LIMIT, (), move |b| {
                b.evict();
                let mut frames = frames(b, a.pid, &allow)?;
                if a.window.as_deref() == Some("")
                    && !frames
                        .iter()
                        .any(|f| f.pid == a.pid && f.title.trim().is_empty())
                {
                    a.window = None;
                }
                let window = a.window.as_deref();
                if uia
                    && !frames.iter().any(|f| {
                        f.pid == a.pid
                            && window.is_none_or(|w| title_matches(TITLE_TIERS - 1, &f.title, w))
                    })
                    && let Some(p) = b.owner_at(a.x, a.y).ok().flatten()
                {
                    (a.window, a.pid) = (None, Some(p));
                    frames = self::frames(b, a.pid, &allow)?;
                }
                if under && !allow.is_open() {
                    check_process(b, &allow, a.pid)?;
                }
                if let Some(f) = number.and_then(|n| frames.iter().find(|f| f.number == Some(n))) {
                    a.window = Some(f.title.clone());
                }
                let kept = (!allow.is_open()).then(|| frames.clone());
                let window = a.window.as_deref();
                let held = under
                    .then(|| holding(b, &frames, window, a.pid, (a.x, a.y)))
                    .flatten();
                let (frame, rivals) = match held {
                    Some(held) => (held?, 1),
                    None => pick(b, &allow, background, frames, window, a.pid)?,
                };
                let frame = live(frame, os)?;
                let mut out = json!({"found": null, "window": &frame});
                if rivals > 1 {
                    out["matches"] = rivals.into();
                }
                let Some(hit) = b.at(&frame.id, a.x, a.y)? else {
                    return Ok(out.to_string());
                };
                let pid = b.pid_of(&hit)?;
                if let Some(frames) = &kept {
                    allow.check_frame(frame_of(frames, pid))?;
                }
                let covered = cover_at(b, &frame, a.x, a.y);
                let node = b.node(&hit, Extras::default(), 0)?;
                let path: Vec<Value> = b
                    .ancestors(&hit)?
                    .into_iter()
                    .filter_map(|id| {
                        let n = b.node(&id, Extras::default(), 0).ok()?;
                        Some(Value::from_iter([
                            ("id", Value::from(id)),
                            ("role", n.role.into()),
                            ("name", n.name.into()),
                        ]))
                    })
                    .collect();
                out["found"] = node.into_json(0);
                out["path"] = Value::Array(path);
                out["pid"] = pid.into();
                if let Some((title, pid)) = covered {
                    out["covered"] =
                        Value::from_iter([("title", Value::from(title)), ("pid", pid.into())]);
                }
                Ok(out.to_string())
            })
            .await
    }

    async fn close(&self, a: WindowArgs, turn: Option<Turn>) -> Result<String, String> {
        let (allow, background, os) = (self.allow.clone(), self.bg() && !self.auto, self.os);
        let window = match a.id.as_deref() {
            Some(id) if os == Os::Linux => {
                self.id_window(id, &a.window, a.pid).await?.id.parse().ok()
            }
            _ => None,
        };
        self.access
            .run(CALL_LIMIT, turn, move |b| {
                let listed = frames(b, a.pid, &allow)?;
                let frame = match a.id.as_deref() {
                    Some(id) => {
                        let f = window::pick_id(listed, id, &a.window, a.pid, |f| f.id.as_str())?;
                        allow.check_frame(Some(&f))?;
                        f
                    }
                    None => {
                        let (f, rivals) =
                            pick(b, &allow, background, listed, Some(&a.window), a.pid)?;
                        window::input_to(&f, &a.window, rivals, window::BY_ID)?;
                        f
                    }
                };
                let frame = live(
                    Frame {
                        number: window.or(frame.number),
                        ..frame
                    },
                    os,
                )?;
                let closed = b.close(&frame);
                let mut out =
                    Value::from_iter([("ok", Value::from(true)), ("title", frame.title.into())]);
                match closed {
                    Err(e) if e == CLOSE_UNANSWERED => out["unverified"] = e.into(),
                    closed => closed?,
                }
                Ok(out.to_string())
            })
            .await
    }

    async fn key(&self, a: KeyArgs) -> Result<String, String> {
        let times = a.times()?;
        let mut req = press_request(key_names(&a.keys, self.os)?);
        let to = self.target(a.window.as_deref(), a.pid).await?;
        if self.os == Os::Mac && to.is_none() {
            hid_plus(&mut req);
        }
        let raised = self.raised_window(a.window.as_deref(), a.pid).await?;
        let front = match raised {
            Some(w) if self.os == Os::Mac && times > 1 => self.raise_watched(w).await?,
            _ => {
                self.raise(raised).await?;
                None
            }
        };
        let mut note = None;
        let mut budget = ANSWER_WAIT;
        for left in (0..times).rev() {
            if left + 1 < times
                && let Some(w) = raised
                && let Some(Some(why)) = self.answered_move(w, front.as_deref(), &mut budget).await
            {
                return Err(format!(
                    "{} of {times} presses were sent, then {why}, so the rest were not sent",
                    times - left - 1
                ));
            }
            match self.send("press_key", req.clone(), to, &mut note).await {
                Err(e) if left == 0 && e.contains(WINDOW_GONE) => {
                    let gone = format!(
                        "the window closed while {} was sent, so it may have reached it: {e}",
                        a.keys
                    );
                    note = Some(match note.take() {
                        Some(n) => format!("{n}; {gone}"),
                        None => gone,
                    });
                }
                done => {
                    done.map_err(|e| match times - left - 1 {
                        0 => e,
                        sent => format!(
                            "{sent} of {times} presses were sent, then this stopped the rest: {e}"
                        ),
                    })?;
                }
            }
        }
        Ok(ok_with(note))
    }

    async fn type_text(&self, a: TypeArgs, turn: Option<Turn>) -> Result<String, String> {
        if a.chooser {
            return self.chooser_name(a).await;
        }
        let text = without_protocol_tail(&a.text);
        let to = self.target(a.window.as_deref(), a.pid).await?;
        let focus = match to {
            Some(to) if self.os == Os::Mac => Some(
                self.typing_focus(to, a.focus == Some(Focus::Unverified))
                    .await?,
            ),
            _ => None,
        };
        let raised = self.raised_window(a.window.as_deref(), a.pid).await?;
        let chromium = match to.and_then(|(pid, _)| u32::try_from(pid).ok()) {
            Some(pid) if self.os == Os::Mac => self
                .access
                .run(CALL_LIMIT, (), move |b| Ok(b.chromium(pid)))
                .await
                .unwrap_or(false),
            _ => false,
        };
        let mut note = None;
        let mut terminal = false;
        let split: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
        let (lines, ended) = (split.len(), split.last().is_some_and(|l| l.is_empty()));
        let watched = raised.filter(|_| lines > 2 || (lines == 2 && !ended));
        let mut front: Option<String> = None;
        let mut moved = None;
        let mut budget = ANSWER_WAIT;
        let mut blind = false;
        for (i, &line) in split.iter().enumerate() {
            let mut returned = false;
            let mut closed = false;
            let mut part = 0;
            let sent: Result<(), String> = async {
                let mut checked = false;
                if i >= 2
                    && !blind
                    && !split[i - 1].is_empty()
                    && let (Some(w), Some(f)) = (watched, &front)
                {
                    match self.answered_move(w, Some(f), &mut budget).await {
                        Some(Some(why)) => {
                            moved = Some(why);
                            return Err(String::new());
                        }
                        Some(None) => checked = self.os == Os::Mac,
                        None => blind = true,
                    }
                }
                if i == 0
                    && let Some(w) = watched
                {
                    front = self.raise_watched(w).await?;
                } else if !checked {
                    self.raise(raised).await?;
                }
                if i > 0 {
                    self.send("press_key", json!({"key": "return"}), to, &mut note)
                        .await
                        .inspect_err(|e| closed = e.contains(WINDOW_GONE))?;
                    returned = true;
                    if let (Some(w), Some(f), false) =
                        (watched, &front, blind || (i + 1 == lines && ended))
                    {
                        tokio::time::sleep(RETURN_SETTLE).await;
                        match self.answered_move(w, Some(f), &mut budget).await {
                            Some(why) => moved = why,
                            None => blind = true,
                        }
                        if moved.is_some() {
                            return Err(String::new());
                        }
                    }
                }
                if self.os == Os::Linux {
                    if line.is_empty()
                        || (to.is_none() && xtest(self.typer, line, turn.clone()).await?)
                    {
                        return Ok(());
                    }
                    for run in text_runs(line) {
                        terminal |= self
                            .send(
                                "type_text",
                                json!({"text": run, "literal": true}),
                                to,
                                &mut note,
                            )
                            .await?;
                        part += run.chars().count();
                    }
                    return Ok(());
                }
                let clicked_at = lock(&self.plain_click).take();
                if self.os == Os::Mac
                    && to.is_none()
                    && raised.is_none()
                    && lines == 1
                    && !line.is_empty()
                    && let Some(at) = clicked_at
                {
                    let line = line.to_owned();
                    let insert = self
                        .access
                        .run(CALL_LIMIT, turn.clone(), move |b| b.insert_text(&line, at));
                    if self.driver.admitted("type_text", insert).await? {
                        return Ok(());
                    }
                }
                if self.os == Os::Mac || to.is_none() {
                    if !line.is_empty() {
                        let mut req = json!({"text": line, "literal": true});
                        if chromium {
                            req["delay_ms"] = CHROMIUM_TYPE_DELAY_MS.into();
                        } else if self.os == Os::Mac
                            && !self.bg()
                            && line.chars().all(|c| c.len_utf16() == 1)
                        {
                            req["delay_ms"] = MAC_TYPE_DELAY_MS.into();
                        }
                        let mut said = None;
                        let tty = self.send("type_text", req, to, &mut said).await?;
                        terminal |= tty;
                        if tty
                            && i + 1 < lines
                            && let Some(n) = said.as_deref()
                        {
                            return Err(format!(
                                "the terminal did not confirm line {} of {lines}, so Return was not sent: {n}",
                                i + 1
                            ));
                        }
                        note = note.take().or(said);
                    }
                    return Ok(());
                }
                let mut run = None;
                for (at, c) in line.char_indices() {
                    let key = keystroke(c);
                    if key.is_none() && !matches!(c, '\t' | '\r') {
                        run.get_or_insert(at);
                        continue;
                    }
                    if let Some(from) = run.take() {
                        let req = json!({"text": &line[from..at], "literal": true});
                        self.send("type_text", req, to, &mut note).await?;
                        part += line[from..at].chars().count();
                    }
                    let (tool, req) = match key {
                        Some(key) => ("press_key", press_request(vec![key])),
                        None => (
                            "type_text",
                            json!({"text": &line[at..at + c.len_utf8()], "literal": true}),
                        ),
                    };
                    self.send(tool, req, to, &mut note).await?;
                    part += 1;
                }
                if let Some(from) = run {
                    let req = json!({"text": &line[from..], "literal": true});
                    self.send("type_text", req, to, &mut note).await?;
                }
                Ok(())
            }
            .await;
            sent.map_err(|e| {
                let n = line.chars().count();
                let typed = match (i, returned) {
                    (0, _) if part == 0 => return e,
                    (0, _) if lines > 1 => format!("{part} of the {n} characters of line 1"),
                    (0, _) => format!("{part} of the {n} characters"),
                    (_, true) => format!("{i} of {lines} lines and the Return after line {i}"),
                    _ => format!("{i} of {lines} lines"),
                };
                if let Some(why) = moved {
                    return format!("{typed} were typed, then {why}, so the rest were not sent");
                }
                let e = if returned && part > 0 {
                    format!("{part} of the {n} characters of the next line were typed, then {e}")
                } else if closed {
                    format!("the window closed while the Return after the last typed line was sent, so that Return may have reached it: {e}")
                } else {
                    e
                };
                format!("{typed} were typed, then this stopped the rest: {e}")
            })
            .map_err(|e| into_password_field(e, focus.as_ref().is_some_and(|f| f.2)))?;
        }
        let mut protected = self.os == Os::Linux && to.is_none() && self.typed(text).await;
        let mut out = json!({"ok": true, "chars": text.chars().count()});
        if let Some((focused, field, secret)) = focus {
            protected |= secret;
            out["focused"] = focused;
            if !field {
                note = Some(note.map_or_else(
                    || FOCUS_UNKNOWN.to_owned(),
                    |n| format!("{n}; {FOCUS_UNKNOWN}"),
                ));
            }
        }
        if let Some(note) = note {
            out["unverified"] = note.into();
        }
        if terminal {
            out["terminal"] = true.into();
        }
        if protected {
            out["protected"] = true.into();
        }
        Ok(out.to_string())
    }

    async fn chooser_name(&self, a: TypeArgs) -> Result<String, String> {
        if self.os != Os::Windows {
            return Err(CHOOSER_WINDOWS.to_owned());
        }
        if !self.bg() {
            return Err(CHOOSER_FOREGROUND.to_owned());
        }
        let text = without_protocol_tail(&a.text);
        let (name, submit) = match text.strip_suffix('\n') {
            Some(name) => (name.strip_suffix('\r').unwrap_or(name), true),
            None => (text, false),
        };
        if name.contains(['\n', '\r']) {
            return Err(CHOOSER_LINE.to_owned());
        }
        let ((pid, window_id), _) = self.background_window(a.window.as_deref(), a.pid).await?;
        let state = self
            .call(
                "get_window_state",
                json!({
                    "pid": pid,
                    "window_id": window_id,
                    "session": WINDOW_SESSION,
                    "tree_format": "elements",
                    "include_screenshot": false,
                    "max_elements": CHOOSER_ELEMENTS,
                }),
            )
            .await?;
        let elements = state["structuredContent"]["elements"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let field = labeled(elements, "Edit", &CHOOSER_FIELD).ok_or(CHOOSER_NO_FIELD)?;
        let button = submit
            .then(|| labeled(elements, "Button", &CHOOSER_BUTTONS).ok_or(CHOOSER_NO_BUTTON))
            .transpose()?;
        let set = self
            .call(
                "set_value",
                json!({
                    "pid": pid,
                    "element_token": field.0,
                    "value": name,
                    "session": WINDOW_SESSION,
                    "delivery_mode": "background",
                }),
            )
            .await?;
        if !read_back(&set, name) {
            return Err(CHOOSER_UNREAD.to_owned());
        }
        let mut out = json!({"ok": true, "chars": name.chars().count()});
        if let Some((token, label)) = button {
            self.call(
                "click",
                json!({
                    "pid": pid,
                    "element_token": token,
                    "session": WINDOW_SESSION,
                    "delivery_mode": "background",
                }),
            )
            .await
            .map_err(|e| {
                format!("cua-driver set the File name field and read the name back, then pressing the {label} button failed, so the dialog may still be open: {e}")
            })?;
            out["pressed"] = label.into();
        }
        Ok(out.to_string())
    }

    /// The focused element of window `to`'s app as `{role, name}`, whether it is a text field and whether it is a password field.
    async fn typing_focus(
        &self,
        to: (i64, i64),
        unverified: bool,
    ) -> Result<(Value, bool, bool), String> {
        let clicked = lock(&self.clicked).filter(|c| c.to == to).map(|c| c.at);
        let n = self.keyboard_focus(to.0).await;
        let field = n.as_ref().is_some_and(|n| FIELD_ROLES.contains(&n.role));
        if !field && clicked.is_some() && !unverified {
            return Err(FOCUS_UNREAD.to_owned());
        }
        let Some(n) = n else {
            return Ok((Value::Null, false, false));
        };
        if field && clicked.and_then(|at| holds(&n, at)) == Some(false) {
            return Err(format!(
                "type refused, nothing was typed: the keyboard focus is in {} {:?}, not in the field of the last click into this window, so the text would go there; click the field to type into, then type again",
                n.role, n.name
            ));
        }
        let secret = n.states.contains(&"protected");
        let mut focused = json!({"role": n.role});
        focused["name"] = n.name.into();
        Ok((focused, field, secret))
    }

    async fn check_grab(&self, target: Option<(i64, i64)>) -> Result<(), String> {
        if self.os != Os::Linux || (target.is_none() && self.bg()) {
            return Ok(());
        }
        ask_grab(self.grab, target).await
    }

    async fn keyboard_focus(&self, pid: i64) -> Option<Node> {
        let pid = u32::try_from(pid).ok()?;
        self.access
            .run(CALL_LIMIT, (), move |b| b.keyboard_focus(pid))
            .await
            .ok()
            .flatten()
    }

    async fn send(
        &self,
        tool: &str,
        req: Value,
        to: Option<(i64, i64)>,
        note: &mut Option<String>,
    ) -> Result<bool, String> {
        let mut req = match to {
            Some(to) => background(req, to),
            None => desktop(req),
        };
        if self.locked_input
            && self.os == Os::Mac
            && to.is_some()
            && self.bg()
            && LOCKED_TOOLS.contains(&tool)
            && req.get("modifiers").is_none()
        {
            req["locked_input"] = true.into();
        }
        let _session = match to {
            Some(_) if self.os == Os::Linux => Some(self.session.lock().await),
            _ => None,
        };
        let out = self.call(tool, req).await?;
        if note.is_none() {
            *note = self.unverified(&out, to, tool == "type_text");
        }
        Ok(out["content"].as_array().is_some_and(|c| {
            c.iter()
                .any(|t| t["text"].as_str().is_some_and(|t| t.contains(TERMINAL)))
        }))
    }

    /// The driver's note on background input whose effect it could not confirm, with its escalation; for a window nobody sees, ours instead.
    fn unverified(&self, out: &Value, to: Option<(i64, i64)>, typed: bool) -> Option<String> {
        let c = &out["structuredContent"];
        let effect = c["effect"]
            .as_str()
            .filter(|e| self.bg() && *e != "confirmed")?;
        if let Some(u) = to.and_then(|t| lock(&self.unseen).get(&t).copied()) {
            let then = if typed { UNSEEN_TYPED } else { UNSEEN_SENT };
            return Some(format!("{effect}; {}: {then}", u.why()));
        }
        let note = format!("{effect}: {}", text_of(out));
        let escalation = &c["escalation"];
        Some(
            match (escalation["reason"].as_str(), escalation["target"].as_str()) {
                (Some(reason), Some(target)) => {
                    format!("{note} (escalation: {reason}, to {target})")
                }
                _ => note,
            },
        )
    }

    /// Waits at most [`TYPE_SETTLE`] until the focused element holds the end of the typed text; true when it is a password field, which shows none.
    async fn typed(&self, text: &str) -> bool {
        let Some(tail) = typed_tail(text) else {
            return false;
        };
        let allow = self.allow.clone();
        let started = Instant::now();
        let read = tokio::time::timeout(TYPE_SETTLE, async {
            let focused = self
                .access
                .run(CALL_LIMIT, (), move |b| {
                    let frame = allow.pick(b.frames()?, None, None)?;
                    b.focused(&frame, TYPE_SETTLE.saturating_sub(started.elapsed()))
                })
                .await?;
            let Some(focused) = focused else {
                return Ok(false);
            };
            loop {
                let (id, tail) = (focused.clone(), tail.clone());
                let values = Extras {
                    values: true,
                    ..Extras::default()
                };
                let (holds, protected) = self
                    .access
                    .run(CALL_LIMIT, (), move |b| {
                        let n = b.node(&id, values, READ_CHARS)?;
                        Ok((
                            n.value.is_some_and(|v| v.contains(&tail)),
                            n.states.contains(&"protected"),
                        ))
                    })
                    .await?;
                if holds || protected {
                    return Ok::<bool, String>(protected);
                }
                tokio::time::sleep(TYPE_POLL).await;
            }
        })
        .await;
        matches!(read, Ok(Ok(true)))
    }

    async fn click(&self, a: ClickArgs, turn: Option<Turn>) -> Result<String, String> {
        let (named, (x, y), listed) =
            match self.pointed(a.window.as_deref(), a.pid, (a.x, a.y)).await? {
                Some((w, point, listed)) => (Some(w), point, listed),
                None => {
                    self.check_on_screen(&[(a.x, a.y)], "click").await?;
                    (None, (a.x, a.y), None)
                }
            };
        if let Some(w) = named.as_ref().filter(|_| !self.bg() && self.os != Os::Mac) {
            self.front(w, (x, y), listed, a.window.is_some()).await?;
        }
        let mut req = json!({"x": x, "y": y});
        if let Some(button) = a.button {
            req["button"] = button.into();
        }
        if let Some(count) = a.count {
            req["count"] = count.into();
        }
        if let Some(modifiers) = a.modifiers {
            req["modifier"] = modifiers.into();
        }
        let note = match named {
            Some(w) if self.bg() || self.os == Os::Mac => self.click_in(req, &w, (x, y)).await?,
            _ => self.click_at(req, turn.clone()).await?,
        };
        let mut out = json!({"ok": true});
        if let Some(note) = note {
            out["unverified"] = note.into();
        }
        let clicked = *lock(&self.clicked);
        if let Some(c) = clicked.filter(|_| self.os == Os::Mac)
            && let Some(n) = self.keyboard_focus(c.to.0).await
        {
            let at = FIELD_ROLES
                .contains(&n.role)
                .then(|| holds(&n, c.at))
                .flatten();
            let mut focused = json!({"role": n.role});
            focused["name"] = n.name.into();
            if let Some(at) = at {
                focused["at_click"] = at.into();
            }
            out["focused"] = focused;
        }
        Ok(out.to_string())
    }

    async fn pointed(
        &self,
        window: Option<&str>,
        pid: Option<u32>,
        at: (f64, f64),
    ) -> Result<Option<(Value, (f64, f64), Option<Vec<Value>>)>, String> {
        if window.is_none() && pid.is_none() {
            return Ok(None);
        }
        let listed = self.driver_windows(json!({})).await?;
        let (_, w) = self.input_listed(&listed, window, pid, None).await?;
        let key = window_key(&w)?;
        let reads = window.is_some() && self.kept(key, true).is_none();
        let point = match window {
            Some(_) => self.desk_point(&w, at).await?,
            None => self.inside(&w, at).await?,
        };
        Ok(Some((w, point, (!reads).then_some(listed))))
    }

    async fn inside(&self, w: &Value, (x, y): (f64, f64)) -> Result<(f64, f64), String> {
        let (scale, [bx, by, bw, bh]) = (self.scale().await?, bounds(w));
        if (bx..bx + bw).contains(&(x / scale)) && (by..by + bh).contains(&(y / scale)) {
            Ok((x, y))
        } else {
            Err(OUTSIDE_WINDOW.to_owned())
        }
    }

    /// A click at desk point `(x, y)` in driver window `w`, which the allowlist already admitted when it was picked.
    async fn click_in(
        &self,
        req: Value,
        w: &Value,
        (x, y): (f64, f64),
    ) -> Result<Option<String>, String> {
        self.classify(w);
        let scale = self.scale().await?;
        let under = Under::of(w, (x / scale, y / scale)).ok_or(BACKGROUND_TARGET)?;
        self.click_window(req, &under).await
    }

    /// A click at the centre `(x, y)` of element `id`; in the background in the element's own window, whatever covers it.
    async fn click_element(
        &self,
        id: String,
        (x, y): (i32, i32),
        turn: Option<Turn>,
    ) -> Result<Option<String>, String> {
        let req = json!({"x": x, "y": y});
        if !self.bg() {
            return self.click_at(req, turn).await;
        }
        let point = (f64::from(x), f64::from(y));
        let (frame, bounds) = self
            .access
            .run(CALL_LIMIT, (), move |b| {
                let pid = b.pid_of(&id)?.ok_or(BACKGROUND_ELEMENT)?;
                let root = b.ancestors(&id)?.into_iter().next().unwrap_or(id);
                let frame = b.frames_of(pid)?.into_iter().find(|f| f.id == root);
                let frame = frame.ok_or(BACKGROUND_ELEMENT)?;
                let bounds = match frame.number {
                    Some(_) => None,
                    None => b.node(&root, Extras::FRAME, 0)?.bounds,
                };
                Ok((frame, bounds))
            })
            .await?;
        let listed = self.driver_windows(json!({})).await?;
        let picked;
        let mut same = framed(&frame, &listed, TITLE_TIERS);
        if frame.number.is_none() {
            if same.is_empty() {
                picked = self
                    .pick_listed(&listed, Some(&frame.title), frame.pid, false)
                    .await?
                    .1;
                if picked["pid"].as_u64() == frame.pid.map(u64::from) {
                    same.push(&picked);
                }
            }
            same = fitting(self.os, bounds, self.scale().await?, &same);
        }
        match same.as_slice() {
            [w] => self.click_in(req, w, point).await,
            [] if frame.number.is_some() => Err(BACKGROUND_ELEMENT.to_owned()),
            _ => Err(BACKGROUND_TWINS.to_owned()),
        }
    }

    async fn click_at(&self, req: Value, turn: Option<Turn>) -> Result<Option<String>, String> {
        let point = req["x"].as_f64().zip(req["y"].as_f64());
        if self.os == Os::Mac
            && let Some((x, y)) = point
        {
            let (px, py) = (x as i32, y as i32);
            let allow = self.allow.clone();
            let pressed = self
                .access
                .run(CALL_LIMIT, turn.clone(), move |b| {
                    let Some(item) = b.menu_at(px, py)? else {
                        return Ok(false);
                    };
                    if !allow.is_open() {
                        let pid = b.pid_of(&item)?;
                        check_process(b, &allow, pid)?;
                    }
                    if b.act(&item, Act::Action)? {
                        Ok(true)
                    } else {
                        Err(format!("menu item {item} took no action"))
                    }
                })
                .await?;
            if pressed {
                return Ok(None);
            }
        }
        let under = match point {
            Some((x, y)) if self.bg() || self.os == Os::Mac || !self.allow.is_open() => {
                self.window_at(x, y).await?
            }
            _ => None,
        };
        if !self.allow.is_open()
            && let Some((x, y)) = point
        {
            self.check_point(x, y, under.as_ref()).await?;
        }
        if (self.bg() || self.os == Os::Mac)
            && let Some(w) = under
        {
            return self.click_window(req, &w).await;
        }
        if self.bg() {
            return Err(BACKGROUND_NO_WINDOW.to_owned());
        }
        let (before, at) = (click_owner(self.os, "click", &req), plain(&req));
        match self.call("click", desktop(req)).await {
            Err(e) => own_popup_front(&e, before, window_pid).map(Some).ok_or(e),
            Ok(_) => {
                *lock(&self.plain_click) = at;
                Ok(None)
            }
        }
    }

    /// Refuses a point whose window, or the process on top there, the allowlist does not admit.
    async fn check_point(&self, x: f64, y: f64, under: Option<&Under>) -> Result<(), String> {
        let under = under.ok_or(NO_WINDOW_UNDER)?;
        let (pid, id) = (u32::try_from(under.pid).ok(), under.id);
        let (allow, bg) = (self.allow.clone(), self.bg());
        self.access
            .run(CALL_LIMIT, (), move |b| {
                let counts = bg || b.in_view(id) != Some(false);
                if counts {
                    check_process(b, &allow, pid)?;
                }
                match b.pid_at(x as i32, y as i32)? {
                    Some(top) if !counts || Some(top) != pid => check_process(b, &allow, Some(top)),
                    None if !counts => allow.check(None),
                    _ => Ok(()),
                }
            })
            .await
    }

    async fn admit_point(&self, x: f64, y: f64) -> Result<(), String> {
        if self.allow.is_open() {
            return Ok(());
        }
        let under = self.window_at(x, y).await?;
        self.check_point(x, y, under.as_ref()).await
    }

    async fn check_on_screen(&self, points: &[(f64, f64)], verb: &str) -> Result<(), String> {
        if self.os != Os::Linux {
            return Ok(());
        }
        let v = self.call("get_desktop_state", display_only()).await?;
        let size = &v["structuredContent"];
        let k = size["scale_factor"].as_f64().unwrap_or(1.0);
        let _ = SCALE.try_with(|s| s.set(Some(k)));
        points
            .iter()
            .find_map(|&p| off_desk(p, size, verb))
            .map_or(Ok(()), Err)
    }

    async fn scroll(&self, a: ScrollArgs) -> Result<String, String> {
        if a.x.is_some() != a.y.is_some() {
            return Err(SCROLL_POINT.to_owned());
        }
        let mut req =
            json!({"direction": a.direction, "amount": a.amount.unwrap_or(SCROLL_AMOUNT)});
        if self.bg() {
            let (to, w) = self.background_window(a.window.as_deref(), a.pid).await?;
            let _session = self.session.lock().await;
            let point = match (a.x, a.y, a.window.as_deref()) {
                (Some(x), Some(y), Some(_)) => Some(self.desk_point(&w, (x, y)).await?),
                (Some(x), Some(y), None) => Some(self.inside(&w, (x, y)).await?),
                _ => None,
            };
            let mut retry = point.is_some();
            let out = loop {
                if let Some(point) = point {
                    let ((lx, ly), cached) = self.local(&w, point).await?;
                    retry &= cached;
                    req["x"] = lx.into();
                    req["y"] = ly.into();
                }
                match self.call("scroll", background(req.clone(), to)).await {
                    Err(e) if retry && e.contains(WINDOW_NEVER_READ) => retry = false,
                    done => break done?,
                }
            };
            return Ok(ok_with(self.unverified(&out, Some(to), false)));
        }
        let (x, y) = match (a.x, a.y) {
            (Some(x), Some(y)) => match self.pointed(a.window.as_deref(), a.pid, (x, y)).await? {
                Some((w, point, listed)) => {
                    if self.front(&w, point, listed, a.window.is_some()).await?
                        && self.os == Os::Windows
                    {
                        tokio::time::sleep(WHEEL_SETTLE).await;
                    }
                    if layer(&w) != 0 {
                        req["delivery_mode"] = "foreground".into();
                    }
                    point
                }
                None => {
                    self.check_on_screen(&[(x, y)], "scroll").await?;
                    (x, y)
                }
            },
            _ => {
                let named = a.window.is_some() || a.pid.is_some();
                let (mut target, listed) = if named && self.os == Os::Mac {
                    let (_, w) = self.input_window(a.window.as_deref(), a.pid, None).await?;
                    if w["is_on_screen"] == false || off_space(&w) {
                        return Err(format!(
                            "{:?} is not on screen (minimized or on another Space), so nothing was scrolled",
                            w["title"].as_str().unwrap_or_default()
                        ));
                    }
                    let (pid, id, _) = window_key(&w)?;
                    self.raise(Some((pid, id))).await?;
                    (w, Vec::new())
                } else if named {
                    let (_, w) = self.input_window(a.window.as_deref(), a.pid, None).await?;
                    let (pid, id, _) = window_key(&w)?;
                    let raised = self.raise(Some((pid, id))).await?;
                    let s = &raised["structuredContent"];
                    let behind = self.os == Os::Windows
                        && (s["previous_fg_hwnd"].is_null()
                            || s["previous_fg_hwnd"] != s["now_fg_hwnd"]);
                    let [bx, by, bw, bh] = bounds(&w);
                    self.front(&w, (bx + bw / 2.0, by + bh / 2.0), None, true)
                        .await?;
                    if behind {
                        tokio::time::sleep(WHEEL_SETTLE).await;
                    }
                    let listed = self.on_screen().await?;
                    let shown = listed
                        .iter()
                        .find(|l| l["window_id"] == w["window_id"])
                        .cloned()
                        .ok_or_else(|| {
                            format!(
                                "{:?} is not on screen, so nothing was scrolled",
                                w["title"].as_str().unwrap_or_default()
                            )
                        })?;
                    (shown, listed)
                } else {
                    self.front_window().await?
                };
                if self.os == Os::Mac {
                    req["pid"] = target["pid"].take();
                    req["window_id"] = target["window_id"].take();
                    req["session"] = WINDOW_SESSION.into();
                    self.call("scroll", req).await?;
                    return Ok(OK.to_owned());
                }
                let [bx, by, bw, bh] = bounds(&target);
                let (x, y) = (bx + bw / 2.0, by + bh / 2.0);
                let scale = self.scale().await?;
                let point = (x / scale, y / scale);
                let under = self
                    .top_in(listed, point)
                    .await?
                    .and_then(|w| Under::of(&w, point));
                if under.is_none_or(|u| {
                    (Some(u.pid), Some(u.id))
                        != (target["pid"].as_i64(), target["window_id"].as_i64())
                }) {
                    return Err(if named {
                        "another window covers the named window's center, so nothing was scrolled"
                    } else {
                        "another window covers the front window's center"
                    }
                    .to_owned());
                }
                (x, y)
            }
        };
        self.admit_point(x, y).await?;
        req["x"] = x.into();
        req["y"] = y.into();
        let req = desktop(req);
        match self.call("scroll", req.clone()).await {
            Err(e) if e.contains(DESKTOP_NEVER_READ) => {
                self.call("get_desktop_state", json!({"max_image_dimension": 0}))
                    .await?;
                self.call("scroll", req).await?;
            }
            done => drop(done?),
        }
        Ok(OK.to_owned())
    }

    async fn front_window(&self) -> Result<(Value, Vec<Value>), String> {
        let picked = if self.allow.is_open() && self.os != Os::Linux {
            None
        } else {
            let allow = self.allow.clone();
            let frame = self
                .access
                .run(CALL_LIMIT, (), move |b| allow.pick(b.frames()?, None, None))
                .await?;
            Some((frame.pid, frame.title))
        };
        let listed = self.on_screen().await?;
        let target = listed
            .iter()
            .filter(|w| layer(w) == 0)
            .filter(|w| {
                picked.as_ref().is_none_or(|(pid, _)| {
                    pid.is_some_and(|p| w["pid"].as_u64() == Some(u64::from(p)))
                })
            })
            .max_by_key(|w| {
                let titled = picked
                    .as_ref()
                    .is_some_and(|(_, t)| w["title"] == t.as_str());
                (titled, w["z_index"].as_i64().unwrap_or(i64::MIN))
            })
            .cloned()
            .ok_or_else(|| "no app window is in front to scroll".to_owned())?;
        Ok((target, listed))
    }

    async fn drag(&self, a: DragArgs) -> Result<String, String> {
        let (mut from, mut to) = ((a.x, a.y), (a.to_x, a.to_y));
        if a.window.is_none() {
            self.check_on_screen(&[from, to], "drag").await?;
        }
        if self.bg() {
            let (target, w) = self.background_window(a.window.as_deref(), a.pid).await?;
            let _session = self.session.lock().await;
            if a.window.is_some() {
                from = self.desk_point(&w, from).await?;
                to = self.desk_point(&w, to).await?;
            } else {
                self.inside(&w, from).await?;
            }
            let mut retry = true;
            let out = loop {
                let ((fx, fy), from_cached) = self.local(&w, from).await?;
                let ((tx, ty), to_cached) = self.local(&w, to).await?;
                retry &= from_cached || to_cached;
                let req = json!({"from_x": fx, "from_y": fy, "to_x": tx, "to_y": ty});
                match self.call("drag", background(req, target)).await {
                    Err(e) if retry && e.contains(WINDOW_NEVER_READ) => retry = false,
                    done => break done?,
                }
            };
            return Ok(ok_with(self.unverified(&out, Some(target), false)));
        }
        let (mut raised, mut behind) = (false, None);
        if let Some((w, point, listed)) = self.pointed(a.window.as_deref(), a.pid, from).await? {
            raised = layer(&w) != 0;
            if a.window.is_some() {
                to = self.desk_point(&w, to).await?;
            }
            from = point;
            self.front(&w, from, listed, a.window.is_some()).await?;
            if raised {
                let (pid, id, _) = window_key(&w)?;
                let came = self.lead((pid, id)).await?;
                if came.is_some() {
                    self.front(&w, from, None, a.window.is_some()).await?;
                }
                behind = stayed_behind(came);
            }
        }
        self.admit_point(from.0, from.1).await?;
        self.admit_point(to.0, to.1).await?;
        let mut req = json!({"from_x": from.0, "from_y": from.1, "to_x": to.0, "to_y": to.1});
        if raised {
            req["delivery_mode"] = "foreground".into();
        }
        self.call("drag", desktop(req)).await?;
        Ok(ok_with(behind))
    }

    /// Waits until no block of the screen changes in a way that counts (see [`Watch`]) for `hold_ms`, at most `timeout_ms`.
    async fn still(&self, a: StillArgs) -> Result<String, String> {
        let limit = a
            .timeout_ms
            .map_or(STILL_TIMEOUT, Duration::from_millis)
            .min(STILL_MAX);
        let hold = a.hold_ms.map_or(STILL_HOLD, Duration::from_millis);
        let started = Instant::now();
        let mut last = self.still_frame().await?;
        let mut watch = Watch::default();
        let (mut since, mut changed) = (Instant::now(), false);
        loop {
            let still = since.elapsed() >= hold;
            if still || started.elapsed() >= limit {
                let waited = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                return Ok(json!({"still": still, "changed": changed, "ms": waited, "volatile": watch.volatile()}).to_string());
            }
            tokio::time::sleep(STILL_POLL).await;
            let now = self.still_frame().await?;
            if watch.counts(&last, &now) {
                (changed, since) = (true, Instant::now());
            }
            last = now;
        }
    }

    async fn still_frame(&self) -> Result<StillFrame, String> {
        let v = self
            .call(
                "get_desktop_state",
                json!({"max_image_dimension": STILL_EDGE, "session": CAPTURE_SESSION}),
            )
            .await?;
        let png = image_of(&v).ok_or("the driver returned no screenshot")?;
        StillFrame::decode(
            &B64.decode(png)
                .map_err(|e| format!("decode capture: {e}"))?,
        )
    }

    async fn click_window(&self, mut req: Value, w: &Under) -> Result<Option<String>, String> {
        let _session = self.session.lock().await;
        if w.raised && !self.bg() {
            let (mut cover, mut came) = (self.cover(&req, w.pid).await?, None);
            if cover.is_none() {
                came = self.lead((w.pid, w.id)).await?;
            }
            if came.is_some() {
                cover = self.cover(&req, w.pid).await?;
            }
            req["delivery_mode"] = "foreground".into();
            self.uncovered_click(cover.as_deref(), req).await?;
            return Ok(stayed_behind(came));
        }
        let mut cover = None;
        if !self.bg() {
            self.raise(Some((w.pid, w.id))).await?;
            cover = self.cover(&req, w.pid).await?;
        }
        let cached = self.kept((w.pid, w.id, w.bounds), false);
        let k = match cached {
            Some(k) => Some(k),
            None => self.pixels(w).await?,
        };
        let Some(k) = k else {
            return self.uncovered_click(cover.as_deref(), req).await;
        };
        let mut win = req.clone();
        win["session"] = WINDOW_SESSION.into();
        win["pid"] = w.pid.into();
        win["window_id"] = w.id.into();
        win["delivery_mode"] = if self.bg() || cover.is_some() {
            "background"
        } else {
            "foreground"
        }
        .into();
        let at = |win: &mut Value, (kx, ky): (f64, f64)| {
            win["x"] = ((w.point.0 - w.bounds[0]) * kx).into();
            win["y"] = ((w.point.1 - w.bounds[1]) * ky).into();
        };
        at(&mut win, k);
        let out = match self.call("click", win.clone()).await {
            Err(e) if e.contains(NO_WINDOWSERVER_CONNECTION) => {
                return self.uncovered_click(cover.as_deref(), req).await;
            }
            Err(e) if cached.is_some() && e.contains(WINDOW_NEVER_READ) => {
                match self.pixels(w).await? {
                    Some(k) => {
                        at(&mut win, k);
                        self.call("click", win).await?
                    }
                    None => return self.uncovered_click(cover.as_deref(), req).await,
                }
            }
            done => done?,
        };
        if cover.is_some() {
            return Ok(cover);
        }
        if !self.bg() {
            *lock(&self.plain_click) = plain(&req);
        } else if let Some(at) = req["x"].as_f64().zip(req["y"].as_f64()) {
            *lock(&self.clicked) = Some(Clicked {
                to: (w.pid, w.id),
                at,
            });
        }
        Ok(self.unverified(&out, Some((w.pid, w.id)), false))
    }

    fn flag(&self, arg: &str) -> bool {
        arg.starts_with('-') || (self.os == Os::Windows && arg.starts_with('/'))
    }

    async fn uncovered_click(
        &self,
        cover: Option<&str>,
        req: Value,
    ) -> Result<Option<String>, String> {
        match cover {
            Some(COVER_UNKNOWN) => Err(COVER_UNCHECKED_NO_CLICK.to_owned()),
            Some(_) => Err(COVERED_NO_CLICK.to_owned()),
            None if self.bg() => Err(BACKGROUND_DESKTOP.to_owned()),
            None => {
                let at = plain(&req);
                self.call("click", desktop(req)).await?;
                *lock(&self.plain_click) = at;
                Ok(None)
            }
        }
    }

    /// Why the point of `req` takes no foreground click into process `pid`: another app's window is on top there.
    async fn cover(&self, req: &Value, pid: i64) -> Result<Option<String>, String> {
        let Some((x, y)) = req["x"].as_f64().zip(req["y"].as_f64()) else {
            return Ok(None);
        };
        let (x, y) = (x as i32, y as i32);
        let top = match self
            .access
            .run(CALL_LIMIT, (), move |b| b.owner_at(x, y))
            .await
        {
            Ok(top) => top,
            Err(_) => match self
                .access
                .run(CALL_LIMIT, (), move |b| b.listed_owner_at(x, y))
                .await
            {
                Ok(Some(top)) => Some(top),
                _ => return Ok(Some(COVER_UNKNOWN.to_owned())),
            },
        };
        let Some(top) = top.filter(|&t| i64::from(t) != pid) else {
            return Ok(None);
        };
        let v = self.call("list_windows", json!({"pid": top})).await?;
        let app = v["structuredContent"]["windows"][0]["app_name"]
            .as_str()
            .map_or_else(|| format!("process {top}"), str::to_owned);
        Ok(Some(format!("{app} {COVERED}")))
    }

    async fn target(
        &self,
        window: Option<&str>,
        pid: Option<u32>,
    ) -> Result<Option<(i64, i64)>, String> {
        if !self.bg() {
            return Ok(None);
        }
        let (to, w) = self.background_window(window, pid).await?;
        if self.os == Os::Windows && is_windows_terminal(&w) && !self.takes_keys(&w).await? {
            return Err(BACKGROUND_TERMINAL.to_owned());
        }
        Ok(Some(to))
    }

    /// Whether Windows Terminal window `w` takes background keys: it is the foreground window, or its terminal holds the keyboard focus.
    async fn takes_keys(&self, w: &Value) -> Result<bool, String> {
        let Some(id) = w["window_id"].as_i64() else {
            return Ok(true);
        };
        self.access
            .run(CALL_LIMIT, (), move |b| {
                Ok(b.foreground().is_none_or(|h| h == id) || b.focus_within(id) == Some(true))
            })
            .await
    }

    async fn raised_window(
        &self,
        window: Option<&str>,
        pid: Option<u32>,
    ) -> Result<Option<(i64, i64)>, String> {
        if self.bg() || (window.is_none() && pid.is_none()) {
            return Ok(None);
        }
        let (_, w) = self.input_window(window, pid, None).await?;
        let (pid, id, _) = window_key(&w)?;
        Ok(Some((pid, id)))
    }

    async fn front(
        &self,
        w: &Value,
        at: (f64, f64),
        listed: Option<Vec<Value>>,
        titled: bool,
    ) -> Result<bool, String> {
        let raised = self.raise_past(w, at, listed, titled).await?;
        if self.os != Os::Mac {
            return Ok(raised);
        }
        let (owner, _, _) = window_key(w)?;
        match self.cover(&json!({"x": at.0, "y": at.1}), owner).await? {
            Some(c) if c != COVER_UNKNOWN => Err(format!(
                "{}covers the point; nothing was sent",
                c.trim_end_matches(COVERED)
            )),
            _ => Ok(raised),
        }
    }

    /// Raises a normal (layer 0) window `w`, the target of pointer input named by `window` or `pid`, when the point lies in it and the window on top there is not `w`, one of [`Self::own_popup`] or, with no title named, a raised window of `w`'s app, or, off macOS, when no window is on top there.
    async fn raise_past(
        &self,
        w: &Value,
        (x, y): (f64, f64),
        listed: Option<Vec<Value>>,
        titled: bool,
    ) -> Result<bool, String> {
        if layer(w) != 0 {
            return Ok(false);
        }
        let scale = self.scale().await?;
        let point = (x / scale, y / scale);
        let [bx, by, bw, bh] = bounds(w);
        if !(bx..bx + bw).contains(&point.0) || !(by..by + bh).contains(&point.1) {
            return Ok(false);
        }
        let (tp, tid, _) = window_key(w)?;
        let to = (tp, tid);
        let key = |w: &Value| (w["pid"].as_i64(), w["window_id"].as_i64());
        let shown = match listed {
            Some(all) => on_screen_of(self.os, all),
            None => self.on_screen().await?,
        };
        let mine = (Some(to.0), Some(to.1));
        let cover = self.top_in(shown, point).await?;
        match &cover {
            Some(c) if key(c) == mine || self.own_popup(c, to.0).await? => return Ok(false),
            Some(c) if !titled && layer(c) != 0 && c["pid"] == to.0 => return Ok(false),
            None if self.os == Os::Mac => return Ok(false),
            _ => {}
        }
        self.raise(Some(to)).await?;
        let end = Instant::now() + RAISE_WAIT;
        while match (self.top_at(point).await?, &cover) {
            (top, Some(c)) => top.is_some_and(|t| key(&t) == key(c)),
            (top, None) => !top.is_some_and(|t| key(&t) == mine),
        } {
            if Instant::now() >= end {
                let title = w["title"].as_str().unwrap_or_default();
                let Some(cover) = &cover else {
                    return Err(format!(
                        "{title:?} is still not on screen after it was brought to the front, so nothing was sent"
                    ));
                };
                let (px, py) = (x as i32, y as i32);
                if self.os == Os::Windows
                    && self
                        .access
                        .run(CALL_LIMIT, (), move |b| b.owner_at(px, py))
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|p| i64::from(p) == to.0)
                {
                    return Ok(true);
                }
                return Err(format!(
                    "the window {:?} still covers the point after {title:?} came to the front; nothing was sent",
                    cover["title"].as_str().unwrap_or_default()
                ));
            }
            tokio::time::sleep(WAIT_POLL).await;
        }
        Ok(true)
    }

    /// Whether driver window `w` is a window of process `pid` other than an unowned top-level window the desk lists, such as its popup menu or a dialog it owns.
    async fn own_popup(&self, w: &Value, pid: i64) -> Result<bool, String> {
        if w["pid"].as_i64() != Some(pid) {
            return Ok(false);
        }
        let title = w["title"].as_str().unwrap_or_default().trim();
        if title.is_empty() {
            return Ok(true);
        }
        Ok(!lists_top_level(&self.listed().await?, w))
    }

    /// Brings raised window `w` to the front for a click or drag, which may only activate an app in the back; whether its app came, none when the window already was in front.
    async fn lead(&self, w: (i64, i64)) -> Result<Option<bool>, String> {
        if self.front_frame(w).await.is_some() {
            return Ok(None);
        }
        match self.call("bring_to_front", target_of(w)).await {
            Err(e) if raised_app::<B>(&e, w) => self.bring_raised(w, true).await.map(Some),
            done => done.map(|_| Some(true)),
        }
    }

    /// Raises window `w` itself: the driver brings only normal (layer 0) windows to the front.
    async fn bring_raised(
        &self,
        (pid, window_id): (i64, i64),
        for_click: bool,
    ) -> Result<bool, String> {
        let (Ok(pid), Ok(id)) = (u32::try_from(pid), u32::try_from(window_id)) else {
            return Ok(false);
        };
        self.access
            .run(CALL_LIMIT, (), move |b| {
                b.bring(pid, id, for_click, RAISE_WAIT)
            })
            .await
    }

    async fn raise(&self, window: Option<(i64, i64)>) -> Result<Value, String> {
        let Some(w) = window else {
            self.check_grab(None).await?;
            return Ok(Value::Null);
        };
        if self.os == Os::Mac && self.front_frame(w).await.is_some() {
            return Ok(Value::Null);
        }
        self.bring(w).await
    }

    async fn raise_watched(&self, w: (i64, i64)) -> Result<Option<String>, String> {
        if self.os == Os::Mac
            && let Some(front) = self.front_frame(w).await
        {
            return Ok(Some(front));
        }
        self.bring(w).await?;
        if let Some(front) = self.front_frame(w).await {
            return Ok(Some(front));
        }
        Ok(self.front_frame(w).await)
    }

    async fn bring(&self, w: (i64, i64)) -> Result<Value, String> {
        self.check_grab(Some(w)).await?;
        let e = match self.call("bring_to_front", target_of(w)).await {
            Ok(v) => return Ok(v),
            Err(e) if raised_app::<B>(&e, w) => {
                if !self.bring_raised(w, false).await? {
                    return Err(RAISED_BEHIND.to_owned());
                }
                let end = Instant::now() + RAISE_WAIT;
                while self.front_frame(w).await.is_none() {
                    if Instant::now() >= end {
                        return Err(RAISED_UNFOCUSED.to_owned());
                    }
                    tokio::time::sleep(WAIT_POLL).await;
                }
                return Ok(Value::Null);
            }
            Err(e) => e,
        };
        let front = match e
            .rsplit_once(crate::driver::ACTUAL_FRONT)
            .and_then(|(_, id)| id.trim().parse::<u64>().ok())
        {
            Some(id) => self
                .on_screen()
                .await
                .unwrap_or_default()
                .into_iter()
                .find(|w| w["window_id"].as_u64() == Some(id))
                .and_then(|w| w["title"].as_str().map(str::to_owned)),
            None => None,
        };
        Err(match front {
            Some(title) => format!("{e}; the front window is {title:?}"),
            None => e,
        })
    }

    async fn answered_move(
        &self,
        w: (i64, i64),
        front: Option<&str>,
        budget: &mut Duration,
    ) -> Option<Option<&'static str>> {
        let mut since = None;
        let moved = loop {
            match self.moved_from(w, front).await {
                Some(why) => break why,
                None if since.get_or_insert_with(Instant::now).elapsed() < *budget => {
                    tokio::time::sleep(WAIT_CHECK).await;
                }
                None => {
                    *budget = Duration::ZERO;
                    return None;
                }
            }
        };
        *budget = budget.saturating_sub(since.map_or(Duration::ZERO, |t| t.elapsed()));
        Some(moved)
    }

    async fn moved_from(&self, w: (i64, i64), front: Option<&str>) -> Option<Option<&'static str>> {
        let Some((true, now)) = self.front_read(w).await else {
            return None;
        };
        if self.os != Os::Mac || front.is_none() {
            return Some(now.is_none().then_some("the window left the front"));
        }
        Some(match now {
            None => Some("the window left the front"),
            now if now.as_deref() != front => Some("the frame in front of the window changed"),
            _ => None,
        })
    }

    /// The active frame that puts window `(pid, window_id)` in front: on macOS the window by its number or a focused sheet of it, elsewhere an active window of its process.
    async fn front_frame(&self, w: (i64, i64)) -> Option<String> {
        self.front_read(w).await.and_then(|(_, front)| front)
    }

    async fn front_read(&self, (pid, window_id): (i64, i64)) -> Option<(bool, Option<String>)> {
        let app = u32::try_from(pid).ok()?;
        let mac = self.os == Os::Mac;
        let frames = self
            .access
            .run(CALL_LIMIT, (), move |b| b.frames_of(app))
            .await
            .ok()?;
        let front = frames
            .iter()
            .find(|f| {
                f.active
                    && (!mac
                        || sheet_window(&frames, f).is_some_and(|w| {
                            !w.stale && w.number.map(i64::from) == Some(window_id)
                        }))
            })
            .map(|f| f.id.clone());
        let answered = !frames.iter().any(|f| f.stale) || !frames.iter().any(|f| f.active);
        Some((answered, front))
    }

    async fn background_window(
        &self,
        window: Option<&str>,
        pid: Option<u32>,
    ) -> Result<((i64, i64), Value), String> {
        if window.is_none() && pid.is_none() {
            return Err(BACKGROUND_TARGET.to_owned());
        }
        let (_, w) = self.input_window(window, pid, None).await?;
        let to = w["pid"]
            .as_i64()
            .zip(w["window_id"].as_i64())
            .ok_or(BACKGROUND_TARGET)?;
        Ok((to, w))
    }

    /// The desk point `(x, y)` in the screenshot pixels of driver window `w`, which the driver reads first as for a click, and whether its scale was kept.
    async fn local(&self, w: &Value, (x, y): (f64, f64)) -> Result<((f64, f64), bool), String> {
        let scale = self.scale().await?;
        let under = Under::of(w, (x / scale, y / scale)).ok_or(BACKGROUND_TARGET)?;
        let cached = self.kept((under.pid, under.id, under.bounds), false);
        let (kx, ky) = match cached {
            Some(k) => k,
            None => self.pixels(&under).await?.ok_or(BACKGROUND_DESKTOP)?,
        };
        Ok((
            (
                (under.point.0 - under.bounds[0]) * kx,
                (under.point.1 - under.bounds[1]) * ky,
            ),
            cached.is_some(),
        ))
    }

    async fn scale(&self) -> Result<f64, String> {
        if self.os == Os::Windows {
            return Ok(1.0);
        }
        if let Ok(Some(k)) = SCALE.try_with(Cell::get) {
            return Ok(k);
        }
        let v = self.call("get_desktop_state", display_only()).await?;
        let k = v["structuredContent"]["scale_factor"]
            .as_f64()
            .unwrap_or(1.0);
        let _ = SCALE.try_with(|s| s.set(Some(k)));
        Ok(k)
    }

    async fn window_at(&self, x: f64, y: f64) -> Result<Option<Under>, String> {
        let scale = self.scale().await?;
        let point = (x / scale, y / scale);
        Ok(self.top_at(point).await?.and_then(|w| Under::of(&w, point)))
    }

    /// The topmost app window the driver lists at `point`, in points.
    async fn top_at(&self, point: (f64, f64)) -> Result<Option<Value>, String> {
        self.top_in(self.on_screen().await?, point).await
    }

    async fn top_in(
        &self,
        mut listed: Vec<Value>,
        point: (f64, f64),
    ) -> Result<Option<Value>, String> {
        listed.retain(|w| {
            let [bx, by, bw, bh] = bounds(w);
            APP_LAYERS.contains(&layer(w))
                && (bx..bx + bw).contains(&point.0)
                && (by..by + bh).contains(&point.1)
                && (layer(w) == 0
                    || w["pid"]
                        .as_u64()
                        .and_then(|p| u32::try_from(p).ok())
                        .is_some_and(|p| p != std::process::id() && B::lists_raised(p)))
        });
        listed.sort_by_key(stacking);
        if let Some(top) = listed.last().filter(|w| layer(w) != 0)
            && let Some(next) = listed.iter().rfind(|w| layer(w) == 0)
            && top["pid"] != next["pid"]
        {
            let scale = self.scale().await?;
            let (x, y) = ((point.0 * scale) as i32, (point.1 * scale) as i32);
            let hit = self
                .access
                .run(CALL_LIMIT, (), move |b| b.owner_at(x, y))
                .await;
            if hit.ok().flatten().is_some_and(|p| next["pid"] == p) {
                listed.retain(|w| layer(w) == 0);
            }
        }
        let top = listed.pop();
        if let Some(w) = &top {
            self.classify(w);
        }
        Ok(top)
    }

    async fn on_screen(&self) -> Result<Vec<Value>, String> {
        self.driver_windows(json!({"on_screen_only": true})).await
    }

    async fn floating(&self) -> Result<Vec<Value>, String> {
        if self.os != Os::Mac {
            return Ok(Vec::new());
        }
        tokio::task::spawn_blocking(B::floating)
            .await
            .map_err(|e| format!("read the floating windows: {e}"))
    }

    async fn driver_windows(&self, req: Value) -> Result<Vec<Value>, String> {
        let (listed, floating) = tokio::join!(self.call("list_windows", req), self.floating());
        let mut windows = floating?;
        if let Value::Array(listed) = listed?["structuredContent"]["windows"].take() {
            windows.extend(listed);
        }
        Ok(windows)
    }

    async fn pixels(&self, w: &Under) -> Result<Option<(f64, f64)>, String> {
        let read = json!({
            "session": WINDOW_SESSION,
            "pid": w.pid,
            "window_id": w.id,
            "include_accessibility_tree": false
        });
        let v = self.call("get_window_state", read).await?;
        self.remember((w.pid, w.id, w.bounds), &v, false)
    }

    /// Keeps the image scale of read `v` of window `(pid, id, bounds)`, which the driver maps the next window click by.
    fn remember(
        &self,
        key: (i64, i64, [f64; 4]),
        v: &Value,
        full: bool,
    ) -> Result<Option<(f64, f64)>, String> {
        let mut reads = lock(&self.reads);
        if self.os == Os::Mac {
            reads.remove(&(key.0, key.1));
        } else {
            reads.clear();
        }
        if refuses_pointer(v) {
            return Ok(None);
        }
        let k = image_scale(v, key.1)?;
        reads.insert(
            (key.0, key.1),
            Read {
                bounds: key.2,
                k,
                full,
            },
        );
        Ok(Some(k))
    }

    /// Image scale kept for window `(pid, id)` while its bounds stay `bounds`; `full` wants a native read.
    fn kept(&self, (pid, id, bounds): (i64, i64, [f64; 4]), full: bool) -> Option<(f64, f64)> {
        lock(&self.reads)
            .get(&(pid, id))
            .filter(|r| r.bounds == bounds && (r.full || !full))
            .map(|r| r.k)
    }

    /// The desk point of pixel `(x, y)` in the `shot` image of driver window `w`.
    async fn desk_point(&self, w: &Value, (x, y): (f64, f64)) -> Result<(f64, f64), String> {
        let key = window_key(w)?;
        let cached = self.kept(key, true);
        let (kx, ky) = match cached {
            Some(k) => k,
            None => {
                let v = self
                    .call("get_window_state", full_read(key.0, key.1))
                    .await?;
                match self.remember(key, &v, true)? {
                    Some(k) => k,
                    None => image_scale(&v, key.1)?,
                }
            }
        };
        if lock(&self.shot_size)
            .get(&(key.0, key.1))
            .is_some_and(|s| *s != pixels(key.2, (kx, ky)))
        {
            return Err(RESIZED_SINCE_SHOT.to_owned());
        }
        if !(0.0..key.2[2] * kx).contains(&x) || !(0.0..key.2[3] * ky).contains(&y) {
            return Err(OUTSIDE_SHOT.to_owned());
        }
        let scale = self.scale().await?;
        Ok(((key.2[0] + x / kx) * scale, (key.2[1] + y / ky) * scale))
    }

    /// Keeps why nobody sees driver window `w`, which the note on unconfirmed input to it gives.
    fn classify(&self, w: &Value) {
        if let Some(to) = w["pid"].as_i64().zip(w["window_id"].as_i64()) {
            let mut unseen = lock(&self.unseen);
            match unseen_of(w, self.os == Os::Mac) {
                Some(u) => unseen.insert(to, u),
                None => unseen.remove(&to),
            };
        }
    }

    async fn focus(&self, a: WindowArgs, way_out: Option<&str>) -> Result<String, String> {
        let w = match a.id.as_deref() {
            Some(id) => self.id_window(id, &a.window, a.pid).await?,
            None => self.input_window(Some(&a.window), a.pid, way_out).await?.0,
        };
        let window_id: i64 =
            w.id.parse()
                .map_err(|_| format!("window id {:?} is not a number", w.id))?;
        let pid = w
            .pid
            .ok_or_else(|| format!("window {:?} has no process", w.title))?;
        let mut v = self.raise(Some((pid.into(), window_id))).await?;
        let mut out = Value::from_iter([
            ("ok", Value::from(true)),
            ("title", w.title.into()),
            ("pid", w.pid.into()),
        ]);
        let done = &mut v["structuredContent"];
        if let Some(path) = done.get_mut("path") {
            out["path"] = path.take();
            out["front"] = done["observed"]["workspace_frontmost_pid"].take();
        }
        Ok(out.to_string())
    }

    async fn pick_window(
        &self,
        window: Option<&str>,
        pid: Option<u32>,
    ) -> Result<(Frame, Value, usize), String> {
        let listed = self.driver_windows(json!({})).await?;
        self.pick_listed(&listed, window, pid, true).await
    }

    async fn input_window(
        &self,
        window: Option<&str>,
        pid: Option<u32>,
        way_out: Option<&str>,
    ) -> Result<(Frame, Value), String> {
        let listed = self.driver_windows(json!({})).await?;
        self.input_listed(&listed, window, pid, way_out).await
    }

    async fn input_listed(
        &self,
        listed: &[Value],
        window: Option<&str>,
        pid: Option<u32>,
        way_out: Option<&str>,
    ) -> Result<(Frame, Value), String> {
        let (f, w, rivals) = self.pick_listed(listed, window, pid, true).await?;
        if let Some(want) = window {
            let way_out = way_out.unwrap_or(match pid {
                None => window::BY_TITLE,
                Some(_) if self.bg() => FOCUS_THEN_PID,
                Some(_) => FOCUS_THEN_FRONT,
            });
            window::input_to(&f, want, rivals, way_out)?;
        }
        Ok((f, w))
    }

    async fn id_window(&self, id: &str, want: &str, pid: Option<u32>) -> Result<Frame, String> {
        let (allow, background) = (self.allow.clone(), self.bg());
        let (named, title) = (id.to_owned(), want.to_owned());
        let (f, twinned) = self
            .access
            .run(CALL_LIMIT, (), move |b| {
                let frames = shown(b, background)?;
                let twinned = frames.iter().find(|f| f.id == named).is_some_and(|f| {
                    frames
                        .iter()
                        .any(|o| o.id != f.id && o.pid == f.pid && o.title == f.title)
                });
                let f = window::pick_id(frames, &named, &title, pid, |f| f.id.as_str())?;
                allow.check_frame(Some(&f))?;
                Ok((f, twinned))
            })
            .await?;
        let listed = self.driver_windows(json!({})).await?;
        let same = framed(&f, &listed, TITLE_TIERS);
        let contained = f.number.is_none() && framed(&f, &listed, TITLE_TIERS - 1).is_empty();
        let fit = if same.len() > 1 || contained || (twinned && f.number.is_none()) {
            let root = id.to_owned();
            let frame = self
                .access
                .run(CALL_LIMIT, (), move |b| {
                    Ok(b.node(&root, Extras::FRAME, 0)?.bounds)
                })
                .await?;
            fitting(self.os, frame, self.scale().await?, &same)
        } else {
            same
        };
        match fit.as_slice() {
            [r] => {
                self.classify(r);
                Ok(Frame {
                    id: r["window_id"].to_string(),
                    ..f
                })
            }
            [] => Err(format!(
                "window id {id:?} is not in the driver's window list, so nothing was sent"
            )),
            [_, ..] => Err(format!(
                "window id {id:?} shares its title and its bounds with another window of its process, so the desk cannot tell which of them that id is, and nothing was sent"
            )),
        }
    }

    /// The driver window titled like `window` or of `pid`, as a frame and as the driver lists it, with how many listed windows its title picks among.
    async fn pick_listed(
        &self,
        listed: &[Value],
        window: Option<&str>,
        pid: Option<u32>,
        by_title: bool,
    ) -> Result<(Frame, Value, usize), String> {
        let mac = self.os == Os::Mac;
        let raw: Vec<&Value> = listed
            .iter()
            .filter(|w| !mac || pickable(w, listed))
            .collect();
        let mut windows: Vec<Frame> = raw
            .iter()
            .map(|w| Frame {
                id: w["window_id"].to_string(),
                title: w["title"].as_str().unwrap_or_default().to_owned(),
                pid: w["pid"].as_u64().and_then(|p| u32::try_from(p).ok()),
                app: w["app_name"].as_str().map(str::to_owned),
                ..Frame::default()
            })
            .collect();
        let want = window.unwrap_or_default().trim().to_lowercase();
        let unique = windows
            .iter()
            .filter(|w| pid.is_none_or(|p| w.pid == Some(p)))
            .filter(|w| w.title.to_lowercase().contains(&want))
            .count()
            == 1;
        if !self.allow.is_open() || !unique {
            let background = self.bg();
            let (frames, front) = self
                .access
                .run(CALL_LIMIT, (), move |b| {
                    Ok((shown(b, background)?, b.foreground()))
                })
                .await?;
            for w in &mut windows {
                let of = frame_of(&frames, w.pid);
                w.app = of.and_then(|f| f.app.clone());
                w.bundle = of.and_then(|f| f.bundle.clone());
                let number = w.id.parse::<u32>().ok();
                match frames
                    .iter()
                    .find(|f| f.number.is_some() && f.number == number)
                {
                    Some(f) => {
                        w.title.clone_from(&f.title);
                        w.active = f.active;
                    }
                    None => {
                        w.active = match front {
                            Some(front) => w.id.parse::<i64>().ok() == Some(front),
                            None => frames
                                .iter()
                                .any(|f| f.active && f.pid == w.pid && f.title == w.title),
                        };
                    }
                }
            }
        }
        let rivals = window.map_or(1, |want| {
            let admitted = windows.iter().filter(|w| self.allow.admits_frame(w));
            window::rivals(admitted, want, pid)
        });
        let w = self.allow.pick(windows, window, pid)?;
        let id = w.id.parse::<i64>().ok();
        let at = raw.iter().position(|r| r["window_id"].as_i64() == id);
        if by_title
            && self.bg()
            && mac
            && let Some(listed) = at.map(|i| &raw[i])
        {
            let twins: Vec<&Value> = raw
                .iter()
                .copied()
                .filter(|r| r["pid"] == listed["pid"] && r["title"] == listed["title"])
                .collect();
            if twins.len() > 1 && twins.iter().any(|t| off_space(t)) {
                let named: Vec<String> = twins
                    .iter()
                    .map(|t| {
                        let space = if off_space(t) {
                            "another Space"
                        } else {
                            "this Space"
                        };
                        format!("{} on {space}", t["window_id"])
                    })
                    .collect();
                return Err(format!(
                    "{} windows of pid {} are titled {:?} ({}): background input cannot tell them apart; give one of them a title of its own or close the other",
                    twins.len(),
                    listed["pid"],
                    w.title,
                    named.join(", ")
                ));
            }
        }
        let listed = at.map_or(Value::Null, |i| raw[i].clone());
        self.classify(&listed);
        Ok((w, listed, rivals))
    }

    async fn shot(&self, a: ShotArgs) -> Result<Output, String> {
        let rect = [
            a.x.unwrap_or(0.0),
            a.y.unwrap_or(0.0),
            a.w.unwrap_or(f64::MAX / 4.0),
            a.h.unwrap_or(f64::MAX / 4.0),
        ];
        if let Some(window) = a.window.as_deref() {
            return self.window_shot(window, a.pid, rect).await;
        }
        let (w, h, png) = self.screen_png(rect, None).await?;
        Ok(delivered(&png, sized(w, h)))
    }

    async fn screen_png(
        &self,
        rect: [f64; 4],
        still_at: Option<[f64; 4]>,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        let (grab, shown) = if self.allow.is_open() {
            (self.grab(rect).await?, None)
        } else {
            let (grab, shown) = self.steady_grab(rect).await?;
            if still_at.is_some_and(|at| !shown.iter().any(|&(r, admitted)| admitted && r == at)) {
                return Err(WINDOW_NOT_SHOWN.to_owned());
            }
            (grab, Some(shown))
        };
        match grab {
            Grab::Read(c) => {
                let mask = self.mask(shown, 1.0).await?;
                let png = rgb_png(c.rgb, c.rect, mask.as_deref())?;
                Ok((c.rect[2], c.rect[3], png))
            }
            Grab::Driver(png, factor) => {
                let mask = self.mask(shown, factor).await?;
                crop_png(&png, rect, factor, mask.as_deref()).map_err(|e| {
                    if e == OFF_SCREEN {
                        format!("{e}{OTHER_DISPLAY}")
                    } else {
                        e
                    }
                })
            }
        }
    }

    async fn screen_at(
        &self,
        bounds: [f64; 4],
        rect: [f64; 4],
    ) -> Result<(Value, Vec<u8>), String> {
        let scale = self.scale().await?;
        let [bx, by, bw, bh] = bounds.map(|v| v * scale);
        let (x, y) = (rect[0].clamp(0.0, bw), rect[1].clamp(0.0, bh));
        let (right, bottom) = (
            (rect[0] + rect[2]).clamp(0.0, bw),
            (rect[1] + rect[3]).clamp(0.0, bh),
        );
        if right <= x || bottom <= y {
            return Err("the rectangle is off the window".to_owned());
        }
        if bx + x < 0.0 || by + y < 0.0 {
            return Err(WINDOW_OFF_SCREEN.to_owned());
        }
        let part = [bx + x, by + y, right - x, bottom - y];
        let (w, h, png) = self.screen_png(part, Some(bounds)).await.map_err(|e| {
            if e.starts_with(OFF_SCREEN) {
                WINDOW_OFF_SCREEN.to_owned()
            } else {
                e
            }
        })?;
        let mut out = sized(w, h);
        out["origin"] = json!([x as u32, y as u32]);
        Ok((out, png))
    }

    async fn grab(&self, rect: [f64; 4]) -> Result<Grab, String> {
        let overlay = self.overlay;
        if let Some(c) = self
            .access
            .run(CALL_LIMIT, (), move |b| b.capture(rect, overlay))
            .await?
        {
            return Ok(Grab::Read(c));
        }
        let v = self
            .call("get_desktop_state", json!({"session": CAPTURE_SESSION}))
            .await?;
        let png = image_of(&v).ok_or("the driver returned no screenshot")?;
        let png = B64
            .decode(png)
            .map_err(|e| format!("decode screenshot: {e}"))?;
        let s = &v["structuredContent"];
        let shot_w = s["screenshot_width"].as_f64().unwrap_or(0.0);
        let full_w = s["screenshot_original_width"].as_f64().unwrap_or(shot_w);
        let factor = if full_w > 0.0 { shot_w / full_w } else { 1.0 };
        Ok(Grab::Driver(png, factor))
    }

    async fn steady_grab(&self, rect: [f64; 4]) -> Result<(Grab, Vec<([f64; 4], bool)>), String> {
        for _ in 0..MASK_TRIES {
            let before = self.mask_rects().await?;
            let grab = self.grab(rect).await?;
            let after = self.mask_rects().await?;
            if after == before {
                return Ok((grab, self.framed(after).await?));
            }
        }
        Err(WINDOWS_MOVING.to_owned())
    }

    async fn framed(
        &self,
        shown: Vec<([f64; 4], bool, Option<u32>)>,
    ) -> Result<Vec<([f64; 4], bool)>, String> {
        let out: Vec<u32> = shown.iter().filter(|s| !s.1).filter_map(|s| s.2).collect();
        let extents = if self.os == Os::Linux && !out.is_empty() {
            self.access
                .run(CALL_LIMIT, (), move |b| Ok(b.frame_extents(&out)))
                .await?
        } else {
            Vec::new()
        };
        let mut extents = extents.into_iter();
        Ok(shown
            .into_iter()
            .map(|(r, admitted, id)| match id {
                Some(_) if !admitted => (grown(r, extents.next().unwrap_or_default()), false),
                _ => (r, admitted),
            })
            .collect())
    }

    /// The image of the window titled `window`, as the driver captures that window alone, cropped to `rect` in its pixels; the masked screen there when, under an app allowlist, the driver says its image is the screen's.
    async fn window_shot(
        &self,
        window: &str,
        pid: Option<u32>,
        rect: [f64; 4],
    ) -> Result<Output, String> {
        let (f, w, rivals) = self.pick_window(Some(window), pid).await?;
        let key = window_key(&w)?;
        let stale = lock(&self.unseen)
            .get(&(key.0, key.1))
            .filter(|_| self.os == Os::Mac)
            .map(|u| {
                let app = w["app_name"].as_str().filter(|a| !a.is_empty());
                format!(
                    "pixels may be stale: {} repaints only when visible, and {}; do not conclude an action failed from this image",
                    app.unwrap_or("the app"),
                    u.why()
                )
            });
        let session = self.session.lock().await;
        let v = self
            .call("get_window_state", full_read(key.0, key.1))
            .await?;
        let _ = self.remember(key, &v, true);
        let k = image_scale(&v, key.1);
        drop(session);
        let (mut out, png) =
            if !self.allow.is_open() && v["structuredContent"]["screenshot_composited"] == true {
                self.screen_at(key.2, rect).await?
            } else {
                let png = image_of(&v).ok_or("the driver returned no screenshot of the window")?;
                let png = B64
                    .decode(png)
                    .map_err(|e| format!("decode screenshot: {e}"))?;
                let (width, height, png) = crop_png(&png, rect, 1.0, None).map_err(|e| {
                    if e == OFF_SCREEN {
                        "the rectangle is off the window".to_owned()
                    } else {
                        e
                    }
                })?;
                let mut out = sized(width, height);
                out["origin"] = json!([rect[0].max(0.0) as u32, rect[1].max(0.0) as u32]);
                if let Some(note) = stale {
                    out["stale"] = true.into();
                    out["note"] = note.into();
                } else if v["structuredContent"]["screenshot_composited"] == true {
                    out["note"] = SCREEN_COPY.into();
                }
                (out, png)
            };
        out["window_id"] = key.1.into();
        out["title"] = f.title.into();
        if rivals > 1 {
            out["matches"] = rivals.into();
        }
        if let Ok(k) = k {
            lock(&self.shot_size).insert((key.0, key.1), pixels(key.2, k));
        }
        Ok(delivered(&png, out))
    }

    async fn mask(
        &self,
        shown: Option<Vec<([f64; 4], bool)>>,
        factor: f64,
    ) -> Result<Option<Vec<([f64; 4], bool)>>, String> {
        let Some(mut mask) = shown else {
            return Ok(None);
        };
        let k = self.scale().await? * factor;
        for (rect, _) in &mut mask {
            *rect = rect.map(|v| v * k);
        }
        Ok(Some(mask))
    }

    async fn mask_rects(&self) -> Result<Vec<([f64; 4], bool, Option<u32>)>, String> {
        let mut windows = self.on_screen().await?;
        let frames = self.access.run(CALL_LIMIT, (), B::frames).await?;
        windows.sort_by_key(stacking);
        Ok(windows
            .into_iter()
            .map(|w| {
                let pid = w["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
                (
                    bounds(&w),
                    frame_of(&frames, pid).is_some_and(|f| self.allow.admits_frame(f)),
                    w["window_id"]
                        .as_u64()
                        .and_then(|id| u32::try_from(id).ok()),
                )
            })
            .collect())
    }
}

enum Grab {
    Read(Capture),
    Driver(Vec<u8>, f64),
}

struct Under {
    pid: i64,
    id: i64,
    bounds: [f64; 4],
    point: (f64, f64),
    raised: bool,
}

impl Under {
    fn of(w: &Value, point: (f64, f64)) -> Option<Self> {
        Some(Self {
            pid: w["pid"].as_i64()?,
            id: w["window_id"].as_i64()?,
            bounds: bounds(w),
            point,
            raised: layer(w) != 0,
        })
    }
}

/// The window of the last background click and its desk point, which typing into that window checks the focus against.
#[derive(Clone, Copy)]
struct Clicked {
    to: (i64, i64),
    at: (f64, f64),
}

struct Held {
    was: bool,
    holders: HashSet<String>,
}

struct Read {
    bounds: [f64; 4],
    k: (f64, f64),
    full: bool,
}

/// Why nobody sees a window, which its app then may not repaint.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Unseen {
    OffSpace,
    Hidden,
}

impl Unseen {
    fn why(self) -> &'static str {
        match self {
            Self::OffSpace => "the window is on another Space",
            Self::Hidden => "the window is minimized or hidden",
        }
    }
}

/// Moves a Linux launch into a systemd scope of its own; false when it stays in the daemon's cgroup.
#[cfg(target_os = "linux")]
pub(crate) async fn adopt(launched: Value) -> bool {
    tokio::spawn(async move {
        crate::scope::adopt(&launched).await.unwrap_or_else(|e| {
            eprintln!("desk: scope the launch: {e}");
            false
        })
    })
    .await
    .unwrap_or(false)
}

#[cfg(not(target_os = "linux"))]
pub(crate) async fn adopt(_: Value) -> bool {
    false
}

/// The name a `launch_app` call gets for `app`: on Linux, the desktop file id of the application whose menu name `app` repeats, else `app`.
#[cfg(target_os = "linux")]
pub(crate) fn launch_name(app: &str) -> Cow<'_, str> {
    crate::entry::id_for(app).map_or(Cow::Borrowed(app), Cow::Owned)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn launch_name(app: &str) -> Cow<'_, str> {
    Cow::Borrowed(app)
}

pub(crate) fn runs_app(window_app: &str, app: &str) -> bool {
    names_app(window_app, app) || names_app(window_app, &launch_name(app))
}

pub(crate) fn without_protocol_tail(text: &str) -> &str {
    let mut end = text.trim_end().len();
    let mut stripped = false;
    loop {
        let head = text[..end].trim_end();
        let Some(rest) = head.strip_suffix('>') else {
            break;
        };
        let Some(open) = rest.rfind("</") else {
            break;
        };
        let name = &rest[open + 2..];
        if name.is_empty()
            || name.contains(char::is_whitespace)
            || !PROTOCOL_TAGS.iter().any(|t| name.eq_ignore_ascii_case(t))
            || opens(&head[..open], name)
        {
            break;
        }
        end = open;
        stripped = true;
    }
    if stripped {
        text[..end].trim_end()
    } else {
        text
    }
}

/// Runs of `text` with at most [`RUN_CHARS`] distinct non-ASCII characters, one spare keycode each.
pub(crate) fn text_runs(text: &str) -> Vec<&str> {
    let (mut runs, mut start, mut seen) = (Vec::new(), 0, Vec::new());
    for (i, c) in text.char_indices() {
        if c.is_ascii() || seen.contains(&c) {
            continue;
        }
        if seen.len() == RUN_CHARS {
            runs.push(&text[start..i]);
            start = i;
            seen.clear();
        }
        seen.push(c);
    }
    if start < text.len() {
        runs.push(&text[start..]);
    }
    runs
}

/// Whether the typer typed `text`; a drop of this call stops it at its next key.
pub(crate) async fn xtest(typer: Typer, text: &str, turn: Option<Turn>) -> Result<bool, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let _cancel = Cancel(stop.clone());
    let (text, human) = (text.to_owned(), human());
    tokio::task::spawn_blocking(move || {
        let _turn = turn;
        typer(&text, human, &stop)
    })
    .await
    .map_err(|e| format!("XTest: {e}"))?
}

pub(crate) async fn ask_grab(grab: GrabCheck, target: Option<(i64, i64)>) -> Result<(), String> {
    tokio::task::spawn_blocking(move || grab(target))
        .await
        .map_err(|e| format!("XTest: {e}"))?
}

pub(crate) fn hold_for_hand(turn: &Turn) {
    let _ = HAND_TURN.try_with(|t| *t.borrow_mut() = Arc::downgrade(turn));
}

/// On a `human` call, the gesture for the desktop point of a click, scroll or drag, or for desktop keys the hand can press itself, with the reply for when it does.
pub(crate) fn human_gesture(tool: &str, req: &Value) -> Option<(Gesture, String)> {
    if !human() {
        return None;
    }
    if let Some(to) = pointer_point(tool, req) {
        let clicks = clicks(req).filter(|_| tool == "click");
        // the computer verbs turn "Sent screen-absolute click at (x, y)" into screenshot pixels, as for the driver's own reply
        let text = clicks.as_ref().map_or_else(String::new, |_| {
            format!(
                "Sent, effect not verified: Sent screen-absolute click at ({}, {}) at a person's pace.",
                to.0, to.1
            )
        });
        return Some((Gesture::Point(to, clicks), text));
    }
    let (keysyms, names) = desktop_keys(tool, req)?;
    let text =
        format!("Sent, effect not verified: Pressed desktop key {names} at a person's pace.");
    Some((Gesture::Keys(keysyms), text))
}

/// Moves the pointer along a person's path and presses what the hand can press itself at a person's pace, answering in place of the driver; none when it pressed nothing.
pub(crate) async fn human_press(
    hand: Hand,
    (gesture, text): (Gesture, String),
) -> Result<Option<Value>, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let _cancel = Cancel(stop.clone());
    let turn = HAND_TURN.try_with(|t| t.borrow().upgrade()).ok().flatten();
    let pressed = tokio::task::spawn_blocking(move || {
        let _turn = turn;
        hand(gesture, &stop)
    })
    .await
    .map_err(|e| format!("XTest: {e}"))??;
    Ok(pressed.then(|| {
        json!({"content": [{"type": "text", "text": text}], "structuredContent": {"effect": "unverifiable"}})
    }))
}

fn human() -> bool {
    HUMAN.try_with(|h| *h).unwrap_or(false)
}

/// The keysyms of a desktop press_key request and its key names, the held ones first; none for a key without one.
fn desktop_keys(tool: &str, req: &Value) -> Option<(Vec<u32>, String)> {
    if tool != "press_key" || !on_desktop(req) {
        return None;
    }
    let held = req["modifiers"].as_array().into_iter().flatten();
    let names: Vec<&str> = held
        .chain([&req["key"]])
        .map(Value::as_str)
        .collect::<Option<_>>()?;
    let keysyms = names.iter().map(|n| x_keysym(n)).collect::<Option<_>>()?;
    Some((keysyms, names.join("+")))
}

/// The clicks of a desktop click request that XTest can press as the driver would; none for a button or modifier it does not map.
fn clicks(req: &Value) -> Option<Clicks> {
    let button = match req["button"].as_str().unwrap_or("left") {
        "left" => 1,
        "middle" => 2,
        "right" => 3,
        _ => return None,
    };
    let count = match &req["count"] {
        Value::Null => 1,
        c => u32::try_from(c.as_u64()?)
            .ok()
            .filter(|c| (1..=3).contains(c))?,
    };
    let modifiers = match &req["modifier"] {
        Value::Null => Vec::new(),
        Value::Array(m) => m
            .iter()
            .map(|m| match m.as_str()? {
                "ctrl" => x_keysym("ctrl"),
                "shift" => x_keysym("shift"),
                "alt" => x_keysym("alt"),
                _ => None,
            })
            .collect::<Option<_>>()?,
        _ => return None,
    };
    Some(Clicks {
        button,
        count,
        modifiers,
    })
}

fn pointer_point(tool: &str, req: &Value) -> Option<(f64, f64)> {
    let (x, y) = match tool {
        "click" | "scroll" => ("x", "y"),
        "drag" => ("from_x", "from_y"),
        _ => return None,
    };
    req[x]
        .as_f64()
        .zip(req[y].as_f64())
        .filter(|_| on_desktop(req))
}

fn on_desktop(req: &Value) -> bool {
    req["scope"] == "desktop" || req["target"]["kind"] == "desktop"
}

fn off_desk((x, y): (f64, f64), size: &Value, verb: &str) -> Option<String> {
    let (w, h) = (size["width"].as_f64()?, size["height"].as_f64()?);
    if (0.0..w).contains(&x.round()) && (0.0..h).contains(&y.round()) {
        return None;
    }
    Some(format!(
        "({x},{y}) is off the screen, which is {w}x{h} desk pixels over every display (x 0 to {}, y 0 to {}); the {verb} did not run, and nothing was sent: use a point inside it",
        w - 1.0,
        h - 1.0
    ))
}

fn opens(prelude: &str, name: &str) -> bool {
    let prelude = prelude.to_ascii_lowercase();
    let tag = format!("<{}", name.to_ascii_lowercase());
    prelude.match_indices(&tag).any(|(i, _)| {
        prelude[i + tag.len()..]
            .chars()
            .next()
            .is_none_or(|c| c == '>' || c.is_whitespace())
    })
}

fn names_app(window_app: &str, wanted: &str) -> bool {
    let (have, want) = (words(window_app), words(wanted));
    !have.is_empty()
        && !want.is_empty()
        && (want.iter().all(|w| have.iter().any(|h| part_of_word(h, w)))
            || have.iter().all(|h| want.contains(h)))
}

fn part_of_word(word: &str, part: &str) -> bool {
    word == part
        || (part.len() >= 3
            && word
                .strip_prefix(part)
                .is_some_and(|rest| rest.starts_with(char::is_alphanumeric)))
        || (part.len() >= 4 && word.ends_with(part))
}

fn words(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphanumeric() && c != '+')
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn shown<B: Access>(b: &mut B, background: bool) -> Result<Vec<Frame>, String> {
    let mut frames = b.frames()?;
    if background {
        frames.extend(b.off_space());
    }
    Ok(frames)
}

/// The windows a call picks from: the app of `pid` alone, unless the allowlist needs every window to judge the call.
fn frames<B: Access>(b: &mut B, pid: Option<u32>, allow: &Allow) -> Result<Vec<Frame>, String> {
    match pid {
        Some(p) if allow.is_open() => b.frames_of(p),
        _ => b.frames(),
    }
}

fn holding<B: Access>(
    b: &mut B,
    frames: &[Frame],
    window: Option<&str>,
    pid: Option<u32>,
    (x, y): (i32, i32),
) -> Option<Result<Frame, String>> {
    let want = window?;
    let alike: Vec<&Frame> = (0..TITLE_TIERS)
        .map(|tier| {
            frames
                .iter()
                .filter(|f| {
                    pid.is_none_or(|p| f.pid == Some(p)) && title_matches(tier, &f.title, want)
                })
                .collect::<Vec<_>>()
        })
        .find(|alike| !alike.is_empty())?;
    if alike.len() < 2 {
        return None;
    }
    let held: Vec<&Frame> = alike
        .iter()
        .copied()
        .filter(|f| {
            b.node(&f.id, Extras::FRAME, 0)
                .ok()
                .and_then(|n| n.bounds)
                .is_some_and(|[l, t, w, h]| x >= l && x < l + w && y >= t && y < t + h)
        })
        .collect();
    Some(match held.as_slice() {
        [one] => Ok(Frame::clone(one)),
        _ => Err(format!(
            "{} windows match the title {want:?}, and their bounds do not single out the one at the point; give one of them a title of its own",
            alike.len()
        )),
    })
}

fn check_process<B: Access>(b: &mut B, allow: &Allow, pid: Option<u32>) -> Result<(), String> {
    let frames = pid.map_or(Ok(Vec::new()), |p| b.frames_of(p))?;
    allow.check_frame(frame_of(&frames, pid))
}

fn pick<B: Access>(
    b: &mut B,
    allow: &Allow,
    background: bool,
    frames: Vec<Frame>,
    window: Option<&str>,
    pid: Option<u32>,
) -> Result<(Frame, usize), String> {
    let rivals = window.map_or(1, |want| {
        window::rivals(frames.iter().filter(|f| allow.admits_frame(f)), want, pid)
    });
    let frame = allow.pick(frames, window, pid).map_err(|e| {
        let want = window.unwrap_or_default();
        let named = |f: &Frame| {
            pid.is_none_or(|p| f.pid == Some(p)) && title_matches(TITLE_TIERS - 1, &f.title, want)
        };
        window
            .and_then(|_| away(b, allow, background, named))
            .unwrap_or(e)
    })?;
    Ok((frame, rivals))
}

fn pick_id_or_title<B: Access>(
    b: &mut B,
    allow: &Allow,
    background: bool,
    frames: Vec<Frame>,
    id: Option<&str>,
    window: Option<&str>,
    pid: Option<u32>,
) -> Result<(Frame, usize), String> {
    let Some(id) = id else {
        return pick(b, allow, background, frames, window, pid);
    };
    let Some(f) = frames.into_iter().find(|f| f.id == id) else {
        return Err(
            away(b, allow, background, |f| f.id == id).unwrap_or_else(|| format!("no window {id}"))
        );
    };
    allow.check_frame(Some(&f))?;
    Ok((f, 1))
}

fn away<B: Access>(
    b: &mut B,
    allow: &Allow,
    background: bool,
    named: impl Fn(&Frame) -> bool,
) -> Option<String> {
    if !background {
        return None;
    }
    let f = b
        .off_space()
        .into_iter()
        .find(|f| allow.admits_frame(f) && named(f))?;
    Some(format!(
        "window {:?} is on another Space: {ANOTHER_SPACE}",
        f.title
    ))
}

fn live(frame: Frame, os: Os) -> Result<Frame, String> {
    if frame.stale {
        let froze = if os == Os::Linux { ACTION_FROZE } else { "" };
        return Err(format!(
            "window list is stale: {:?} did not answer in time, so its app is busy or hung; wait and retry, or close the app{froze}",
            frame.title
        ));
    }
    Ok(frame)
}

fn delivered(png: &[u8], out: Value) -> Output {
    Output {
        text: out.to_string(),
        image_b64: Some(B64.encode(png)),
        ..Output::default()
    }
}

fn sized(w: u32, h: u32) -> Value {
    json!({"ok": true, "width": w, "height": h})
}

/// The last characters of the last line of `text`, which a field holds once it has read the typing.
fn typed_tail(text: &str) -> Option<String> {
    let line = text.rsplit('\n').next()?.trim_end_matches('\r');
    let n = line.chars().count();
    (n > 0).then(|| line.chars().skip(n.saturating_sub(TYPE_TAIL)).collect())
}

fn labeled<'a>(elements: &'a [Value], role: &str, names: &[&str]) -> Option<(&'a str, &'a str)> {
    let in_combo = |e: &Value| {
        e["parent_index"].as_u64().is_some_and(|p| {
            elements
                .iter()
                .any(|x| x["element_index"] == p && x["role"] == "ComboBox")
        })
    };
    names.iter().find_map(|name| {
        elements.iter().find_map(|e| {
            let (label, token) = (e["label"].as_str()?, e["element_token"].as_str()?);
            (e["role"] == role
                && label.replace('&', "").trim_end_matches(':') == *name
                && (role != "Button" || !in_combo(e)))
            .then_some((token, label))
        })
    })
}

fn read_back(set: &Value, name: &str) -> bool {
    let c = &set["structuredContent"];
    let quoted = format!("'{name}'");
    c["effect"] == "confirmed"
        && c["evidence"].as_array().into_iter().flatten().any(|e| {
            e["kind"] == "value_readback"
                && e["detail"].as_str().is_some_and(|d| d.contains(&quoted))
        })
}

fn at_lock(os: Os, e: String) -> String {
    if os == Os::Mac && e.contains("cannot receive input: the screen is locked") {
        format!("{e}; {LOCKED_SCREEN}")
    } else {
        e
    }
}

/// The get_desktop_state request for the primary display's size and scale factor, which takes no capture.
fn display_only() -> Value {
    json!({"metadata_only": "display"})
}

fn is_windows_terminal(w: &Value) -> bool {
    w["app_name"].as_str().is_some_and(|a| {
        a.trim_end_matches(".exe")
            .eq_ignore_ascii_case("WindowsTerminal")
    })
}

fn sheet_window<'a>(frames: &'a [Frame], f: &'a Frame) -> Option<&'a Frame> {
    let mut at = f;
    while let Some(owner) = &at.owner {
        at = frames.iter().find(|w| &w.id == owner)?;
    }
    Some(at)
}

/// Whether `frames` hold driver window `w` as an unowned top-level window: by window number where frames carry one, else by title.
fn lists_top_level(frames: &[Frame], w: &Value) -> bool {
    let pid = w["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
    let number = w["window_id"].as_u64().and_then(|n| u32::try_from(n).ok());
    let title = w["title"].as_str().unwrap_or_default().trim();
    frames.iter().any(|f| {
        f.pid == pid
            && f.owner.is_none()
            && f.number
                .map_or_else(|| f.title.trim() == title, |n| Some(n) == number)
    })
}

fn raised_app<B: Access>(e: &str, (pid, _): (i64, i64)) -> bool {
    e.contains(NOT_ORDINARY) && u32::try_from(pid).is_ok_and(B::lists_raised)
}

fn plain(req: &Value) -> Option<(f64, f64)> {
    let is_plain = req.get("button").is_none()
        && req.get("modifier").is_none()
        && req["count"].as_u64().is_none_or(|n| n == 1);
    req["x"]
        .as_f64()
        .zip(req["y"].as_f64())
        .filter(|_| is_plain)
}

fn stayed_behind(came: Option<bool>) -> Option<String> {
    (came == Some(false)).then(|| BEHIND_SENT.to_owned())
}

fn target_of((pid, window_id): (i64, i64)) -> Value {
    json!({"pid": pid, "window_id": window_id})
}

fn window_key(w: &Value) -> Result<(i64, i64, [f64; 4]), String> {
    w["pid"]
        .as_i64()
        .zip(w["window_id"].as_i64())
        .map(|(pid, id)| (pid, id, bounds(w)))
        .ok_or_else(|| "the driver lists the window without its pid or window id".to_owned())
}

fn full_read(pid: i64, id: i64) -> Value {
    json!({
        "session": WINDOW_SESSION,
        "pid": pid,
        "window_id": id,
        "include_accessibility_tree": false,
        "max_image_dimension": 0
    })
}

fn refuses_pointer(v: &Value) -> bool {
    v["structuredContent"]["background_input"]["routes"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|r| r["route"] == "window_pointer" && r["status"] == "refused")
}

/// The image pixels per point of driver read `v` of window `id`, across and down.
fn image_scale(v: &Value, id: i64) -> Result<(f64, f64), String> {
    let c = &v["structuredContent"];
    let ratio = |px: &str, pt: &str| {
        c[px]
            .as_f64()
            .zip(c["window_bounds"][pt].as_f64())
            .filter(|&(_, pt)| pt > 0.0)
            .map(|(px, pt)| px / pt)
            .ok_or_else(|| format!("get_window_state of window {id} has no {px}"))
    };
    Ok((
        ratio("screenshot_width", "width")?,
        ratio("screenshot_height", "height")?,
    ))
}

fn pixels(bounds: [f64; 4], (kx, ky): (f64, f64)) -> [f64; 2] {
    [(bounds[2] * kx).round(), (bounds[3] * ky).round()]
}

/// A driver window's layer, 0 when the driver gives none, as on Linux.
fn layer(w: &Value) -> i64 {
    w["layer"].as_i64().unwrap_or(0)
}

fn stacking(w: &Value) -> (i64, i64) {
    (layer(w), w["z_index"].as_i64().unwrap_or(i64::MIN))
}

fn on_screen_of(os: Os, mut all: Vec<Value>) -> Vec<Value> {
    all.retain(|w| match os {
        Os::Mac => !w["z_index"].is_null(),
        Os::Windows | Os::Linux => w["is_on_screen"] != false,
    });
    all
}

/// Whether a title or pid may pick macOS driver window `w` of `all`: one on screen, or one off screen in a known Space; one off screen on this Space gives way to a window of its process and title on screen or on another Space.
fn pickable(w: &Value, all: &[Value]) -> bool {
    let shown = |o: &Value| o["is_on_screen"] != false;
    shown(w)
        || (!w["on_current_space"].is_null()
            && (w["on_current_space"] != true
                || !all.iter().any(|o| {
                    o["pid"] == w["pid"] && o["title"] == w["title"] && (shown(o) || off_space(o))
                })))
}

fn off_space(w: &Value) -> bool {
    w["on_current_space"] == false && w["space_ids"].as_array().is_some_and(|s| !s.is_empty())
}

fn unseen_of(w: &Value, mac: bool) -> Option<Unseen> {
    if off_space(w) {
        return Some(Unseen::OffSpace);
    }
    (mac && w["is_on_screen"] == false).then_some(Unseen::Hidden)
}

fn holds(n: &Node, (x, y): (f64, f64)) -> Option<bool> {
    let [l, t, w, h] = n.bounds?.map(f64::from);
    Some(x >= l && x < l + w && y >= t && y < t + h)
}

fn weakest(seen: &mut Option<Value>, out: &Value) {
    if let Some(note) = out["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["text"].as_str())
        .find(|t| t.contains(auto::MAC_MENU_OPEN))
    {
        seen.get_or_insert_with(|| json!({}))["menu_open"] = note.into();
    }
    let c = &out["structuredContent"];
    let Some(effect) = c["effect"].as_str() else {
        return;
    };
    let rank = |e: &str| EFFECTS.iter().position(|&x| x == e).unwrap_or(1);
    if seen
        .as_ref()
        .and_then(|s| s["effect"].as_str())
        .is_some_and(|was| rank(was) >= rank(effect))
    {
        return;
    }
    let v = seen.get_or_insert_with(|| json!({}));
    v["effect"] = effect.into();
    let escalation = &c["escalation"];
    if escalation.is_object() {
        v["escalation"] = json!({"reason": escalation["reason"], "target": escalation["target"]});
    } else if let Some(v) = v.as_object_mut() {
        v.remove("escalation");
    }
}

fn with_effect(mut out: Output, effect: Option<Value>) -> Output {
    if let Some(Value::Object(e)) = effect
        && let Ok(Value::Object(mut v)) = serde_json::from_str::<Value>(&out.text)
    {
        v.extend(e);
        out.text = Value::Object(v).to_string();
    }
    out
}

fn ok_with(unverified: Option<String>) -> String {
    match unverified {
        Some(note) => {
            Value::from_iter([("ok", Value::from(true)), ("unverified", note.into())]).to_string()
        }
        None => OK.to_owned(),
    }
}

fn framed<'a>(f: &Frame, listed: &'a [Value], tiers: usize) -> Vec<&'a Value> {
    if let Some(n) = f.number {
        return listed
            .iter()
            .filter(|r| r["window_id"].as_u64() == Some(n.into()))
            .collect();
    }
    let titled = |r: &Value, tier| {
        r["pid"].as_u64() == f.pid.map(u64::from)
            && title_matches(tier, r["title"].as_str().unwrap_or_default(), &f.title)
    };
    (0..tiers)
        .map(|t| listed.iter().filter(|r| titled(r, t)).collect::<Vec<_>>())
        .find(|m| !m.is_empty())
        .unwrap_or_default()
}

fn fitting<'a>(os: Os, frame: Option<[i32; 4]>, scale: f64, same: &[&'a Value]) -> Vec<&'a Value> {
    let tiers: &[[f64; 4]] = match os {
        Os::Windows => &[[FRAME_BORDER; 4]],
        Os::Linux => &[
            [2.0; 4],
            [FRAME_BORDER, TITLE_BAR, FRAME_BORDER, FRAME_BORDER],
        ],
        Os::Mac => &[[2.0; 4]],
    };
    let fits = |w: &Value, border: [f64; 4]| {
        let [x, y, width, height] = bounds(w);
        frame.is_some_and(|[l, t, fw, fh]| {
            let [l, t, r, b] = [l, t, l + fw, t + fh].map(|v| f64::from(v) / scale);
            [x - l, y - t, r - x - width, b - y - height]
                .iter()
                .zip(border)
                .all(|(d, most)| (-2.0..=most).contains(d))
        })
    };
    tiers
        .iter()
        .map(|&t| {
            same.iter()
                .copied()
                .filter(|w| fits(w, t))
                .collect::<Vec<_>>()
        })
        .find(|m| !m.is_empty())
        .unwrap_or_default()
}

fn bounds(w: &Value) -> [f64; 4] {
    let b = &w["bounds"];
    ["x", "y", "width", "height"].map(|k| b[k].as_f64().unwrap_or(0.0))
}

fn grown([x, y, w, h]: [f64; 4], extents: [u32; 4]) -> [f64; 4] {
    let [l, r, t, b] = extents.map(f64::from);
    [x - l, y - t, w + l + r, h + t + b]
}

/// One line per node: `- role "name" [disabled] [checked] [shortcut] [id=ID]: "value"`, indented by depth.
fn outline(nodes: &[Node], max_chars: usize) -> String {
    let mut out = String::new();
    for n in nodes {
        let _ = write!(out, "{:indent$}- {}", "", n.role, indent = n.depth * 2);
        if !n.name.is_empty() {
            let _ = write!(out, " \"{}\"", quote(&n.name, max_chars));
        }
        for state in ["disabled", "checked", "mixed"] {
            if n.has(state) {
                let _ = write!(out, " [{state}]");
            }
        }
        if let Some(k) = n.keys.as_ref().or(n.shortcut.as_ref()) {
            let _ = write!(out, " [{k}]");
        }
        if !n.id.is_empty() {
            let _ = write!(out, " [id={}]", n.id);
        }
        if let Some(value) = &n.value {
            let _ = write!(out, ": \"{}\"", quote(value, max_chars));
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::VecDeque;
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, OnceLock};

    use desk_core::text::clip;
    use desk_core::wire::{Call, INTO_PASSWORD_FIELD};

    use super::*;
    use crate::model::{MAX_IDS, Tree, evict_ids, lookup};
    use crate::press::ACT_TIMED_OUT;
    use crate::server::Handler;

    const PID_CALLS: [(&str, &str); 4] = [
        ("desk_snapshot", r#"{"pid": 4}"#),
        ("desk_find", r#"{"name": "Save", "pid": 4}"#),
        ("desk_at", r#"{"x": 1, "y": 1, "pid": 4}"#),
        ("desk_close", r#"{"window": "Notepad", "pid": 4}"#),
    ];

    const CLASS_REFUSED: &str = "Background delivery is not available for target window class 'Chrome_WidgetWin_1' on this event kind (key_combo). Act on the element by its element_token from get_window_state if it has one. Retry this action with delivery_mode:\"foreground\" otherwise.";
    const MENU_REFUSED: &str = "Select All is disabled. invoke_menu does not activate a background app: macOS keeps this menu item unavailable while the app is behind the user's window. If the user allows it, call bring_to_front for this window first, then invoke_menu, or send the app's keyboard shortcut with hotkey and delivery_mode:\"foreground\".";
    const QT5_UNKNOWN: &str = "the Qt5 AT-SPI write had started, but the Qt5 route ran out of time; whether the text landed is unknown. Read the field back (get_window_state) before typing again.";
    const CLICK_UNKNOWN: &str = "the AT-SPI action for the point (50, 50) was sent, but the action timed out; whether it took effect is unknown. Refresh state (get_window_state or a screenshot) before clicking again.";
    const STALE_WINDOW: &str =
        "Window target pid 4, window_id 1 is stale or no longer running; refresh list_windows.";
    const LAUNCH_UNCONFIRMED: &str = "'gedit' was handed off for D-Bus activation but no new window appeared within 10s; the launch could not be confirmed. Call list_windows to check whether it started anyway, or retry.";
    const NOTEPAD: (i64, &str) = (4, "Untitled - Notepad");
    const LONG_TITLE: &str = "Example Competitive Analysis: Pricing and GTM (October 2026) - Example Docs - Google Chrome \u{2013} Work (example.com)";

    static PAGE_LIT: AtomicBool = AtomicBool::new(false);
    static LAUNCHED: AtomicBool = AtomicBool::new(false);
    static STOPPED: AtomicBool = AtomicBool::new(false);
    static GLIDES: Mutex<Vec<(f64, f64)>> = Mutex::new(Vec::new());
    static TYPED_HUMAN: Mutex<Vec<bool>> = Mutex::new(Vec::new());
    static SENT_ORDER: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static PRESSED: Mutex<Vec<Gesture>> = Mutex::new(Vec::new());
    static FLOATING: Mutex<VecDeque<Vec<Value>>> = Mutex::new(VecDeque::new());

    macro_rules! idle {
        (tree) => {
            fn tree(&mut self, frame: &Frame, _: Extras) -> Result<Tree, String> {
                Ok(Tree {
                    frame: frame.clone(),
                    ..Tree::default()
                })
            }
        };
        (ancestors) => {
            fn ancestors(&mut self, _: &str) -> Result<Vec<String>, String> {
                Ok(Vec::new())
            }
        };
        (at) => {
            fn at(&mut self, _: &str, _: i32, _: i32) -> Result<Option<String>, String> {
                Ok(None)
            }
        };
        (act_ok) => {
            fn act(&mut self, _: &str, _: Act) -> Result<bool, String> {
                Ok(true)
            }
        };
        (act_no) => {
            fn act(&mut self, _: &str, _: Act) -> Result<bool, String> {
                Ok(false)
            }
        };
        (close) => {
            fn close(&mut self, _: &Frame) -> Result<(), String> {
                Ok(())
            }
        };
        ($($name:ident)+) => { $(idle!($name);)+ };
    }

    macro_rules! as_apps {
        () => {
            fn tree(&mut self, frame: &Frame, extras: Extras) -> Result<Tree, String> {
                Apps.tree(frame, extras)
            }

            fn node(&mut self, id: &str, extras: Extras, chars: usize) -> Result<Node, String> {
                Apps.node(id, extras, chars)
            }

            fn ancestors(&mut self, id: &str) -> Result<Vec<String>, String> {
                Apps.ancestors(id)
            }

            fn at(&mut self, window: &str, x: i32, y: i32) -> Result<Option<String>, String> {
                Apps.at(window, x, y)
            }

            fn act(&mut self, id: &str, act: Act) -> Result<bool, String> {
                Apps.act(id, act)
            }

            fn close(&mut self, frame: &Frame) -> Result<(), String> {
                Apps.close(frame)
            }
        };
    }

    #[test]
    fn an_outline_shows_a_linux_raw_key_binding_in_place_of_the_shortcut() {
        let n = |keys: Option<&str>| Node {
            id: "1.2/3".into(),
            role: "menuitem",
            name: "Save".into(),
            shortcut: Some("ctrl+s".into()),
            keys: keys.map(str::to_owned),
            ..Node::default()
        };
        assert_eq!(
            outline(&[n(Some("<Alt>s;;<Control>s"))], 80),
            "- menuitem \"Save\" [<Alt>s;;<Control>s] [id=1.2/3]\n"
        );
        assert_eq!(
            outline(&[n(None)], 80),
            "- menuitem \"Save\" [ctrl+s] [id=1.2/3]\n"
        );
    }

    #[tokio::test]
    async fn the_window_list_marks_the_windows_of_the_desktop_shell() {
        let desk = Desk::new(
            || {
                Ok(Stub {
                    frames: vec![
                        frame("4/1", "Untitled - Notepad", 4, true, Some("Notepad")),
                        frame("8/1", "Desktop", 8, false, Some("xfdesktop")),
                        frame("9/1", "", 9, false, Some("xfce4-panel")),
                    ],
                    shells: vec![8, 9],
                    ..Stub::default()
                })
            },
            Slow(Arc::default()),
            Os::Mac,
        );
        let out = desk.run("desk_windows", json!({})).await.unwrap().text;
        let listed: Vec<Value> = serde_json::from_str(&out).unwrap();
        let shell: Vec<(&str, bool)> = listed
            .iter()
            .map(|w| (w["id"].as_str().unwrap(), w["shell"] == true))
            .collect();
        assert_eq!(shell, [("4/1", false), ("8/1", true), ("9/1", true)]);
        assert!(listed[0].get("shell").is_none(), "{out}");
    }

    #[tokio::test]
    async fn the_window_list_names_the_window_a_modal_dialog_blocks_also_when_the_screen_shows_it()
    {
        const DOC: &str = "Untitled 1 - Mousepad";
        let desk = Desk::new(
            || {
                let modal = |title: &str, place: Option<&str>| Modal {
                    title: title.to_owned(),
                    pid: Some(4),
                    owner: DOC.to_owned(),
                    place: place.map(str::to_owned),
                };
                Ok(Stub {
                    frames: vec![
                        frame("4/1", DOC, 4, true, None),
                        frame("4/2", "Save As", 4, false, None),
                        frame("4/3", "Encoding", 4, false, None),
                        frame("5/1", "Save As", 5, false, None),
                    ],
                    modals: vec![modal("Save As", None), modal("Encoding", Some("hidden"))],
                    ..Stub::default()
                })
            },
            Slow(Arc::default()),
            Os::Linux,
        );
        let out = desk.run("desk_windows", json!({})).await.unwrap().text;
        let listed: Vec<Value> = serde_json::from_str(&out).unwrap();
        let marks: Vec<_> = listed
            .iter()
            .map(|w| (w["blocks"].as_str(), w["modal"].as_str()))
            .collect();
        assert_eq!(
            marks,
            [
                (None, None),
                (Some(DOC), None),
                (Some(DOC), Some("hidden")),
                (None, None)
            ]
        );
    }

    #[tokio::test]
    async fn an_alert_listed_under_another_title_blocks_the_owner_of_its_modal_dialog() {
        let desk = Desk::new(
            || {
                let alert = |id: &str, title: &str, pid: u32| Frame {
                    role: "alert",
                    ..frame(id, title, pid, false, None)
                };
                let modal = |title: &str, owner: &str| Modal {
                    title: title.to_owned(),
                    pid: Some(4),
                    owner: owner.to_owned(),
                    place: Some("hidden".to_owned()),
                };
                Ok(Stub {
                    frames: vec![
                        frame("4/1", "Notes", 4, true, None),
                        alert("4/2", "Question", 4),
                        alert("4/3", "Encoding", 4),
                        alert("5/1", "Question", 5),
                    ],
                    modals: vec![modal("Encoding", "Save As"), modal("Save Changes", "Notes")],
                    ..Stub::default()
                })
            },
            Slow(Arc::default()),
            Os::Linux,
        );
        let out = desk.run("desk_windows", json!({})).await.unwrap().text;
        let listed: Vec<Value> = serde_json::from_str(&out).unwrap();
        let marks: Vec<_> = listed
            .iter()
            .map(|w| (w["blocks"].as_str(), w["modal"].as_str()))
            .collect();
        assert_eq!(
            marks,
            [
                (None, None),
                (Some("Notes"), None),
                (Some("Save As"), Some("hidden")),
                (None, None)
            ]
        );
    }

    #[tokio::test]
    async fn the_unanswered_front_window_is_named_only_for_an_allowed_app() {
        let busy = || {
            Ok(Stub {
                unanswered: Some(frame(
                    "",
                    "answers.xlsx - LibreOffice Calc",
                    5173,
                    false,
                    Some("soffice.bin"),
                )),
                ..Stub::default()
            })
        };
        let open = Desk::new(busy, Slow(Arc::default()), Os::Linux);
        let out = open.run("desk_unanswered", json!({})).await.unwrap().text;
        let front: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            (&front["title"], &front["pid"], &front["app"]),
            (
                &json!("answers.xlsx - LibreOffice Calc"),
                &json!(5173),
                &json!("soffice.bin")
            ),
            "{out}"
        );
        let gated = Desk::new(busy, Slow(Arc::default()), Os::Linux).allow(&["mousepad".into()]);
        assert_eq!(
            gated.run("desk_unanswered", json!({})).await.unwrap().text,
            "null"
        );
        let none = Desk::new(|| Ok(Stub::default()), Slow(Arc::default()), Os::Linux);
        assert_eq!(
            none.run("desk_unanswered", json!({})).await.unwrap().text,
            "null"
        );
    }

    #[tokio::test]
    async fn auto_input_refused_before_any_was_sent_fronts_its_window_and_runs_once_in_the_foreground()
     {
        for os in [Os::Windows, Os::Linux] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || Ok(Apps),
                Refuses(
                    Behind(Arc::clone(&calls)),
                    |t, _| t == "press_key",
                    CLASS_REFUSED,
                ),
                os,
            )
            .background(true)
            .auto(true);
            let key = json!({"keys": "ctrl+a", "window": "Untitled - Notepad"});
            let out = desk.run("desk_key", key).await;
            assert!(out.is_ok(), "{os:?}: {out:?}");
            let v: Value = serde_json::from_str(&out.unwrap().text).unwrap();
            assert_eq!(v["input"], "foreground", "{os:?}: {v}");
            assert_eq!(
                order(&calls),
                [
                    "press_key background",
                    "bring_to_front -",
                    "press_key desktop"
                ],
                "{os:?}"
            );
            let raised = sent(&calls, "bring_to_front");
            assert_eq!(raised[0]["window_id"], 1, "{os:?}");
        }
    }

    #[tokio::test]
    async fn a_driver_error_names_the_desk_verb_where_the_driver_names_its_own_read() {
        let typed = json!({"text": "abc", "window": "Untitled - Notepad"});
        let clicked = json!({"x": 50.0, "y": 50.0, "window": "Untitled - Notepad"});
        for (verb, args, tool, text, want) in [
            (
                "desk_type",
                typed,
                "type_text",
                QT5_UNKNOWN,
                "Read the field back (desk snapshot) before typing again",
            ),
            (
                "desk_click",
                clicked,
                "click",
                CLICK_UNKNOWN,
                "Refresh state (desk snapshot or a screenshot) before clicking again",
            ),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || Ok(Apps),
                Refuses(
                    Behind(Arc::clone(&calls)),
                    |t, _| t == "type_text" || t == "click",
                    text,
                ),
                Os::Linux,
            )
            .background(true);
            let err = desk.run(verb, args).await.unwrap_err();
            assert!(err.contains(want), "{err}");
            assert!(!err.contains("get_window_state"), "{err}");
            assert_eq!(sent(&calls, tool).len(), 1, "{verb}");
        }
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Apps),
            Fails(Behind(Arc::clone(&calls)), "launch_app", LAUNCH_UNCONFIRMED),
            Os::Linux,
        );
        let err = desk
            .run("desk_launch", json!({"app": "gedit"}))
            .await
            .unwrap_err();
        assert!(err.contains("Call desk windows to check"), "{err}");
        assert!(!err.contains("list_windows"), "{err}");
    }

    #[tokio::test]
    async fn a_desk_read_that_fails_keeps_the_name_of_the_call_desk_made_and_names_desk_windows() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Apps),
            Fails(Behind(Arc::clone(&calls)), "get_window_state", STALE_WINDOW),
            Os::Linux,
        );
        let err = desk
            .run("desk_shot", json!({"window": "Untitled - Notepad"}))
            .await
            .unwrap_err();
        assert!(
            err.contains("get_window_state: Window target pid 4"),
            "{err}"
        );
        assert!(err.contains("refresh desk windows"), "{err}");
        assert!(!err.contains("list_windows"), "{err}");
        assert_eq!(sent(&calls, "get_window_state").len(), 1);
    }

    #[tokio::test]
    async fn an_auto_macos_key_whose_menu_item_is_disabled_in_the_background_runs_once_in_the_foreground()
     {
        let key = json!({"keys": "cmd+a", "window": "Untitled - Notepad"});
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Apps),
            Refuses(
                Behind(Arc::clone(&calls)),
                |t, _| t == "press_key",
                MENU_REFUSED,
            ),
            Os::Mac,
        )
        .background(true)
        .auto(true);
        let v = ran(&desk, "desk_key", key.clone()).await;
        assert_eq!(v["input"], "foreground", "{v}");
        assert_eq!(
            order(&calls),
            [
                "press_key background",
                "bring_to_front -",
                "press_key desktop"
            ]
        );
        let calls = Arc::new(Mutex::new(Vec::new()));
        let behind = Desk::new(
            || Ok(Apps),
            Refuses(
                Behind(Arc::clone(&calls)),
                |t, _| t == "press_key",
                MENU_REFUSED,
            ),
            Os::Mac,
        )
        .background(true);
        let err = behind.run("desk_key", key).await.unwrap_err();
        assert!(err.contains(MENU_REFUSED), "{err}");
        assert_eq!(order(&calls), ["press_key background"]);
    }

    #[tokio::test]
    async fn an_auto_pointer_call_by_pid_alone_runs_in_the_foreground_among_several_windows_of_that_pid()
     {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let driver = Twins(Arc::clone(&calls), 900.0, "Untitled - Notepad", 0.0);
        let desk = Desk::new(|| Ok(TwinDocs::new(true, true, false)), driver, Os::Windows)
            .background(true)
            .auto(true);
        desk.run(
            "desk_drag",
            json!({"x": 10.0, "y": 10.0, "to_x": 20.0, "to_y": 20.0, "pid": 4}),
        )
        .await
        .unwrap();
        assert_eq!(sent(&calls, "drag").len(), 1);
        let err = desk
            .run("desk_act", json!({"id": "x9", "action": "focus"}))
            .await
            .unwrap_err();
        assert_eq!(err, BACKGROUND_UIA);
        assert!(sent(&calls, "bring_to_front").is_empty());
    }

    #[tokio::test]
    async fn an_auto_drag_by_a_title_twins_share_names_a_way_out_drag_has() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let driver = Twins(Arc::clone(&calls), 900.0, "Untitled - Notepad", 0.0);
        let desk = Desk::new(|| Ok(TwinDocs::new(true, true, false)), driver, Os::Windows)
            .background(true)
            .auto(true);
        let start = "2 windows match the title \"Untitled - Notepad\", so nothing was sent: ";
        for (pid, ending) in [(Some(4), FOCUS_THEN_PID), (None, window::BY_TITLE)] {
            let mut drag = json!({"x": 10.0, "y": 10.0, "to_x": 20.0, "to_y": 20.0, "window": "Untitled - Notepad"});
            drag["pid"] = pid.into();
            let err = desk.run("desk_drag", drag).await.unwrap_err();
            assert_eq!(err, format!("{start}{ending}"), "{pid:?}");
        }
        assert!(sent(&calls, "drag").is_empty());
    }

    #[tokio::test]
    async fn an_empty_window_title_names_only_an_untitled_window() {
        for tool in ["desk_focus", "desk_key"] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let driver = Twins(Arc::clone(&calls), 900.0, "Untitled - Notepad", 0.0);
            let desk = Desk::new(|| Ok(TwinDocs::new(true, true, false)), driver, Os::Windows);
            let err = desk
                .run(tool, json!({"window": "", "keys": "a"}))
                .await
                .unwrap_err();
            assert!(
                err.starts_with("no window \"\"; windows: "),
                "{tool}: {err}"
            );
            assert!(
                calls
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|(t, _)| t == "list_windows"),
                "{tool}"
            );
        }
        let untitled = vec![
            frame("t", "Untitled - Notepad", 4, true, None),
            frame("u", "", 4, false, None),
        ];
        assert_eq!(
            window::pick(untitled, Some(""), None).map(|f| f.id),
            Ok("u".to_owned())
        );
    }

    #[tokio::test]
    async fn an_auto_act_refused_in_the_background_fronts_its_own_one_of_two_same_titled_windows() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let driver = Twins(Arc::clone(&calls), 900.0, "Untitled - Notepad", 0.0);
        let desk = Desk::new(|| Ok(TwinDocs::new(true, true, false)), driver, Os::Windows)
            .background(true)
            .auto(true);
        let v = ran(&desk, "desk_act", json!({"id": "b3", "action": "focus"})).await;
        assert_eq!(
            (&v["ok"], &v["input"]),
            (&json!(true), &json!("foreground")),
            "{v}"
        );
        assert_eq!(sent(&calls, "bring_to_front"), [front(4, 3)]);
    }

    #[tokio::test]
    async fn input_naming_an_app_goes_to_that_app_or_nowhere() {
        for (background, auto) in [(true, true), (true, false), (false, false)] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac)
                .background(background)
                .auto(auto);
            for (tool, args) in [
                ("desk_key", json!({"keys": "cmd+0", "app": "Notes"})),
                ("desk_type", json!({"text": "a", "app": "Notes"})),
                (
                    "desk_click",
                    json!({"x": 300.0, "y": 250.0, "app": "Notes"}),
                ),
            ] {
                let err = desk.run(tool, args).await.unwrap_err();
                assert!(
                    err.contains("app \"Notes\" has no window") && err.contains("nothing was sent"),
                    "{background} {auto} {tool}: {err}"
                );
            }
            assert!(
                order(&calls).is_empty() && sent(&calls, "click").is_empty(),
                "{background} {auto}: {:?}",
                order(&calls)
            );
            desk.run("desk_key", json!({"keys": "cmd+0", "app": "notepad"}))
                .await
                .unwrap();
            let key = sent(&calls, "press_key");
            assert_eq!(key.len(), 1, "{background} {auto}");
            if background {
                assert_eq!(key[0]["target"]["pid"], 4, "{}", key[0]);
            } else {
                assert_eq!(sent(&calls, "bring_to_front")[0]["pid"], 4);
            }
        }
    }

    #[tokio::test]
    async fn input_naming_an_app_by_its_bundle_goes_to_its_localized_window() {
        let localized = || {
            Ok(Stub::of(vec![Frame {
                bundle: Some("TextEdit".into()),
                ..frame("w", "未命名", 4, true, Some("文本编辑"))
            }]))
        };
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(localized, Behind(Arc::clone(&calls)), Os::Mac).background(true);
        desk.run("desk_key", json!({"keys": "cmd+s", "app": "TextEdit"}))
            .await
            .unwrap();
        let key = sent(&calls, "press_key");
        assert_eq!(key.len(), 1);
        assert_eq!(key[0]["target"]["pid"], 4, "{}", key[0]);
    }

    #[tokio::test]
    async fn input_naming_an_app_prefers_its_name_to_another_process_bundle() {
        let hosted = || {
            Ok(Stub::of(vec![
                Frame {
                    bundle: Some("CrossOver".into()),
                    ..frame("w", "Untitled - Notepad", 5, true, Some("notepad.exe"))
                },
                frame("v", "CrossOver", 4, true, Some("CrossOver")),
            ]))
        };
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(hosted, Behind(Arc::clone(&calls)), Os::Mac).background(true);
        desk.run("desk_key", json!({"keys": "cmd+s", "app": "CrossOver"}))
            .await
            .unwrap();
        let key = sent(&calls, "press_key");
        assert_eq!(key[0]["target"]["pid"], 4, "{}", key[0]);
    }

    #[tokio::test]
    async fn the_allowlist_admits_a_localized_macos_window_by_its_bundle() {
        let localized = || {
            Ok(Stub::of(vec![
                Frame {
                    bundle: Some("TextEdit".into()),
                    ..frame("w", "未命名", 4, true, Some("文本编辑"))
                },
                frame("v", "备忘录", 5, false, Some("备忘录")),
                Frame {
                    bundle: Some("Notes".into()),
                    ..frame("u", "便笺", 6, false, Some("便笺"))
                },
            ]))
        };
        let desk =
            Desk::new(localized, Behind(Arc::default()), Os::Mac).allow(&["TextEdit".into()]);
        let listed: Vec<Value> =
            serde_json::from_str(&desk.run("desk_windows", json!({})).await.unwrap().text).unwrap();
        let titles: Vec<&str> = listed.iter().filter_map(|w| w["title"].as_str()).collect();
        assert_eq!(titles, ["未命名"]);
        desk.run("desk_snapshot", json!({"window": "未命名"}))
            .await
            .unwrap();
        let err = desk
            .run("desk_snapshot", json!({"window": "便笺"}))
            .await
            .unwrap_err();
        assert!(err.contains("no window \"便笺\""), "{err}");
    }

    #[tokio::test]
    async fn a_macos_key_raises_its_window_only_when_it_is_not_already_active() {
        fn listed(active: bool) -> Stub {
            Stub::of(vec![Frame {
                number: Some(1),
                ..frame("w", "Untitled - Notepad", 4, active, Some("Notepad"))
            }])
        }
        fn sheets(owner: &str) -> Stub {
            let mut s = listed(false);
            s.frames.push(Frame {
                number: Some(2),
                ..frame("x", "Other", 4, false, Some("Notepad"))
            });
            s.frames.push(Frame {
                role: "dialog",
                owner: Some("w".into()),
                ..frame("s", "save", 4, false, Some("Notepad"))
            });
            s.frames.push(Frame {
                role: "dialog",
                owner: Some(owner.into()),
                ..frame("t", "replace", 4, true, Some("Notepad"))
            });
            s
        }
        async fn raises(stub: fn() -> Result<Stub, String>) -> usize {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(stub, Behind(Arc::clone(&calls)), Os::Mac);
            desk.run(
                "desk_key",
                json!({"keys": "cmd+0", "window": "Untitled - Notepad"}),
            )
            .await
            .unwrap();
            assert_eq!(sent(&calls, "press_key").len(), 1);
            sent(&calls, "bring_to_front").len()
        }
        assert_eq!(raises(|| Ok(listed(true))).await, 0);
        assert_eq!(raises(|| Ok(listed(false))).await, 1);
        let stale = || {
            let mut s = listed(true);
            s.frames[0].stale = true;
            Ok(s)
        };
        assert_eq!(raises(stale).await, 1);
        assert_eq!(raises(|| Ok(sheets("w"))).await, 0);
        assert_eq!(raises(|| Ok(sheets("s"))).await, 0);
        assert_eq!(raises(|| Ok(sheets("x"))).await, 1);
    }

    #[tokio::test]
    async fn a_macos_focus_raises_only_a_window_whose_sheet_does_not_hold_the_focus() {
        fn listed(sheet: bool) -> Stub {
            let mut frames = vec![
                Frame {
                    number: Some(1),
                    ..frame("w", "Untitled - Notepad", 4, false, Some("Notepad"))
                },
                Frame {
                    number: Some(3),
                    ..frame("f", "Find", 4, false, Some("Notepad"))
                },
            ];
            if sheet {
                frames.push(Frame {
                    role: "dialog",
                    owner: Some("w".into()),
                    ..frame("s", "save", 4, true, Some("Notepad"))
                });
            }
            Stub {
                frames,
                ..Stub::default()
            }
        }
        async fn raised(stub: fn() -> Result<Stub, String>, window: &str) -> Vec<Value> {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(stub, Pathed(Wheel(Arc::clone(&calls))), Os::Mac);
            let v = ran(&desk, "desk_focus", json!({"window": window})).await;
            assert_eq!(v["ok"], true);
            let raises = sent(&calls, "bring_to_front");
            assert_eq!(v.get("path").is_some(), !raises.is_empty(), "{v}");
            raises
        }
        let sheet = || Ok(listed(true));
        assert!(raised(sheet, "Untitled - Notepad").await.is_empty());
        let find = raised(sheet, "Find").await;
        assert_eq!(find.len(), 1);
        assert_eq!(find[0]["window_id"], 3);
        assert_eq!(
            raised(|| Ok(listed(false)), "Untitled - Notepad")
                .await
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn a_repeated_macos_key_goes_on_into_a_sheet_that_was_in_front_when_it_began() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let held = || {
            Ok(Stub::of(vec![
                Frame {
                    number: Some(1),
                    ..frame("w", "Untitled - Notepad", 4, false, Some("Notepad"))
                },
                Frame {
                    role: "dialog",
                    owner: Some("w".into()),
                    ..frame("s", "save", 4, true, Some("Notepad"))
                },
            ]))
        };
        let desk = Desk::new(held, Behind(Arc::clone(&calls)), Os::Mac);
        desk.run(
            "desk_key",
            json!({"keys": "tab", "window": "Untitled - Notepad", "repeat": 3}),
        )
        .await
        .unwrap();
        assert_eq!(sent(&calls, "press_key").len(), 3);
        assert!(sent(&calls, "bring_to_front").is_empty());
    }

    #[tokio::test]
    async fn a_repeated_macos_key_whose_front_reads_find_nothing_at_first_sends_every_press() {
        static READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let slow = || {
            Ok(Stub {
                frames: vec![Frame {
                    number: Some(1),
                    ..frame("w", "Untitled - Notepad", 4, true, Some("Notepad"))
                }],
                unread: Some(|| READS.fetch_add(1, Ordering::SeqCst) < 3),
                ..Stub::default()
            })
        };
        let desk = Desk::new(slow, Behind(Arc::clone(&calls)), Os::Mac);
        desk.run(
            "desk_key",
            json!({"keys": "tab", "window": "Untitled - Notepad", "repeat": 3}),
        )
        .await
        .unwrap();
        assert_eq!(sent(&calls, "press_key").len(), 3);
    }

    #[tokio::test]
    async fn a_repeated_macos_key_stops_when_a_sheet_opens_on_its_window() {
        static PRESSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let opens = || {
            Ok(Stub {
                frames: vec![Frame {
                    number: Some(1),
                    ..frame("w", "Untitled - Notepad", 4, true, Some("Notepad"))
                }],
                sheet_opened: Some(|| PRESSES.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let desk = Desk::new(
            opens,
            Returns(Behind(Arc::clone(&calls)), &PRESSES),
            Os::Mac,
        );
        let err = desk
            .run(
                "desk_key",
                json!({"keys": "tab", "window": "Untitled - Notepad", "repeat": 3}),
            )
            .await
            .unwrap_err();
        assert_eq!(
            err,
            "1 of 3 presses were sent, then the frame in front of the window changed, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "press_key").len(), 1);
    }

    struct Returns(Behind, &'static std::sync::atomic::AtomicUsize);

    impl Input for Returns {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if tool == "press_key" {
                self.1.fetch_add(1, Ordering::SeqCst);
            }
            self.0.call(tool, args).await
        }
    }

    fn notepad_window(active: bool) -> Frame {
        Frame {
            number: Some(1),
            ..frame("w", "Untitled - Notepad", 4, active, Some("Notepad"))
        }
    }

    fn late_after(
        count: &AtomicUsize,
        since: &AtomicUsize,
        late: &AtomicUsize,
        reads: usize,
    ) -> bool {
        let n = count.load(Ordering::SeqCst);
        if n == 0 {
            return false;
        }
        if since.swap(n, Ordering::SeqCst) != n {
            late.store(0, Ordering::SeqCst);
        }
        late.fetch_add(1, Ordering::SeqCst) < reads
    }

    async fn typed_lines(
        os: Os,
        stub: fn() -> Result<Stub, String>,
        returns: &'static std::sync::atomic::AtomicUsize,
        text: &str,
    ) -> (Result<Output, String>, Arc<Mutex<Vec<(String, Value)>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(stub, Returns(Behind(Arc::clone(&calls)), returns), os)
            .with_typer(|_, _, _| Ok(false));
        let args = if os == Os::Mac {
            json!({"text": text, "window": "Untitled - Notepad"})
        } else {
            json!({"text": text, "pid": 4})
        };
        (desk.run("desk_type", args).await, calls)
    }

    #[tokio::test]
    async fn a_macos_multi_line_type_stops_when_a_return_opens_a_sheet_on_its_window() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let opens = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                sheet_opened: Some(|| RETURNS.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Mac, opens, &RETURNS, "a\nb").await;
        assert_eq!(
            got.unwrap_err(),
            "1 of 2 lines and the Return after line 1 were typed, then the frame in front of the window changed, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "type_text").len(), 1);
    }

    #[tokio::test]
    async fn a_macos_multi_line_type_into_a_sheet_stops_when_a_return_opens_another_sheet() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let stacked = || {
            Ok(Stub {
                frames: vec![
                    notepad_window(false),
                    Frame {
                        role: "dialog",
                        owner: Some("w".into()),
                        ..frame("s1", "save", 4, true, Some("Notepad"))
                    },
                ],
                sheet_opened: Some(|| RETURNS.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Mac, stacked, &RETURNS, "name\nmore").await;
        assert_eq!(
            got.unwrap_err(),
            "1 of 2 lines and the Return after line 1 were typed, then the frame in front of the window changed, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "type_text").len(), 1);
    }

    #[tokio::test]
    async fn a_macos_multi_line_type_whose_window_is_not_seen_in_front_at_first_types_every_line() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let unnumbered = || {
            Ok(Stub {
                frames: vec![frame("w", "Untitled - Notepad", 4, true, Some("Notepad"))],
                sheet_opened: Some(|| RETURNS.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Mac, unnumbered, &RETURNS, "a\nb").await;
        got.unwrap();
        assert_eq!(sent(&calls, "type_text").len(), 2);
    }

    #[tokio::test]
    async fn a_type_whose_last_return_closes_its_window_is_not_checked_after_that_return_with_lf_or_crlf()
     {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let closes = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unread: Some(|| RETURNS.load(Ordering::SeqCst) > 1),
                ..Stub::default()
            })
        };
        for text in ["a\nreport\n", "a\r\nreport\r\n"] {
            RETURNS.store(0, Ordering::SeqCst);
            let (got, calls) = typed_lines(Os::Mac, closes, &RETURNS, text).await;
            assert!(got.is_ok(), "{text:?}: {got:?}");
            assert_eq!(sent(&calls, "press_key").len(), 2, "{text:?}");
            let texts: Vec<Value> = sent(&calls, "type_text")
                .into_iter()
                .map(|a| a["text"].clone())
                .collect();
            assert_eq!(texts, [json!("a"), json!("report")], "{text:?}");
        }
    }

    #[tokio::test]
    async fn a_type_checks_its_window_after_a_return_that_a_blank_line_follows() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let leaves = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unread: Some(|| RETURNS.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Mac, leaves, &RETURNS, "a\n\nb").await;
        assert_eq!(
            got.unwrap_err(),
            "1 of 3 lines and the Return after line 1 were typed, then the window left the front, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "press_key").len(), 1);
    }

    #[tokio::test]
    async fn on_linux_foreground_keys_and_text_named_by_title_alone_raise_their_window_first() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Linux);
        desk.run("desk_key", json!({"keys": "a", "window": "Inbox"}))
            .await
            .unwrap();
        desk.run("desk_type", json!({"text": "r89k", "window": "Inbox"}))
            .await
            .unwrap();
        assert_eq!(
            order(&calls),
            [
                "bring_to_front -",
                "press_key desktop",
                "bring_to_front -",
                "type_text desktop"
            ]
        );
        assert_eq!(sent(&calls, "bring_to_front"), vec![front(8, 2); 2]);
    }

    #[tokio::test]
    async fn on_linux_foreground_keys_and_text_another_app_s_grab_would_take_send_nothing_and_raise_nothing()
     {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Linux)
            .with_typer(|_, _, _| Err("the typer ran".to_owned()))
            .with_hand(|_, _| Err("the hand ran".to_owned()))
            .with_grab(|w| match w {
                Some((8, 2)) => Err("grabbed".to_owned()),
                None | Some((4, 1)) => Ok(()),
                _ => Err(format!("{w:?}")),
            });
        for (tool, args) in [
            ("desk_key", json!({"keys": "a", "window": "Inbox"})),
            (
                "desk_key",
                json!({"keys": "a", "window": "Inbox", "human": true}),
            ),
            ("desk_type", json!({"text": "q\nr", "window": "Inbox"})),
        ] {
            assert_eq!(desk.run(tool, args).await.unwrap_err(), "grabbed");
        }
        let active = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Linux)
            .with_grab(|_| Err("another app's popup".to_owned()));
        let args = json!({"keys": "a", "window": "Untitled - Notepad"});
        assert_eq!(
            active.run("desk_key", args).await.unwrap_err(),
            "another app's popup"
        );
        desk.run("desk_key", json!({"keys": "a"})).await.unwrap();
        desk.run(
            "desk_key",
            json!({"keys": "a", "window": "Untitled - Notepad"}),
        )
        .await
        .unwrap();
        let typed = desk
            .run(
                "desk_type",
                json!({"text": "q\nr", "window": "Untitled - Notepad"}),
            )
            .await;
        assert_eq!(typed.unwrap_err(), "the typer ran");
        assert_eq!(
            order(&calls),
            [
                "press_key desktop",
                "bring_to_front -",
                "press_key desktop",
                "bring_to_front -"
            ]
        );
    }

    #[tokio::test]
    async fn on_linux_input_with_no_window_asks_about_the_grab_and_only_keys_are_refused() {
        static ASKED: Mutex<Vec<Option<(i64, i64)>>> = Mutex::new(Vec::new());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = |os| {
            Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), os)
                .with_typer(|_, _, _| Err("the typer ran".to_owned()))
                .with_grab(|w| {
                    ASKED.lock().unwrap().push(w);
                    Err("grabbed".to_owned())
                })
        };
        let linux = desk(Os::Linux);
        for (tool, args) in [
            ("desk_key", json!({"keys": "a"})),
            ("desk_type", json!({"text": "q\nr"})),
        ] {
            assert_eq!(linux.run(tool, args).await.unwrap_err(), "grabbed");
        }
        assert!(order(&calls).is_empty(), "{:?}", order(&calls));
        for (tool, args) in [
            ("desk_click", json!({"x": 300.0, "y": 250.0})),
            (
                "desk_drag",
                json!({"x": 200.0, "y": 100.0, "to_x": 400.0, "to_y": 150.0}),
            ),
        ] {
            linux.run(tool, args).await.unwrap();
        }
        for tool in ["click", "drag"] {
            assert_eq!(sent(&calls, tool).len(), 1, "{tool}");
        }
        assert_eq!(std::mem::take(&mut *ASKED.lock().unwrap()), [None; 4]);
        let back = desk(Os::Linux).background(true);
        let _ = back
            .run("desk_click", json!({"x": 300.0, "y": 250.0}))
            .await;
        desk(Os::Windows)
            .run("desk_key", json!({"keys": "a"}))
            .await
            .unwrap();
        assert!(ASKED.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn on_linux_a_focus_another_app_s_grab_would_take_raises_nothing() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk =
            Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Linux).with_grab(|w| match w {
                Some((8, 2)) => Err("grabbed".to_owned()),
                _ => Ok(()),
            });
        assert_eq!(
            desk.run("desk_focus", json!({"window": "Inbox"}))
                .await
                .unwrap_err(),
            "grabbed"
        );
        desk.run("desk_focus", json!({"window": "Untitled - Notepad"}))
            .await
            .unwrap();
        assert_eq!(order(&calls), ["bring_to_front -"]);
        assert_eq!(sent(&calls, "bring_to_front"), [front(4, 1)]);
    }

    #[tokio::test]
    async fn a_linux_multi_line_type_to_a_window_named_by_pid_stops_when_it_leaves_the_front() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let taken = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unread: Some(|| RETURNS.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Linux, taken, &RETURNS, "a\nb\nc").await;
        assert_eq!(
            got.unwrap_err(),
            "1 of 3 lines and the Return after line 1 were typed, then the window left the front, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "press_key").len(), 1);
    }

    #[tokio::test]
    async fn a_multi_line_type_goes_on_when_the_read_after_a_return_finds_its_app_busy() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let busy = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unanswering: Some(|| RETURNS.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let text = ["x"; 20].join("\n");
        let began = std::time::Instant::now();
        let (got, calls) = typed_lines(Os::Mac, busy, &RETURNS, &text).await;
        got.unwrap();
        assert_eq!(sent(&calls, "type_text").len(), 20);
        assert!(
            began.elapsed() < Duration::from_millis(3300),
            "{:?}",
            began.elapsed()
        );
    }

    #[tokio::test]
    async fn a_macos_multi_line_type_stops_when_its_app_answers_late_with_a_sheet() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static STALE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let late = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unanswering: Some(|| {
                    RETURNS.load(Ordering::SeqCst) > 0 && STALE.fetch_add(1, Ordering::SeqCst) == 0
                }),
                sheet_opened: Some(|| RETURNS.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Mac, late, &RETURNS, "a\nb").await;
        assert_eq!(
            got.unwrap_err(),
            "1 of 2 lines and the Return after line 1 were typed, then the frame in front of the window changed, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "type_text").len(), 1);
    }

    #[tokio::test]
    async fn a_multi_line_type_goes_on_when_the_read_after_a_return_fails() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let failing = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unread: Some(|| {
                    READS.fetch_add(1, Ordering::SeqCst);
                    false
                }),
                failing: Some(|| RETURNS.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let began = std::time::Instant::now();
        let (got, calls) = typed_lines(Os::Mac, failing, &RETURNS, "a\nb").await;
        got.unwrap();
        assert_eq!(sent(&calls, "type_text").len(), 2);
        let reads = READS.load(Ordering::SeqCst);
        assert!((12..=26).contains(&reads), "{reads}");
        let took = began.elapsed();
        assert!(
            took >= Duration::from_secs(2) && took < Duration::from_millis(3500),
            "{took:?}"
        );
    }

    #[tokio::test]
    async fn a_multi_line_type_spends_one_answer_wait_per_call_on_an_app_late_after_every_return() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static SINCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static LATE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let late = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unanswering: Some(|| late_after(&RETURNS, &SINCE, &LATE, 10)),
                ..Stub::default()
            })
        };
        let began = std::time::Instant::now();
        let (got, calls) = typed_lines(Os::Mac, late, &RETURNS, "a\nb\nc\nd\ne\nf").await;
        got.unwrap();
        assert_eq!(sent(&calls, "type_text").len(), 6);
        assert!(
            began.elapsed() < Duration::from_millis(3500),
            "{:?}",
            began.elapsed()
        );
    }

    #[tokio::test]
    async fn a_multi_line_type_keeps_its_answer_wait_for_a_busy_return_after_prompt_ones() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static STALE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let late = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unanswering: Some(|| {
                    RETURNS.load(Ordering::SeqCst) == 25
                        && STALE.fetch_add(1, Ordering::SeqCst) == 0
                }),
                sheet_opened: Some(|| RETURNS.load(Ordering::SeqCst) >= 25),
                ..Stub::default()
            })
        };
        let text = ["x"; 27].join("\n");
        let began = std::time::Instant::now();
        let (got, calls) = typed_lines(Os::Mac, late, &RETURNS, &text).await;
        assert!(began.elapsed() > ANSWER_WAIT, "{:?}", began.elapsed());
        assert_eq!(
            got.unwrap_err(),
            "25 of 27 lines and the Return after line 25 were typed, then the frame in front of the window changed, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "type_text").len(), 25);
    }

    #[tokio::test]
    async fn a_multi_line_type_stops_before_a_return_a_late_sheet_would_take() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static SEEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let late = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                sheet_opened: Some(|| {
                    RETURNS.load(Ordering::SeqCst) >= 1 && SEEN.fetch_add(1, Ordering::SeqCst) >= 1
                }),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Mac, late, &RETURNS, "a\nb\nc").await;
        assert_eq!(
            got.unwrap_err(),
            "2 of 3 lines were typed, then the frame in front of the window changed, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "press_key").len(), 1);
        assert_eq!(sent(&calls, "type_text").len(), 2);
    }

    #[tokio::test]
    async fn a_multi_line_type_checks_every_return_and_not_only_the_first() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let second = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                sheet_opened: Some(|| RETURNS.load(Ordering::SeqCst) > 1),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Mac, second, &RETURNS, "a\nb\nc").await;
        assert_eq!(
            got.unwrap_err(),
            "2 of 3 lines and the Return after line 2 were typed, then the frame in front of the window changed, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "type_text").len(), 2);
    }

    #[tokio::test]
    async fn a_macos_multi_line_type_counts_a_read_with_one_stale_frame_as_unanswered() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let partly = || {
            Ok(Stub {
                frames: vec![
                    notepad_window(true),
                    Frame {
                        stale: true,
                        ..frame("w2", "Other - Notepad", 4, false, Some("Notepad"))
                    },
                ],
                sheet_opened: Some(|| RETURNS.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Mac, partly, &RETURNS, "a\nb").await;
        got.unwrap();
        assert_eq!(sent(&calls, "type_text").len(), 2);
    }

    #[tokio::test]
    async fn a_windows_multi_line_type_goes_on_when_its_app_does_not_answer_after_a_return() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let busy = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unanswering: Some(|| RETURNS.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Windows, busy, &RETURNS, "a\nb\nc").await;
        got.unwrap();
        assert_eq!(sent(&calls, "press_key").len(), 2);
    }

    #[tokio::test]
    async fn a_type_whose_text_ends_in_a_line_break_and_a_carriage_return_leaves_that_return_unchecked()
     {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let closes = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unread: Some(|| RETURNS.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Mac, closes, &RETURNS, "report\n\r").await;
        got.unwrap();
        assert_eq!(sent(&calls, "press_key").len(), 1);
    }

    #[tokio::test]
    async fn a_repeated_macos_key_goes_on_when_a_read_between_presses_finds_its_app_busy() {
        static PRESSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let busy = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unanswering: Some(|| PRESSES.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let desk = Desk::new(busy, Returns(Behind(Arc::clone(&calls)), &PRESSES), Os::Mac);
        desk.run(
            "desk_key",
            json!({"keys": "tab", "window": "Untitled - Notepad", "repeat": 3}),
        )
        .await
        .unwrap();
        assert_eq!(sent(&calls, "press_key").len(), 3);
    }

    #[tokio::test]
    async fn a_macos_multi_line_type_reads_its_front_again_when_the_first_read_finds_nothing() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let slow = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unread: Some(|| READS.fetch_add(1, Ordering::SeqCst) < 2),
                sheet_opened: Some(|| RETURNS.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Mac, slow, &RETURNS, "a\nb").await;
        assert_eq!(
            got.unwrap_err(),
            "1 of 2 lines and the Return after line 1 were typed, then the frame in front of the window changed, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "type_text").len(), 1);
    }

    async fn pressed(
        os: Os,
        stub: fn() -> Result<Stub, String>,
        presses: &'static std::sync::atomic::AtomicUsize,
        repeat: u32,
    ) -> (Result<Output, String>, Arc<Mutex<Vec<(String, Value)>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(stub, Returns(Behind(Arc::clone(&calls)), presses), os);
        let got = desk
            .run(
                "desk_key",
                json!({"keys": "return", "window": "Untitled - Notepad", "repeat": repeat}),
            )
            .await;
        (got, calls)
    }

    #[tokio::test]
    async fn a_repeated_key_stops_when_its_busy_app_leaves_the_front() {
        static PRESSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let left = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unanswering: Some(|| PRESSES.load(Ordering::SeqCst) > 0),
                behind: Some(|| PRESSES.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        for os in [Os::Mac, Os::Windows] {
            PRESSES.store(0, Ordering::SeqCst);
            let started = Instant::now();
            let (got, calls) = pressed(os, left, &PRESSES, 3).await;
            assert_eq!(
                got.unwrap_err(),
                "1 of 3 presses were sent, then the window left the front, so the rest were not sent",
                "{os:?}"
            );
            assert_eq!(sent(&calls, "press_key").len(), 1, "{os:?}");
            assert!(started.elapsed() < ANSWER_WAIT, "{os:?}");
        }
    }

    #[tokio::test]
    async fn a_repeated_windows_key_waits_for_its_busy_app_in_front_then_sends_every_press() {
        static PRESSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let busy = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unanswering: Some(|| PRESSES.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let started = Instant::now();
        let (got, calls) = pressed(Os::Windows, busy, &PRESSES, 3).await;
        got.unwrap();
        assert_eq!(sent(&calls, "press_key").len(), 3);
        assert!(started.elapsed() >= ANSWER_WAIT);
    }

    #[tokio::test]
    async fn a_repeated_macos_key_waits_for_its_busy_app_and_stops_at_the_sheet_it_shows() {
        static PRESSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static STALE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let late = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unanswering: Some(|| {
                    PRESSES.load(Ordering::SeqCst) == 1 && STALE.fetch_add(1, Ordering::SeqCst) < 3
                }),
                sheet_opened: Some(|| PRESSES.load(Ordering::SeqCst) >= 1),
                ..Stub::default()
            })
        };
        let (got, calls) = pressed(Os::Mac, late, &PRESSES, 3).await;
        assert_eq!(
            got.unwrap_err(),
            "1 of 3 presses were sent, then the frame in front of the window changed, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "press_key").len(), 1);
    }

    #[tokio::test]
    async fn a_repeated_macos_key_sends_every_press_to_a_slow_app_that_answers_unchanged() {
        static PRESSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static SINCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static LATE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let slow = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unanswering: Some(|| late_after(&PRESSES, &SINCE, &LATE, 3)),
                ..Stub::default()
            })
        };
        let (got, calls) = pressed(Os::Mac, slow, &PRESSES, 3).await;
        got.unwrap();
        assert_eq!(sent(&calls, "press_key").len(), 3);
    }

    #[tokio::test]
    async fn a_repeated_macos_key_spends_one_answer_wait_per_call_on_an_app_late_after_every_press()
    {
        static PRESSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static SINCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static LATE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let late = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unanswering: Some(|| late_after(&PRESSES, &SINCE, &LATE, 10)),
                ..Stub::default()
            })
        };
        let began = std::time::Instant::now();
        let (got, calls) = pressed(Os::Mac, late, &PRESSES, 6).await;
        got.unwrap();
        assert_eq!(sent(&calls, "press_key").len(), 6);
        assert!(
            began.elapsed() < Duration::from_millis(3500),
            "{:?}",
            began.elapsed()
        );
    }

    #[tokio::test]
    async fn a_multi_line_type_keeps_checking_after_an_answered_wait_spends_its_whole_budget() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static FIRST: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let spent = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unanswering: Some(|| {
                    RETURNS.load(Ordering::SeqCst) == 1
                        && FIRST.get_or_init(std::time::Instant::now).elapsed()
                            < Duration::from_millis(1999)
                }),
                sheet_opened: Some(|| RETURNS.load(Ordering::SeqCst) >= 2),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Mac, spent, &RETURNS, "a\nb\nc").await;
        assert_eq!(
            got.unwrap_err(),
            "2 of 3 lines and the Return after line 2 were typed, then the frame in front of the window changed, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "type_text").len(), 2);
    }

    #[tokio::test]
    async fn a_repeated_macos_key_still_checks_an_answered_read_after_its_budget_is_spent() {
        static PRESSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let spent = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unanswering: Some(|| PRESSES.load(Ordering::SeqCst) == 1),
                sheet_opened: Some(|| PRESSES.load(Ordering::SeqCst) >= 2),
                ..Stub::default()
            })
        };
        let (got, calls) = pressed(Os::Mac, spent, &PRESSES, 3).await;
        assert_eq!(
            got.unwrap_err(),
            "2 of 3 presses were sent, then the frame in front of the window changed, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "press_key").len(), 2);
    }

    #[tokio::test]
    async fn a_type_with_no_return_that_more_text_follows_makes_no_front_read_of_its_own() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let counted = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unread: Some(|| {
                    READS.fetch_add(1, Ordering::SeqCst);
                    false
                }),
                ..Stub::default()
            })
        };
        let mut reads = Vec::new();
        for text in ["x", "x\n", "x\ny", "a\nb\nc", "a\n\nb"] {
            READS.store(0, Ordering::SeqCst);
            typed_lines(Os::Mac, counted, &RETURNS, text)
                .await
                .0
                .unwrap();
            reads.push(READS.load(Ordering::SeqCst));
        }
        assert_eq!(reads, [1, 2, 3, 5, 5]);
    }

    #[tokio::test]
    async fn a_windows_multi_line_type_stops_when_another_app_takes_the_front_after_a_return() {
        static RETURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let taken = || {
            Ok(Stub {
                frames: vec![notepad_window(true)],
                unread: Some(|| RETURNS.load(Ordering::SeqCst) > 0),
                ..Stub::default()
            })
        };
        let (got, calls) = typed_lines(Os::Windows, taken, &RETURNS, "a\nb\nc").await;
        assert_eq!(
            got.unwrap_err(),
            "1 of 3 lines and the Return after line 1 were typed, then the window left the front, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "press_key").len(), 1);
    }

    #[tokio::test]
    async fn a_windows_background_chooser_name_is_set_on_its_file_name_field_and_its_save_or_open_button_invoked_without_a_key()
     {
        for (text, button, pressed) in [
            ("r98s.txt\n", "Save", Some("Save")),
            ("r98s.txt\n", "Open", Some("Open")),
            ("r98s.txt\r\n", "Save", Some("Save")),
            ("r98s.txt", "Save", None),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || Ok(notepad()),
                Chooser(Behind(Arc::clone(&calls)), "r98s.txt", true, button),
                Os::Windows,
            )
            .background(true);
            let out = ran(
                &desk,
                "desk_type",
                json!({"text": text, "pid": 4, "chooser": true}),
            )
            .await;
            assert_eq!(out["ok"], true, "{out}");
            assert_eq!(out["chars"], 8, "{out}");
            assert_eq!(out["pressed"].as_str(), pressed, "{out}");
            assert_eq!(
                sent(&calls, "get_window_state"),
                [
                    json!({"pid": 4, "window_id": 1, "session": WINDOW_SESSION, "tree_format": "elements", "include_screenshot": false, "max_elements": CHOOSER_ELEMENTS})
                ]
            );
            assert_eq!(
                sent(&calls, "set_value"),
                [
                    json!({"pid": 4, "element_token": "t41", "value": "r98s.txt", "session": WINDOW_SESSION, "delivery_mode": "background"})
                ]
            );
            let clicks = sent(&calls, "click");
            match pressed {
                Some(_) => {
                    assert_eq!(
                        clicks,
                        [
                            json!({"pid": 4, "element_token": "t50", "session": WINDOW_SESSION, "delivery_mode": "background"})
                        ]
                    );
                    assert_eq!(out["effect"], "unverifiable", "{out}");
                }
                None => assert!(clicks.is_empty(), "{clicks:?}"),
            }
            let tools = tools(&calls);
            let at = |tool: &str| tools.iter().position(|t| t == tool);
            assert!(
                at("set_value") < at("click").or(Some(usize::MAX)),
                "{tools:?}"
            );
            assert!(order(&calls).is_empty(), "{:?}", order(&calls));
        }
    }

    #[tokio::test]
    async fn a_chooser_name_the_field_does_not_read_back_presses_no_button() {
        for (readback, confirmed) in [("w98pre.txt", true), ("r98s.txt", false)] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || Ok(notepad()),
                Chooser(Behind(Arc::clone(&calls)), readback, confirmed, "Save"),
                Os::Windows,
            )
            .background(true);
            let err = desk
                .run(
                    "desk_type",
                    json!({"text": "r98s.txt\n", "pid": 4, "chooser": true}),
                )
                .await
                .unwrap_err();
            assert_eq!(err, CHOOSER_UNREAD);
            assert_eq!(sent(&calls, "set_value").len(), 1);
            assert!(sent(&calls, "click").is_empty(), "{readback}");
            assert!(order(&calls).is_empty(), "{:?}", order(&calls));
        }
    }

    #[tokio::test]
    async fn a_chooser_button_that_fails_after_the_name_is_set_says_the_field_holds_it_without_the_name()
     {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(notepad()),
            Unpressed(Chooser(
                Behind(Arc::clone(&calls)),
                "r98s.txt",
                true,
                "Save",
            )),
            Os::Windows,
        )
        .background(true);
        let err = desk
            .run(
                "desk_type",
                json!({"text": "r98s.txt\n", "pid": 4, "chooser": true}),
            )
            .await
            .unwrap_err();
        assert_eq!(
            err,
            "cua-driver set the File name field and read the name back, then pressing the Save button failed, so the dialog may still be open: element click timed out"
        );
        assert_eq!(sent(&calls, "set_value").len(), 1);
    }

    #[tokio::test]
    async fn an_auto_chooser_refused_for_a_window_with_no_desktop_keeps_its_error_and_runs_no_foreground()
     {
        for (refused, want, set) in [
            (
                "set_value",
                "set_value: Background input refused: Windows has not assigned the background window to a desktop. No input was sent.",
                0,
            ),
            (
                "click",
                "cua-driver set the File name field and read the name back, then pressing the Save button failed, so the dialog may still be open: click: Background input refused: Windows has not assigned the background window to a desktop. No input was sent.",
                1,
            ),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || Ok(notepad()),
                Undesked(
                    Chooser(Behind(Arc::clone(&calls)), "r98s.txt", true, "Save"),
                    refused,
                ),
                Os::Windows,
            )
            .background(true)
            .auto(true);
            let err = desk
                .run(
                    "desk_type",
                    json!({"text": "r98s.txt\n", "pid": 4, "chooser": true}),
                )
                .await
                .unwrap_err();
            assert_eq!(err, want, "{refused}");
            assert_eq!(sent(&calls, "set_value").len(), set, "{refused}");
            assert!(sent(&calls, "bring_to_front").is_empty(), "{refused}");
        }
    }

    #[tokio::test]
    async fn a_chooser_name_is_refused_with_nothing_sent_off_windows_in_the_foreground_with_a_line_break_inside_or_outside_the_allowlist()
     {
        let refused = [
            (Os::Mac, true, "r.txt\n", None, CHOOSER_WINDOWS),
            (Os::Linux, true, "r.txt\n", None, CHOOSER_WINDOWS),
            (Os::Windows, false, "r.txt\n", None, CHOOSER_FOREGROUND),
            (Os::Windows, true, "r1.txt\nr2.txt\n", None, CHOOSER_LINE),
            (Os::Windows, true, "r1.txt\rr2.txt", None, CHOOSER_LINE),
            (Os::Windows, true, "r.txt\n", Some("Mail"), "allowlist"),
        ];
        for (os, background, text, allowed, want) in refused {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let mut desk = Desk::new(
                || Ok(notepad()),
                Chooser(Behind(Arc::clone(&calls)), "r.txt", true, "Save"),
                os,
            )
            .background(background);
            if let Some(app) = allowed {
                desk = desk.allow(&[app.to_owned()]);
            }
            let err = desk
                .run(
                    "desk_type",
                    json!({"text": text, "pid": 4, "chooser": true}),
                )
                .await
                .unwrap_err();
            assert!(err.contains(want), "{os:?} {text:?}: {err}");
            for tool in [
                "get_window_state",
                "set_value",
                "click",
                "type_text",
                "press_key",
            ] {
                assert!(sent(&calls, tool).is_empty(), "{os:?} {text:?}: {tool}");
            }
        }
    }

    #[tokio::test]
    async fn a_chooser_with_no_file_name_field_or_no_save_button_for_a_line_break_gets_no_value() {
        for (text, field, want) in [
            ("r.txt", false, CHOOSER_NO_FIELD),
            ("r.txt\n", true, CHOOSER_NO_BUTTON),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || Ok(notepad()),
                Bare(Behind(Arc::clone(&calls)), field),
                Os::Windows,
            )
            .background(true);
            let err = desk
                .run(
                    "desk_type",
                    json!({"text": text, "pid": 4, "chooser": true}),
                )
                .await
                .unwrap_err();
            assert_eq!(err, want);
            assert!(sent(&calls, "set_value").is_empty() && sent(&calls, "click").is_empty());
        }
    }

    #[tokio::test]
    async fn windows_terminal_behind_without_focus_takes_no_background_keys() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Apps),
            Terminals(Behind(Arc::clone(&calls))),
            Os::Windows,
        )
        .background(true);
        for (verb, args) in [
            ("desk_key", json!({"keys": "return", "pid": 8})),
            ("desk_type", json!({"text": "ab", "pid": 8})),
        ] {
            let err = desk.run(verb, args).await.unwrap_err();
            assert_eq!(err, BACKGROUND_TERMINAL, "{verb}");
        }
        assert!(sent(&calls, "press_key").is_empty() && sent(&calls, "type_text").is_empty());
        desk.run("desk_key", json!({"keys": "return", "pid": 4}))
            .await
            .unwrap();
        assert_eq!(sent(&calls, "press_key").len(), 1);
        let opens: [(OpenFocus, bool); 2] =
            [(|| Ok(Focus(false)), false), (|| Ok(Focus(true)), true)];
        for (open, focused) in opens {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(open, Terminals(Behind(Arc::clone(&calls))), Os::Windows)
                .background(true);
            let out = desk
                .run("desk_key", json!({"keys": "return", "pid": 8}))
                .await;
            assert_eq!(out.is_ok(), focused, "{out:?}");
            assert_eq!(sent(&calls, "press_key").len(), usize::from(focused));
        }
    }

    #[tokio::test]
    async fn a_windows_background_type_sends_each_run_without_a_single_key_as_one_text() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk =
            Desk::new(|| Ok(notepad()), Behind(Arc::clone(&calls)), Os::Windows).background(true);
        desk.run("desk_type", json!({"text": "aB!@c€D\tE\rF", "pid": 4}))
            .await
            .unwrap();
        let seq: Vec<String> = calls
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(t, a)| match t.as_str() {
                "press_key" => Some(format!("press {}", a["key"].as_str().unwrap_or_default())),
                "type_text" => Some(format!("type {}", a["text"].as_str().unwrap_or_default())),
                _ => None,
            })
            .collect();
        assert_eq!(
            seq,
            [
                "press a",
                "type B!@",
                "press c",
                "type €D",
                "type \t",
                "type E",
                "type \r",
                "type F"
            ]
        );
    }

    #[tokio::test]
    async fn a_type_that_fails_on_a_later_line_says_how_many_went_in() {
        let desk = Desk::new(|| Ok(Apps), FailsText(Behind(Arc::default()), "b"), Os::Mac);
        let err = desk
            .run("desk_type", json!({"text": "a\nb\nc"}))
            .await
            .unwrap_err();
        assert!(
            err.starts_with(
                "1 of 3 lines and the Return after line 1 were typed, then this stopped the rest: "
            ),
            "{err}"
        );
        let err = desk
            .run("desk_type", json!({"text": "b"}))
            .await
            .unwrap_err();
        assert!(!err.contains("lines were typed"), "{err}");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Apps),
            GoneFrom(Behind(calls), AtomicUsize::new(0), 1, "nothing was sent"),
            Os::Mac,
        );
        let err = desk
            .run("desk_type", json!({"text": "a\nb\nc"}))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            "2 of 3 lines were typed, then this stopped the rest: press_key: nothing was sent"
        );
    }

    #[tokio::test]
    async fn a_windows_background_type_whose_return_meets_a_closed_window_says_that_return_may_have_reached_it()
     {
        let gone = "Invalid window handle. (0x80070578)";
        let stale = "window_id 1 is closed, stale, or invalid.";
        for (key, error, want) in [
            (
                "return",
                gone,
                format!(
                    "1 of 2 lines were typed, then this stopped the rest: the window closed while the Return after the last typed line was sent, so that Return may have reached it: press_key: {gone}"
                ),
            ),
            (
                "return",
                stale,
                format!("1 of 2 lines were typed, then this stopped the rest: press_key: {stale}"),
            ),
            (
                "b",
                gone,
                format!(
                    "1 of 2 lines and the Return after line 1 were typed, then this stopped the rest: press_key: {gone}"
                ),
            ),
        ] {
            let desk = Desk::new(
                || Ok(notepad()),
                Gone(Behind(Arc::default()), key, error),
                Os::Windows,
            )
            .background(true);
            let err = desk
                .run("desk_type", json!({"text": "alpha\nbravo", "pid": 4}))
                .await
                .unwrap_err();
            assert_eq!(err, want, "{key} {error}");
        }
    }

    #[tokio::test]
    async fn a_windows_background_type_refused_inside_a_line_says_how_much_of_it_went_in() {
        let hung = "Window 1 did not answer within 2 s, so press_key sent no input. Retry once the app responds.";
        for (text, key, want) in [
            (
                "alpha",
                "p",
                format!(
                    "2 of the 5 characters were typed, then this stopped the rest: press_key: {hung}"
                ),
            ),
            (
                "alpha\nzulu",
                "p",
                format!(
                    "2 of the 5 characters of line 1 were typed, then this stopped the rest: press_key: {hung}"
                ),
            ),
            (
                "alpha\nbravo",
                "r",
                format!(
                    "1 of 2 lines and the Return after line 1 were typed, then this stopped the rest: 1 of the 5 characters of the next line were typed, then press_key: {hung}"
                ),
            ),
            ("alpha", "a", format!("press_key: {hung}")),
        ] {
            let desk = Desk::new(
                || Ok(notepad()),
                Gone(Behind(Arc::default()), key, hung),
                Os::Windows,
            )
            .background(true);
            let err = desk
                .run("desk_type", json!({"text": text, "pid": 4}))
                .await
                .unwrap_err();
            assert_eq!(err, want, "{text}");
        }
    }

    #[tokio::test]
    async fn a_windows_background_key_whose_last_press_meets_a_closed_window_says_it_may_have_reached_it()
     {
        let gone = "Invalid window handle. (0x80070578)";
        let stale = "window_id 1 is closed, stale, or invalid.";
        let note = format!(
            "the window closed while escape was sent, so it may have reached it: press_key: {gone}"
        );
        for (repeat, from, error, want) in [
            (1, 0, gone, Ok(note.clone())),
            (2, 1, gone, Ok(note.clone())),
            (1, 0, stale, Err(format!("press_key: {stale}"))),
            (
                2,
                1,
                stale,
                Err(format!(
                    "1 of 2 presses were sent, then this stopped the rest: press_key: {stale}"
                )),
            ),
            (2, 0, gone, Err(format!("press_key: {gone}"))),
            (
                3,
                1,
                gone,
                Err(format!(
                    "1 of 3 presses were sent, then this stopped the rest: press_key: {gone}"
                )),
            ),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || Ok(notepad()),
                GoneFrom(Behind(Arc::clone(&calls)), AtomicUsize::new(0), from, error),
                Os::Windows,
            )
            .background(true);
            let got = desk
                .run(
                    "desk_key",
                    json!({"keys": "escape", "pid": 4, "repeat": repeat}),
                )
                .await
                .map(|out| serde_json::from_str::<Value>(&out.text).unwrap());
            match want {
                Ok(note) => {
                    let got = got.unwrap();
                    assert_eq!(
                        [&got["ok"], &got["unverified"]],
                        [&json!(true), &json!(note)],
                        "{repeat} {from} {error}: {got}"
                    );
                }
                Err(want) => assert_eq!(got.unwrap_err(), want, "{repeat} {from} {error}"),
            }
            let presses = calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(tool, _)| tool == "press_key")
                .count();
            assert_eq!(presses, from + 1, "{repeat} {from} {error}");
        }
    }

    #[tokio::test]
    async fn a_type_into_a_terminal_says_so_whether_or_not_the_driver_confirmed_it() {
        let tty = "Sent (unverified) 1 char(s) via CGEvent (terminal emulator, 0ms delay).";
        for (quiet, said, terminal) in [
            ("a", tty, true),
            ("-", tty, true),
            ("a", "Posted via CGEvent.", false),
            ("-", "Posted via CGEvent.", false),
        ] {
            let desk =
                Desk::new(|| Ok(Apps), Tty(Arc::default(), quiet, said), Os::Mac).background(true);
            let v = ran(&desk, "desk_type", json!({"text": "a", "window": "Doc"})).await;
            assert_eq!(v["terminal"] == true, terminal, "{quiet} {said}: {v}");
        }
    }

    #[tokio::test]
    async fn a_line_a_terminal_nobody_sees_did_not_confirm_gets_no_return() {
        let tty = "Sent (unverified) 1 char(s) via CGEvent (terminal emulator, 0ms delay).";
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Apps),
            HiddenTty(Tty(Arc::clone(&calls), "a", tty)),
            Os::Mac,
        )
        .background(true);
        let err = desk
            .run("desk_type", json!({"text": "a\nb", "window": "Doc"}))
            .await
            .unwrap_err();
        assert!(
            err.starts_with(
                "the terminal did not confirm line 1 of 2, so Return was not sent: unverifiable; "
            ),
            "{err}"
        );
        assert!(err.ends_with(UNSEEN_TYPED), "{err}");
        assert!(sent(&calls, "press_key").is_empty());
    }

    #[tokio::test]
    async fn a_line_a_terminal_did_not_confirm_gets_no_return_and_other_lines_do() {
        let tty = "Sent (unverified) 1 char(s) via CGEvent (terminal emulator, 0ms delay).";
        for (quiet, said, text, stopped, returns) in [
            ("a", tty, "a\nb", Some("line 1 of 2"), 0),
            ("b", tty, "a\nb\nc", Some("line 2 of 3"), 1),
            ("b", tty, "a\nb", None, 1),
            ("-", tty, "a\nb", None, 1),
            ("a", "Posted via CGEvent.", "a\nb", None, 1),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Apps), Tty(Arc::clone(&calls), quiet, said), Os::Mac)
                .background(true);
            let out = desk
                .run("desk_type", json!({"text": text, "window": "Doc"}))
                .await;
            match stopped {
                Some(line) => {
                    let err = out.unwrap_err();
                    assert!(
                        err.contains(&format!(
                            "the terminal did not confirm {line}, so Return was not sent: unverifiable: {tty}"
                        )),
                        "{err}"
                    );
                    assert_eq!(
                        err.starts_with(
                            "1 of 3 lines and the Return after line 1 were typed, then this stopped the rest: "
                        ),
                        returns == 1,
                        "{err}"
                    );
                }
                None => {
                    let note = note(out.unwrap());
                    assert_eq!(note.is_empty(), quiet == "-", "{text} {quiet}: {note}");
                }
            }
            assert_eq!(sent(&calls, "press_key").len(), returns, "{text} {quiet}");
            assert_eq!(
                sent(&calls, "type_text").len(),
                returns + 1,
                "{text} {quiet}"
            );
        }
    }

    #[tokio::test]
    async fn a_locked_line_gets_no_return_only_when_the_driver_names_a_terminal() {
        for (said, stopped) in [
            (
                "\u{1f4e8} Sent (unverified) 1 char(s) via CGEvent (terminal emulator, 0ms delay). Sent while the screen is locked: the keys went to the app's key window as it was before the lock, and nothing could confirm them; check a window screenshot.",
                true,
            ),
            (
                "\u{1f4e8} Sent (unverified) 1 char(s) via CGEvent. Sent while the screen is locked: the keys went to the app's key window as it was before the lock, and nothing could confirm them; check a window screenshot.",
                false,
            ),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Apps), Tty(Arc::clone(&calls), "a", said), Os::Mac)
                .background(true)
                .locked_input(true);
            let out = desk
                .run("desk_type", json!({"text": "a\nb", "window": "Doc"}))
                .await;
            if stopped {
                assert_eq!(
                    out.unwrap_err(),
                    format!(
                        "the terminal did not confirm line 1 of 2, so Return was not sent: unverifiable: {said}"
                    )
                );
            } else {
                assert!(out.is_ok(), "{out:?}");
            }
            assert_eq!(
                sent(&calls, "press_key").len(),
                usize::from(!stopped),
                "{said}"
            );
            assert!(
                sent(&calls, "type_text")
                    .iter()
                    .all(|a| a["locked_input"] == true),
                "{said}"
            );
        }
    }

    #[tokio::test]
    async fn a_text_read_keeps_its_head_or_with_tail_its_end_and_says_when_it_was_cut() {
        let desk = Desk::new(
            || Ok(Scrollback),
            Stack(Arc::default(), Mutex::new(json!({}))),
            Os::Mac,
        );
        let head = "a".repeat(READ_CHARS);
        let end = format!("{}中🙂end", "a".repeat(READ_CHARS - 5));
        let edge = "b".repeat(READ_CHARS);
        for (id, tail, want, cut) in [
            ("long", false, &head, true),
            ("long", true, &end, true),
            ("edge", true, &edge, false),
            ("edge", false, &edge, false),
        ] {
            let v = ran(
                &desk,
                "desk_read",
                json!({"id": id, "text": true, "tail": tail}),
            )
            .await;
            assert!(v["value"] == want.as_str(), "{id} {tail}");
            assert_eq!(v.get("truncated").is_some(), cut, "{id} {tail}");
            assert_eq!(v["truncated"] == true, cut, "{id} {tail}");
        }
        let err = desk
            .run("desk_read", json!({"id": "long", "tail": true}))
            .await
            .unwrap_err();
        assert_eq!(err, READ_TAIL);
    }

    #[tokio::test]
    async fn a_read_without_text_previews_eighty_characters_of_the_value_and_the_whole_name() {
        let desk = Desk::new(
            || Ok(Scrollback),
            Stack(Arc::default(), Mutex::new(json!({}))),
            Os::Mac,
        );
        let v = ran(&desk, "desk_read", json!({"id": "edge"})).await;
        assert_eq!(v["value"], "b".repeat(NAME_CHARS).as_str());
        assert_eq!(v["name"], "n".repeat(100).as_str());
        assert!(v.get("truncated").is_none(), "{v}");
    }

    #[tokio::test]
    async fn auto_input_asked_for_the_foreground_passes_the_allowlist_by_the_front_window() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Windows)
            .background(true)
            .auto(true)
            .allow(&["Mail".to_owned()]);
        let err = desk
            .run(
                "desk_key",
                json!({"keys": "ctrl+s", "window": "Inbox", "delivery_mode": "foreground"}),
            )
            .await
            .unwrap_err();
        assert!(err.contains("allowlist"), "{err}");
        assert!(order(&calls).is_empty(), "{:?}", order(&calls));
    }

    #[tokio::test]
    async fn auto_input_asked_for_the_foreground_runs_there_without_a_window() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac)
            .background(true)
            .auto(true);
        desk.run(
            "desk_key",
            json!({"keys": "cmd+0", "delivery_mode": "foreground"}),
        )
        .await
        .unwrap();
        assert_eq!(order(&calls), ["press_key desktop"]);
        let err = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac)
            .background(true)
            .run(
                "desk_key",
                json!({"keys": "cmd+0", "delivery_mode": "foreground"}),
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("delivery_mode \"foreground\" refused"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn auto_input_refused_after_some_was_sent_stays_an_error_and_is_not_sent_again() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Apps),
            Refuses(
                Behind(Arc::clone(&calls)),
                |t, a| t == "press_key" && a["key"] == "return",
                CLASS_REFUSED,
            ),
            Os::Windows,
        )
        .background(true)
        .auto(true);
        let err = desk
            .run(
                "desk_type",
                json!({"text": "a\nb", "window": "Untitled - Notepad"}),
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("Background delivery is not available"),
            "{err}"
        );
        assert!(sent(&calls, "bring_to_front").is_empty());
        assert!(
            order(&calls).iter().all(|c| c.ends_with("background")),
            "{:?}",
            order(&calls)
        );
    }

    #[tokio::test]
    async fn auto_input_the_driver_could_not_confirm_returns_its_note_without_a_foreground_run() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac)
            .background(true)
            .auto(true);
        let v = ran(
            &desk,
            "desk_type",
            json!({"text": "hi", "window": "Untitled - Notepad"}),
        )
        .await;
        assert!(v["unverified"].is_string(), "{v}");
        assert!(v.get("input").is_none(), "{v}");
        assert_eq!(order(&calls), ["type_text background"]);
    }

    #[tokio::test]
    async fn an_auto_drag_on_windows_runs_in_the_foreground_from_the_start() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Windows)
            .background(true)
            .auto(true);
        let out = desk
            .run(
                "desk_drag",
                json!({"x": 200.0, "y": 100.0, "to_x": 300.0, "to_y": 100.0, "window": "Untitled - Notepad"}),
            )
            .await
            .unwrap();
        assert!(
            out.text.contains("\"input\":\"foreground\""),
            "{}",
            out.text
        );
        assert_eq!(order(&calls), ["bring_to_front -", "drag desktop"]);
    }

    #[tokio::test]
    async fn a_shot_by_window_captures_that_window_on_any_display_within_the_allowlist() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), SecondDisplay(Arc::clone(&calls)), Os::Mac);
        let size = |out: Output| {
            let v: Value = serde_json::from_str(&out.text).unwrap();
            (
                v["width"].clone(),
                v["height"].clone(),
                out.image_b64.is_some(),
            )
        };
        let whole = desk
            .run("desk_shot", json!({"window": "\u{5fae}\u{4fe1}"}))
            .await
            .unwrap();
        assert_eq!(size(whole), (json!(846), json!(774), true));
        let read = sent(&calls, "get_window_state");
        assert_eq!(read.len(), 1, "{read:?}");
        assert_eq!(
            (
                &read[0]["window_id"],
                &read[0]["include_accessibility_tree"]
            ),
            (&json!(100), &json!(false))
        );
        assert!(sent(&calls, "get_desktop_state").is_empty());
        let part = desk
            .run(
                "desk_shot",
                json!({"window": "\u{5fae}\u{4fe1}", "x": 10, "y": 20, "w": 100, "h": 50}),
            )
            .await
            .unwrap();
        assert_eq!(size(part), (json!(100), json!(50), true));
        desk.run("desk_shot", json!({"pid": 9})).await.unwrap();
        assert_eq!(sent(&calls, "get_window_state").len(), 2);
        assert_eq!(sent(&calls, "get_desktop_state").len(), 1);
        let off = desk
            .run("desk_shot", json!({"x": -1416, "y": 0, "w": 100, "h": 100}))
            .await
            .unwrap_err();
        assert!(off.ends_with(OTHER_DISPLAY), "{off}");
        let gated_calls = Arc::new(Mutex::new(Vec::new()));
        let gated = Desk::new(
            || Ok(Apps),
            SecondDisplay(Arc::clone(&gated_calls)),
            Os::Mac,
        )
        .allow(&["notepad".into()]);
        let refused = gated
            .run("desk_shot", json!({"window": "\u{5fae}\u{4fe1}"}))
            .await
            .unwrap_err();
        assert_eq!(
            refused,
            "no window \"\u{5fae}\u{4fe1}\"; windows: [\"Untitled - Notepad\"]"
        );
        assert!(sent(&gated_calls, "get_window_state").is_empty());
    }

    #[tokio::test]
    async fn a_click_after_a_shot_of_its_window_lands_where_the_click_before_it_landed() {
        for background in [false, true] {
            let driver = Wide::new(2.0);
            let desk = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac).background(background);
            let point = json!({"x": -1600.0, "y": 800.0});
            desk.run("desk_click", point.clone()).await.unwrap();
            let before = driver.landed();
            desk.run("desk_shot", json!({"window": "Wide"}))
                .await
                .unwrap();
            desk.run("desk_click", point).await.unwrap();
            let after = driver.landed();
            assert_eq!(before, [(-800.0, 400.0)], "background {background}");
            assert_eq!(after[1], (-800.0, 400.0), "background {background}");
        }
    }

    #[tokio::test]
    async fn with_a_window_x_and_y_are_pixels_of_its_shot_on_any_display_and_scale() {
        for (main, background, shot_first) in [
            (1.0, true, false),
            (2.0, true, true),
            (1.0, false, true),
            (2.0, false, false),
        ] {
            let driver = Wide::new(main);
            let desk = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac).background(background);
            if shot_first {
                desk.run("desk_shot", json!({"window": "Wide"}))
                    .await
                    .unwrap();
            } else {
                desk.run("desk_click", json!({"x": -800.0 * main, "y": 400.0 * main}))
                    .await
                    .unwrap();
            }
            desk.run(
                "desk_click",
                json!({"x": 1000.0, "y": 600.0, "window": "Wide"}),
            )
            .await
            .unwrap();
            assert_eq!(
                driver.landed().last(),
                Some(&(-800.0, 400.0)),
                "main {main}, background {background}, shot first {shot_first}"
            );
        }
    }

    #[tokio::test]
    async fn a_scroll_or_drag_with_a_window_takes_pixels_of_its_shot() {
        let driver = Wide::new(2.0);
        let back = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac).background(true);
        back.run(
            "desk_scroll",
            json!({"direction": "down", "x": 1000.0, "y": 600.0, "window": "Wide"}),
        )
        .await
        .unwrap();
        back.run(
            "desk_drag",
            json!({"x": 100.0, "y": 200.0, "to_x": 1000.0, "to_y": 600.0, "window": "Wide"}),
        )
        .await
        .unwrap();
        let (scroll, drag) = (driver.sent("scroll"), driver.sent("drag"));
        assert_eq!(
            (&scroll[0]["x"], &scroll[0]["y"]),
            (&json!(1000.0), &json!(600.0))
        );
        assert_eq!(
            [
                &drag[0]["from_x"],
                &drag[0]["from_y"],
                &drag[0]["to_x"],
                &drag[0]["to_y"]
            ],
            [&json!(100.0), &json!(200.0), &json!(1000.0), &json!(600.0)]
        );
        assert_eq!(*driver.ratio.lock().unwrap(), 1.0);
        let driver = Wide::new(2.0);
        let fore = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac);
        fore.run(
            "desk_scroll",
            json!({"direction": "down", "x": 1000.0, "y": 600.0, "window": "Wide"}),
        )
        .await
        .unwrap();
        fore.run(
            "desk_drag",
            json!({"x": 100.0, "y": 200.0, "to_x": 1000.0, "to_y": 600.0, "window": "Wide"}),
        )
        .await
        .unwrap();
        let (scroll, drag) = (driver.sent("scroll"), driver.sent("drag"));
        assert_eq!(
            (&scroll[0]["x"], &scroll[0]["y"], &scroll[0]["scope"]),
            (&json!(-1600.0), &json!(800.0), &json!("desktop"))
        );
        assert_eq!(
            [
                &drag[0]["from_x"],
                &drag[0]["from_y"],
                &drag[0]["to_x"],
                &drag[0]["to_y"]
            ],
            [
                &json!(-2500.0),
                &json!(400.0),
                &json!(-1600.0),
                &json!(800.0)
            ]
        );
    }

    #[tokio::test]
    async fn a_title_two_windows_share_takes_no_points_in_shot_pixels() {
        let driver = Wide::with(1.0, ("Wide", Some("Wide")), false);
        let desk = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac).background(true);
        for (tool, args) in [
            (
                "desk_click",
                json!({"x": 10.0, "y": 10.0, "window": "Wide"}),
            ),
            (
                "desk_scroll",
                json!({"direction": "down", "x": 10.0, "y": 10.0, "window": "Wide"}),
            ),
            (
                "desk_drag",
                json!({"x": 10.0, "y": 10.0, "to_x": 20.0, "to_y": 20.0, "window": "Wide"}),
            ),
        ] {
            let err = desk.run(tool, args).await.unwrap_err();
            assert!(err.contains("a title of its own"), "{tool}: {err}");
        }
        assert!(driver.sent("click").is_empty() && driver.sent("scroll").is_empty());
        let v = ran(&desk, "desk_shot", json!({"window": "Wide"})).await;
        let read = driver.sent("get_window_state");
        assert_eq!(
            (&v["window_id"], &v["matches"]),
            (&read[read.len() - 1]["window_id"], &json!(2)),
            "{v}"
        );
        desk.run("desk_click", json!({"x": -800.0, "y": 400.0}))
            .await
            .unwrap();
        assert_eq!(driver.landed(), [(-800.0, 400.0)]);
    }

    #[tokio::test]
    async fn a_title_that_matches_two_windows_at_one_tier_takes_no_points_in_shot_pixels() {
        let driver = Wide::with(1.0, ("Draft — Chrome", Some("Inbox — Chrome")), false);
        let desk = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac).background(true);
        let click = |window: &'static str| {
            desk.run(
                "desk_click",
                json!({"x": 1000.0, "y": 600.0, "window": window}),
            )
        };
        let err = click("Chrome").await.unwrap_err();
        assert!(err.contains("a longer title"), "{err}");
        assert!(driver.landed().is_empty());
        click("Draft").await.unwrap();
        assert_eq!(driver.landed(), [(-800.0, 400.0)]);
    }

    #[tokio::test]
    async fn a_window_shot_during_a_click_does_not_change_the_scale_the_click_is_sent_by() {
        let driver = Wide::with(2.0, ("Wide", None), true);
        let desk = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac).background(true);
        let (clicked, shot) = tokio::join!(
            desk.run("desk_click", json!({"x": -1600.0, "y": 800.0})),
            async {
                tokio::time::sleep(Duration::from_millis(10)).await;
                desk.run("desk_shot", json!({"window": "Wide"})).await
            }
        );
        clicked.unwrap();
        shot.unwrap();
        assert_eq!(driver.landed(), [(-800.0, 400.0)]);
    }

    #[tokio::test]
    async fn shot_pixels_are_refused_once_their_window_changed_size_and_follow_a_window_that_moved()
    {
        for background in [false, true] {
            let driver = Wide::new(1.0);
            let desk = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac).background(background);
            desk.run("desk_shot", json!({"window": "Wide"}))
                .await
                .unwrap();
            *driver.bounds.lock().unwrap() = [-1300.0, 100.0, 1200.0, 600.0];
            for (tool, args) in [
                (
                    "desk_click",
                    json!({"x": 1000.0, "y": 600.0, "window": "Wide"}),
                ),
                (
                    "desk_scroll",
                    json!({"direction": "down", "x": 1000.0, "y": 600.0, "window": "Wide"}),
                ),
                (
                    "desk_drag",
                    json!({"x": 100.0, "y": 200.0, "to_x": 1000.0, "to_y": 600.0, "window": "Wide"}),
                ),
            ] {
                let err = desk.run(tool, args).await.unwrap_err();
                assert_eq!(err, RESIZED_SINCE_SHOT, "{tool} background {background}");
            }
            assert!(
                driver.landed().is_empty()
                    && driver.sent("scroll").is_empty()
                    && driver.sent("drag").is_empty(),
                "background {background}"
            );
            desk.run(
                "desk_shot",
                json!({"window": "Wide", "x": 5000, "y": 0, "w": 50, "h": 50}),
            )
            .await
            .unwrap_err();
            let err = desk
                .run(
                    "desk_click",
                    json!({"x": 1000.0, "y": 600.0, "window": "Wide"}),
                )
                .await
                .unwrap_err();
            assert_eq!(err, RESIZED_SINCE_SHOT, "background {background}");
            desk.run("desk_shot", json!({"window": "Wide"}))
                .await
                .unwrap();
            *driver.bounds.lock().unwrap() = [-1000.0, 200.0, 1200.0, 600.0];
            desk.run(
                "desk_click",
                json!({"x": 1000.0, "y": 600.0, "window": "Wide"}),
            )
            .await
            .unwrap();
            assert_eq!(
                driver.landed(),
                [(-500.0, 500.0)],
                "background {background}"
            );
            *driver.backing.lock().unwrap() = 1.0;
            *driver.bounds.lock().unwrap() = [2000.0, 200.0, 1200.0, 600.0];
            let err = desk
                .run(
                    "desk_click",
                    json!({"x": 1000.0, "y": 600.0, "window": "Wide"}),
                )
                .await
                .unwrap_err();
            assert_eq!(err, RESIZED_SINCE_SHOT, "background {background}");
        }
    }

    #[tokio::test]
    async fn on_macos_clicks_alternating_between_two_windows_read_each_window_once() {
        for background in [false, true] {
            let driver = Duo::new();
            let desk = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac).background(background);
            alternate(&desk, &driver, &format!("background {background}")).await;
            assert_eq!(driver.reads(), 2, "background {background}");
        }
    }

    #[tokio::test]
    async fn a_window_moved_to_another_display_costs_one_read_and_a_resized_one_refuses_its_shot_pixels()
     {
        for background in [false, true] {
            let driver = Duo::new();
            let desk = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac).background(background);
            alternate(&desk, &driver, &format!("background {background}")).await;
            let reads = driver.reads();
            driver.place(50, [1700.0, 0.0, 800.0, 600.0], 1.0);
            desk.run("desk_click", json!({"x": 2100.0, "y": 200.0}))
                .await
                .unwrap();
            assert_eq!(
                (driver.reads() - reads, driver.landed().last()),
                (1, Some(&(2100.0, 200.0))),
                "background {background}"
            );
            desk.run("desk_click", json!({"x": 300.0, "y": 200.0}))
                .await
                .unwrap();
            assert_eq!(
                (driver.reads() - reads, driver.landed().last()),
                (1, Some(&(300.0, 200.0))),
                "background {background}"
            );
            desk.run("desk_shot", json!({"window": "abD"}))
                .await
                .unwrap();
            driver.place(50, [1700.0, 0.0, 1000.0, 600.0], 1.0);
            let clicks = driver.sent("click").len();
            let err = desk
                .run(
                    "desk_click",
                    json!({"x": 400.0, "y": 300.0, "window": "abD"}),
                )
                .await
                .unwrap_err();
            assert_eq!(err, RESIZED_SINCE_SHOT, "background {background}");
            assert_eq!(
                driver.sent("click").len(),
                clicks,
                "background {background}"
            );
        }
    }

    #[tokio::test]
    async fn a_driver_that_lost_its_frames_costs_one_read_not_a_stuck_window() {
        for background in [false, true] {
            let driver = Duo::new();
            let desk = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac).background(background);
            alternate(&desk, &driver, &format!("background {background}")).await;
            let reads = driver.reads();
            driver.forget();
            desk.run(
                "desk_click",
                json!({"x": 400.0, "y": 300.0, "window": "abC"}),
            )
            .await
            .unwrap();
            assert_eq!(
                (driver.reads() - reads, driver.landed().last()),
                (1, Some(&(200.0, 150.0))),
                "background {background}"
            );
        }
        let driver = Duo::new();
        let desk = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac).background(true);
        alternate(&desk, &driver, "scroll").await;
        let reads = driver.reads();
        driver.forget();
        desk.run(
            "desk_scroll",
            json!({"direction": "down", "x": 400.0, "y": 300.0, "window": "abD"}),
        )
        .await
        .unwrap();
        assert_eq!(
            (driver.reads() - reads, driver.landed().last()),
            (1, Some(&(1100.0, 150.0))),
            "scroll"
        );
        let reads = driver.reads();
        desk.run("desk_click", json!({"x": 300.0, "y": 200.0}))
            .await
            .unwrap();
        driver.forget();
        desk.run(
            "desk_drag",
            json!({"x": 300.0, "y": 200.0, "to_x": 500.0, "to_y": 200.0, "pid": 7}),
        )
        .await
        .unwrap();
        assert_eq!(
            (driver.reads() - reads, driver.sent("drag").len()),
            (2, 2),
            "drag"
        );
        assert!(
            driver.landed().ends_with(&[(300.0, 200.0), (500.0, 200.0)]),
            "drag"
        );
    }

    #[tokio::test]
    async fn off_macos_the_read_cache_stays_one_slot() {
        for os in [Os::Linux, Os::Windows] {
            let driver = Duo::new();
            let desk = Desk::new(|| Ok(notepad()), driver.clone(), os).background(true);
            alternate(&desk, &driver, &format!("{os:?}")).await;
            assert_eq!(driver.reads(), 10, "{os:?}");
        }
    }

    #[tokio::test]
    async fn a_cropped_window_shot_names_its_origin_in_the_window_pixels() {
        let desk = Desk::new(|| Ok(Apps), SecondDisplay(Arc::default()), Os::Mac);
        let origin = |args: Value| async { ran(&desk, "desk_shot", args).await["origin"].clone() };
        assert_eq!(
            origin(json!({"window": "\u{5fae}\u{4fe1}"})).await,
            json!([0, 0])
        );
        assert_eq!(
            origin(json!({"window": "\u{5fae}\u{4fe1}", "x": 10.5, "y": 20, "w": 100, "h": 50}))
                .await,
            json!([10, 20])
        );
    }

    #[tokio::test]
    async fn a_macos_window_shot_says_its_pixels_may_be_stale_on_another_space_or_minimized_and_not_when_covered()
     {
        let away = json!({"is_on_screen": false, "on_current_space": false, "space_ids": [18], "bounds": {"x": 900.0, "y": 100.0, "width": 400.0, "height": 300.0}});
        let mut minimized = doc_at(900.0);
        minimized["is_on_screen"] = false.into();
        for (os, doc, why) in [
            (Os::Mac, doc_at(100.0), None),
            (Os::Mac, away.clone(), Some(Unseen::OffSpace)),
            (Os::Mac, minimized, Some(Unseen::Hidden)),
            (Os::Mac, doc_at(900.0), None),
            (Os::Windows, doc_at(100.0), None),
            (Os::Windows, away, None),
        ] {
            let desk = Desk::new(
                || Ok(Apps),
                Stack(Arc::default(), Mutex::new(doc.clone())),
                os,
            );
            let out = desk
                .run("desk_shot", json!({"window": "Doc"}))
                .await
                .unwrap();
            assert!(out.image_b64.is_some(), "{os:?} {doc}");
            let v: Value = serde_json::from_str(&out.text).unwrap();
            match why {
                Some(why) => {
                    assert_eq!(v["stale"], true, "{os:?} {doc} {v}");
                    assert_eq!(
                        v["note"],
                        format!(
                            "pixels may be stale: TextEdit repaints only when visible, and {}; do not conclude an action failed from this image",
                            why.why()
                        ),
                        "{doc}"
                    );
                }
                None => {
                    assert!(
                        v.get("stale").is_none() && v.get("note").is_none(),
                        "{os:?} {doc} {v}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn unconfirmed_background_input_to_a_minimized_window_may_have_taken_effect_and_to_a_covered_one_keeps_the_driver_note()
     {
        let mut minimized = doc_at(900.0);
        minimized["is_on_screen"] = false.into();
        for (doc, hidden) in [(minimized, true), (doc_at(100.0), false)] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || Ok(Apps),
                Stack(Arc::clone(&calls), Mutex::new(doc.clone())),
                Os::Mac,
            )
            .background(true);
            let clicked = desk
                .run("desk_click", json!({"x": 10.0, "y": 10.0, "window": "Doc"}))
                .await
                .unwrap();
            let typed = desk
                .run("desk_type", json!({"text": "x", "window": "Doc"}))
                .await
                .unwrap();
            let (clicked, typed) = (note(clicked), note(typed));
            if hidden {
                let why = Unseen::Hidden.why();
                assert_eq!(clicked, format!("unverifiable; {why}: {UNSEEN_SENT}"));
                assert_eq!(typed, format!("unverifiable; {why}: {UNSEEN_TYPED}"));
            } else {
                assert_eq!(clicked, "unverifiable: Posted via CGEvent.");
                assert_eq!(typed, "unverifiable: Posted via CGEvent.");
            }
            assert_eq!(sent(&calls, "click").len(), 1, "{doc}");
            assert_eq!(sent(&calls, "type_text").len(), 1, "{doc}");
        }
    }

    #[tokio::test]
    async fn a_restored_window_clicked_by_its_point_keeps_the_driver_note() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut minimized = doc_at(900.0);
        minimized["is_on_screen"] = false.into();
        let desk = Desk::new(
            || Ok(Apps),
            Stack(Arc::clone(&calls), Mutex::new(minimized)),
            Os::Mac,
        )
        .background(true);
        let shot = desk
            .run("desk_shot", json!({"window": "Doc"}))
            .await
            .unwrap();
        assert!(shot.text.contains("\"stale\":true"), "{}", shot.text);
        *desk.driver.1.lock().unwrap() = doc_at(900.0);
        let v = ran(&desk, "desk_click", json!({"x": 1000.0, "y": 200.0})).await;
        assert_eq!(v["unverified"], "unverifiable: Posted via CGEvent.");
        assert_eq!(sent(&calls, "click")[0]["window_id"], 3);
    }

    #[test]
    fn a_window_is_unseen_on_another_space_and_on_macos_also_off_screen() {
        let doc = json!({"window_id": 1, "is_on_screen": true, "on_current_space": true, "space_ids": [8]});
        let mut away = doc.clone();
        away["is_on_screen"] = false.into();
        away["on_current_space"] = false.into();
        away["space_ids"] = json!([18]);
        let mut minimized = doc.clone();
        minimized["is_on_screen"] = false.into();
        for mac in [true, false] {
            assert_eq!(unseen_of(&doc, mac), None);
            assert_eq!(unseen_of(&away, mac), Some(Unseen::OffSpace));
        }
        assert_eq!(unseen_of(&minimized, true), Some(Unseen::Hidden));
        assert_eq!(unseen_of(&minimized, false), None);
    }

    #[tokio::test]
    async fn a_title_picks_the_on_screen_window_over_its_hidden_twin_and_still_reaches_a_lone_minimized_window()
     {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), HiddenTwin(Arc::clone(&calls)), Os::Mac).background(true);
        desk.run(
            "desk_click",
            json!({"x": 416.0, "y": 300.0, "window": "\u{5fae}\u{4fe1}"}),
        )
        .await
        .unwrap();
        let clicks = sent(&calls, "click");
        assert_eq!(clicks.len(), 1, "{clicks:?}");
        assert_eq!(clicks[0]["window_id"], 100, "{clicks:?}");
        desk.run("desk_focus", json!({"window": "Doc"}))
            .await
            .unwrap();
        let fronted = sent(&calls, "bring_to_front");
        assert_eq!(fronted.len(), 1, "{fronted:?}");
        assert_eq!(fronted[0]["window_id"], 300, "{fronted:?}");
    }

    #[tokio::test]
    async fn background_input_lists_a_window_on_another_space_and_foreground_input_does_not() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let back = Desk::new(|| Ok(Apps), Spaces(Arc::clone(&calls)), Os::Mac).background(true);
        let listed: Vec<Value> =
            serde_json::from_str(&back.run("desk_windows", json!({})).await.unwrap().text).unwrap();
        let other: Vec<&Value> = listed.iter().filter(|w| w["space"] == "other").collect();
        assert_eq!(other.len(), 1, "{listed:?}");
        assert_eq!(
            (
                &other[0]["id"],
                &other[0]["title"],
                &other[0]["pid"],
                &other[0]["active"]
            ),
            (
                &json!("84080"),
                &json!("\u{5fae}\u{4fe1}"),
                &json!(9),
                &json!(false)
            )
        );
        let fore = Desk::new(|| Ok(Apps), Spaces(Arc::clone(&calls)), Os::Mac);
        let listed = fore.run("desk_windows", json!({})).await.unwrap().text;
        assert!(!listed.contains("\"space\""), "{listed}");
    }

    #[tokio::test]
    async fn an_allowlisted_app_whose_windows_are_all_on_another_space_takes_background_input() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Spaces(Arc::clone(&calls)), Os::Mac)
            .background(true)
            .allow(&["WeChat".to_owned()]);
        for (tool, args) in [
            (
                "desk_type",
                json!({"text": "x", "window": "\u{5fae}\u{4fe1}"}),
            ),
            (
                "desk_key",
                json!({"keys": "cmd+a", "window": "\u{5fae}\u{4fe1}"}),
            ),
        ] {
            desk.run(tool, args).await.unwrap();
        }
        assert_eq!(sent(&calls, "type_text").len(), 1);
    }

    #[tokio::test]
    async fn a_background_snapshot_of_a_window_on_another_space_says_so_by_title_or_id() {
        for (background, auto) in [(false, false), (true, true), (true, false)] {
            let desk = Desk::new(|| Ok(Apps), Spaces(Arc::default()), Os::Mac)
                .background(background)
                .auto(auto);
            let background = background && !auto;
            for args in [
                json!({"window": "\u{5fae}\u{4fe1}"}),
                json!({"id": "84080"}),
            ] {
                let err = desk.run("desk_snapshot", args.clone()).await.unwrap_err();
                assert_eq!(
                    err.contains("is on another Space"),
                    background,
                    "{background} {args} {err}"
                );
            }
            for args in [
                json!({"name": "x", "window": "\u{5fae}\u{4fe1}"}),
                json!({"name": "x", "id": "84080"}),
            ] {
                let err = desk.run("desk_find", args.clone()).await.unwrap_err();
                assert_eq!(
                    err.contains("is on another Space"),
                    background,
                    "{background} {args} {err}"
                );
            }
            let err = desk
                .run("desk_snapshot", json!({"window": "Nope"}))
                .await
                .unwrap_err();
            assert!(!err.contains("Space"), "{err}");
        }
        for (app, away) in [("wechat", true), ("notepad", false)] {
            let desk = Desk::new(|| Ok(Apps), Spaces(Arc::default()), Os::Mac)
                .background(true)
                .allow(&[app.into()]);
            for (tool, args) in [
                ("desk_snapshot", json!({"window": "\u{5fae}\u{4fe1}"})),
                ("desk_snapshot", json!({"id": "84080"})),
                (
                    "desk_find",
                    json!({"name": "x", "window": "\u{5fae}\u{4fe1}"}),
                ),
                ("desk_find", json!({"name": "x", "id": "84080"})),
            ] {
                let err = desk.run(tool, args.clone()).await.unwrap_err();
                assert_eq!(
                    err.contains("is on another Space"),
                    away,
                    "{app} {tool} {args} {err}"
                );
            }
        }
    }

    #[tokio::test]
    async fn background_input_to_a_title_twin_goes_to_the_window_on_a_space_and_says_not_to_send_it_again()
     {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Spaces(Arc::clone(&calls)), Os::Mac).background(true);
        let typed = desk
            .run(
                "desk_type",
                json!({"text": "x", "window": "\u{5fae}\u{4fe1}"}),
            )
            .await
            .unwrap();
        let sent_text = sent(&calls, "type_text");
        assert_eq!(sent_text.len(), 1, "{sent_text:?}");
        assert_eq!(sent_text[0]["target"]["window_id"], 84080, "{sent_text:?}");
        let typed = note(typed);
        let away = Unseen::OffSpace.why();
        assert!(
            typed.ends_with(&format!("; {away}: {UNSEEN_TYPED}")),
            "{typed}"
        );
        let key = desk
            .run(
                "desk_key",
                json!({"keys": "return", "window": "\u{5fae}\u{4fe1}"}),
            )
            .await
            .unwrap();
        let key = note(key);
        assert!(key.ends_with(&format!("; {away}: {UNSEEN_SENT}")), "{key}");
    }

    #[tokio::test]
    async fn background_input_to_title_twins_on_two_spaces_is_refused_and_names_both() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Spaces(Arc::clone(&calls)), Os::Mac).background(true);
        let err = desk
            .run("desk_type", json!({"text": "x", "window": "Untitled"}))
            .await
            .unwrap_err();
        assert!(
            err.contains("2 on this Space") && err.contains("3 on another Space"),
            "{err}"
        );
        assert!(sent(&calls, "type_text").is_empty());
    }

    #[tokio::test]
    async fn background_input_goes_to_the_named_window_without_raising_it() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac).background(true);
        let window = json!({"kind": "window", "pid": 4, "window_id": 1});
        desk.run(
            "desk_key",
            json!({"keys": "ctrl+s", "window": "Untitled - Notepad"}),
        )
        .await
        .unwrap();
        desk.run("desk_type", json!({"text": "a\nb", "pid": 4}))
            .await
            .unwrap();
        desk.run(
            "desk_click",
            json!({"x": 300.0, "y": 250.0, "window": "Untitled"}),
        )
        .await
        .unwrap();
        desk.run(
            "desk_scroll",
            json!({"direction": "down", "x": 300.0, "y": 250.0, "pid": 4}),
        )
        .await
        .unwrap();
        desk.run(
            "desk_drag",
            json!({"x": 200.0, "y": 100.0, "to_x": 400.0, "to_y": 150.0, "pid": 4}),
        )
        .await
        .unwrap();
        for tool in ["type_text", "press_key", "scroll", "drag"] {
            let all = sent(&calls, tool);
            assert!(!all.is_empty(), "{tool}");
            for a in all {
                assert_eq!(a["target"], window, "{tool} {a}");
                assert_eq!(a["delivery_mode"], "background", "{tool} {a}");
                assert_eq!(a["session"], WINDOW_SESSION, "{tool} {a}");
                assert!(a.get("scope").is_none(), "{tool} {a}");
            }
        }
        let click = sent(&calls, "click");
        assert_eq!(click.len(), 1, "{click:?}");
        assert_eq!(
            (
                &click[0]["session"],
                &click[0]["pid"],
                &click[0]["window_id"],
                &click[0]["delivery_mode"]
            ),
            (
                &json!("desk-window"),
                &json!(4),
                &json!(1),
                &json!("background")
            )
        );
        assert_eq!(
            (&click[0]["x"], &click[0]["y"]),
            (&json!(300.0), &json!(250.0))
        );
        assert_eq!(sent(&calls, "scroll")[0]["x"], 200.0);
        assert_eq!(
            (
                &sent(&calls, "drag")[0]["from_x"],
                &sent(&calls, "drag")[0]["to_y"]
            ),
            (&json!(100.0), &json!(100.0))
        );
        assert!(sent(&calls, "bring_to_front").is_empty());
    }

    #[tokio::test]
    async fn background_typing_after_a_click_the_keyboard_focus_did_not_follow_is_refused() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk =
            Desk::new(|| Ok(Chat("textbox")), Behind(Arc::clone(&calls)), Os::Mac).background(true);
        let click = |y: f64| {
            desk.run(
                "desk_click",
                json!({"x": 300.0, "y": y, "window": "Untitled"}),
            )
        };
        let type_word = || desk.run("desk_type", json!({"text": "word", "window": "Untitled"}));
        let missed: Value = serde_json::from_str(&click(30.0).await.unwrap().text).unwrap();
        assert_eq!(
            missed["focused"],
            json!({"role": "textbox", "name": "Message", "at_click": false})
        );
        let err = type_word().await.unwrap_err();
        assert!(
            err.contains("nothing was typed") && err.contains("textbox \"Message\""),
            "{err}"
        );
        assert!(sent(&calls, "type_text").is_empty());
        let hit: Value = serde_json::from_str(&click(480.0).await.unwrap().text).unwrap();
        assert_eq!(hit["focused"]["at_click"], true, "{hit}");
        let typed: Value = serde_json::from_str(&type_word().await.unwrap().text).unwrap();
        assert_eq!(
            typed["focused"],
            json!({"role": "textbox", "name": "Message"})
        );
        assert_eq!(sent(&calls, "type_text").len(), 1);
        click(30.0).await.unwrap();
        desk.run("desk_key", json!({"keys": "tab", "window": "Untitled"}))
            .await
            .unwrap();
        type_word().await.unwrap();
        assert_eq!(sent(&calls, "type_text").len(), 2);
    }

    #[tokio::test]
    async fn background_typing_after_a_click_into_an_app_with_no_focused_text_field_needs_focus_unverified()
     {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk =
            Desk::new(|| Ok(Chat("window")), Behind(Arc::clone(&calls)), Os::Mac).background(true);
        desk.run(
            "desk_click",
            json!({"x": 300.0, "y": 30.0, "window": "Untitled"}),
        )
        .await
        .unwrap();
        let err = desk
            .run("desk_type", json!({"text": "word", "window": "Untitled"}))
            .await
            .unwrap_err();
        assert_eq!(err, FOCUS_UNREAD);
        assert!(sent(&calls, "type_text").is_empty());
        let typed = ran(
            &desk,
            "desk_type",
            json!({"text": "word", "window": "Untitled", "focus": "unverified"}),
        )
        .await;
        assert_eq!(sent(&calls, "type_text").len(), 1);
        assert_eq!(
            typed["focused"],
            json!({"role": "window", "name": "Message"})
        );
        assert!(
            typed["unverified"]
                .as_str()
                .is_some_and(|n| n.ends_with(FOCUS_UNKNOWN)),
            "{typed}"
        );
    }

    #[tokio::test]
    async fn a_macos_background_type_that_fails_after_its_focus_read_found_a_password_field_ends_by_saying_so()
     {
        type OpenSecret = fn() -> Result<Secret, String>;
        let opens: [(OpenSecret, &str); 2] = [
            (|| Ok(Secret(true, 0)), INTO_PASSWORD_FIELD),
            (|| Ok(Secret(false, 0)), ""),
        ];
        for (open, clause) in opens {
            for (text, failed) in [
                ("b", "type_text: refused"),
                (
                    "a\nb",
                    "1 of 2 lines and the Return after line 1 were typed, then this stopped the rest: type_text: refused",
                ),
            ] {
                let desk = Desk::new(open, FailsText(Behind(Arc::default()), "b"), Os::Mac)
                    .background(true);
                let err = desk
                    .run(
                        "desk_type",
                        json!({"text": text, "window": "Untitled - Notepad"}),
                    )
                    .await
                    .unwrap_err();
                assert_eq!(err, format!("{failed}{clause}"), "{text:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_type_says_protected_only_for_a_password_field_its_own_focus_read_finds() {
        type OpenSecret = fn() -> Result<Secret, String>;
        let opens: [(OpenSecret, bool); 2] = [
            (|| Ok(Secret(true, 0)), true),
            (|| Ok(Secret(false, 0)), false),
        ];
        for (os, background, args) in [
            (Os::Linux, false, json!({"text": "hello"})),
            (
                Os::Mac,
                true,
                json!({"text": "hello", "window": "Untitled - Notepad"}),
            ),
            (Os::Windows, true, json!({"text": "hello", "pid": 4})),
        ] {
            for (open, password) in opens {
                let desk = Desk::new(open, Behind(Arc::default()), os)
                    .background(background)
                    .with_typer(|_, _, _| Ok(true));
                let out = ran(&desk, "desk_type", args.clone()).await;
                let protected = password && os != Os::Windows;
                assert_eq!(
                    out.get("protected"),
                    protected.then_some(&Value::Bool(true)),
                    "{os:?} {password}: {out}"
                );
                let reads = desk.access.run(CALL_LIMIT, (), |b| Ok(b.1)).await.unwrap();
                assert_eq!(reads, usize::from(os == Os::Linux), "{os:?} {password}");
            }
        }
    }

    #[tokio::test]
    async fn a_lock_screen_refusal_says_once_that_shuttle_cannot_reach_the_password_field() {
        for (os, auto, notes) in [
            (Os::Mac, false, 1),
            (Os::Mac, true, 1),
            (Os::Linux, false, 0),
        ] {
            let desk = Desk::new(|| Ok(Apps), Locked(Behind(Arc::default())), os)
                .background(true)
                .auto(auto);
            let err = desk
                .run(
                    "desk_key",
                    json!({"keys": "return", "window": "Untitled - Notepad"}),
                )
                .await
                .unwrap_err();
            assert!(err.contains(LOCK_HINT), "{os:?} {auto} {err}");
            assert_eq!(
                err.matches(LOCKED_SCREEN).count(),
                notes,
                "{os:?} {auto} {err}"
            );
        }
    }

    #[tokio::test]
    async fn locked_input_typing_aimed_at_loginwindows_pid_sends_nothing() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Apps),
            LoginWindow(Behind(Arc::clone(&calls))),
            Os::Mac,
        )
        .background(true)
        .locked_input(true);
        for (tool, args) in [
            ("desk_type", json!({"text": "a", "pid": 776})),
            ("desk_key", json!({"keys": "return", "pid": 776})),
        ] {
            let err = desk.run(tool, args).await.unwrap_err();
            assert_eq!(err, "no focused window", "{tool}");
        }
        assert!(sent(&calls, "type_text").is_empty());
        assert!(sent(&calls, "press_key").is_empty());
        desk.run("desk_type", json!({"text": "a", "pid": 4}))
            .await
            .unwrap();
        assert_eq!(sent(&calls, "type_text").len(), 1);
    }

    #[tokio::test]
    async fn locked_input_asks_the_driver_to_send_background_keys_and_typing_only() {
        for (background, on) in [(true, false), (true, true), (false, true)] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac)
                .background(background)
                .locked_input(on);
            desk.run("desk_key", json!({"keys": "return", "pid": 4}))
                .await
                .unwrap();
            desk.run("desk_type", json!({"text": "a", "pid": 4}))
                .await
                .unwrap();
            desk.run("desk_click", json!({"x": 300.0, "y": 250.0, "pid": 4}))
                .await
                .unwrap();
            let asked = background && on;
            for tool in ["press_key", "type_text"] {
                let all = sent(&calls, tool);
                assert!(!all.is_empty(), "{tool}");
                for a in all {
                    assert_eq!(a.get("locked_input").is_some(), asked, "{tool} {a}");
                }
            }
            assert!(
                sent(&calls, "click")
                    .iter()
                    .all(|a| a.get("locked_input").is_none())
            );
            desk.run("desk_key", json!({"keys": "cmd+s", "pid": 4}))
                .await
                .unwrap();
            let chord = sent(&calls, "press_key").pop().unwrap();
            assert_eq!(chord["modifiers"], json!(["cmd"]));
            assert!(chord.get("locked_input").is_none(), "{chord}");
        }
        let refusing = Desk::new(
            || Ok(Apps),
            Refuses(
                Behind(Arc::new(Mutex::new(Vec::new()))),
                |_, a| a.get("locked_input").is_some(),
                LOCKED_REFUSAL,
            ),
            Os::Mac,
        )
        .background(true)
        .locked_input(true);
        let err = refusing
            .run("desk_type", json!({"text": "a", "pid": 4}))
            .await
            .unwrap_err();
        assert!(err.contains(LOCKED_REFUSAL), "{err}");
    }

    #[tokio::test]
    async fn macos_background_input_never_waits_for_the_driver_s_window_change_report() {
        for background in [true, false] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk =
                Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac).background(background);
            let args = if background {
                json!({"keys": "backspace", "pid": 4, "repeat": 3})
            } else {
                json!({"keys": "backspace", "repeat": 3})
            };
            desk.run("desk_key", args).await.unwrap();
            let waits: Vec<_> = sent(&calls, "press_key")
                .iter()
                .map(|a| a.get("post_action_wait").cloned())
                .collect();
            let skip = background.then(|| json!("none"));
            assert_eq!(waits, [skip.clone(), skip.clone(), skip], "{background}");
        }
    }

    #[tokio::test]
    async fn a_repeated_key_sends_no_window_watch_choice_off_macos() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Windows).background(true);
        desk.run(
            "desk_key",
            json!({"keys": "backspace", "pid": 4, "repeat": 3}),
        )
        .await
        .unwrap();
        let presses = sent(&calls, "press_key");
        assert_eq!(presses.len(), 3);
        assert!(presses.iter().all(|a| a.get("post_action_wait").is_none()));
    }

    #[tokio::test]
    async fn a_repeated_foreground_key_stops_at_the_first_press_its_window_is_not_in_front_for() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Windows);
        let err = desk
            .run(
                "desk_key",
                json!({"keys": "backspace", "pid": 8, "repeat": 3}),
            )
            .await
            .unwrap_err();
        assert_eq!(
            err,
            "1 of 3 presses were sent, then the window left the front, so the rest were not sent"
        );
        assert_eq!(sent(&calls, "press_key").len(), 1);
        desk.run(
            "desk_key",
            json!({"keys": "backspace", "pid": 4, "repeat": 3}),
        )
        .await
        .unwrap();
        assert_eq!(sent(&calls, "press_key").len(), 4);
    }

    #[tokio::test]
    async fn input_asking_for_a_delivery_mode_the_desk_does_not_use_is_refused_before_it_is_sent() {
        for background in [true, false] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk =
                Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac).background(background);
            let (other, same) = if background {
                ("foreground", "background")
            } else {
                ("background", "foreground")
            };
            let click = |mode: &str| {
                desk.run(
                    "desk_click",
                    json!({"x": 300.0, "y": 250.0, "window": "Untitled", "delivery_mode": mode}),
                )
            };
            let err = click(other).await.unwrap_err();
            assert!(
                err.contains(&format!(
                    "delivery_mode \"{other}\" refused, nothing was sent"
                )),
                "{err}"
            );
            assert!(sent(&calls, "click").is_empty());
            click(same).await.unwrap();
            assert_eq!(sent(&calls, "click").len(), 1);
        }
    }

    #[tokio::test]
    async fn a_linux_launch_raises_the_running_app_and_starts_it_only_when_asked_or_absent() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Linux);
        let raised = ran(&desk, "desk_launch", json!({"app": "mail"})).await;
        assert_eq!(
            (&raised["running"], &raised["title"], &raised["pid"]),
            (&json!(true), &json!("Inbox"), &json!(8)),
            "{raised}"
        );
        assert_eq!(sent(&calls, "bring_to_front").len(), 1);
        assert!(sent(&calls, "launch_app").is_empty());
        let args = json!({"app": "mail", "args": ["--compose"]});
        desk.run("desk_launch", args).await.unwrap();
        desk.run("desk_launch", json!({"app": "Mousepad"}))
            .await
            .unwrap();
        assert_eq!(sent(&calls, "launch_app").len(), 2);
        assert_eq!(sent(&calls, "bring_to_front").len(), 1);
    }

    #[tokio::test]
    async fn on_linux_pointer_input_another_app_s_grab_would_take_raises_and_sends_nothing() {
        let grab: GrabCheck = |w| match w {
            Some((8, 2)) => Err("grabbed".to_owned()),
            _ => Ok(()),
        };
        let calls = Arc::new(Mutex::new(Vec::new()));
        let covered =
            Desk::new(|| Ok(Apps), Topmost(covered_by(&calls, NOTEPAD)), Os::Linux).with_grab(grab);
        for (tool, args) in inbox_pointers() {
            assert_eq!(
                covered.run(tool, args).await.unwrap_err(),
                "grabbed",
                "{tool}"
            );
        }
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Linux).with_grab(grab);
        let args = json!({"window": "Inbox", "pid": 8, "direction": "down"});
        assert_eq!(desk.run("desk_scroll", args).await.unwrap_err(), "grabbed");
        for tool in ["bring_to_front", "click", "scroll", "drag"] {
            assert!(sent(&calls, tool).is_empty(), "{tool}: {:?}", order(&calls));
        }
    }

    #[tokio::test]
    async fn a_linux_launch_of_a_running_app_another_app_s_grab_would_take_raises_nothing() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk =
            Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Linux).with_grab(|w| match w {
                Some((8, 2)) => Err("grabbed".to_owned()),
                _ => Ok(()),
            });
        assert_eq!(
            desk.run("desk_launch", json!({"app": "mail"}))
                .await
                .unwrap_err(),
            "grabbed"
        );
        assert!(sent(&calls, "bring_to_front").is_empty());
        assert!(sent(&calls, "launch_app").is_empty());
    }

    #[tokio::test]
    async fn a_linux_launch_of_an_app_whose_window_id_cannot_be_told_from_a_twin_raises_it_by_title()
     {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let driver = Twins(Arc::clone(&calls), 0.0, "Untitled - Notepad", 0.0);
        let desk = Desk::new(|| Ok(TwinDocs::new(false, false, false)), driver, Os::Linux);
        let raised = ran(&desk, "desk_launch", json!({"app": "Notepad"})).await;
        assert_eq!(raised["running"], json!(true), "{raised}");
        assert_eq!(sent(&calls, "bring_to_front").len(), 1);
        assert!(sent(&calls, "launch_app").is_empty());
    }

    #[tokio::test]
    async fn a_linux_launch_raises_the_new_window_under_foreground_input_and_fails_on_a_grab() {
        let free: GrabCheck = |_| Ok(());
        let grabbed: GrabCheck = |w| w.map_or(Ok(()), |_| Err("grabbed".to_owned()));
        let cases = [
            (false, free, Ok("; brought its window to the front"), 1),
            (true, free, Ok("."), 0),
            (
                false,
                grabbed,
                Err("; its window was not raised: grabbed"),
                0,
            ),
        ];
        for (background, grab, tail, raises) in cases {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || Ok(Apps),
                LaunchedWindow(Behind(Arc::clone(&calls))),
                Os::Linux,
            )
            .background(background)
            .with_grab(grab);
            let launched = desk
                .run("desk_launch", json!({"app": "Mousepad"}))
                .await
                .map(|out| serde_json::from_str::<Value>(&out.text).unwrap()["launched"].take());
            let want = tail
                .map(|t| json!(format!("Launched mousepad (pid 9){t}")))
                .map_err(|t| format!("Launched mousepad (pid 9){t}"));
            assert_eq!(launched, want, "{background}");
            assert_eq!(
                sent(&calls, "bring_to_front"),
                vec![front(9, 5); raises],
                "{background}"
            );
        }
    }

    #[tokio::test]
    async fn a_macos_launch_never_raises_a_running_app_and_a_windows_one_does() {
        for (os, raised) in [(Os::Mac, false), (Os::Windows, true)] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), os);
            desk.run("desk_launch", json!({"app": "Mail"}))
                .await
                .unwrap();
            assert_eq!(sent(&calls, "launch_app").is_empty(), raised, "{os:?}");
            assert_eq!(
                sent(&calls, "bring_to_front").len(),
                usize::from(raised),
                "{os:?}"
            );
        }
    }

    #[test]
    fn a_window_names_an_app_by_its_process_or_the_desktop_id_of_its_menu_name() {
        assert!(names_app("xfce4-terminal", "Terminal"));
        assert!(names_app("xfce4-terminal", "xfce4-terminal"));
        assert!(names_app("xfce4-terminal", "xfce4-terminal-emulator"));
        assert!(!names_app("xfce4-terminal", "Mousepad"));
        assert!(!names_app("", "Terminal"));
    }

    #[test]
    fn a_name_matches_the_start_or_end_of_app_words_never_a_short_fragment() {
        for (app, name) in [
            ("Notepad.exe", "Notepad"),
            ("Notepad.exe", "Note"),
            ("Google Chrome", "Chrome"),
            ("chrome", "Google Chrome"),
            ("gnome-terminal-server", "gnome-terminal"),
            ("TextEdit", "textedit"),
            ("TextEdit", "Text"),
            ("xfce4-terminal", "term"),
            ("xfce4-terminal", "Xfce Terminal"),
            ("mousepad", "mouse"),
            ("mspaint.exe", "Paint"),
            ("msedge.exe", "Edge"),
            ("notepad++.exe", "Notepad++"),
        ] {
            assert!(names_app(app, name), "{app} {name}");
        }
        for (app, name) in [
            ("mousepad", "pad"),
            ("xfce4-terminal", "rmin"),
            ("xfce4-terminal", "e"),
            ("xfce4-terminal", "xf"),
            ("xfce4-terminal", ""),
            ("xfce4-terminal", "  "),
            ("Notepad.exe", "No"),
            ("notepad++.exe", "notepad"),
            ("Notepad.exe", "notepad++"),
        ] {
            assert!(!names_app(app, name), "{app} {name:?}");
        }
    }

    #[tokio::test]
    async fn an_allowlist_refuses_launch_flags_and_keeps_plain_arguments() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Linux)
            .allow(&["Google Chrome".into()]);
        let err = desk
            .run(
                "desk_launch",
                json!({"app": "Google Chrome", "args": ["--gpu-launcher=/bin/sh"]}),
            )
            .await
            .unwrap_err();
        assert_eq!(err, LAUNCH_FLAGS);
        assert!(sent(&calls, "launch_app").is_empty());
        desk.run(
            "desk_launch",
            json!({"app": "Google Chrome", "args": ["https://example.com/"]}),
        )
        .await
        .unwrap();
        assert_eq!(sent(&calls, "launch_app").len(), 1);
        let windows = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Windows)
            .allow(&["Google Chrome".into()]);
        let err = windows
            .run(
                "desk_launch",
                json!({"app": "Google Chrome", "args": ["/gpu-launcher=cmd"]}),
            )
            .await
            .unwrap_err();
        assert_eq!(err, LAUNCH_FLAGS);
    }

    #[tokio::test]
    async fn a_macos_launch_retries_by_bundle_only_for_a_bundle_s_own_executable() {
        struct Named(Arc<Mutex<Vec<String>>>);

        impl Input for Named {
            async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
                let name = args["name"].as_str().unwrap_or_default().to_owned();
                self.0.lock().unwrap().push(name.clone());
                match (tool, name.as_str()) {
                    ("launch_app", "TextEdit") => Ok(
                        json!({"content": [{"type": "text", "text": "Launched TextEdit (pid 4) in background."}]}),
                    ),
                    ("launch_app", _) => Err(format!(
                        "launch_app: No installed macOS app found for name '{name}'."
                    )),
                    _ => Ok(json!({})),
                }
            }
        }

        let running = || {
            Ok(Stub::of(vec![
                Frame {
                    bundle: Some("TextEdit".into()),
                    ..frame("w", "未命名", 4, true, Some("文本编辑"))
                },
                frame("v", "Untitled - Notepad", 5, false, Some("notepad.exe")),
            ]))
        };
        let names = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(running, Named(Arc::clone(&names)), Os::Mac);
        desk.run("desk_launch", json!({"app": "文本编辑"}))
            .await
            .unwrap();
        let err = desk
            .run("desk_launch", json!({"app": "notepad.exe"}))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            "launch_app: No installed macOS app found for name 'notepad.exe'."
        );
        assert_eq!(
            *names.lock().unwrap(),
            ["文本编辑", "TextEdit", "notepad.exe"]
        );
    }

    #[tokio::test]
    async fn a_launch_with_arguments_starts_a_new_instance_on_macos_with_them() {
        for os in [Os::Mac, Os::Linux, Os::Windows] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), os);
            let args = json!(["--profile-directory=Profile 1", "https://example.com/"]);
            desk.run("desk_launch", json!({"app": "Google Chrome", "args": args}))
                .await
                .unwrap();
            desk.run("desk_launch", json!({"app": "Google Chrome"}))
                .await
                .unwrap();
            let sent = sent(&calls, "launch_app");
            assert_eq!(sent[0]["additional_arguments"], args, "{os:?} {sent:?}");
            assert_eq!(
                sent[0].get("creates_new_application_instance").is_some(),
                os == Os::Mac,
                "{os:?} {sent:?}"
            );
            assert!(sent[1].get("additional_arguments").is_none(), "{sent:?}");
            assert!(
                sent[1].get("creates_new_application_instance").is_none(),
                "{sent:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_launch_with_only_urls_hands_them_to_the_running_app_on_macos() {
        for os in [Os::Mac, Os::Linux, Os::Windows] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), os);
            let urls = json!(["https://example.com/", "/tmp/page.html"]);
            desk.run("desk_launch", json!({"app": "Safari", "args": urls}))
                .await
                .unwrap();
            let sent = sent(&calls, "launch_app");
            let (opened, argv) = if os == Os::Mac {
                (&urls, &Value::Null)
            } else {
                (&Value::Null, &urls)
            };
            assert_eq!(&sent[0]["urls"], opened, "{os:?} {sent:?}");
            assert_eq!(&sent[0]["additional_arguments"], argv, "{os:?} {sent:?}");
            assert!(
                sent[0].get("creates_new_application_instance").is_none(),
                "{os:?} {sent:?}"
            );
        }
    }

    #[tokio::test]
    async fn input_names_a_window_by_its_whole_accessibility_title_where_the_driver_lists_it_elided()
     {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(long()), Elided(Arc::clone(&calls)), Os::Mac).background(true);
        desk.run("desk_key", json!({"keys": "cmd+t", "window": LONG_TITLE}))
            .await
            .unwrap();
        let sent = sent(&calls, "press_key");
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0]["target"]["window_id"], 41, "{sent:?}");
        let err = desk
            .run("desk_key", json!({"keys": "cmd+t", "window": "Nope"}))
            .await
            .unwrap_err();
        assert!(err.contains(LONG_TITLE), "{err}");
    }

    #[tokio::test]
    async fn background_input_without_a_target_or_into_a_window_that_refuses_the_pointer_is_refused()
     {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac).background(true);
        for (tool, args) in [
            ("desk_key", json!({"keys": "a"})),
            ("desk_type", json!({"text": "a"})),
            ("desk_scroll", json!({"direction": "down"})),
            (
                "desk_drag",
                json!({"x": 1.0, "y": 1.0, "to_x": 2.0, "to_y": 2.0}),
            ),
        ] {
            let err = desk.run(tool, args).await.unwrap_err();
            assert!(err.contains("needs its target window"), "{tool}: {err}");
        }
        let err = desk
            .run(
                "desk_scroll",
                json!({"direction": "down", "x": 600.0, "window": "Untitled"}),
            )
            .await
            .unwrap_err();
        assert!(err.contains("both x and y"), "{err}");
        for (tool, args) in [
            (
                "desk_click",
                json!({"x": 300.0, "y": 100.0, "window": "Inbox"}),
            ),
            (
                "desk_scroll",
                json!({"direction": "down", "x": 300.0, "y": 100.0, "window": "Inbox"}),
            ),
            (
                "desk_drag",
                json!({"x": 300.0, "y": 100.0, "to_x": 400.0, "to_y": 100.0, "window": "Inbox"}),
            ),
        ] {
            let err = desk.run(tool, args).await.unwrap_err();
            assert!(
                err.contains("no pointer input without the foreground"),
                "{tool}: {err}"
            );
        }
        for tool in [
            "type_text",
            "press_key",
            "scroll",
            "drag",
            "click",
            "bring_to_front",
        ] {
            assert!(sent(&calls, tool).is_empty(), "{tool}");
        }
    }

    #[tokio::test]
    async fn macos_sends_the_plus_key_as_shift_and_equals_only_on_the_hid_path() {
        for (background, want) in [
            (false, json!({"key": "=", "modifiers": ["cmd", "shift"]})),
            (true, json!({"key": "+", "modifiers": ["cmd"]})),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk =
                Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac).background(background);
            desk.run("desk_key", json!({"keys": "cmd++", "pid": 4}))
                .await
                .unwrap();
            let sent = sent(&calls, "press_key");
            assert_eq!(sent.len(), 1, "background {background}: {sent:?}");
            for field in ["key", "modifiers"] {
                assert_eq!(sent[0][field], want[field], "background {background}");
            }
        }
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac);
        desk.run("desk_key", json!({"keys": "enter"}))
            .await
            .unwrap();
        assert_eq!(
            sent(&calls, "press_key"),
            [json!({"key": "return", "scope": "desktop"})]
        );
    }

    #[tokio::test]
    async fn a_confirmed_key_that_left_a_menu_open_says_so_in_menu_open() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Apps),
            MenuLeftOpen(Behind(Arc::clone(&calls))),
            Os::Mac,
        )
        .background(true);
        let out = ran(&desk, "desk_key", json!({"keys": "cmd+s", "pid": 4})).await;
        assert_eq!(out["effect"], "confirmed", "{out}");
        assert_eq!(
            out["menu_open"],
            "The File menu this call opened may still be open: press escape on the window before other input. Saved.",
            "{out}"
        );
        assert!(out.get("unverified").is_none(), "{out}");
        let front = Desk::new(
            || Ok(Apps),
            MenuLeftOpen(Behind(Arc::clone(&calls))),
            Os::Mac,
        );
        let out = ran(&front, "desk_key", json!({"keys": "cmd+s"})).await;
        assert!(out["menu_open"].is_string(), "{out}");
        assert!(out.get("unverified").is_none(), "{out}");
    }

    #[test]
    fn several_inputs_report_the_weakest_effect_with_its_escalation() {
        let out = |effect: &str, escalation: Value| json!({"structuredContent": {"effect": effect, "escalation": escalation}});
        let mut seen = None;
        weakest(&mut seen, &out("confirmed", Value::Null));
        weakest(
            &mut seen,
            &out("partial", json!({"reason": "r", "target": "t", "x": 1})),
        );
        weakest(&mut seen, &out("unverifiable", Value::Null));
        assert_eq!(
            seen,
            Some(json!({"effect": "partial", "escalation": {"reason": "r", "target": "t"}}))
        );
        weakest(&mut seen, &out("suspected_noop", Value::Null));
        weakest(&mut seen, &out("confirmed", Value::Null));
        assert_eq!(seen, Some(json!({"effect": "suspected_noop"})));
        let mut seen = None;
        weakest(&mut seen, &out("confirmed", Value::Null));
        weakest(&mut seen, &out("new", Value::Null));
        weakest(&mut seen, &out("unverifiable", Value::Null));
        assert_eq!(seen, Some(json!({"effect": "new"})));
    }

    #[tokio::test]
    async fn every_input_result_carries_the_driver_effect_and_only_background_input_an_unverified_note()
     {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let back = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac).background(true);
        let typed = ran(&back, "desk_type", json!({"text": "a", "pid": 4})).await;
        assert_eq!(
            typed["unverified"],
            "unverifiable: Sent 1 char(s) via PostMessage (not verified). (escalation: delivery_failed, to foreground)"
        );
        assert_eq!(typed["effect"], "unverifiable");
        assert_eq!(
            back.run("desk_key", json!({"keys": "enter", "pid": 4}))
                .await
                .unwrap()
                .text,
            json!({"ok": true, "effect": "confirmed"}).to_string()
        );
        let front = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac);
        let typed = ran(&front, "desk_type", json!({"text": "a"})).await;
        assert_eq!(
            typed,
            json!({"ok": true, "chars": 1, "effect": "unverifiable", "escalation": {"reason": "delivery_failed", "target": "foreground"}})
        );
    }

    #[tokio::test]
    async fn a_macos_foreground_type_after_a_click_sends_keys_only_when_the_focused_field_did_not_take_the_text()
     {
        let cases: [(OpenStub, bool); 3] = [
            (|| Ok(Stub::typing(None)), true),
            (|| Ok(Stub::typing(Some(Ok(false)))), true),
            (|| Ok(Stub::typing(Some(Ok(true)))), false),
        ];
        for (i, (stub, keys)) in cases.into_iter().enumerate() {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(stub, Behind(Arc::clone(&calls)), Os::Mac);
            *lock(&desk.plain_click) = Some((40.0, 20.0));
            let out = desk
                .run("desk_type", json!({"text": "report.txt"}))
                .await
                .unwrap();
            assert!(out.text.contains(r#""chars":10"#), "{i} {}", out.text);
            assert_eq!(sent(&calls, "type_text").is_empty(), !keys, "{i}");
        }
    }

    #[tokio::test]
    async fn a_macos_foreground_type_sends_keys_with_no_click_before_it_for_several_lines_or_to_a_named_window()
     {
        let cases = [
            (false, json!({"text": "report.txt"}), 1),
            (true, json!({"text": "report\ntxt"}), 2),
            (
                true,
                json!({"text": "report.txt", "window": "Untitled - Notepad"}),
                1,
            ),
        ];
        for (i, (clicked, args, keys)) in cases.into_iter().enumerate() {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let stub = || Ok(Stub::typing(Some(Err("inserted by accessibility"))));
            let desk = Desk::new(stub, Behind(Arc::clone(&calls)), Os::Mac);
            *lock(&desk.plain_click) = clicked.then_some((40.0, 20.0));
            let out = desk.run("desk_type", args).await;
            assert!(out.is_ok(), "{i} {out:?}");
            assert_eq!(sent(&calls, "type_text").len(), keys, "{i}");
        }
    }

    #[tokio::test]
    async fn a_macos_foreground_type_goes_in_by_accessibility_only_right_after_a_plain_click_into_a_window()
     {
        let at = json!({"x": 300.0, "y": 250.0});
        let cases = [
            (at.clone(), None, false),
            (json!({"x": 300.0, "y": 250.0, "count": 2}), None, true),
            (
                json!({"x": 300.0, "y": 250.0, "modifiers": ["cmd"]}),
                None,
                true,
            ),
            (at.clone(), Some(("desk_key", json!({"keys": "tab"}))), true),
            (at, Some(("desk_type", json!({"text": "a"}))), true),
        ];
        for (i, (click, between, keys)) in cases.into_iter().enumerate() {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || {
                    Ok(Stub {
                        field_at: Some((300.0, 250.0)),
                        ..Stub::typing(Some(Ok(true)))
                    })
                },
                Behind(Arc::clone(&calls)),
                Os::Mac,
            );
            desk.run("desk_click", click).await.unwrap();
            let clicks = sent(&calls, "click");
            assert_eq!(clicks.len(), 1, "{i}");
            assert_eq!(clicks[0]["session"], WINDOW_SESSION, "{i} {clicks:?}");
            if let Some((tool, args)) = between {
                desk.run(tool, args).await.unwrap();
            }
            desk.run("desk_type", json!({"text": "report.txt"}))
                .await
                .unwrap();
            assert_eq!(!sent(&calls, "type_text").is_empty(), keys, "{i}");
        }
    }

    #[tokio::test]
    async fn a_macos_foreground_type_by_accessibility_waits_for_the_user_like_keys() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Stub::typing(Some(Err("inserted by accessibility")))),
            Busy(Behind(Arc::clone(&calls))),
            Os::Mac,
        );
        *lock(&desk.plain_click) = Some((40.0, 20.0));
        let err = desk
            .run("desk_type", json!({"text": "report.txt"}))
            .await
            .unwrap_err();
        assert!(err.contains(crate::driver::USER_BUSY), "{err}");
        assert!(sent(&calls, "type_text").is_empty());
    }

    #[tokio::test]
    async fn a_macos_foreground_type_whose_field_read_back_otherwise_fails_without_keys() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Stub::typing(Some(Err("the field read back otherwise")))),
            Behind(Arc::clone(&calls)),
            Os::Mac,
        );
        *lock(&desk.plain_click) = Some((40.0, 20.0));
        let err = desk
            .run("desk_type", json!({"text": "report.txt"}))
            .await
            .unwrap_err();
        assert!(err.contains("the field read back otherwise"), "{err}");
        assert!(sent(&calls, "type_text").is_empty());
    }

    #[tokio::test]
    async fn macos_typing_sets_the_driver_delay_for_foreground_basic_plane_text_and_background_chromium_apps()
     {
        for (os, background, pid, text, delay) in [
            (Os::Mac, false, 4, "ab\u{4e2d}\ncd", Some(MAC_TYPE_DELAY_MS)),
            (Os::Mac, true, 4, "ab\u{4e2d}\ncd", None),
            (Os::Mac, false, 4, "a\u{1f600}", None),
            (
                Os::Mac,
                true,
                8,
                "ab\u{4e2d}\ncd",
                Some(CHROMIUM_TYPE_DELAY_MS),
            ),
            (Os::Mac, true, 8, "a\u{1f600}", Some(CHROMIUM_TYPE_DELAY_MS)),
            (Os::Mac, false, 8, "ab\u{4e2d}\ncd", Some(MAC_TYPE_DELAY_MS)),
            (Os::Mac, false, 8, "a\u{1f600}", None),
            (Os::Windows, true, 8, "ab\u{4e2d}\ncd", None),
            (Os::Windows, false, 4, "ab\u{4e2d}\ncd", None),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk =
                Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), os).background(background);
            desk.run("desk_type", json!({"text": text, "pid": pid}))
                .await
                .unwrap();
            let typed = sent(&calls, "type_text");
            assert!(!typed.is_empty(), "{os:?} {pid}");
            for req in typed {
                assert_eq!(req["delay_ms"].as_u64(), delay, "{os:?} {pid} {req}");
            }
        }
    }

    #[tokio::test]
    async fn a_background_element_click_goes_to_the_elements_own_window_under_the_window_that_covers_it()
     {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || {
                let mut f = notepad();
                f.add("lost", None, "window", &["showing"], Some([0, 0, 50, 50]));
                f.add(
                    "orphan",
                    Some("lost"),
                    "button",
                    &["showing"],
                    Some([10, 10, 20, 20]),
                );
                f.hits.insert((20, 20), "orphan".into());
                Ok(f)
            },
            Overlaid(Arc::clone(&calls)),
            Os::Mac,
        )
        .background(true);
        let out = desk
            .run("desk_act", json!({"id": "ok", "action": "click"}))
            .await
            .unwrap();
        assert!(
            out.text.contains(r#""unverified":"unverifiable: "#),
            "{}",
            out.text
        );
        let clicks = sent(&calls, "click");
        assert_eq!(clicks.len(), 1, "{clicks:?}");
        assert_eq!(
            (
                &clicks[0]["pid"],
                &clicks[0]["window_id"],
                &clicks[0]["x"],
                &clicks[0]["y"]
            ),
            (&json!(4), &json!(1), &json!(140.0), &json!(110.0))
        );
        assert_eq!(sent(&calls, "list_windows").len(), 1);
        let err = desk
            .run("desk_act", json!({"id": "orphan", "action": "click"}))
            .await
            .unwrap_err();
        assert!(err.contains("own window could not be found"), "{err}");
        assert_eq!(sent(&calls, "click").len(), 1);
    }

    #[tokio::test]
    async fn a_background_element_click_whose_centre_another_element_of_its_window_takes_sends_nothing()
     {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || {
                let mut f = notepad();
                f.add(
                    "banner",
                    Some("w"),
                    "group",
                    &["showing"],
                    Some([110, 100, 60, 20]),
                );
                f.hits.insert((140, 110), "banner".into());
                Ok(f)
            },
            Overlaid(Arc::clone(&calls)),
            Os::Mac,
        )
        .background(true);
        let err = desk
            .run("desk_act", json!({"id": "ok", "action": "click"}))
            .await
            .unwrap_err();
        assert_eq!(err, ACT_CLICK_MISSED);
        assert!(sent(&calls, "click").is_empty());
    }

    #[tokio::test]
    async fn a_background_element_click_tells_same_titled_windows_apart_by_frame_or_refuses() {
        fn untitled() -> Result<Fake, String> {
            let mut f = notepad();
            f.untitled = true;
            Ok(f)
        }
        click_one_of_twins("Untitled - Notepad", || Ok(notepad())).await;
        click_one_of_twins("", untitled).await;
        click_one_of_twins("Untitled - Notepad (2)", || Ok(notepad())).await;
    }

    #[tokio::test]
    async fn on_linux_a_background_element_click_allows_the_window_manager_s_decorations() {
        fn decorated() -> Result<Fake, String> {
            let mut f = notepad();
            f.add("w", None, "window", &["showing"], Some([-5, -29, 810, 634]));
            Ok(f)
        }
        fn too_wide() -> Result<Fake, String> {
            let mut f = notepad();
            f.add(
                "w",
                None,
                "window",
                &["showing"],
                Some([-30, -29, 860, 634]),
            );
            Ok(f)
        }
        let cases = [
            (Os::Linux, decorated as fn() -> _, 900.0, true),
            (Os::Mac, decorated, 900.0, false),
            (Os::Linux, decorated, 0.0, false),
            (Os::Linux, too_wide, 900.0, false),
        ];
        for (os, fake, twin, clicked) in cases {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let twins = Twins(Arc::clone(&calls), twin, "Untitled - Notepad", 0.0);
            let desk = Desk::new(fake, twins, os).background(true);
            let done = desk
                .run("desk_act", json!({"id": "ok", "action": "click"}))
                .await;
            let got: Vec<Value> = sent(&calls, "click")
                .iter()
                .map(|c| c["window_id"].clone())
                .collect();
            assert_eq!(done.is_ok(), clicked, "{os:?} {twin} {done:?}");
            assert_eq!(
                got,
                if clicked { vec![json!(1)] } else { vec![] },
                "{os:?} {twin}"
            );
        }
    }

    #[tokio::test]
    async fn on_linux_a_background_type_waits_for_a_window_shot_s_read() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(notepad()),
            SlowRead(Behind(Arc::clone(&calls))),
            Os::Linux,
        )
        .background(true);
        let (_, typed) = tokio::join!(
            desk.run("desk_shot", json!({"window": "Untitled - Notepad"})),
            async {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !tools(&calls).iter().any(|t| t == "get_window_state") {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                })
                .await
                .expect("the shot never read the window");
                desk.run("desk_type", json!({"text": "x", "pid": 4})).await
            }
        );
        typed.unwrap();
        let tools = tools(&calls);
        let mut open = 0;
        for tool in &tools {
            match tool.as_str() {
                "get_window_state" => open += 1,
                "read_done" => open -= 1,
                "type_text" => assert_eq!(open, 0, "{tools:?}"),
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn background_pointer_input_at_a_point_outside_the_window_its_pid_names_sends_nothing() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk =
            Desk::new(|| Ok(notepad()), Behind(Arc::clone(&calls)), Os::Mac).background(true);
        for (tool, args) in [
            ("desk_click", json!({"x": 950.0, "y": 250.0, "pid": 4})),
            (
                "desk_scroll",
                json!({"direction": "down", "x": 300.0, "y": 700.0, "pid": 4}),
            ),
            (
                "desk_drag",
                json!({"x": 20.0, "y": 100.0, "to_x": 300.0, "to_y": 100.0, "pid": 4}),
            ),
        ] {
            let err = desk.run(tool, args).await.unwrap_err();
            assert_eq!(err, OUTSIDE_WINDOW, "{tool}");
        }
        for tool in ["click", "scroll", "drag"] {
            assert!(sent(&calls, tool).is_empty(), "{tool}");
        }
    }

    #[tokio::test]
    async fn on_linux_a_window_input_drops_the_read_its_driver_session_held() {
        for (os, reads) in [(Os::Linux, 3), (Os::Mac, 1)] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(notepad()), Behind(Arc::clone(&calls)), os).background(true);
            for _ in 0..2 {
                desk.run("desk_click", json!({"x": 300.0, "y": 250.0, "pid": 4}))
                    .await
                    .unwrap();
            }
            desk.run(
                "desk_drag",
                json!({"x": 200.0, "y": 100.0, "to_x": 300.0, "to_y": 100.0, "pid": 4}),
            )
            .await
            .unwrap();
            assert_eq!(
                sent(&calls, "get_window_state").len(),
                reads,
                "{os:?} {:?}",
                order(&calls)
            );
        }
    }

    #[tokio::test]
    async fn a_background_element_click_picks_its_window_by_frame_over_a_title_twin_on_another_space()
     {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let twins = SpaceTwins(
            Twins(Arc::clone(&calls), 900.0, "Untitled - Notepad", 0.0),
            1,
        );
        let desk = Desk::new(|| Ok(notepad()), twins, Os::Mac).background(true);
        desk.run("desk_act", json!({"id": "ok", "action": "click"}))
            .await
            .unwrap();
        let clicks = sent(&calls, "click");
        assert_eq!(
            (clicks.len(), &clicks[0]["window_id"]),
            (1, &json!(1)),
            "{clicks:?}"
        );
        let err = desk
            .run(
                "desk_type",
                json!({"text": "x", "window": "Untitled - Notepad"}),
            )
            .await
            .unwrap_err();
        assert!(err.contains("cannot tell them apart"), "{err}");
    }

    #[tokio::test]
    async fn a_background_element_click_into_its_window_on_another_space_says_so() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let twins = SpaceTwins(
            Twins(Arc::clone(&calls), 900.0, "Untitled - Notepad", 0.0),
            3,
        );
        let desk = Desk::new(|| Ok(notepad()), twins, Os::Mac).background(true);
        let out = desk
            .run("desk_act", json!({"id": "ok", "action": "click"}))
            .await
            .unwrap();
        assert_eq!(sent(&calls, "click")[0]["window_id"], 1);
        let v: Value = serde_json::from_str(&out.text).unwrap();
        assert_eq!(
            v["unverified"],
            format!("unverifiable; {}: {UNSEEN_SENT}", Unseen::OffSpace.why())
        );
    }

    #[tokio::test]
    async fn only_windows_allows_a_resize_border_between_the_element_frame_and_its_window() {
        for (os, clicks) in [(Os::Mac, 1), (Os::Linux, 1), (Os::Windows, 0)] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || Ok(notepad()),
                Twins(Arc::clone(&calls), 0.0, "Untitled - Notepad", 10.0),
                os,
            )
            .background(true);
            let out = desk
                .run("desk_act", json!({"id": "ok", "action": "click"}))
                .await;
            let sent = sent(&calls, "click");
            assert_eq!(sent.len(), clicks, "{os:?}: {out:?}");
            if clicks == 1 {
                assert_eq!(sent[0]["window_id"], json!(1), "{os:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_background_focus_action_refuses_on_windows_where_it_fronts_the_window() {
        let back = Desk::new(|| Ok(notepad()), Slow(Arc::default()), Os::Windows).background(true);
        let mac = Desk::new(|| Ok(notepad()), Slow(Arc::default()), Os::Mac).background(true);
        for action in ["focus", "select", "action"] {
            let err = back
                .run("desk_act", json!({"id": "ok", "action": action}))
                .await
                .unwrap_err();
            assert!(
                err.contains("only by bringing its window to the front"),
                "{action}: {err}"
            );
            assert!(
                mac.run("desk_act", json!({"id": "ok", "action": action}))
                    .await
                    .is_ok(),
                "{action}"
            );
        }
    }

    #[tokio::test]
    async fn a_background_element_click_goes_to_its_frames_numbered_window_among_same_titled_twins_of_one_size()
     {
        for os in [Os::Windows, Os::Mac] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let driver = Twins(Arc::clone(&calls), 0.0, "Untitled - Notepad", 0.0);
            let desk =
                Desk::new(|| Ok(TwinDocs::new(true, false, false)), driver, os).background(true);
            desk.run("desk_act", json!({"id": "b3", "action": "click"}))
                .await
                .unwrap();
            let clicks = sent(&calls, "click");
            assert_eq!(clicks.len(), 1, "{os:?}");
            assert_eq!(clicks[0]["window_id"], 3, "{os:?}");
        }
    }

    #[tokio::test]
    async fn a_background_element_click_checks_the_frame_of_a_lone_or_fuzzy_title_match() {
        for (os, title, x, scale, border, clicks) in [
            (Os::Mac, "Untitled - Notepad", 900.0, 1.0, 0.0, 0),
            (Os::Mac, "Untitled - Notepad (2)", 900.0, 1.0, 0.0, 0),
            (Os::Mac, "Untitled - Notepad (2)", 0.0, 1.0, 0.0, 1),
            (Os::Mac, "Untitled - Notepad", 0.0, 2.0, 0.0, 1),
            (Os::Mac, "Untitled - Notepad", 450.0, 2.0, 0.0, 0),
            (Os::Mac, "Untitled - Notepad", 0.0, 1.0, 5.0, 0),
            (Os::Windows, "Untitled - Notepad", 0.0, 1.0, 5.0, 1),
            (Os::Windows, "Untitled - Notepad", 0.0, 1.0, 20.0, 0),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || Ok(notepad()),
                Solo(Arc::clone(&calls), title, x, scale, border),
                os,
            )
            .background(true);
            let out = desk
                .run("desk_act", json!({"id": "ok", "action": "click"}))
                .await;
            assert_eq!(
                sent(&calls, "click").len(),
                clicks,
                "{title} at {x}: {out:?}"
            );
            if clicks == 0 {
                assert!(
                    out.unwrap_err().contains("own window is ambiguous"),
                    "{title} at {x}"
                );
            }
        }
    }

    #[tokio::test]
    async fn the_allowlist_gates_named_background_input_on_its_target_app_not_on_what_covers_it() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Overlaid(Arc::clone(&calls)), Os::Mac)
            .allow(&["notepad".into()])
            .background(true);
        let notepad = json!({"x": 50.0, "y": 599.0, "window": "Untitled"});
        desk.run("desk_click", notepad.clone()).await.unwrap();
        let mut scroll = notepad.clone();
        scroll["direction"] = "down".into();
        desk.run("desk_scroll", scroll).await.unwrap();
        let mut drag = notepad;
        drag["to_x"] = 60.0.into();
        drag["to_y"] = 599.0.into();
        desk.run("desk_drag", drag).await.unwrap();
        for tool in ["click", "scroll", "drag"] {
            let all = sent(&calls, tool);
            assert_eq!(all.len(), 1, "{tool}");
            let pid = all[0]["pid"].as_i64().or(all[0]["target"]["pid"].as_i64());
            assert_eq!(pid, Some(4), "{tool} {all:?}");
        }
        assert!(
            desk.run(
                "desk_click",
                json!({"x": 50.0, "y": 600.0, "window": "Inbox"})
            )
            .await
            .is_err()
        );
        assert_eq!(sent(&calls, "click").len(), 1);
    }

    #[tokio::test]
    async fn a_background_click_in_a_named_window_does_not_raise_it() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Windows).background(true);
        let _ = desk
            .run(
                "desk_click",
                json!({"x": 300.0, "y": 250.0, "window": "Inbox", "pid": 8}),
            )
            .await;
        assert!(
            sent(&calls, "bring_to_front").is_empty(),
            "{:?}",
            order(&calls)
        );
    }

    #[tokio::test]
    async fn a_foreground_click_outside_the_named_window_is_refused_before_any_raise() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), covered_by(&calls, NOTEPAD), Os::Windows);
        let out = desk
            .run(
                "desk_click",
                json!({"x": 600.0, "y": 250.0, "window": "Inbox", "pid": 8}),
            )
            .await;
        assert!(out.is_err(), "{out:?}");
        assert!(
            sent(&calls, "bring_to_front").is_empty(),
            "{:?}",
            order(&calls)
        );
    }

    #[tokio::test]
    async fn a_foreground_click_in_a_named_window_off_the_screen_raises_it_or_sends_nothing() {
        for comes in [true, false] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || Ok(Apps),
                OffScreen(Behind(Arc::clone(&calls)), AtomicBool::new(false), comes),
                Os::Windows,
            );
            let out = desk
                .run(
                    "desk_click",
                    json!({"x": 450.0, "y": 250.0, "window": "Inbox", "pid": 8}),
                )
                .await;
            assert_eq!(out.is_ok(), comes, "{out:?}");
            assert_eq!(
                sent(&calls, "bring_to_front").len(),
                1,
                "{:?}",
                order(&calls)
            );
            assert_eq!(
                sent(&calls, "click").len(),
                usize::from(comes),
                "{:?}",
                order(&calls)
            );
        }
    }

    #[tokio::test]
    async fn pointer_input_a_window_still_covers_after_the_raise_is_refused_with_nothing_sent() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Apps),
            Topmost(covered_by(&calls, NOTEPAD)),
            Os::Windows,
        );
        for (tool, args) in inbox_pointers() {
            let err = desk.run(tool, args).await.unwrap_err();
            assert!(
                err.contains("\"Untitled - Notepad\" still covers the point")
                    && err.contains("nothing was sent"),
                "{tool}: {err}"
            );
        }
        assert_eq!(sent(&calls, "bring_to_front").len(), 3);
        for tool in ["click", "scroll", "drag"] {
            assert!(sent(&calls, tool).is_empty(), "{tool}: {:?}", order(&calls));
        }
    }

    #[tokio::test]
    async fn foreground_pointer_input_by_pid_into_its_modal_panel_is_sent_over_the_window_below() {
        let alert = || {
            Ok(Stub::of(vec![
                Frame {
                    number: Some(1),
                    ..frame("w", "Untitled - Notepad", 4, false, Some("Notepad"))
                },
                Frame {
                    number: Some(5),
                    ..frame("a", "", 4, true, Some("Notepad"))
                },
            ]))
        };
        let calls = Arc::new(Mutex::new(Vec::new()));
        let panel = ModalPanel(Behind(Arc::clone(&calls)), 4, PANEL);
        let desk = Desk::new(alert, panel, Os::Mac);
        for (tool, args) in [
            (
                "desk_scroll",
                json!({"direction": "down", "x": 400.0, "y": 250.0, "pid": 4}),
            ),
            (
                "desk_drag",
                json!({"x": 400.0, "y": 250.0, "to_x": 450.0, "to_y": 300.0, "pid": 4}),
            ),
        ] {
            let out = desk.run(tool, args).await;
            assert!(out.is_ok(), "{tool}: {out:?}");
        }
        assert_eq!(sent(&calls, "scroll").len(), 1);
        assert_eq!(sent(&calls, "drag").len(), 1);
        assert!(sent(&calls, "bring_to_front").is_empty());
    }

    #[tokio::test]
    async fn a_point_another_app_owns_over_a_modal_panel_stays_refused() {
        let owned = || {
            let mut f = notepad();
            f.untitled = true;
            f.top = Some(8);
            f.listed = Some(8);
            Ok(f)
        };
        let calls = Arc::new(Mutex::new(Vec::new()));
        let panel = ModalPanel(Behind(Arc::clone(&calls)), 4, PANEL);
        let desk = Desk::new(owned, panel, Os::Mac);
        for (tool, args) in [
            (
                "desk_scroll",
                json!({"direction": "down", "x": 550.0, "y": 250.0, "pid": 4}),
            ),
            (
                "desk_drag",
                json!({"x": 550.0, "y": 250.0, "to_x": 560.0, "to_y": 260.0, "pid": 4}),
            ),
        ] {
            let err = desk.run(tool, args).await.unwrap_err();
            assert_eq!(err, "Mail covers the point; nothing was sent", "{tool}");
        }
        for tool in ["scroll", "drag", "bring_to_front"] {
            assert!(sent(&calls, tool).is_empty(), "{tool}: {:?}", order(&calls));
        }
    }

    #[tokio::test]
    async fn a_foreground_click_over_a_floating_window_reaches_it_or_the_window_the_hit_test_names()
    {
        let clicked = |open: OpenPinned, at: Value| async move {
            let (desk, calls) = refronts(open);
            let out = desk.run("desk_click", at).await;
            assert_eq!(whole_lists(&calls).len(), 1, "{:?}", order(&calls));
            let front = sent(&calls, "bring_to_front");
            (out, sent(&calls, "click"), front)
        };
        let alert = json!({"x": 400.0, "y": 250.0});
        let (out, clicks, front) = clicked(|| Ok(Pinned::hit(20)), alert.clone()).await;
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(front, [json!({"pid": 20, "window_id": 30})]);
        assert_eq!(
            clicks,
            [json!({"x": 400.0, "y": 250.0, "scope": "desktop", "delivery_mode": "foreground"})]
        );
        let (out, clicks, front) = clicked(|| Ok(Pinned::hit(4)), alert.clone()).await;
        assert!(out.is_ok() && front.is_empty(), "{out:?} {front:?}");
        assert_eq!((&clicks[0]["pid"], clicks.len()), (&json!(4), 1));
        let (out, clicks, front) = clicked(|| Ok(Pinned::hit(8)), alert.clone()).await;
        assert_eq!(out.unwrap_err(), COVERED_NO_CLICK);
        assert!(
            clicks.is_empty() && front.is_empty(),
            "{clicks:?} {front:?}"
        );
        let (out, clicks, front) = clicked(|| Ok(Pinned::front()), alert).await;
        assert!(out.is_ok() && front.is_empty(), "{out:?} {front:?}");
        assert_eq!(clicks.len(), 1);
    }

    #[tokio::test]
    async fn a_point_under_a_raised_window_of_a_system_process_belongs_to_the_window_below() {
        let (desk, calls) = refronts(|| Ok(Pinned::hit(SYSTEM_PID)));
        let out = ran(&desk, "desk_click", json!({"x": 150.0, "y": 600.0})).await;
        assert!(
            out["unverified"].as_str().unwrap().contains(COVERED),
            "{out}"
        );
        let clicks = sent(&calls, "click");
        assert_eq!(
            (&clicks[0]["pid"], &clicks[0]["delivery_mode"], clicks.len()),
            (&json!(4), &json!("background"), 1)
        );
    }

    #[tokio::test]
    async fn pointer_input_at_a_raised_window_waits_for_its_raise_and_says_when_its_app_stayed_behind()
     {
        static CALLS: LazyLock<Calls> = LazyLock::new(Calls::default);
        let opens: [(OpenPinned, Option<&str>); 2] = [
            (|| Ok(Pinned::hit(20).logged(&CALLS)), None),
            (
                || Ok(Pinned::staying_behind().logged(&CALLS)),
                Some(BEHIND_SENT),
            ),
        ];
        for (tool, args) in pointer_at_alert() {
            let input = tool.trim_start_matches("desk_");
            for (open, note) in opens {
                let desk = Desk::new(open, Refronts(Behind(Arc::clone(&CALLS))), Os::Mac);
                let out = ran(&desk, tool, args.clone()).await;
                assert_eq!(out["unverified"].as_str(), note, "{tool}");
                let mut seen = std::mem::take(&mut *CALLS.lock().unwrap());
                seen.retain(|(t, _)| ["bring_to_front", "bring", input].contains(&t.as_str()));
                let names: Vec<&str> = seen.iter().map(|(t, _)| t.as_str()).collect();
                assert_eq!(names, ["bring_to_front", "bring", input], "{tool}");
                assert_eq!(seen[0].1, json!({"pid": 20, "window_id": 30}), "{tool}");
                let raised = json!({"pid": 20, "window_id": 30, "for_click": true});
                assert_eq!(seen[1].1, raised, "{tool}");
            }
        }
    }

    #[tokio::test]
    async fn pointer_input_at_a_raised_window_that_leaves_the_point_during_its_raise_sends_nothing()
    {
        for (tool, args) in pointer_at_alert() {
            let open = || {
                Ok(Pinned {
                    then: Some(8),
                    ..Pinned::hit(20)
                })
            };
            let (desk, calls) = refronts(open);
            let err = desk.run(tool, args).await.unwrap_err();
            assert!(err.contains("covers the point"), "{tool}: {err}");
            assert_eq!(sent(&calls, "bring_to_front").len(), 1, "{tool}");
            let input = tool.trim_start_matches("desk_");
            assert!(sent(&calls, input).is_empty(), "{tool}");
        }
    }

    #[tokio::test]
    async fn a_raised_window_of_a_system_process_is_never_brought_to_the_front() {
        static CALLS: LazyLock<Calls> = LazyLock::new(Calls::default);
        let desk = Desk::new(
            || Ok(Pinned::hit(SYSTEM_PID).logged(&CALLS)),
            Refronts(Behind(Arc::clone(&CALLS))),
            Os::Mac,
        );
        for (tool, args) in [
            ("desk_focus", json!({"window": "", "pid": SYSTEM_PID})),
            ("desk_key", json!({"keys": "a", "pid": SYSTEM_PID})),
            (
                "desk_click",
                json!({"x": 150.0, "y": 600.0, "pid": SYSTEM_PID}),
            ),
            (
                "desk_drag",
                json!({"x": 150.0, "y": 600.0, "to_x": 160.0, "to_y": 610.0, "pid": SYSTEM_PID}),
            ),
        ] {
            let out = desk.run(tool, args).await;
            assert!(out.is_err(), "{tool}: {out:?}");
        }
        for tool in ["bring", "press_key", "click", "drag"] {
            assert!(sent(&CALLS, tool).is_empty(), "{tool}");
        }
    }

    #[tokio::test]
    async fn pointer_input_at_a_raised_window_whose_raise_is_refused_sends_nothing() {
        static CALLS: LazyLock<Calls> = LazyLock::new(Calls::default);
        for why in [crate::driver::USER_BUSY, "window_id 30 is stale or unknown"] {
            for (tool, args) in pointer_at_alert() {
                let driver = StaysBehind(Behind(Arc::clone(&CALLS)), why);
                let desk = Desk::new(|| Ok(Pinned::hit(20).logged(&CALLS)), driver, Os::Mac);
                let err = desk.run(tool, args).await.unwrap_err();
                assert!(err.contains(why), "{tool}: {err}");
                for sends in ["bring", tool.trim_start_matches("desk_")] {
                    assert!(sent(&CALLS, sends).is_empty(), "{tool}: {sends}");
                }
            }
        }
    }

    #[tokio::test]
    async fn a_scroll_over_a_titled_palette_of_the_named_app_is_sent_unless_the_call_names_a_window()
     {
        let (desk, calls) = refronts(|| Ok(Pinned::hit(4)));
        let mut scroll = json!({"direction": "down", "x": 750.0, "y": 620.0, "pid": 4});
        let out = desk.run("desk_scroll", scroll.clone()).await;
        assert!(out.is_ok(), "{out:?}");
        scroll["window"] = "Untitled - Notepad".into();
        (scroll["x"], scroll["y"]) = (650.0.into(), 570.0.into());
        let err = desk.run("desk_scroll", scroll).await.unwrap_err();
        assert!(err.contains("\"Colors\" still covers the point"), "{err}");
        assert_eq!(sent(&calls, "scroll").len(), 1);
    }

    #[tokio::test]
    async fn an_auto_click_refused_in_the_background_reaches_a_floating_window_that_takes_no_focus()
    {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Pinned::hit(20)),
            NoBackground(Refronts(Behind(Arc::clone(&calls)))),
            Os::Mac,
        )
        .background(true)
        .auto(true);
        let args = json!({"x": 400.0, "y": 250.0, "pid": 20});
        for window in [None, Some("Hypervisor check failed")] {
            let mut args = args.clone();
            if window.is_some() {
                args["window"] = window.into();
                (args["x"], args["y"]) = (100.0.into(), 50.0.into());
            }
            let out = ran(&desk, "desk_click", args).await;
            assert_eq!(out["input"], "foreground", "{window:?}: {out}");
        }
        let clicks = sent(&calls, "click");
        assert_eq!(
            clicks.iter().filter(|c| c["scope"] == "desktop").count(),
            2,
            "{clicks:?}"
        );
    }

    #[tokio::test]
    async fn a_scroll_and_a_drag_named_by_pid_reach_a_floating_window() {
        let (desk, calls) = refronts(|| Ok(Pinned::hit(20)));
        for (tool, args) in [
            (
                "desk_scroll",
                json!({"direction": "down", "x": 400.0, "y": 250.0, "pid": 20}),
            ),
            (
                "desk_drag",
                json!({"x": 400.0, "y": 250.0, "to_x": 450.0, "to_y": 300.0, "pid": 20}),
            ),
        ] {
            let out = desk.run(tool, args).await;
            assert!(out.is_ok(), "{tool}: {out:?}");
        }
        for tool in ["scroll", "drag"] {
            let all = sent(&calls, tool);
            assert_eq!(all.len(), 1, "{tool}");
            assert_eq!(
                (&all[0]["scope"], &all[0]["delivery_mode"]),
                (&json!("desktop"), &json!("foreground")),
                "{tool}"
            );
        }
    }

    #[tokio::test]
    async fn an_allowlist_refuses_input_at_a_floating_window_of_another_app() {
        let (desk, calls) = refronts(|| Ok(Pinned::hit(20)));
        let desk = desk.allow(&["notepad".into()]);
        for (tool, args) in [
            ("desk_click", json!({"x": 400.0, "y": 250.0})),
            (
                "desk_scroll",
                json!({"direction": "down", "x": 400.0, "y": 250.0}),
            ),
            (
                "desk_drag",
                json!({"x": 400.0, "y": 250.0, "to_x": 410.0, "to_y": 260.0}),
            ),
        ] {
            assert!(refused(desk.run(tool, args).await), "{tool}");
        }
        for tool in ["click", "scroll", "drag", "bring_to_front"] {
            assert!(sent(&calls, tool).is_empty(), "{tool}");
        }
    }

    #[tokio::test]
    async fn input_by_pid_alone_prefers_the_document_to_a_floating_palette_of_its_app() {
        let (desk, calls) = refronts(|| Ok(Pinned::front()));
        let _ = desk
            .run("desk_key", json!({"keys": "cmd+s", "pid": 4}))
            .await;
        assert_eq!(
            sent(&calls, "bring_to_front"),
            [json!({"pid": 4, "window_id": 1})]
        );
    }

    #[tokio::test]
    async fn a_floating_window_is_focused_by_its_app_and_takes_no_text_unless_it_has_the_focus() {
        let window = "Hypervisor check failed";
        let opens: [(OpenPinned, Option<&str>); 3] = [
            (|| Ok(Pinned::taking_focus()), None),
            (|| Ok(Pinned::hit(20)), Some(RAISED_UNFOCUSED)),
            (|| Ok(Pinned::staying_behind()), Some(RAISED_BEHIND)),
        ];
        for (open, refusal) in opens {
            for (tool, args) in [
                ("desk_focus", json!({"window": window})),
                ("desk_type", json!({"text": "a", "window": window})),
                ("desk_key", json!({"keys": "a", "window": window})),
            ] {
                let (desk, calls) = refronts(open);
                let out = desk.run(tool, args).await;
                assert_eq!(
                    sent(&calls, "bring_to_front"),
                    [json!({"pid": 20, "window_id": 30})],
                    "{tool}"
                );
                let sends = ["type_text", "press_key"].map(|t| sent(&calls, t).len());
                let want = [tool == "desk_type", tool == "desk_key"]
                    .map(|t| usize::from(t && refusal.is_none()));
                assert_eq!(sends, want, "{tool}: {out:?}");
                assert_eq!(out.err().as_deref(), refusal, "{tool}");
            }
        }
    }

    #[tokio::test]
    async fn a_click_under_the_question_shuttle_shows_the_user_never_reaches_it() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Pinned::hit(std::process::id())),
            ModalPanel(
                Behind(Arc::clone(&calls)),
                std::process::id(),
                [120.0, 450.0, 300.0, 100.0],
            ),
            Os::Mac,
        );
        let out = desk
            .run("desk_click", json!({"x": 200.0, "y": 500.0}))
            .await
            .unwrap();
        assert!(out.text.contains(COVERED), "{out:?}");
        let clicks = sent(&calls, "click");
        assert_eq!(clicks.len(), 1);
        assert_eq!(
            (&clicks[0]["pid"], &clicks[0]["delivery_mode"]),
            (&json!(4), &json!("background"))
        );
    }

    #[tokio::test]
    async fn named_foreground_pointer_input_with_no_raise_lists_the_windows_once() {
        let pointer = [
            ("desk_click", json!({"x": 600.0, "y": 250.0, "pid": 8})),
            (
                "desk_scroll",
                json!({"direction": "down", "x": 600.0, "y": 250.0, "pid": 8}),
            ),
            (
                "desk_drag",
                json!({"x": 600.0, "y": 250.0, "to_x": 700.0, "to_y": 300.0, "pid": 8}),
            ),
        ];
        for os in [Os::Windows, Os::Linux, Os::Mac] {
            for (tool, args) in pointer.clone() {
                if os == Os::Mac && tool == "desk_click" {
                    continue;
                }
                let calls = Arc::new(Mutex::new(Vec::new()));
                let desk = Desk::new(|| Ok(Pinned::hit(8)), Behind(Arc::clone(&calls)), os);
                let out = desk.run(tool, args).await;
                assert!(out.is_ok(), "{os:?} {tool}: {out:?}");
                assert_eq!(whole_lists(&calls), [json!({})], "{os:?} {tool}");
            }
        }
    }

    #[tokio::test]
    async fn a_window_named_point_that_reads_the_window_first_lists_the_windows_again() {
        for os in [Os::Windows, Os::Linux] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), os);
            let out = desk
                .run(
                    "desk_click",
                    json!({"x": 100.0, "y": 250.0, "window": "Inbox"}),
                )
                .await;
            assert!(out.is_ok(), "{os:?}: {out:?}");
            assert_eq!(
                whole_lists(&calls),
                [json!({}), json!({"on_screen_only": true})],
                "{os:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_window_off_the_screen_over_the_point_does_not_cover_it() {
        for os in [Os::Windows, Os::Linux] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Apps), Cloaked(Behind(Arc::clone(&calls))), os);
            let out = desk
                .run("desk_click", json!({"x": 600.0, "y": 250.0, "pid": 8}))
                .await;
            assert!(out.is_ok(), "{os:?}: {out:?}");
            assert_eq!(whole_lists(&calls).len(), 1, "{os:?}");
            assert!(sent(&calls, "bring_to_front").is_empty(), "{os:?}");
        }
    }

    #[tokio::test]
    async fn a_window_named_point_with_a_cached_read_lists_the_windows_once() {
        for os in [Os::Windows, Os::Linux] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), os);
            let _ = desk
                .run("desk_shot", json!({"window": "Untitled - Notepad"}))
                .await;
            assert_eq!(sent(&calls, "get_window_state").len(), 1, "{os:?}");
            calls.lock().unwrap().clear();
            let out = desk
                .run(
                    "desk_click",
                    json!({"x": 100.0, "y": 250.0, "window": "Untitled - Notepad"}),
                )
                .await;
            assert!(out.is_ok(), "{os:?}: {out:?}");
            assert_eq!(whole_lists(&calls), [json!({})], "{os:?}");
        }
    }

    #[tokio::test]
    async fn named_foreground_pointer_input_lists_the_windows_again_after_a_raise() {
        let cases = [
            (
                Os::Windows,
                "desk_click",
                json!({"x": 600.0, "y": 250.0, "pid": 8}),
                [
                    "list_windows",
                    "bring_to_front",
                    "list_windows on screen",
                    "click",
                ]
                .as_slice(),
            ),
            (
                Os::Linux,
                "desk_drag",
                json!({"x": 600.0, "y": 250.0, "to_x": 700.0, "to_y": 300.0, "pid": 8}),
                &[
                    "list_windows",
                    "bring_to_front",
                    "list_windows on screen",
                    "drag",
                ],
            ),
            (
                Os::Linux,
                "desk_scroll",
                json!({"direction": "down", "pid": 8}),
                &[
                    "list_windows",
                    "bring_to_front",
                    "list_windows on screen",
                    "list_windows on screen",
                    "scroll",
                ],
            ),
        ];
        for (os, tool, args, want) in cases {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Apps), covered_by(&calls, NOTEPAD), os);
            let out = desk.run(tool, args).await;
            let seen: Vec<String> = calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(t, _)| !["get_desktop_state", "get_window_state"].contains(&t.as_str()))
                .map(|(t, a)| {
                    if a["on_screen_only"] == true {
                        format!("{t} on screen")
                    } else {
                        t.clone()
                    }
                })
                .collect();
            assert_eq!(seen, want, "{os:?} {tool}: {out:?}");
        }
    }

    #[tokio::test]
    async fn on_linux_pointer_input_named_by_title_alone_raises_its_window_past_a_cover() {
        let window = "Inbox";
        let pointer = [
            (
                "desk_click",
                json!({"x": 100.0, "y": 250.0, "window": window}),
            ),
            (
                "desk_scroll",
                json!({"direction": "down", "x": 100.0, "y": 250.0, "window": window}),
            ),
            (
                "desk_scroll",
                json!({"direction": "down", "window": window}),
            ),
            (
                "desk_drag",
                json!({"x": 100.0, "y": 100.0, "to_x": 200.0, "to_y": 150.0, "window": window}),
            ),
        ];
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), covered_by(&calls, NOTEPAD), Os::Linux);
        let mut replies = Vec::new();
        for (tool, args) in pointer.clone() {
            replies.push(desk.run(tool, args).await.map(|o| o.text));
        }
        let input: Vec<String> = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| ["bring_to_front", "click", "scroll", "drag"].contains(&t.as_str()))
            .map(|(t, a)| format!("{t} {}", a["pid"].as_i64().unwrap_or(0)))
            .collect();
        assert_eq!(
            input,
            [
                "bring_to_front 8",
                "click 0",
                "bring_to_front 8",
                "scroll 0",
                "bring_to_front 8",
                "scroll 0",
                "bring_to_front 8",
                "drag 0"
            ],
            "{replies:?}"
        );
        assert!(replies.iter().all(Result::is_ok), "{replies:?}");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Topmost(covered_by(&calls, NOTEPAD)), Os::Linux);
        for (tool, args) in pointer {
            let err = desk.run(tool, args).await.unwrap_err();
            assert!(
                err.contains("Untitled - Notepad") || err.contains("covers"),
                "{tool}: {err}"
            );
        }
        for tool in ["click", "scroll", "drag"] {
            assert!(sent(&calls, tool).is_empty(), "{tool}: {:?}", order(&calls));
        }
    }

    #[tokio::test]
    async fn a_point_on_the_far_edge_of_a_window_is_outside_it_and_the_pixel_before_is_inside() {
        let window = "Untitled - Notepad";
        let by_window = |x: f64, y: f64| {
            [
                ("desk_click", json!({"x": x, "y": y, "window": window})),
                (
                    "desk_scroll",
                    json!({"direction": "down", "x": x, "y": y, "window": window}),
                ),
                (
                    "desk_drag",
                    json!({"x": 10.0, "y": 10.0, "to_x": x, "to_y": y, "window": window}),
                ),
                (
                    "desk_drag",
                    json!({"x": x, "y": y, "to_x": 10.0, "to_y": 10.0, "window": window}),
                ),
            ]
        };
        let by_pid = |x: f64, y: f64| {
            [
                ("desk_click", json!({"x": x, "y": y, "pid": 4})),
                (
                    "desk_scroll",
                    json!({"direction": "down", "x": x, "y": y, "pid": 4}),
                ),
                (
                    "desk_drag",
                    json!({"x": x, "y": y, "to_x": 200.0, "to_y": 200.0, "pid": 4}),
                ),
            ]
        };
        for bg in [false, true] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk =
                Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Windows).background(bg);
            for (x, y) in [(800.0, 100.0), (100.0, 600.0)] {
                for (tool, args) in by_window(x, y) {
                    let err = desk.run(tool, args.clone()).await.unwrap_err();
                    assert_eq!(err, OUTSIDE_SHOT, "{bg} {args}");
                }
            }
            for (x, y) in [(900.0, 100.0), (200.0, 650.0)] {
                for (tool, args) in by_pid(x, y) {
                    let err = desk.run(tool, args.clone()).await.unwrap_err();
                    assert_eq!(err, OUTSIDE_WINDOW, "{bg} {args}");
                }
            }
            for tool in ["click", "scroll", "drag", "bring_to_front"] {
                assert!(sent(&calls, tool).is_empty(), "{bg} {tool}");
            }
            for (tool, args) in by_window(799.0, 599.0)
                .into_iter()
                .chain(by_pid(899.0, 649.0))
            {
                assert!(desk.run(tool, args.clone()).await.is_ok(), "{bg} {args}");
            }
            let went = ["click", "scroll", "drag"].map(|t| sent(&calls, t).len());
            assert_eq!(went, [2, 2, 3], "{bg}");
        }
    }

    #[tokio::test]
    async fn foreground_pointer_input_named_by_pid_alone_goes_to_that_pids_window() {
        let pointer = [
            ("desk_click", json!({"x": 600.0, "y": 250.0, "pid": 8})),
            (
                "desk_scroll",
                json!({"direction": "down", "x": 600.0, "y": 250.0, "pid": 8}),
            ),
            (
                "desk_drag",
                json!({"x": 600.0, "y": 100.0, "to_x": 700.0, "to_y": 150.0, "pid": 8}),
            ),
        ];
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), covered_by(&calls, NOTEPAD), Os::Windows);
        for (tool, args) in pointer.clone() {
            desk.run(tool, args).await.unwrap();
        }
        let input: Vec<String> = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| ["bring_to_front", "click", "scroll", "drag"].contains(&t.as_str()))
            .map(|(t, a)| format!("{t} {}", a["pid"].as_i64().unwrap_or(0)))
            .collect();
        assert_eq!(
            input,
            [
                "bring_to_front 8",
                "click 0",
                "bring_to_front 8",
                "scroll 0",
                "bring_to_front 8",
                "drag 0"
            ]
        );
        assert_eq!(
            sent(&calls, "click"),
            [json!({"x": 600.0, "y": 250.0, "scope": "desktop"})]
        );
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Apps),
            Topmost(covered_by(&calls, NOTEPAD)),
            Os::Windows,
        );
        for (tool, args) in pointer.clone() {
            let err = desk.run(tool, args).await.unwrap_err();
            assert!(
                err.contains("\"Untitled - Notepad\" still covers the point"),
                "{tool}: {err}"
            );
        }
        for (tool, mut args) in pointer {
            args["x"] = 300.0.into();
            let err = desk.run(tool, args).await.unwrap_err();
            assert_eq!(err, OUTSIDE_WINDOW, "{tool}");
        }
        for tool in ["click", "scroll", "drag"] {
            assert!(sent(&calls, tool).is_empty(), "{tool}: {:?}", order(&calls));
        }
    }

    #[tokio::test]
    async fn an_allowlisted_point_click_whose_hit_test_fails_sends_nothing() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let unhit = || {
            let mut f = notepad();
            f.unhit = true;
            Ok(f)
        };
        let desk =
            Desk::new(unhit, Behind(Arc::clone(&calls)), Os::Windows).allow(&["notepad".into()]);
        let err = desk
            .run("desk_click", json!({"x": 140.0, "y": 110.0}))
            .await
            .unwrap_err();
        assert!(err.contains("hit test at the point failed"), "{err}");
        assert!(sent(&calls, "click").is_empty(), "{:?}", order(&calls));
    }

    #[tokio::test]
    async fn an_allowlisted_point_click_under_a_cloaked_window_goes_by_the_hit_test() {
        async fn click(
            cloaked: Option<i64>,
            top: Option<u32>,
            unhit: bool,
            bg: bool,
        ) -> (Result<Output, String>, usize) {
            static CASE: Mutex<(Option<i64>, Option<u32>, bool)> = Mutex::new((None, None, false));
            *lock(&CASE) = (cloaked, top, unhit);
            let fake = || {
                let mut f = notepad();
                (f.cloaked, f.top, f.unhit) = *lock(&CASE);
                Ok(f)
            };
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(fake, Behind(Arc::clone(&calls)), Os::Windows)
                .allow(&["notepad".into()])
                .background(bg);
            let out = desk
                .run("desk_click", json!({"x": 600.0, "y": 200.0}))
                .await;
            let clicks = sent(&calls, "click").len();
            (out, clicks)
        }
        let (out, clicks) = click(Some(2), Some(4), false, false).await;
        assert!(out.is_ok() && clicks == 1, "{out:?}");
        let (out, clicks) = click(Some(2), Some(4), false, true).await;
        assert!(
            out.as_ref()
                .is_err_and(|e| e.contains("not in the app allowlist"))
                && clicks == 0,
            "{out:?}"
        );
        for (cloaked, top, unhit, why) in [
            (None, Some(4), false, "not in the app allowlist"),
            (Some(2), Some(8), false, "not in the app allowlist"),
            (
                Some(2),
                None,
                false,
                "an unknown app is not in the app allowlist",
            ),
            (
                Some(2),
                Some(4),
                true,
                "the UI Automation hit test at the point failed",
            ),
        ] {
            let (out, clicks) = click(cloaked, top, unhit, false).await;
            assert!(
                out.as_ref().is_err_and(|e| e.contains(why)) && clicks == 0,
                "{cloaked:?} {top:?} {unhit} {out:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_windows_cover_the_hit_test_passes_through_does_not_stop_pointer_input() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let through = || {
            let mut f = notepad();
            f.top = Some(8);
            Ok(f)
        };
        let desk = Desk::new(through, Topmost(covered_by(&calls, NOTEPAD)), Os::Windows);
        desk.run(
            "desk_click",
            json!({"x": 300.0, "y": 250.0, "window": "Inbox", "pid": 8}),
        )
        .await
        .unwrap();
        assert_eq!(sent(&calls, "click").len(), 1, "{:?}", order(&calls));
    }

    #[tokio::test]
    async fn a_same_app_window_on_top_is_raised_past_unless_the_desk_does_not_list_it() {
        for (cover, raised) in [
            ((8, "Other - Mail"), true),
            ((8, ""), false),
            ((8, "PopupHost"), false),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Sibling), covered_by(&calls, cover), Os::Windows);
            let began = Instant::now();
            let _ = desk
                .run(
                    "desk_scroll",
                    json!({"direction": "down", "x": 300.0, "y": 250.0, "window": "Inbox", "pid": 8}),
                )
                .await;
            assert_eq!(
                !sent(&calls, "bring_to_front").is_empty(),
                raised,
                "{cover:?}: {:?}",
                order(&calls)
            );
            assert_eq!(began.elapsed() >= WHEEL_SETTLE, raised, "{cover:?}");
        }
    }

    #[test]
    fn a_listed_window_is_found_by_its_number_where_frames_carry_one_else_by_title() {
        let numbered = Frame {
            title: "A very long document title that the window server shortens".into(),
            pid: Some(8),
            number: Some(41),
            ..Frame::default()
        };
        let elided = json!({"pid": 8, "window_id": 41, "title": "A very long document…"});
        assert!(lists_top_level(std::slice::from_ref(&numbered), &elided));
        let other = json!({"pid": 8, "window_id": 42, "title": numbered.title});
        assert!(!lists_top_level(std::slice::from_ref(&numbered), &other));
        let titled = Frame {
            title: "Other - Mail".into(),
            pid: Some(8),
            ..Frame::default()
        };
        let sibling = json!({"pid": 8, "window_id": 7, "title": "Other - Mail"});
        assert!(lists_top_level(std::slice::from_ref(&titled), &sibling));
        let owned = Frame {
            owner: Some("8/1".into()),
            ..titled
        };
        assert!(!lists_top_level(&[owned], &sibling));
    }

    #[tokio::test]
    async fn foreground_input_raises_the_named_window_and_goes_to_the_desktop_at_its_pixels() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Mac);
        desk.run("desk_key", json!({"keys": "ctrl+s", "window": "Inbox"}))
            .await
            .unwrap();
        assert_eq!(order(&calls), ["bring_to_front -", "press_key desktop"]);
        assert_eq!(sent(&calls, "bring_to_front"), [front(8, 2)]);
        assert_eq!(
            sent(&calls, "press_key"),
            [json!({"key": "s", "modifiers": ["ctrl"], "scope": "desktop"})]
        );
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), covered_by(&calls, NOTEPAD), Os::Windows);
        let typed = json!({"text": "a", "window": "Inbox", "pid": 8});
        for (tool, args) in [("desk_type", typed)].into_iter().chain(inbox_pointers()) {
            desk.run(tool, args).await.unwrap();
        }
        let input: Vec<(String, Value)> = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| {
                !["get_desktop_state", "list_windows", "get_window_state"].contains(&t.as_str())
            })
            .cloned()
            .collect();
        assert_eq!(
            input,
            [
                ("bring_to_front".to_owned(), front(8, 2)),
                (
                    "type_text".to_owned(),
                    json!({"literal": true, "text": "a", "scope": "desktop"})
                ),
                ("bring_to_front".to_owned(), front(8, 2)),
                (
                    "click".to_owned(),
                    json!({"x": 800.0, "y": 250.0, "scope": "desktop"})
                ),
                ("bring_to_front".to_owned(), front(8, 2)),
                (
                    "scroll".to_owned(),
                    json!({"direction": "down", "amount": 3, "x": 800.0, "y": 250.0, "scope": "desktop"})
                ),
                ("bring_to_front".to_owned(), front(8, 2)),
                (
                    "drag".to_owned(),
                    json!({"from_x": 700.0, "from_y": 100.0, "to_x": 900.0, "to_y": 150.0, "scope": "desktop"})
                ),
            ]
        );
    }

    #[tokio::test]
    async fn a_foreground_click_on_a_covered_point_goes_to_the_named_window_on_macos() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Overlaid(Arc::clone(&calls)), Os::Mac);
        desk.run(
            "desk_click",
            json!({"x": 50.0, "y": 60.0, "window": "Untitled"}),
        )
        .await
        .unwrap();
        assert_eq!(sent(&calls, "bring_to_front"), [front(4, 1)]);
        let clicks = sent(&calls, "click");
        assert_eq!(clicks.len(), 1, "{clicks:?}");
        assert_eq!(
            (&clicks[0]["pid"], &clicks[0]["window_id"]),
            (&json!(4), &json!(1)),
            "{clicks:?}"
        );
    }

    #[tokio::test]
    async fn a_macos_foreground_scroll_or_drag_another_app_owns_the_point_of_is_not_sent() {
        fn owned(top: u32, listed: u32) -> Result<Fake, String> {
            let mut f = notepad();
            (f.top, f.listed) = (Some(top), Some(listed));
            Ok(f)
        }
        for (top, sent_ok) in [(9, false), (8, true), (7, false)] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let fake = match top {
                9 => || owned(9, 9),
                8 => || owned(8, 8),
                _ => || owned(7, 8),
            };
            let desk = Desk::new(fake, Behind(Arc::clone(&calls)), Os::Mac);
            for (tool, args) in inbox_pointers().into_iter().skip(1) {
                let out = desk.run(tool, args).await;
                assert_eq!(out.is_ok(), sent_ok, "{top} {tool}: {out:?}");
                if let Err(e) = out {
                    assert!(e.ends_with("covers the point; nothing was sent"), "{e}");
                }
            }
            for tool in ["scroll", "drag"] {
                assert_eq!(
                    sent(&calls, tool).len(),
                    usize::from(sent_ok),
                    "{top} {tool}: {:?}",
                    order(&calls)
                );
            }
        }
    }

    #[tokio::test]
    async fn foreground_input_to_a_window_that_cannot_come_to_the_front_sends_nothing_on_macos() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let driver = StaysBehind(Behind(Arc::clone(&calls)), "window 2 is not frontmost");
        let desk = Desk::new(|| Ok(Apps), driver, Os::Mac);
        let err = desk
            .run("desk_type", json!({"text": "hi\nthere", "window": "Inbox"}))
            .await
            .unwrap_err();
        assert!(err.contains("is not frontmost"), "{err}");
        let err = desk
            .run("desk_key", json!({"keys": "ctrl+s", "window": "Inbox"}))
            .await
            .unwrap_err();
        assert!(err.contains("is not frontmost"), "{err}");
        assert_eq!(order(&calls), ["bring_to_front -", "bring_to_front -"]);
        assert!(sent(&calls, "type_text").is_empty());
    }

    #[tokio::test]
    async fn the_screen_is_in_pixels_on_a_retina_mac_and_as_the_driver_reports_it_elsewhere() {
        for (os, want) in [
            (
                Os::Mac,
                json!({"width": 2560, "height": 1600, "scale_factor": 2.0}),
            ),
            (
                Os::Windows,
                json!({"width": 1280, "height": 800, "scale_factor": 2.0}),
            ),
        ] {
            let desk = Desk::new(
                || Ok(Apps),
                Retina(Desktop(Arc::default()), Arc::default()),
                os,
            );
            let got = ran(&desk, "desk_screen", json!({})).await;
            assert_eq!(got, want, "{os:?}");
        }
    }

    #[tokio::test]
    async fn a_shot_captures_in_its_own_driver_session() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Apps),
            Retina(Desktop(Arc::default()), calls.clone()),
            Os::Mac,
        );
        desk.run("desk_shot", json!({})).await.unwrap();
        let calls = calls.lock().unwrap();
        let shots: Vec<_> = calls
            .iter()
            .filter(|c| c["tool"] == "get_desktop_state" && c["args"]["metadata_only"].is_null())
            .collect();
        assert!(!shots.is_empty(), "{calls:?}");
        assert!(
            shots
                .iter()
                .all(|c| c["args"]["session"] == CAPTURE_SESSION),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn each_desk_verb_that_takes_the_turn_counts_once_and_a_read_does_not() {
        let desk = Desk::new(|| Ok(Apps), Desktop(Arc::default()), Os::Mac);
        let _ = desk.run("desk_key", json!({"keys": "a"})).await;
        let _ = desk.run("desk_windows", json!({})).await;
        let _ = desk.run("desk_key", json!({"keys": "b"})).await;
        assert_eq!(*desk.turn().try_lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn only_a_macos_launch_reports_that_it_stays_in_the_background() {
        for (os, background) in [(Os::Mac, true), (Os::Windows, false)] {
            let desk = Desk::new(|| Ok(Apps), Desktop(Arc::default()), os);
            let v = ran(&desk, "desk_launch", json!({"app": "TextEdit"})).await;
            assert_eq!(v["background"] == true, background, "{os:?} {v}");
            assert_eq!(v["pid"] == 7, background, "{os:?} {v}");
            assert_eq!(v["launched"], "Launched TextEdit (pid 7) in background.");
        }
    }

    #[tokio::test]
    async fn a_plan_focuses_a_window_it_launched_on_a_macos_desk_only() {
        let runtime = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/lib");
        for (os, focused) in [(Os::Mac, true), (Os::Windows, false)] {
            LAUNCHED.store(false, Ordering::SeqCst);
            let dir = tempfile::tempdir().unwrap();
            let endpoint = if cfg!(windows) {
                format!(r"\\.\pipe\shuttle-launch-{os:?}-{}", std::process::id())
            } else {
                dir.path().join("desk.sock").to_string_lossy().into_owned()
            };
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Launched), Launcher(calls.clone()), os);
            let listener = crate::server::bind(&endpoint).await.unwrap();
            let served = tokio::spawn(crate::server::serve(Arc::new(desk), listener));
            std::fs::write(
                dir.path().join("params.json"),
                json!({"steps": [{"app": "TextEdit"}]}).to_string(),
            )
            .unwrap();
            let mut node = std::process::Command::new("node");
            node.arg(runtime.join("entry.mts"))
                .env("SHUTTLE_SCRIPT", runtime.join("gui_plan.mts"))
                .env("SHUTTLE_RUN", dir.path())
                .env("SHUTTLE_FLOWS", dir.path().join("flows"))
                .env("SHUTTLE_SOCKET", &endpoint)
                .env("HOME", dir.path());
            let status = tokio::task::spawn_blocking(move || node.status())
                .await
                .unwrap()
                .unwrap();
            served.abort();
            let result = std::fs::read_to_string(dir.path().join("result.json"))
                .or_else(|_| std::fs::read_to_string(dir.path().join("error.json")))
                .unwrap();
            assert!(status.success(), "{os:?}: {result}");
            let calls = calls.lock().unwrap().clone();
            assert_eq!(
                calls.iter().any(|c| c == "bring_to_front"),
                focused,
                "{os:?}: {calls:?} {result}"
            );
            let runs = std::fs::read_to_string(dir.path().join("flows/.runs.jsonl")).unwrap();
            assert_eq!(
                runs.contains(r#""focused":"already_front front 3""#),
                focused,
                "{os:?}: {runs}"
            );
        }
    }

    #[test]
    fn the_outline_shows_states_shortcuts_ids_and_values() {
        let nodes = vec![
            Node {
                id: "42-1".into(),
                role: "dialog",
                name: "Font".into(),
                ..Node::default()
            },
            Node {
                id: "42-1-7".into(),
                role: "checkbox",
                name: "Bold \"b\"".into(),
                states: vec!["checked"],
                depth: 1,
                parent: Some(0),
                shortcut: Some("ctrl+b".into()),
                ..Node::default()
            },
            Node {
                role: "checkbox",
                name: "Mixed".into(),
                states: vec!["mixed", "disabled"],
                depth: 1,
                parent: Some(0),
                value: Some("12".into()),
                ..Node::default()
            },
        ];
        assert_eq!(
            outline(&nodes, 80),
            "- dialog \"Font\" [id=42-1]\n  - checkbox \"Bold \\\"b\\\"\" [checked] [ctrl+b] [id=42-1-7]\n  - checkbox \"Mixed\" [disabled] [mixed]: \"12\"\n"
        );
    }

    #[tokio::test]
    async fn closing_a_title_two_windows_share_closes_neither_unless_pid_names_one() {
        let twins = || {
            Ok(Stub::of(vec![
                frame("front", "Untitled - Notepad", 4, true, None),
                frame("back", "Untitled - Notepad", 8, false, None),
            ]))
        };
        let desk = Desk::new(twins, Slow(Arc::default()), Os::Mac);
        let err = desk
            .run("desk_close", json!({"window": "Untitled - Notepad"}))
            .await
            .unwrap_err();
        assert!(
            err.starts_with(
                "2 windows match the title \"Untitled - Notepad\", so nothing was sent"
            ),
            "{err}"
        );
        assert!(closed(&desk).await.is_empty());
        desk.run(
            "desk_close",
            json!({"window": "Untitled - Notepad", "pid": 8}),
        )
        .await
        .unwrap();
        assert_eq!(closed(&desk).await, ["back"]);
    }

    #[tokio::test]
    async fn a_close_the_app_does_not_answer_in_time_is_ok_with_a_note_and_another_failure_stays_an_error()
     {
        let windows = || {
            Ok(Stub::of(vec![
                frame("plain", "Plain", 4, true, None),
                frame("asking", "Asking", 4, false, None),
                frame("dead", "Dead", 4, false, None),
            ]))
        };
        let desk = Desk::new(windows, Slow(Arc::default()), Os::Mac);
        let plain = ran(&desk, "desk_close", json!({"window": "Plain"})).await;
        assert_eq!(plain, json!({"ok": true, "title": "Plain"}));
        let asking = ran(&desk, "desk_close", json!({"window": "Asking"})).await;
        assert_eq!(
            asking,
            json!({"ok": true, "title": "Asking", "unverified": CLOSE_UNANSWERED})
        );
        let dead = desk.run("desk_close", json!({"window": "Dead"})).await;
        assert_eq!(dead.unwrap_err(), "the close button did not respond");
    }

    #[tokio::test]
    async fn closing_by_id_takes_that_one_of_two_same_titled_windows_of_one_process() {
        let twins = || {
            Ok(Stub::of(vec![
                frame("front", "Untitled - Notepad", 4, true, None),
                frame("back", "Untitled - Notepad", 4, false, None),
            ]))
        };
        let desk = Desk::new(twins, Slow(Arc::default()), Os::Mac);
        let close = |args: Value| desk.run("desk_close", args);
        assert_eq!(
            close(json!({"window": "Untitled - Notepad", "pid": 4}))
                .await
                .unwrap_err(),
            "2 windows match the title \"Untitled - Notepad\", so nothing was sent: pass the window's id from desk windows"
        );
        for (args, want) in [
            (
                json!({"window": "Untitled - Notepad", "pid": 4, "id": "gone"}),
                "no window id \"gone\" of pid 4 in the window list, so nothing was sent",
            ),
            (
                json!({"window": "Untitled - Notepad", "pid": 8, "id": "back"}),
                "no window id \"back\" of pid 8 in the window list, so nothing was sent",
            ),
            (
                json!({"window": "Report", "pid": 4, "id": "back"}),
                "window id \"back\" is titled \"Untitled - Notepad\", not \"Report\", so nothing was sent",
            ),
        ] {
            assert_eq!(close(args).await.unwrap_err(), want);
        }
        assert!(closed(&desk).await.is_empty());
        close(json!({"window": "Untitled - Notepad", "pid": 4, "id": "back"}))
            .await
            .unwrap();
        assert_eq!(closed(&desk).await, ["back"]);
    }

    #[tokio::test]
    async fn find_takes_a_window_id_over_the_title_and_refuses_one_no_longer_listed_as_snapshot_does()
     {
        let twins = || {
            Ok(Stub::of(vec![
                frame("front", "Untitled - Notepad", 4, true, None),
                frame("back", "Untitled - Notepad", 4, false, None),
            ]))
        };
        let desk = Desk::new(twins, Slow(Arc::default()), Os::Mac);
        for tool in ["desk_snapshot", "desk_find"] {
            for args in [
                json!({"name": "x", "id": "back"}),
                json!({"name": "x", "id": "back", "window": "Untitled - Notepad"}),
                json!({"name": "x", "id": "back", "window": "Report"}),
            ] {
                let v = ran(&desk, tool, args.clone()).await;
                assert_eq!(
                    (&v["window"]["id"], v.get("matches")),
                    (&json!("back"), None),
                    "{tool} {args}"
                );
            }
            let gone = json!({"name": "x", "id": "gone", "window": "Untitled - Notepad"});
            assert_eq!(
                desk.run(tool, gone).await.unwrap_err(),
                "no window gone",
                "{tool}"
            );
        }
    }

    #[tokio::test]
    async fn a_snapshot_takes_the_menu_bar_only_when_asked_and_find_always_searches_it() {
        let desk = Desk::new(|| Ok(notepad()), Slow(Arc::default()), Os::Mac);
        desk.run("desk_snapshot", json!({})).await.unwrap();
        desk.run("desk_snapshot", json!({"menus": true}))
            .await
            .unwrap();
        desk.run("desk_find", json!({"name": "Save"}))
            .await
            .unwrap();
        let menus = desk
            .access
            .run(CALL_LIMIT, (), |b| Ok(b.menus.clone()))
            .await
            .unwrap();
        assert_eq!(menus, [false, true, true]);
    }

    #[tokio::test]
    async fn a_read_by_a_title_two_windows_share_says_how_many_match() {
        let twins = || {
            Ok(Stub::of(vec![
                frame("a", "Untitled", 4, true, Some("TextEdit")),
                frame("b", "Untitled", 8, false, Some("Pages")),
            ]))
        };
        let desk = Desk::new(twins, Slow(Arc::default()), Os::Mac);
        for (tool, args) in [
            ("desk_snapshot", json!({"window": "Untitled"})),
            ("desk_find", json!({"name": "x", "window": "Untitled"})),
        ] {
            let v = ran(&desk, tool, args).await;
            assert_eq!(
                (&v["window"]["id"], &v["matches"]),
                (&json!("a"), &json!(2)),
                "{tool}"
            );
        }
        let v = ran(
            &desk,
            "desk_snapshot",
            json!({"window": "Untitled", "pid": 8}),
        )
        .await;
        assert!(v.get("matches").is_none(), "{v}");
    }

    #[tokio::test]
    async fn snapshot_and_find_read_link_urls_only_when_asked_and_read_always_does() {
        let desk = Desk::new(|| Ok(notepad()), Slow(Arc::default()), Os::Mac);
        desk.run("desk_snapshot", json!({})).await.unwrap();
        desk.run("desk_snapshot", json!({"urls": true}))
            .await
            .unwrap();
        desk.run("desk_snapshot", json!({"urls": true, "text": true}))
            .await
            .unwrap();
        desk.run("desk_find", json!({"name": "Save"}))
            .await
            .unwrap();
        desk.run("desk_find", json!({"name": "Save", "urls": true}))
            .await
            .unwrap();
        desk.run("desk_read", json!({"id": "ok"})).await.unwrap();
        let urls = desk
            .access
            .run(CALL_LIMIT, (), |b| Ok(b.urls.clone()))
            .await
            .unwrap();
        assert_eq!(urls, [false, true, false, false, true, true]);
    }

    #[tokio::test]
    async fn a_snapshot_since_the_callers_last_read_answers_only_what_changed() {
        let desk = Desk::new(|| Ok(Grows(0)), Slow(Arc::default()), Os::Mac);
        let snap = async |agent: &str, args: Value| {
            let call = Call {
                agent_id: agent.into(),
                tool: "desk_snapshot".into(),
                args,
            };
            desk.answer(call).await
        };
        let read = |out: Output| serde_json::from_str::<Value>(&out.text).unwrap();
        let first = read(snap("a", json!({"since": true})).await);
        assert_eq!(
            (&first["diff"], first["nodes"].as_array().map(Vec::len)),
            (&json!(false), Some(5))
        );
        let second = read(snap("a", json!({"since": true})).await);
        assert_eq!(second["diff"], true);
        assert_eq!(second["changed"][0]["value"], "aa");
        assert_eq!(second["changed"].as_array().map(Vec::len), Some(1));
        assert_eq!(read(snap("b", json!({"since": true})).await)["diff"], false);
        let plain = read(snap("a", json!({})).await);
        assert!(plain.get("diff").is_none() && plain["nodes"].is_array());
        let text = snap("a", json!({"since": true, "text": true})).await;
        assert_eq!((text.is_error, text.text.as_str()), (true, SINCE_TEXT));
    }

    struct Grows(usize);

    impl Access for Grows {
        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Ok(vec![frame(
                "w",
                "Untitled - Notepad",
                4,
                true,
                Some("Notepad"),
            )])
        }

        fn tree(&mut self, frame: &Frame, _: Extras) -> Result<Tree, String> {
            self.0 += 1;
            let node = |role: &'static str, parent| Node {
                id: role.into(),
                parent,
                role,
                name: role.into(),
                states: vec!["showing"],
                ..Node::default()
            };
            let mut field = node("textbox", Some(0));
            field.value = Some("a".repeat(self.0));
            Ok(Tree {
                frame: frame.clone(),
                nodes: vec![
                    node("window", None),
                    node("toolbar", Some(0)),
                    node("button", Some(1)),
                    node("checkbox", Some(1)),
                    field,
                ],
                ..Tree::default()
            })
        }

        fn node(&mut self, _: &str, _: Extras, _: usize) -> Result<Node, String> {
            Err("unused".into())
        }

        fn ancestors(&mut self, _: &str) -> Result<Vec<String>, String> {
            Err("unused".into())
        }

        fn at(&mut self, _: &str, _: i32, _: i32) -> Result<Option<String>, String> {
            Err("unused".into())
        }

        fn act(&mut self, _: &str, _: Act) -> Result<bool, String> {
            Err("unused".into())
        }

        fn close(&mut self, _: &Frame) -> Result<(), String> {
            Err("unused".into())
        }
    }

    #[tokio::test]
    async fn a_window_kept_from_an_earlier_list_is_listed_but_never_acted_on() {
        let busy = || {
            Ok(Stub::of(vec![Frame {
                stale: true,
                ..frame("w", "Draft", 4, true, None)
            }]))
        };
        let desk = Desk::new(busy, Slow(Arc::default()), Os::Mac);
        let listed = desk.run("desk_windows", json!({})).await.unwrap();
        assert!(
            listed.text.contains(r#""title":"Draft""#) && listed.text.contains(r#""stale":true"#),
            "{}",
            listed.text
        );
        for (tool, args) in [
            ("desk_close", json!({"window": "Draft"})),
            ("desk_snapshot", json!({"window": "Draft"})),
            ("desk_find", json!({"name": "Save", "window": "Draft"})),
        ] {
            let err = desk.run(tool, args).await.unwrap_err();
            assert!(err.contains("busy or hung"), "{tool}: {err}");
        }
        assert!(closed(&desk).await.is_empty());
    }

    #[tokio::test]
    async fn a_stale_linux_window_names_the_deadlock_an_accessibility_action_can_cause() {
        let busy = || {
            Ok(Stub::of(vec![Frame {
                stale: true,
                ..frame("1.3/117", "Mousepad", 130, true, Some("mousepad"))
            }]))
        };
        for os in [Os::Linux, Os::Mac, Os::Windows] {
            let desk = Desk::new(busy, Slow(Arc::default()), os);
            let err = desk
                .run("desk_snapshot", json!({"window": "Mousepad"}))
                .await
                .unwrap_err();
            let old = r#"window list is stale: "Mousepad" did not answer in time, so its app is busy or hung; wait and retry, or close the app"#;
            if os == Os::Linux {
                assert!(err.starts_with(&format!("{old}. ")), "{err}");
                let click = err.find("title-bar close button");
                assert!(click.is_some_and(|c| old.len() < c), "{err}");
            } else {
                assert_eq!(err, old, "{os:?}");
            }
        }
    }

    #[tokio::test]
    async fn at_names_the_process_of_the_element_under_the_point() {
        let desk = Desk::new(|| Ok(notepad()), Desktop(Arc::default()), Os::Windows);
        let v = ran(&desk, "desk_at", json!({"x": 140, "y": 110})).await;
        assert_eq!(
            (v["found"]["id"].as_str(), v["pid"].as_u64()),
            (Some("ok"), Some(4)),
            "{v}"
        );
        assert!(v.get("covered").is_none(), "{v}");
    }

    #[tokio::test]
    async fn at_without_a_window_reads_the_top_window_at_the_point_not_the_front_one() {
        let open = Desk::new(|| Ok(Apps), Desktop(Arc::default()), Os::Mac);
        assert_eq!(at_window(&open, 600, 100).await, Ok(json!("Inbox")));
        assert_eq!(
            at_window(&open, 300, 700).await,
            Ok(json!("Untitled - Notepad"))
        );
        assert_eq!(
            at_window(&open, 2000, 2000).await,
            Err(NO_WINDOW_AT.to_owned())
        );
        let notepad =
            Desk::new(|| Ok(Apps), Desktop(Arc::default()), Os::Mac).allow(&["notepad".into()]);
        let err = at_window(&notepad, 600, 100).await.unwrap_err();
        assert!(err.starts_with("Mail is not in the app allowlist"), "{err}");
    }

    #[tokio::test]
    async fn at_without_a_window_reads_the_untitled_dialog_under_the_point_not_its_titled_parent() {
        let desk = Desk::new(|| Ok(ParentDialog), DialogOver, Os::Linux);
        let v = ran(&desk, "desk_at", json!({"x": 50, "y": 50})).await;
        assert_eq!(v["found"]["id"], "dlg/ok", "{v}");
        let v = ran(&desk, "desk_at", json!({"x": 500, "y": 500})).await;
        assert_eq!(v["found"]["id"], "main/ok", "{v}");
    }

    #[tokio::test]
    async fn at_without_a_window_reads_the_twin_whose_bounds_hold_the_point() {
        let desk = Desk::new(|| Ok(TwinFrames), Pair, Os::Linux);
        let v = ran(&desk, "desk_at", json!({"x": 600, "y": 100})).await;
        assert_eq!(
            (&v["found"]["id"], &v["pid"]),
            (&json!("5/b1"), &json!(5)),
            "{v}"
        );
        let err = desk
            .run("desk_at", json!({"x": 450, "y": 100}))
            .await
            .unwrap_err();
        assert!(err.starts_with("2 windows match the title"), "{err}");
    }

    #[tokio::test]
    async fn at_by_a_title_two_windows_share_reads_one_and_says_how_many_match() {
        let twins = || {
            Ok(Stub::of(vec![
                frame("front", "Untitled - Notepad", 4, true, None),
                frame("back", "Untitled - Notepad", 8, false, None),
            ]))
        };
        let desk = Desk::new(twins, Slow(Arc::default()), Os::Linux);
        let v = ran(
            &desk,
            "desk_at",
            json!({"x": 10, "y": 10, "window": "Untitled - Notepad"}),
        )
        .await;
        assert_eq!(
            (&v["window"]["id"], &v["matches"]),
            (&json!("front"), &json!(2)),
            "{v}"
        );
    }

    #[tokio::test]
    async fn a_read_by_a_title_only_its_app_part_names_reads_that_window_and_names_it() {
        let driver = Wide::with(1.0, ("Draft — Chrome", None), false);
        let desk = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac);
        let stale = "notes.txt - Notepad";
        for (tool, args) in [
            ("desk_snapshot", json!({"window": stale})),
            ("desk_find", json!({"name": "ok", "window": stale})),
            ("desk_at", json!({"x": 140, "y": 110, "window": stale})),
        ] {
            let v = ran(&desk, tool, args).await;
            assert_eq!(v["window"]["title"], "Untitled - Notepad", "{tool}: {v}");
        }
        let shot = ran(&desk, "desk_shot", json!({"window": "Report — Chrome"})).await;
        assert_eq!(
            (&shot["title"], &shot["window_id"]),
            (&json!("Draft — Chrome"), &json!(40)),
            "{shot}"
        );
    }

    #[tokio::test]
    async fn a_windows_at_under_a_window_uia_does_not_list_reads_the_hit_tests_window() {
        let desk = Desk::new(hit_behind, Behind(Arc::default()), Os::Windows);
        let v = ran(&desk, "desk_at", json!({"x": 600, "y": 100})).await;
        assert_eq!(
            (&v["found"]["id"], &v["pid"]),
            (&json!("ok"), &json!(4)),
            "{v}"
        );
    }

    #[tokio::test]
    async fn a_windows_at_under_a_cloaked_window_of_the_same_app_reads_its_visible_window() {
        let desk = Desk::new(hit_behind, SameApp(Behind(Arc::default())), Os::Windows);
        let v = ran(&desk, "desk_at", json!({"x": 600, "y": 100})).await;
        assert_eq!(
            (&v["found"]["id"], &v["pid"]),
            (&json!("ok"), &json!(4)),
            "{v}"
        );
    }

    #[tokio::test]
    async fn a_windows_at_under_a_window_uia_lists_reads_that_window_without_the_hit_test() {
        let listed = || {
            let mut f = notepad();
            f.hits.insert((140, 110), "ok".into());
            f.top = Some(9);
            Ok(f)
        };
        let desk = Desk::new(listed, Behind(Arc::default()), Os::Windows);
        let v = ran(&desk, "desk_at", json!({"x": 140, "y": 110})).await;
        assert_eq!(
            (&v["found"]["id"], &v["pid"]),
            (&json!("ok"), &json!(4)),
            "{v}"
        );
    }

    #[tokio::test]
    async fn at_under_a_window_the_tree_does_not_list_has_no_hit_test_fallback_off_windows() {
        for os in [Os::Mac, Os::Linux] {
            let desk = Desk::new(hit_behind, Behind(Arc::default()), os);
            let err = desk
                .run("desk_at", json!({"x": 600, "y": 100}))
                .await
                .unwrap_err();
            assert!(err.starts_with("no window \"Inbox\""), "{os:?}: {err}");
        }
    }

    #[tokio::test]
    async fn at_names_the_window_that_covers_the_point() {
        let covered = || {
            let mut f = notepad();
            f.covers = Some(("tmp - Thunar".to_owned(), Some(9)));
            Ok(f)
        };
        let desk = Desk::new(covered, Desktop(Arc::default()), Os::Linux);
        let v = ran(&desk, "desk_at", json!({"x": 140, "y": 110})).await;
        assert_eq!(
            v["covered"],
            json!({"title": "tmp - Thunar", "pid": 9}),
            "{v}"
        );
    }

    #[tokio::test]
    async fn a_failed_hit_test_at_a_covered_button_clicks_nothing_and_names_the_covers_process() {
        let covered = || {
            let mut f = notepad();
            (f.behind, f.blind) = (true, true);
            f.listed = Some(9);
            Ok(f)
        };
        let calls = Arc::default();
        let desk = Desk::new(covered, Desktop(Arc::clone(&calls)), Os::Mac);
        let at = json!({"x": 140, "y": 110, "window": "Untitled"});
        let v = ran(&desk, "desk_at", at).await;
        assert_eq!(v["covered"], json!({"title": "", "pid": 9}), "{v}");
        let v = ran(&desk, "desk_press", json!({"id": "ok"})).await;
        assert_eq!(v, json!({"ok": true, "how": "action"}));
        let act = json!({"id": "ok", "action": "click"});
        let err = desk.run("desk_act", act).await.unwrap_err();
        assert!(err.starts_with("another window covers"), "{err}");
        assert!(!calls.lock().unwrap().iter().any(|t| t == "click"));
    }

    #[tokio::test]
    async fn a_call_that_names_a_process_reads_only_that_apps_windows() {
        let desk = Desk::new(|| Ok(one_app()), Slow(Arc::default()), Os::Mac);
        for (tool, args) in PID_CALLS {
            desk.run(tool, serde_json::from_str(args).unwrap())
                .await
                .unwrap();
        }
        assert!(desk.run("desk_snapshot", json!({})).await.is_err());
    }

    #[tokio::test]
    async fn a_masked_shot_never_shows_a_window_that_left_while_it_was_taken() {
        let desk = Desk::new(|| Ok(Apps), Shifting(Default::default()), Os::Windows)
            .allow(&["notepad".into()]);
        let shot = pixels(&desk.run("desk_shot", json!({})).await.unwrap());
        assert!(shot.iter().all(|p| *p != [255; 3]), "{shot:?}");
    }

    #[tokio::test]
    async fn a_masked_shot_whose_windows_never_hold_still_is_refused_after_its_tries() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let driver = Churning(Desktop(calls.clone()), AtomicUsize::new(0));
        let desk = Desk::new(|| Ok(Apps), driver, Os::Windows).allow(&["notepad".into()]);
        let out = desk.run("desk_shot", json!({})).await;
        assert_eq!(out.unwrap_err(), WINDOWS_MOVING);
        let calls = calls.lock().unwrap();
        let count = |tool: &str| calls.iter().filter(|t| *t == tool).count();
        assert_eq!(
            (count("get_desktop_state"), count("list_windows")),
            (MASK_TRIES, 2 * MASK_TRIES)
        );
    }

    #[tokio::test]
    async fn at_a_point_reads_the_window_the_driver_lists_there_by_its_number_not_its_elided_title()
    {
        let desk = Desk::new(|| Ok(long()), Elided(Arc::default()), Os::Mac);
        let v = ran(&desk, "desk_at", json!({"x": 10, "y": 10})).await;
        assert_eq!(v["window"]["title"], LONG_TITLE, "{v}");
    }

    #[tokio::test]
    async fn foreground_keys_naming_an_app_bring_its_window_to_the_front_first() {
        for os in [Os::Windows, Os::Linux] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(notepad()), Behind(Arc::clone(&calls)), os);
            desk.run("desk_key", json!({"keys": "a", "app": "Notepad"}))
                .await
                .unwrap();
            let calls = calls.lock().unwrap();
            let at = |tool: &str| calls.iter().position(|(t, _)| t == tool);
            let raised = at("bring_to_front");
            assert!(
                raised.is_some() && raised < at("press_key"),
                "{os:?}: {calls:?}"
            );
            assert_eq!(calls[raised.unwrap()].1, front(4, 1), "{os:?}");
        }
    }

    #[tokio::test]
    async fn background_input_naming_only_the_pid_of_an_app_behind_reaches_its_window() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk =
            Desk::new(|| Ok(notepad()), Behind(Arc::clone(&calls)), Os::Windows).background(true);
        desk.run("desk_key", json!({"keys": "a", "pid": 8}))
            .await
            .unwrap();
        let calls = calls.lock().unwrap();
        let (_, pressed) = calls.iter().find(|(t, _)| t == "press_key").unwrap();
        assert_eq!(
            pressed["target"],
            json!({"kind": "window", "pid": 8, "window_id": 2}),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn with_an_allowlist_a_call_that_names_a_process_still_reads_every_window() {
        let desk =
            Desk::new(|| Ok(one_app()), Slow(Arc::default()), Os::Mac).allow(&["Notepad".into()]);
        for (tool, args) in PID_CALLS {
            let err = desk
                .run(tool, serde_json::from_str(args).unwrap())
                .await
                .unwrap_err();
            assert_eq!(err, "every app was read", "{tool}");
        }
    }

    #[tokio::test]
    async fn with_an_allowlist_background_keys_and_text_read_the_window_list_once() {
        for (tool, args) in [
            (
                "desk_key",
                json!({"keys": "ctrl+s", "window": "Untitled - Notepad"}),
            ),
            ("desk_type", json!({"text": "a", "pid": 4})),
        ] {
            let desk = Desk::new(|| Ok(notepad()), Behind(Arc::default()), Os::Mac)
                .allow(&["Notepad".into()])
                .background(true);
            desk.run(tool, args).await.unwrap();
            let reads = desk
                .access
                .run(CALL_LIMIT, (), |b| Ok(b.listings))
                .await
                .unwrap();
            assert_eq!(reads, 1, "{tool}");
        }
    }

    #[tokio::test]
    async fn windows_foreground_typing_sends_each_line_as_one_text() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Windows);
        desk.run("desk_type", json!({"text": "Ab!\nC é"}))
            .await
            .unwrap();
        assert_eq!(
            order(&calls),
            [
                "type_text desktop",
                "press_key desktop",
                "type_text desktop"
            ]
        );
        assert_eq!(
            sent(&calls, "type_text"),
            [
                json!({"text": "Ab!", "literal": true, "scope": "desktop"}),
                json!({"text": "C é", "literal": true, "scope": "desktop"})
            ]
        );
    }

    fn closing(name: &str) -> String {
        format!("{}/{name}>", '<')
    }

    #[tokio::test]
    async fn typed_lines_keep_a_closing_tag_the_text_opens_and_drop_one_it_does_not() {
        let svg = format!("<text x=\"1\">\nhello\n{}", closing("text"));
        let dangling = format!("hello\n{}", closing("text"));
        let mixed = format!("café\n{}", closing("invoke"));
        for (os, text, lines) in [
            (
                Os::Windows,
                svg.clone(),
                vec![
                    "<text x=\"1\">".to_owned(),
                    "hello".to_owned(),
                    closing("text"),
                ],
            ),
            (Os::Mac, dangling, vec!["hello".to_owned()]),
            (Os::Linux, mixed, vec!["café".to_owned()]),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), os);
            desk.run("desk_type", json!({"text": text})).await.unwrap();
            let typed = sent(&calls, "type_text");
            assert!(
                typed.iter().all(|r| r["literal"] == true),
                "{os:?} {typed:?}"
            );
            let got: Vec<String> = typed
                .iter()
                .map(|r| r["text"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(got, lines, "{os:?}");
        }
    }

    #[test]
    fn a_trailing_protocol_tail_goes_only_when_the_text_does_not_open_it() {
        let c = closing;
        let cases = [
            (
                format!("End of document.\n{}\n{}", c("text"), c("invoke")),
                "End of document.".to_owned(),
            ),
            (
                format!("Done.\n{}\n{}", c("antml:parameter"), c("antml:invoke")),
                "Done.".to_owned(),
            ),
            (
                format!("<text>foo{}", c("text")),
                format!("<text>foo{}", c("text")),
            ),
            (
                format!("<parameter name=\"foo\">body{}", c("parameter")),
                format!("<parameter name=\"foo\">body{}", c("parameter")),
            ),
            (
                format!("Hello world {}", c("div")),
                format!("Hello world {}", c("div")),
            ),
            (
                "Lorem ipsum dolor sit amet.".to_owned(),
                "Lorem ipsum dolor sit amet.".to_owned(),
            ),
            (
                format!("Hello <b>world{}\n{}", c("b"), c("text")),
                format!("Hello <b>world{}", c("b")),
            ),
            (String::new(), String::new()),
            (
                format!("<text>\nhello\n{}", c("text")),
                format!("<text>\nhello\n{}", c("text")),
            ),
            (format!("hello\n{}", c("text")), "hello".to_owned()),
        ];
        for (text, kept) in cases {
            assert_eq!(without_protocol_tail(&text), kept, "{text:?}");
        }
    }

    #[tokio::test]
    async fn windows_foreground_typing_into_a_named_window_raises_it_first() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Behind(Arc::clone(&calls)), Os::Windows);
        desk.run("desk_type", json!({"text": "a", "window": "Inbox"}))
            .await
            .unwrap();
        assert_eq!(order(&calls), ["bring_to_front -", "type_text desktop"]);
        assert_eq!(sent(&calls, "bring_to_front"), [front(8, 2)]);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(Apps),
            NoFront(Behind(Arc::clone(&calls))),
            Os::Windows,
        );
        let err = desk
            .run("desk_type", json!({"text": "a", "window": "Inbox"}))
            .await
            .unwrap_err();
        assert!(
            err.ends_with("; the front window is \"Untitled - Notepad\""),
            "{err}"
        );
        assert!(sent(&calls, "type_text").is_empty());
    }

    #[tokio::test]
    async fn two_typing_calls_at_once_type_one_after_the_other() {
        let keys = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), Slow(keys.clone()), Os::Windows);
        let (a, b) = tokio::join!(
            desk.run("desk_type", json!({"text": "a\na"})),
            desk.run("desk_type", json!({"text": "b\nb"}))
        );
        a.unwrap();
        b.unwrap();
        let got = keys.lock().unwrap().join(" ");
        assert!(
            got == "a return a b return b" || got == "b return b a return a",
            "{got}"
        );
    }

    #[tokio::test]
    async fn an_action_waits_a_bounded_time_for_a_running_one_then_says_the_desk_is_busy() {
        let keys = Arc::new(Mutex::new(Vec::new()));
        let mut desk = Desk::new(|| Ok(notepad()), Slow(keys.clone()), Os::Windows);
        desk.turn_wait = Duration::from_millis(50);
        let long = "a".repeat(100);
        let (typed, busy) = tokio::join!(desk.run("desk_type", json!({"text": long})), async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            desk.run("desk_key", json!({"keys": "ctrl+s"})).await
        });
        typed.unwrap();
        assert_eq!(
            busy.unwrap_err(),
            "desk busy: a previous action is still running"
        );
        assert_eq!(keys.lock().unwrap().join(""), long);
    }

    #[tokio::test]
    async fn keys_and_text_go_to_the_desktop_in_driver_names() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), Recorder(calls.clone()), Os::Mac);
        desk.run("desk_key", json!({"keys": "Super+Shift+S"}))
            .await
            .unwrap();
        desk.run("desk_type", json!({"text": "a\nb"}))
            .await
            .unwrap();
        let got = calls.lock().unwrap().clone();
        assert_eq!(
            got,
            [
                (
                    "press_key".to_owned(),
                    json!({"key": "s", "modifiers": ["cmd", "shift"], "scope": "desktop"})
                ),
                (
                    "type_text".to_owned(),
                    json!({"literal": true, "text": "a", "scope": "desktop", "delay_ms": MAC_TYPE_DELAY_MS})
                ),
                (
                    "press_key".to_owned(),
                    json!({"key": "return", "scope": "desktop"})
                ),
                (
                    "type_text".to_owned(),
                    json!({"literal": true, "text": "b", "scope": "desktop", "delay_ms": MAC_TYPE_DELAY_MS})
                ),
            ]
        );
    }

    #[tokio::test]
    async fn a_focused_lookup_that_never_answers_ends_within_the_settle_and_frees_the_desk() {
        let desk = Desk::new(
            || {
                Ok(Stub {
                    frames: vec![frame("w", "Untitled - Notepad", 4, true, Some("Notepad"))],
                    stalled: true,
                    ..Stub::default()
                })
            },
            Recorder(Arc::default()),
            Os::Linux,
        )
        .with_typer(|_, _, _| Ok(true));
        let started = Instant::now();
        desk.run("desk_type", json!({"text": "hello"}))
            .await
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        let started = Instant::now();
        desk.run("desk_windows", json!({})).await.unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        let budgets = desk
            .access
            .run(CALL_LIMIT, (), |b| Ok(b.budgets.clone()))
            .await
            .unwrap();
        assert_eq!(budgets.len(), 1);
        assert!(budgets[0] <= TYPE_SETTLE, "{budgets:?}");
    }

    #[tokio::test]
    async fn linux_keys_take_keysym_names_and_text_goes_in_runs_of_eight_new_characters() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), Recorder(calls.clone()), Os::Linux)
            .with_typer(|_, _, _| Ok(false));
        desk.run("desk_key", json!({"keys": "Super_L+ctrl++"}))
            .await
            .unwrap();
        desk.run("desk_type", json!({"text": "\u{4e00}\u{4e8c}\u{4e09}\u{56db}\u{4e94}\u{516d}\u{4e03}\u{516b}\u{4e5d}\u{5341}\nok"}))
            .await
            .unwrap();
        let got = calls.lock().unwrap().clone();
        assert_eq!(
            got,
            [
                (
                    "press_key".to_owned(),
                    json!({"key": "+", "modifiers": ["super", "ctrl"], "scope": "desktop"})
                ),
                (
                    "type_text".to_owned(),
                    json!({"literal": true, "text": "\u{4e00}\u{4e8c}\u{4e09}\u{56db}\u{4e94}\u{516d}\u{4e03}\u{516b}", "scope": "desktop"})
                ),
                (
                    "type_text".to_owned(),
                    json!({"literal": true, "text": "\u{4e5d}\u{5341}", "scope": "desktop"})
                ),
                (
                    "press_key".to_owned(),
                    json!({"key": "return", "scope": "desktop"})
                ),
                (
                    "type_text".to_owned(),
                    json!({"literal": true, "text": "ok", "scope": "desktop"})
                ),
            ]
        );
    }

    #[tokio::test]
    async fn a_linux_line_xtest_types_skips_the_driver_and_a_stop_ends_xtest_at_its_next_key() {
        static STARTED: AtomicBool = AtomicBool::new(false);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), Recorder(calls.clone()), Os::Linux)
            .with_typer(|_, _, _| Ok(true));
        desk.run("desk_type", json!({"text": "hello\nworld"}))
            .await
            .unwrap();
        assert_eq!(
            calls.lock().unwrap().clone(),
            [(
                "press_key".to_owned(),
                json!({"key": "return", "scope": "desktop"})
            )]
        );
        let desk = Desk::new(|| Ok(notepad()), Recorder(calls.clone()), Os::Linux).with_typer(
            |_, _, stop| {
                STARTED.store(true, Ordering::SeqCst);
                while !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(Duration::from_millis(50));
                STOPPED.store(true, Ordering::Relaxed);
                Err("stopped by the user".to_owned())
            },
        );
        drop_once_set(
            &STARTED,
            desk.run("desk_type", json!({"text": "long text"})),
            "the typer never started",
        )
        .await;
        desk.run("desk_key", json!({"keys": "a"})).await.unwrap();
        assert!(STOPPED.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn only_a_human_call_glides_to_its_click_and_types_at_a_person_s_pace() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), Recorder(calls.clone()), Os::Linux)
            .with_hand(|g, _| {
                if let Gesture::Point(to, _) = g {
                    GLIDES.lock().unwrap().push(to);
                }
                Ok(false)
            })
            .with_typer(|_, human, _| {
                TYPED_HUMAN.lock().unwrap().push(human);
                Ok(true)
            });
        let click = json!({"x": 300.0, "y": 200.0, "scope": "desktop"});
        desk.run("desk_click", json!({"x": 300.0, "y": 200.0}))
            .await
            .unwrap();
        desk.run("desk_type", json!({"text": "a"})).await.unwrap();
        assert!(GLIDES.lock().unwrap().is_empty());
        desk.run("desk_click", json!({"x": 300.0, "y": 200.0, "human": true}))
            .await
            .unwrap();
        desk.run("desk_type", json!({"text": "b", "human": true}))
            .await
            .unwrap();
        assert_eq!(*GLIDES.lock().unwrap(), [(300.0, 200.0)]);
        assert_eq!(*TYPED_HUMAN.lock().unwrap(), [false, true]);
        assert_eq!(tools(&calls), ["click", "spaced", "click"]);
        assert_eq!(sent(&calls, "click"), [click.clone(), click]);
        assert_eq!(sent(&calls, "spaced"), [json!([300.0, 200.0])]);
    }

    #[tokio::test]
    async fn a_human_flag_that_is_no_boolean_is_refused_before_any_input() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), Recorder(calls.clone()), Os::Linux);
        for human in [json!("true"), json!(1), json!(null)] {
            let err = desk
                .run("desk_click", json!({"x": 1.0, "y": 2.0, "human": human}))
                .await
                .unwrap_err();
            assert_eq!(err, "human: expected a boolean");
        }
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_human_click_glides_before_the_driver_sends_it() {
        let desk = Desk::new(|| Ok(notepad()), Ordered, Os::Linux).with_hand(|_, _| {
            SENT_ORDER.lock().unwrap().push("glide".to_owned());
            Ok(false)
        });
        desk.run("desk_click", json!({"x": 300.0, "y": 200.0}))
            .await
            .unwrap();
        desk.run("desk_click", json!({"x": 300.0, "y": 200.0, "human": true}))
            .await
            .unwrap();
        assert_eq!(*SENT_ORDER.lock().unwrap(), ["click", "glide", "click"]);
    }

    #[tokio::test]
    async fn a_human_click_or_key_the_hand_presses_reaches_no_driver_and_others_still_do() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk =
            Desk::new(|| Ok(notepad()), Recorder(calls.clone()), Os::Linux).with_hand(|g, _| {
                let pressed = !matches!(g, Gesture::Point(_, None));
                PRESSED.lock().unwrap().push(g);
                Ok(pressed)
            });
        let human = |extra: Value| {
            let mut a = json!({"x": 300.0, "y": 200.0, "human": true});
            a.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            a
        };
        let first = ran(&desk, "desk_click", human(json!({}))).await;
        assert_eq!(first["effect"], "unverifiable", "{first}");
        desk.run(
            "desk_click",
            human(json!({"button": "right", "count": 2, "modifiers": ["ctrl", "shift"]})),
        )
        .await
        .unwrap();
        desk.run("desk_click", human(json!({"modifiers": ["cmd"]})))
            .await
            .unwrap();
        desk.run("desk_scroll", human(json!({"direction": "down"})))
            .await
            .unwrap();
        desk.run("desk_key", json!({"keys": "ctrl+a", "human": true}))
            .await
            .unwrap();
        desk.run("desk_key", json!({"keys": "return"}))
            .await
            .unwrap();
        let point = (300.0, 200.0);
        assert_eq!(
            *PRESSED.lock().unwrap(),
            [
                Gesture::Point(
                    point,
                    Some(Clicks {
                        button: 1,
                        count: 1,
                        modifiers: vec![]
                    })
                ),
                Gesture::Point(
                    point,
                    Some(Clicks {
                        button: 3,
                        count: 2,
                        modifiers: vec![0xffe3, 0xffe1]
                    })
                ),
                Gesture::Point(point, None),
                Gesture::Point(point, None),
                Gesture::Keys(vec![0xffe3, 0x61])
            ]
        );
        assert_eq!(
            tools(&calls),
            ["spaced", "spaced", "click", "scroll", "press_key"]
        );
    }

    #[tokio::test]
    async fn a_dropped_human_key_holds_the_turn_until_the_hand_lets_go() {
        static HELD: AtomicBool = AtomicBool::new(false);
        static LET_GO: AtomicBool = AtomicBool::new(false);
        let desk = Desk::new(
            || Ok(notepad()),
            Recorder(Arc::new(Mutex::new(Vec::new()))),
            Os::Linux,
        )
        .with_hand(|_, stop| {
            HELD.store(true, Ordering::SeqCst);
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(100));
            LET_GO.store(true, Ordering::SeqCst);
            Ok(true)
        });
        drop_once_set(
            &HELD,
            desk.run("desk_key", json!({"keys": "ctrl+a", "human": true})),
            "the hand never held the key",
        )
        .await;
        let _turn = desk.turn().lock_owned().await;
        assert!(LET_GO.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_human_click_off_linux_goes_to_the_driver_unspaced_and_unpressed() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), Recorder(calls.clone()), Os::Windows)
            .with_hand(|_, _| panic!("the hand runs on Linux only"));
        desk.run("desk_click", json!({"x": 300.0, "y": 200.0, "human": true}))
            .await
            .unwrap();
        let tools = tools(&calls);
        assert!(!tools.contains(&"spaced".to_owned()), "{tools:?}");
        assert!(tools.contains(&"click".to_owned()), "{tools:?}");
    }

    #[tokio::test]
    async fn a_linux_desktop_click_off_every_display_is_refused_before_anything_is_sent() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), TwoDisplays(calls.clone()), Os::Linux)
            .with_hand(|_, _| panic!("an off-screen click reaches no hand"));
        for human in [false, true] {
            let err = desk
                .run(
                    "desk_click",
                    json!({"x": 180.0, "y": -349.0, "human": human}),
                )
                .await
                .unwrap_err();
            assert_eq!(
                err,
                "(180,-349) is off the screen, which is 3840x1080 desk pixels over every display (x 0 to 3839, y 0 to 1079); the click did not run, and nothing was sent: use a point inside it"
            );
        }
        for (x, y) in [(3840.0, 10.0), (-1.0, 10.0), (10.0, 1080.0)] {
            let refused = desk.run("desk_click", json!({"x": x, "y": y})).await;
            assert!(refused.is_err(), "{x},{y}");
        }
        assert!(tools(&calls).is_empty(), "{:?}", tools(&calls));
        for (x, y) in [(2500.0, 500.0), (3839.0, 1079.0), (0.0, 0.0)] {
            desk.run("desk_click", json!({"x": x, "y": y}))
                .await
                .unwrap();
        }
        assert_eq!(tools(&calls), ["click", "click", "click"]);
        let mac_calls = Arc::new(Mutex::new(Vec::new()));
        let mac = Desk::new(|| Ok(notepad()), TwoDisplays(mac_calls.clone()), Os::Mac);
        mac.run("desk_click", json!({"x": 180.0, "y": -349.0}))
            .await
            .unwrap();
        assert!(tools(&mac_calls).contains(&"click".to_owned()));
    }

    #[tokio::test]
    async fn a_linux_desktop_scroll_or_drag_off_every_display_is_refused_before_anything_is_sent() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), TwoDisplays(calls.clone()), Os::Linux)
            .with_hand(|_, _| panic!("an off-screen point reaches no hand"));
        let off = |verb: &str, x: i32, y: i32| {
            format!(
                "({x},{y}) is off the screen, which is 3840x1080 desk pixels over every display (x 0 to 3839, y 0 to 1079); the {verb} did not run, and nothing was sent: use a point inside it"
            )
        };
        let scroll = json!({"direction": "down", "x": 180.0, "y": -349.0});
        assert_eq!(
            desk.run("desk_scroll", scroll).await.unwrap_err(),
            off("scroll", 180, -349)
        );
        let drag = |from: (f64, f64), to: (f64, f64)| json!({"x": from.0, "y": from.1, "to_x": to.0, "to_y": to.1, "human": true});
        assert_eq!(
            desk.run("desk_drag", drag((-5.0, 10.0), (100.0, 100.0)))
                .await
                .unwrap_err(),
            off("drag", -5, 10)
        );
        assert_eq!(
            desk.run("desk_drag", drag((100.0, 100.0), (100.0, 1200.0)))
                .await
                .unwrap_err(),
            off("drag", 100, 1200)
        );
        assert_eq!(sent(&calls, "get_desktop_state").len(), 3);
        assert!(tools(&calls).is_empty(), "{:?}", tools(&calls));
        calls.lock().unwrap().clear();
        desk.run(
            "desk_drag",
            json!({"x": 100.0, "y": 100.0, "to_x": 2500.0, "to_y": 500.0}),
        )
        .await
        .unwrap();
        desk.run(
            "desk_scroll",
            json!({"direction": "down", "x": 3000.0, "y": 900.0}),
        )
        .await
        .unwrap();
        assert_eq!(sent(&calls, "get_desktop_state").len(), 2);
        assert_eq!(tools(&calls), ["drag", "scroll"]);
        let mac_calls = Arc::new(Mutex::new(Vec::new()));
        let mac = Desk::new(|| Ok(notepad()), TwoDisplays(mac_calls.clone()), Os::Mac);
        mac.run(
            "desk_drag",
            json!({"x": -5.0, "y": 10.0, "to_x": 100.0, "to_y": 100.0}),
        )
        .await
        .unwrap();
        assert!(tools(&mac_calls).contains(&"drag".to_owned()));
    }

    #[test]
    fn a_desk_point_is_checked_as_the_driver_rounds_it() {
        let screen = json!({"width": 1920, "height": 1080});
        for (x, y) in [(1919.75, 5.0), (5.0, 1079.5), (-0.6, 5.0)] {
            assert!(off_desk((x, y), &screen, "click").is_some(), "{x},{y}");
        }
        for (x, y) in [(1919.4, 5.0), (-0.4, 1079.4), (0.0, 0.0)] {
            assert_eq!(off_desk((x, y), &screen, "click"), None, "{x},{y}");
        }
    }

    #[test]
    fn only_a_desktop_click_scroll_or_drag_has_a_point_to_glide_to() {
        let desktop = json!({"x": 1.0, "y": 2.0, "scope": "desktop"});
        let linux = json!({"x": 1.0, "y": 2.0, "target": {"kind": "desktop"}});
        let drag =
            json!({"from_x": 3.0, "from_y": 4.0, "to_x": 5.0, "to_y": 6.0, "scope": "desktop"});
        let window =
            json!({"x": 1.0, "y": 2.0, "target": {"kind": "window", "pid": 4, "window_id": 7}});
        assert_eq!(pointer_point("click", &desktop), Some((1.0, 2.0)));
        assert_eq!(pointer_point("scroll", &linux), Some((1.0, 2.0)));
        assert_eq!(pointer_point("drag", &drag), Some((3.0, 4.0)));
        assert_eq!(pointer_point("click", &window), None);
        assert_eq!(pointer_point("press_key", &desktop), None);
        assert_eq!(pointer_point("click", &json!({"scope": "desktop"})), None);
    }

    #[test]
    fn a_run_repeats_a_character_freely_and_the_typed_tail_is_the_last_line_end() {
        assert_eq!(text_runs("éé abc é"), ["éé abc é"]);
        assert_eq!(text_runs(""), Vec::<&str>::new());
        assert_eq!(
            text_runs(
                "MCP — \u{4f60}\u{597d} café 🙂! \u{4e00}\u{4e8c}\u{4e09}\u{56db}\u{4e94}\u{516d}\u{4e03}\u{516b}\u{4e5d}\u{5341}"
            ),
            [
                "MCP — \u{4f60}\u{597d} café 🙂! \u{4e00}\u{4e8c}\u{4e09}",
                "\u{56db}\u{4e94}\u{516d}\u{4e03}\u{516b}\u{4e5d}\u{5341}"
            ]
        );
        assert_eq!(
            text_runs(
                "\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{597d}"
            ),
            [
                "\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{4f60}\u{597d}"
            ]
        );
        assert_eq!(text_runs("plain"), ["plain"]);
        assert_eq!(typed_tail("x\r\nhello").as_deref(), Some("hello"));
        assert_eq!(typed_tail("line\n"), None);
        assert_eq!(
            typed_tail("abcdefghijklmnopqrstuvwxyz").as_deref(),
            Some("klmnopqrstuvwxyz")
        );
    }

    #[tokio::test]
    async fn input_by_a_title_two_windows_share_is_refused_unless_pid_names_one() {
        let two = || {
            Ok(Stub::of(vec![
                frame("a", "Report - Writer", 4, true, Some("writer")),
                frame("b", "Report - Writer", 8, false, Some("writer")),
            ]))
        };
        for os in [Os::Linux, Os::Mac, Os::Windows] {
            for bg in [false, true] {
                let calls = Arc::new(Mutex::new(Vec::new()));
                let desk = Desk::new(two, TwoWindows(calls.clone()), os).background(bg);
                for (tool, args) in [
                    ("desk_focus", json!({"window": "Report - Writer"})),
                    (
                        "desk_key",
                        json!({"keys": "a", "window": "Report - Writer"}),
                    ),
                    (
                        "desk_type",
                        json!({"text": "a", "window": "Report - Writer"}),
                    ),
                ] {
                    let err = desk.run(tool, args).await.unwrap_err();
                    assert!(
                        err.starts_with(
                            "2 windows match the title \"Report - Writer\", so nothing was sent"
                        ),
                        "{os:?} {bg} {tool}: {err}"
                    );
                }
                assert!(
                    calls
                        .lock()
                        .unwrap()
                        .iter()
                        .all(|(t, _)| t == "list_windows"),
                    "{os:?} {bg}"
                );
            }
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(two, TwoWindows(calls.clone()), os);
            desk.run("desk_focus", json!({"window": "Report - Writer", "pid": 8}))
                .await
                .unwrap();
            assert_eq!(
                calls.lock().unwrap().last().cloned().unwrap(),
                ("bring_to_front".to_owned(), front(8, 2)),
                "{os:?}"
            );
        }
    }

    #[tokio::test]
    async fn focus_by_id_takes_that_one_of_two_same_titled_windows_of_one_process() {
        let twins = || {
            Ok(Stub::of(vec![
                Frame {
                    number: Some(1),
                    ..frame("1", "Untitled - Notepad", 4, true, Some("Notepad"))
                },
                Frame {
                    number: Some(3),
                    ..frame("3", "Untitled - Notepad", 4, false, Some("Notepad"))
                },
            ]))
        };
        let calls = Arc::new(Mutex::new(Vec::new()));
        let driver = Twins(Arc::clone(&calls), 900.0, "Untitled - Notepad", 0.0);
        let desk = Desk::new(twins, driver, Os::Mac);
        let focus = |args: Value| desk.run("desk_focus", args);
        assert_eq!(
            focus(json!({"window": "Untitled - Notepad", "pid": 4}))
                .await
                .unwrap_err(),
            "2 windows match the title \"Untitled - Notepad\", so nothing was sent: pass the window's id from desk windows"
        );
        for (args, want) in [
            (
                json!({"window": "Untitled - Notepad", "pid": 4, "id": "7"}),
                "no window id \"7\" of pid 4 in the window list, so nothing was sent",
            ),
            (
                json!({"window": "Untitled - Notepad", "pid": 9, "id": "3"}),
                "window id \"3\" belongs to pid 4, not 9, so nothing was sent",
            ),
            (
                json!({"window": "Inbox", "id": "3"}),
                "window id \"3\" is titled \"Untitled - Notepad\", not \"Inbox\", so nothing was sent",
            ),
        ] {
            assert_eq!(focus(args).await.unwrap_err(), want);
        }
        assert!(sent(&calls, "bring_to_front").is_empty());
        focus(json!({"window": "Untitled - Notepad", "pid": 4, "id": "3"}))
            .await
            .unwrap();
        assert_eq!(sent(&calls, "bring_to_front"), [front(4, 3)]);
    }

    #[tokio::test]
    async fn focus_by_id_off_macos_takes_the_one_listed_window_of_that_process_and_title() {
        let apart = || {
            Ok(Stub::of(vec![
                frame("a", "Report - Writer", 4, true, Some("writer")),
                frame("b", "Report - Writer", 8, false, Some("writer")),
            ]))
        };
        for os in [Os::Windows, Os::Linux] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(apart, TwoWindows(calls.clone()), os);
            desk.run(
                "desk_focus",
                json!({"window": "Report - Writer", "pid": 8, "id": "b"}),
            )
            .await
            .unwrap();
            assert_eq!(sent(&calls, "bring_to_front"), [front(8, 2)], "{os:?}");
        }
    }

    #[tokio::test]
    async fn focus_by_id_raises_that_one_of_two_same_titled_windows_of_one_process_on_windows() {
        let opens: [fn() -> Result<TwinDocs, String>; 2] = [
            || Ok(TwinDocs::new(true, true, false)),
            || Ok(TwinDocs::new(true, true, true)),
        ];
        for open in opens {
            for (id, number) in [("w3", 3), ("w1", 1)] {
                let calls = Arc::new(Mutex::new(Vec::new()));
                let driver = Twins(Arc::clone(&calls), 900.0, "Untitled - Notepad", 0.0);
                let desk = Desk::new(open, driver, Os::Windows);
                focus_id(&desk, id).await.unwrap();
                assert_eq!(sent(&calls, "bring_to_front"), [front(4, number)], "{id}");
            }
        }
    }

    #[tokio::test]
    async fn on_linux_close_by_id_closes_the_x_window_of_that_one_of_two_same_titled_windows() {
        let open = || -> Desk<TwinDocs, Twins> {
            let driver = Twins(
                Arc::new(Mutex::new(Vec::new())),
                900.0,
                "Untitled - Notepad",
                0.0,
            );
            Desk::new(|| Ok(TwinDocs::new(false, true, false)), driver, Os::Linux)
        };
        for (id, window) in [("w1", 1), ("w3", 3)] {
            let desk = open();
            desk.run(
                "desk_close",
                json!({"window": "Untitled - Notepad", "pid": 4, "id": id}),
            )
            .await
            .unwrap();
            assert_eq!(
                desk.access
                    .run(CALL_LIMIT, (), |b| Ok(b.closed.clone()))
                    .await
                    .unwrap(),
                [(id.to_owned(), Some(window))]
            );
        }
        let desk = open();
        for (args, want) in [
            (
                json!({"window": "Untitled - Notepad", "pid": 4, "id": "w9"}),
                "no window id \"w9\" of pid 4 in the window list, so nothing was sent",
            ),
            (
                json!({"window": "Untitled - Notepad", "pid": 4}),
                "2 windows match the title \"Untitled - Notepad\", so nothing was sent: pass the window's id from desk windows",
            ),
        ] {
            assert_eq!(desk.run("desk_close", args).await.unwrap_err(), want);
        }
        assert!(
            desk.access
                .run(CALL_LIMIT, (), |b| Ok(b.closed.clone()))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn focus_by_id_on_linux_refuses_a_listed_twin_the_driver_no_longer_lists() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(TwinDocs::new(false, true, false)),
            Overlaid(Arc::clone(&calls)),
            Os::Linux,
        );
        assert_eq!(
            focus_id(&desk, "w3").await.unwrap_err(),
            "window id \"w3\" is not in the driver's window list, so nothing was sent"
        );
        assert!(sent(&calls, "bring_to_front").is_empty());
        focus_id(&desk, "w1").await.unwrap();
        assert_eq!(sent(&calls, "bring_to_front"), [front(4, 1)]);
    }

    #[tokio::test]
    async fn on_linux_a_driver_window_that_only_holds_the_frames_title_takes_no_input() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let driver = Listed(Arc::clone(&calls), &[(7, "Untitled - Notepad 2", 2000.0)]);
        let desk = Desk::new(|| Ok(TwinDocs::new(false, true, false)), driver, Os::Linux);
        let err = focus_id(&desk, "w1").await.unwrap_err();
        assert_eq!(
            err,
            "window id \"w1\" is not in the driver's window list, so nothing was sent"
        );
        let calls = Arc::new(Mutex::new(Vec::new()));
        let driver = Listed(Arc::clone(&calls), &[(7, "Untitled - Notepad 2", 2000.0)]);
        let desk =
            Desk::new(|| Ok(TwinDocs::new(false, true, false)), driver, Os::Linux).background(true);
        let err = desk
            .run("desk_act", json!({"id": "b1", "action": "click"}))
            .await
            .unwrap_err();
        assert_eq!(err, BACKGROUND_TWINS);
        assert!(sent(&calls, "bring_to_front").is_empty() && sent(&calls, "click").is_empty());
    }

    #[tokio::test]
    async fn on_linux_focus_by_id_fits_the_bounds_of_a_lone_window_whose_title_holds_the_frames() {
        let elsewhere: &'static [(i64, &str, f64)] =
            &[(7, "Untitled - Notepad \u{2014} Konsole", 900.0)];
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(LoneDoc),
            Listed(Arc::clone(&calls), elsewhere),
            Os::Linux,
        );
        let err = focus_id(&desk, "w1").await.unwrap_err();
        assert_eq!(
            err,
            "window id \"w1\" is not in the driver's window list, so nothing was sent"
        );
        assert!(sent(&calls, "bring_to_front").is_empty());
        let fitting: &'static [(i64, &str, f64)] =
            &[(7, "Untitled - Notepad \u{2014} Konsole", 0.0)];
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(LoneDoc),
            Listed(Arc::clone(&calls), fitting),
            Os::Linux,
        );
        focus_id(&desk, "w1").await.unwrap();
        assert_eq!(sent(&calls, "bring_to_front"), [front(4, 7)]);
    }

    #[tokio::test]
    async fn on_linux_focus_by_id_takes_a_window_whose_title_holds_the_frames_only_where_its_bounds_fit()
     {
        let apart: &'static [(i64, &str, f64)] = &[
            (5, "Untitled - Notepad \u{2014} Konsole", 0.0),
            (7, "Untitled - Notepad \u{2014} Konsole", 900.0),
        ];
        for (id, raised) in [("w1", 5), ("w3", 7)] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(
                || Ok(TwinDocs::new(false, true, false)),
                Listed(Arc::clone(&calls), apart),
                Os::Linux,
            );
            focus_id(&desk, id).await.unwrap();
            assert_eq!(sent(&calls, "bring_to_front"), [front(4, raised)], "{id}");
        }
        let calls = Arc::new(Mutex::new(Vec::new()));
        let level: &'static [(i64, &str, f64)] = &[
            (5, "Untitled - Notepad \u{2014} Konsole", 0.0),
            (7, "Untitled - Notepad \u{2014} Konsole", 0.0),
        ];
        let desk = Desk::new(
            || Ok(TwinDocs::new(false, false, false)),
            Listed(Arc::clone(&calls), level),
            Os::Linux,
        );
        let err = focus_id(&desk, "w1").await.unwrap_err();
        assert!(err.contains("shares its title and its bounds"), "{err}");
        assert!(sent(&calls, "bring_to_front").is_empty());
    }

    #[tokio::test]
    async fn on_linux_the_frames_own_window_wins_over_one_that_only_holds_its_title() {
        let windows: &[(i64, &str, f64)] = &[
            (7, "Untitled - Notepad 2", 0.0),
            (5, "Untitled - Notepad", 0.0),
        ];
        let one = || {
            Ok(Stub {
                frames: vec![frame("w1", "Untitled - Notepad", 4, true, Some("Notepad"))],
                ..Stub::default()
            })
        };
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(one, Listed(Arc::clone(&calls), windows), Os::Linux);
        focus_id(&desk, "w1").await.unwrap();
        assert_eq!(sent(&calls, "bring_to_front"), [front(4, 5)]);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(
            || Ok(TwinDocs::new(false, true, false)),
            Listed(Arc::clone(&calls), windows),
            Os::Linux,
        )
        .background(true);
        desk.run("desk_act", json!({"id": "b1", "action": "click"}))
            .await
            .unwrap();
        let clicks = sent(&calls, "click");
        assert_eq!(
            (clicks.len(), &clicks[0]["window_id"]),
            (1, &json!(5)),
            "{clicks:?}"
        );
    }

    #[tokio::test]
    async fn focus_by_id_on_linux_tells_same_titled_windows_of_one_process_apart_by_their_bounds() {
        for (id, number) in [("w3", 3), ("w1", 1)] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let driver = Twins(Arc::clone(&calls), 900.0, "Untitled - Notepad", 0.0);
            let desk = Desk::new(|| Ok(TwinDocs::new(false, true, false)), driver, Os::Linux);
            focus_id(&desk, id).await.unwrap();
            assert_eq!(sent(&calls, "bring_to_front"), [front(4, number)], "{id}");
        }
        let calls = Arc::new(Mutex::new(Vec::new()));
        let driver = Twins(Arc::clone(&calls), 0.0, "Untitled - Notepad", 0.0);
        let desk = Desk::new(|| Ok(TwinDocs::new(false, false, false)), driver, Os::Linux);
        let err = focus_id(&desk, "w3").await.unwrap_err();
        assert_eq!(
            err,
            "window id \"w3\" shares its title and its bounds with another window of its process, so the desk cannot tell which of them that id is, and nothing was sent"
        );
        assert!(sent(&calls, "bring_to_front").is_empty());
    }

    #[tokio::test]
    async fn on_linux_input_by_pid_alone_after_focus_by_id_goes_to_the_window_focus_raised() {
        for bg in [false, true] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let driver = Twins(Arc::clone(&calls), 900.0, "Untitled - Notepad", 0.0);
            let desk = Desk::new(|| Ok(TwinDocs::new(false, true, false)), driver, Os::Linux)
                .background(bg);
            let typed = |args: Value| desk.run("desk_type", args);
            let err = typed(json!({"text": "a", "window": "Untitled - Notepad", "pid": 4}))
                .await
                .unwrap_err();
            assert!(err.contains("desk focus and its id"), "{bg}: {err}");
            focus_id(&desk, "w1").await.unwrap();
            typed(json!({"text": "a", "pid": 4})).await.unwrap();
            let raised: Vec<Value> = sent(&calls, "bring_to_front")
                .iter()
                .map(|r| r["window_id"].clone())
                .collect();
            assert!(raised.iter().all(|w| *w == 1), "{bg}: {raised:?}");
            for t in sent(&calls, "type_text") {
                assert!(t["window_id"].is_null() || t["window_id"] == 1, "{bg}: {t}");
            }
        }
    }

    #[tokio::test]
    async fn a_shared_title_refusal_names_focus_by_id_when_the_pid_given_owns_both_windows() {
        let twins = || {
            Ok(Stub::of(vec![
                frame("a", "Untitled - Notepad", 4, true, Some("Notepad")),
                frame("b", "Untitled - Notepad", 4, false, Some("Notepad")),
            ]))
        };
        let start = "2 windows match the title \"Untitled - Notepad\", so nothing was sent: ";
        for bg in [false, true] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let driver = Twins(Arc::clone(&calls), 900.0, "Untitled - Notepad", 0.0);
            let desk = Desk::new(twins, driver, Os::Windows).background(bg);
            let focus = if bg { FOCUS_THEN_PID } else { FOCUS_THEN_FRONT };
            for (pid, ending) in [
                (Some(4), focus),
                (
                    None,
                    "pass a longer title that only one window matches or the pid of its process, or give the window a title of its own",
                ),
            ] {
                for (tool, mut args) in [
                    ("desk_key", json!({"keys": "a"})),
                    ("desk_type", json!({"text": "a"})),
                    ("desk_click", json!({"x": 10.0, "y": 10.0})),
                    (
                        "desk_scroll",
                        json!({"direction": "down", "x": 10.0, "y": 10.0}),
                    ),
                    (
                        "desk_drag",
                        json!({"x": 10.0, "y": 10.0, "to_x": 20.0, "to_y": 20.0}),
                    ),
                ] {
                    args["window"] = "Untitled - Notepad".into();
                    args["pid"] = pid.into();
                    let err = desk.run(tool, args).await.unwrap_err();
                    assert_eq!(err, format!("{start}{ending}"), "{bg} {pid:?} {tool}");
                }
            }
            assert!(
                calls
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|(t, _)| t == "list_windows"),
                "{bg}"
            );
        }
    }

    #[tokio::test]
    async fn input_by_a_title_only_its_app_part_names_is_refused_with_nothing_sent() {
        let open = || {
            Ok(Stub::of(vec![
                frame("w", "Untitled - Notepad", 4, true, Some("Notepad")),
                frame("m", "Inbox", 8, false, Some("Mail")),
            ]))
        };
        let want = "no window titled \"notes.txt - Notepad\", so nothing was sent; \"Untitled - Notepad\" of the same app is in front: name it to send there";
        let stale = "notes.txt - Notepad";
        for os in [Os::Mac, Os::Windows, Os::Linux] {
            for bg in [false, true] {
                let calls = Arc::new(Mutex::new(Vec::new()));
                let desk = Desk::new(open, Behind(Arc::clone(&calls)), os).background(bg);
                for (tool, args) in [
                    ("desk_key", json!({"keys": "a", "window": stale})),
                    ("desk_type", json!({"text": "a", "window": stale})),
                    ("desk_click", json!({"x": 10.0, "y": 10.0, "window": stale})),
                    ("desk_scroll", json!({"direction": "down", "window": stale})),
                    (
                        "desk_scroll",
                        json!({"direction": "down", "x": 10.0, "y": 10.0, "window": stale}),
                    ),
                    (
                        "desk_drag",
                        json!({"x": 10.0, "y": 10.0, "to_x": 20.0, "to_y": 20.0, "window": stale}),
                    ),
                    ("desk_focus", json!({"window": stale})),
                    ("desk_close", json!({"window": stale})),
                ] {
                    let err = desk.run(tool, args).await.unwrap_err();
                    assert_eq!(err, want, "{os:?} {bg} {tool}");
                }
                let mut sent = tools(&calls);
                sent.retain(|t| t != "list_windows");
                assert!(sent.is_empty(), "{os:?} {bg}: {sent:?}");
                assert!(closed(&desk).await.is_empty(), "{os:?} {bg}");
            }
        }
    }

    #[tokio::test]
    async fn a_foreground_element_click_goes_only_where_a_hit_test_finds_the_element() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fake = || {
            let mut f = notepad();
            f.hits.insert((340, 110), "elsewhere".into());
            f.add("elsewhere", None, "button", &["showing"], None);
            Ok(f)
        };
        let desk = Desk::new(fake, Behind(Arc::clone(&calls)), Os::Windows);
        let err = desk
            .run("desk_act", json!({"id": "hidden", "action": "click"}))
            .await
            .unwrap_err();
        assert!(err.contains("nothing was clicked"), "{err}");
        assert!(sent(&calls, "click").is_empty(), "{:?}", order(&calls));
        desk.run("desk_act", json!({"id": "ok", "action": "click"}))
            .await
            .unwrap();
        let clicks = sent(&calls, "click");
        assert_eq!(clicks.len(), 1, "{clicks:?}");
        assert_eq!(
            (&clicks[0]["x"], &clicks[0]["y"]),
            (&json!(140), &json!(110))
        );
        let covered = || {
            let mut f = notepad();
            f.covers = Some(("Calculator".into(), Some(9)));
            Ok(f)
        };
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(covered, Behind(Arc::clone(&calls)), Os::Linux);
        let err = desk
            .run("desk_act", json!({"id": "ok", "action": "click"}))
            .await
            .unwrap_err();
        assert!(err.contains("nothing was clicked"), "{err}");
        assert!(sent(&calls, "click").is_empty(), "{:?}", order(&calls));
    }

    #[tokio::test]
    async fn an_element_click_holds_the_input_turn_until_the_driver_clicks() {
        for call in [json!({"id": "ok"}), json!({"id": "ok", "action": "click"})] {
            let (turn, held) = (Arc::new(OnceLock::new()), Arc::new(Mutex::new(Vec::new())));
            let driver = HeldWhileClicking(Arc::clone(&turn), Arc::clone(&held));
            let desk = Desk::new(|| Ok(notepad()), driver, Os::Windows);
            turn.set(desk.turn()).unwrap();
            let tool = if call["action"].is_null() {
                "desk_press"
            } else {
                "desk_act"
            };
            desk.run(tool, call).await.unwrap();
            assert_eq!(*held.lock().unwrap(), [true], "{tool}");
        }
    }

    #[tokio::test]
    async fn a_press_click_goes_through_the_driver() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), Recorder(calls.clone()), Os::Windows);
        let out = ran(&desk, "desk_press", json!({"id": "ok"})).await;
        assert_eq!(out["how"], "click");
        assert_eq!(
            calls.lock().unwrap().clone(),
            [(
                "click".to_owned(),
                json!({"x": 140, "y": 110, "scope": "desktop"})
            )]
        );
    }

    #[tokio::test]
    async fn a_macos_press_resolves_an_id_of_the_snapshot_that_crossed_the_id_cap() {
        let desk = Desk::new(|| Ok(Capped::full()), Recorder(Arc::default()), Os::Mac);
        let snap = ran(&desk, "desk_snapshot", json!({})).await;
        assert_eq!(snap["nodes"][0]["id"], "ok", "{snap}");
        let out = ran(&desk, "desk_press", json!({"id": "ok"})).await;
        assert_eq!(out, json!({"ok": true, "how": "action"}));
        desk.run("desk_snapshot", json!({})).await.unwrap();
        let held = desk
            .access
            .run(CALL_LIMIT, (), |b| Ok(b.ids.len()))
            .await
            .unwrap();
        assert_eq!(held, 2);
    }

    #[tokio::test]
    async fn a_macos_window_click_without_a_windowserver_connection_goes_to_the_desktop() {
        let clicks = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), NoConnection(clicks.clone()), Os::Mac);
        desk.run("desk_click", json!({"x": 20.0, "y": 30.0}))
            .await
            .unwrap();
        assert_eq!(
            *clicks.lock().unwrap(),
            [json!({"x": 20.0, "y": 30.0, "scope": "desktop"})]
        );
    }

    #[tokio::test]
    async fn a_macos_click_into_a_window_refusing_pointer_input_goes_to_the_desktop() {
        let clicks = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), Sheet(clicks.clone()), Os::Mac);
        desk.run("desk_click", json!({"x": 20.0, "y": 30.0}))
            .await
            .unwrap();
        assert_eq!(
            *clicks.lock().unwrap(),
            [json!({"x": 20.0, "y": 30.0, "scope": "desktop"})]
        );
    }

    #[tokio::test]
    async fn macos_clicks_read_an_unmoved_window_once_and_again_when_the_driver_forgot_it() {
        let driver = Arc::new(Reads::default());
        let desk = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac);
        let click = || desk.run("desk_click", json!({"x": 10.0, "y": 10.0}));
        click().await.unwrap();
        click().await.unwrap();
        *driver.forget.lock().unwrap() = true;
        click().await.unwrap();
        assert_eq!(
            (
                *driver.reads.lock().unwrap(),
                *driver.clicks.lock().unwrap()
            ),
            (2, 4)
        );
    }

    #[tokio::test]
    async fn a_macos_click_takes_the_display_scale_of_the_moment() {
        let driver = Arc::new(Reads::default());
        let desk = Desk::new(|| Ok(notepad()), driver.clone(), Os::Mac);
        let click = || desk.run("desk_click", json!({"x": 500.0, "y": 300.0}));
        click().await.unwrap();
        assert_eq!(*driver.reads.lock().unwrap(), 0);
        *driver.scale.lock().unwrap() = Some(2.0);
        click().await.unwrap();
        assert_eq!(*driver.reads.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn a_macos_click_on_an_open_menu_item_runs_it_instead_of_clicking() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let open = || {
            let mut f = notepad();
            f.add("wrap", Some("file"), "menuitem", &["showing"], None);
            f.hits.insert((300, 200), "wrap".into());
            Ok(f)
        };
        let desk = Desk::new(open, Screen(calls.clone()), Os::Mac);
        desk.run("desk_click", json!({"x": 300.0, "y": 200.0}))
            .await
            .unwrap();
        let acts = desk
            .access
            .run(CALL_LIMIT, (), |b| Ok(b.acts.clone()))
            .await
            .unwrap();
        assert!(acts.iter().any(|(id, _)| id == "wrap"), "{acts:?}");
        assert!(!calls.lock().unwrap().iter().any(|(t, _)| t == "click"));
    }

    #[tokio::test]
    async fn a_macos_click_on_a_menu_item_that_takes_no_action_fails() {
        let open = || {
            let mut f = notepad();
            f.add("dead", Some("file"), "menuitem", &["showing"], None);
            f.hits.insert((300, 200), "dead".into());
            Ok(f)
        };
        let desk = Desk::new(open, Screen(Arc::default()), Os::Mac);
        let out = desk
            .run("desk_click", json!({"x": 300.0, "y": 200.0}))
            .await;
        assert!(out.is_err(), "{out:?}");
    }

    #[tokio::test]
    async fn a_macos_action_that_may_have_taken_effect_is_followed_by_nothing() {
        type Open = fn() -> Result<Fake, String>;
        fn asking(role: &'static str) -> Result<Fake, String> {
            let mut f = notepad();
            f.add(
                "asks",
                Some("w"),
                role,
                &["showing"],
                Some([260, 190, 80, 20]),
            );
            f.hits.insert((300, 200), "asks".into());
            Ok(f)
        }
        let rows: [(Open, &str, Value, Result<Value, String>); 3] = [
            (
                || asking("button"),
                "desk_press",
                json!({"id": "asks"}),
                Ok(json!({"ok": true, "how": "action", "unverified": ACT_UNCONFIRMED})),
            ),
            (
                || asking("button"),
                "desk_act",
                json!({"id": "asks", "action": "action"}),
                Ok(json!({"ok": true, "unverified": ACT_UNCONFIRMED})),
            ),
            (
                || asking("menuitem"),
                "desk_click",
                json!({"x": 300.0, "y": 200.0}),
                Err(ACT_UNCONFIRMED.to_owned()),
            ),
        ];
        for (open, tool, args, want) in rows {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(open, Screen(Arc::clone(&calls)), Os::Mac);
            let out = desk.run(tool, args).await;
            assert_eq!(out.map(|r| serde_json::from_str(&r.text).unwrap()), want);
            let acts = desk
                .access
                .run(CALL_LIMIT, (), |b| Ok(b.acts.clone()))
                .await
                .unwrap();
            assert_eq!(acts, [("asks".to_owned(), Act::Action)], "{tool}");
            assert!(!calls.lock().unwrap().iter().any(|(t, _)| t == "click"));
        }
    }

    #[tokio::test]
    async fn an_app_allowlist_hides_and_refuses_the_windows_of_other_apps() {
        let desk =
            Desk::new(|| Ok(Apps), Screen(Arc::default()), Os::Mac).allow(&["NOTEPAD.EXE".into()]);
        let listed = desk.run("desk_windows", json!({})).await.unwrap().text;
        assert!(
            listed.contains("Notepad") && !listed.contains("Inbox"),
            "{listed}"
        );
        assert!(
            desk.run("desk_snapshot", json!({"window": "Notepad"}))
                .await
                .is_ok()
        );
        assert!(
            desk.run("desk_snapshot", json!({"window": "Inbox"}))
                .await
                .is_err_and(|e| e.ends_with("windows: [\"Untitled - Notepad\"]"))
        );
        assert!(refused(desk.run("desk_press", json!({"id": "8/5"})).await));
        assert!(!refused(desk.run("desk_press", json!({"id": "4/5"})).await));
        assert!(refused(
            desk.run("desk_click", json!({"x": 300.0, "y": 200.0}))
                .await
        ));
        assert!(refused(
            desk.run("desk_launch", json!({"app": "Mail"})).await
        ));
        assert!(
            desk.run("desk_key", json!({"keys": "ctrl+s"}))
                .await
                .is_ok()
        );
        let mail = Desk::new(|| Ok(Apps), Screen(Arc::default()), Os::Mac).allow(&["mail".into()]);
        assert!(refused(
            mail.run("desk_key", json!({"keys": "ctrl+s"})).await
        ));
        assert!(refused(mail.run("desk_type", json!({"text": "x"})).await));
    }

    #[tokio::test]
    async fn an_app_allowlist_refuses_another_app_s_window_or_element_named_by_id() {
        let desk =
            Desk::new(|| Ok(Apps), Screen(Arc::default()), Os::Mac).allow(&["notepad".into()]);
        for (tool, args) in [
            ("desk_read", json!({"id": "8/5"})),
            ("desk_snapshot", json!({"id": "8/1"})),
            ("desk_find", json!({"name": "x", "id": "8/1"})),
            ("desk_close", json!({"id": "8/1", "window": "Inbox"})),
            ("desk_focus", json!({"id": "8/1", "window": "Inbox"})),
        ] {
            assert!(refused(desk.run(tool, args).await), "{tool}");
        }
        assert!(!refused(desk.run("desk_read", json!({"id": "4/5"})).await));
    }

    #[tokio::test]
    async fn an_app_allowlist_gates_every_point_and_element_a_call_reaches() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk =
            Desk::new(|| Ok(Apps), Desktop(calls.clone()), Os::Mac).allow(&["notepad".into()]);
        assert!(refused(desk.run("desk_at", json!({"x": 5, "y": 5})).await));
        assert!(refused(
            desk.run("desk_act", json!({"id": "4/5", "action": "click"}))
                .await
        ));
        assert!(refused(
            desk.run("desk_click", json!({"x": 100.0, "y": 800.0}))
                .await
        ));
        assert!(!calls.lock().unwrap().iter().any(|t| t == "click"));
        let windows =
            Desk::new(|| Ok(Apps), Desktop(calls.clone()), Os::Windows).allow(&["notepad".into()]);
        windows
            .run("desk_click", json!({"x": 100.0, "y": 800.0}))
            .await
            .unwrap();
        assert!(refused(
            windows
                .run("desk_click", json!({"x": 50.0, "y": 950.0}))
                .await
        ));
        assert!(refused(
            windows
                .run("desk_click", json!({"x": 50.0, "y": 600.0}))
                .await
        ));
        assert!(calls.lock().unwrap().iter().any(|t| t == "click"));
        let missed = desk
            .run("desk_snapshot", json!({"window": "Nope"}))
            .await
            .unwrap_err();
        assert!(
            missed.contains("Untitled - Notepad") && !missed.contains("Inbox"),
            "{missed}"
        );
    }

    #[tokio::test]
    async fn an_app_allowlist_admits_a_localized_window_by_its_bundle_on_every_path() {
        let mac = Desk::new(|| Ok(Localized), Desktop(Arc::default()), Os::Mac)
            .allow(&["notepad".into()]);
        mac.run("desk_snapshot", json!({})).await.unwrap();
        let past = mac
            .run("desk_shot", json!({"window": "Untitled - Notepad"}))
            .await
            .unwrap_err();
        assert_eq!(past, "the driver returned no screenshot of the window");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let windows = Desk::new(|| Ok(Localized), Desktop(calls.clone()), Os::Windows)
            .allow(&["notepad".into()]);
        windows
            .run("desk_click", json!({"x": 100.0, "y": 800.0}))
            .await
            .unwrap();
        assert!(calls.lock().unwrap().iter().any(|t| t == "click"));
        let shot = pixels(&windows.run("desk_shot", json!({})).await.unwrap());
        assert_eq!(
            (shot[2], shot[7], shot[97], shot[90]),
            ([255; 3], [0; 3], [255; 3], [0; 3])
        );
    }

    #[tokio::test]
    async fn an_app_allowlist_masks_shots_outside_its_windows_and_costs_nothing_without_one() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let open = Desk::new(|| Ok(Apps), Desktop(calls.clone()), Os::Windows);
        let all = pixels(&open.run("desk_shot", json!({})).await.unwrap());
        assert!(all.iter().all(|p| *p == [255; 3]));
        assert_eq!(*calls.lock().unwrap(), ["get_desktop_state"]);
        let masked =
            Desk::new(|| Ok(Apps), Desktop(Arc::default()), Os::Windows).allow(&["notepad".into()]);
        let shot = pixels(&masked.run("desk_shot", json!({})).await.unwrap());
        assert_eq!(
            (shot[2], shot[7], shot[97], shot[90]),
            ([255; 3], [0; 3], [255; 3], [0; 3])
        );
        let crop = masked
            .run(
                "desk_shot",
                json!({"x": 600.0, "y": 0.0, "w": 400.0, "h": 400.0}),
            )
            .await
            .unwrap();
        assert!(pixels(&crop).iter().all(|p| *p == [0; 3]));
    }

    #[tokio::test]
    async fn a_masked_shot_stacks_the_floating_windows_over_the_normal_ones_in_their_own_order() {
        let desk =
            Desk::new(|| Ok(Layered), Desktop(Arc::default()), Os::Mac).allow(&["notepad".into()]);
        let shot = pixels(&desk.run("desk_shot", json!({})).await.unwrap());
        let row = |y: usize| -> Vec<bool> {
            shot[y * 10..][..10]
                .iter()
                .map(|p| *p == [255; 3])
                .collect()
        };
        let (on, off) = (true, false);
        assert_eq!(
            [row(0), row(1), row(5)],
            [
                [off, on, on, on, off, on, off, off, off, off],
                [off, off, off, on, on, off, off, off, off, off],
                [off, off, on, on, on, on, on, on, on, on],
            ]
        );
    }

    #[tokio::test]
    async fn a_masked_shot_is_taken_again_when_a_floating_window_opens_moves_or_closes_meanwhile() {
        let at = |x: f64| vec![floating(8, 0, [x, 500.0, 200.0, 100.0])];
        let cases = [
            ([vec![], at(0.0)], [false, false, true]),
            ([at(0.0), at(100.0)], [true, false, false]),
            ([at(0.0), vec![]], [true, true, true]),
        ];
        for ([before, after], white) in cases {
            *lock(&FLOATING) = [before, after.clone(), after.clone(), after].into();
            let calls = Arc::new(Mutex::new(Vec::new()));
            let masked = Desk::new(|| Ok(Scripted), Desktop(calls.clone()), Os::Mac)
                .allow(&["notepad".into()]);
            let shot = pixels(&masked.run("desk_shot", json!({})).await.unwrap());
            assert_eq!([50, 51, 52].map(|i| shot[i] == [255; 3]), white);
            let count = |tool: &str| calls.lock().unwrap().iter().filter(|t| *t == tool).count();
            assert_eq!((count("get_desktop_state"), count("list_windows")), (2, 4));
            assert!(lock(&FLOATING).is_empty());
        }
        *lock(&FLOATING) = [at(0.0)].into();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let open = Desk::new(|| Ok(Scripted), Desktop(calls.clone()), Os::Mac);
        open.run("desk_shot", json!({})).await.unwrap();
        assert_eq!(*calls.lock().unwrap(), ["get_desktop_state"]);
        assert_eq!(lock(&FLOATING).len(), 1);
    }

    #[tokio::test]
    async fn an_allowlisted_shot_from_the_native_grab_paints_the_windows_outside_it_black() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let grabbed = || {
            Ok(Stub {
                frames: Apps.frames()?,
                captured: Some(Capture {
                    rect: [495, 0, 10, 10],
                    rgb: vec![255; 300],
                }),
                ..Stub::default()
            })
        };
        let desk = Desk::new(grabbed, Desktop(calls.clone()), Os::Linux).allow(&["notepad".into()]);
        let part = json!({"x": 495.0, "y": 0.0, "w": 10.0, "h": 10.0});
        let shot = pixels(&desk.run("desk_shot", part).await.unwrap());
        assert_eq!(
            (shot[4], shot[5], shot[94], shot[95]),
            ([255; 3], [0; 3], [255; 3], [0; 3])
        );
        let sent = calls.lock().unwrap();
        assert!(!sent.iter().any(|t| t == "get_desktop_state"), "{sent:?}");
    }

    #[tokio::test]
    async fn a_linux_mask_grows_each_left_out_window_by_its_own_frame_extents() {
        let shot = |os: Os| async move {
            let desk = Desk::new(|| Ok(Decorated::default()), Desktop(Arc::default()), os)
                .allow(&["notepad".into()]);
            let px = pixels(&desk.run("desk_shot", json!({})).await.unwrap());
            let asked = desk
                .access
                .run(CALL_LIMIT, (), |b| Ok(b.0.clone()))
                .await
                .unwrap();
            (
                [px[4], px[5 * 10 + 4], px[3], px[6 * 10 + 5], px[5 * 10 + 9]],
                asked,
            )
        };
        assert_eq!(
            shot(Os::Linux).await,
            (
                [[0; 3], [0; 3], [255; 3], [255; 3], [0; 3]],
                vec![vec![2, 4]]
            )
        );
        assert_eq!(
            shot(Os::Windows).await,
            (
                [[255; 3], [255; 3], [255; 3], [255; 3], [255; 3]],
                Vec::new()
            )
        );
    }

    #[tokio::test]
    async fn an_allowlist_swaps_a_window_shot_the_driver_took_from_the_screen_for_the_masked_screen()
     {
        let at = |allow: &[String], args: Value, xs: [f64; 3], composited: bool| {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let driver = Titled(Desktop(calls.clone()), xs, AtomicUsize::new(0), composited);
            let desk = Desk::new(|| Ok(Apps), driver, Os::Linux).allow(allow);
            async move {
                let out = desk.run("desk_shot", args).await;
                let calls = calls.lock().unwrap();
                let grabs = calls.iter().filter(|t| *t == "get_desktop_state").count();
                (out, grabs)
            }
        };
        let listed = ["notepad".to_owned()];
        let whole = json!({"window": "Untitled - Notepad"});
        let (out, grabs) = at(&listed, whole.clone(), [100.0; 3], true).await;
        let out = out.unwrap();
        let px = pixels(&out);
        assert_eq!(
            (px[0], px[4], px[3 * 8 + 7], px[4 * 8 + 4], px[63]),
            ([255; 3], [0; 3], [0; 3], [255; 3], [255; 3])
        );
        assert_eq!(
            serde_json::from_str::<Value>(&out.text).unwrap(),
            json!({"ok": true, "width": 8, "height": 8, "origin": [0, 0], "window_id": 1, "title": "Untitled - Notepad"})
        );
        assert_eq!(grabs, 1);
        let part =
            json!({"window": "Untitled - Notepad", "x": 400.0, "y": 0.0, "w": 400.0, "h": 400.0});
        let (out, _) = at(&listed, part, [100.0; 3], true).await;
        let out = out.unwrap();
        assert!(pixels(&out).iter().all(|p| *p == [0; 3]));
        assert!(out.text.contains(r#""origin":[400,0]"#), "{}", out.text);
        let beside = json!({"window": "Untitled - Notepad", "x": -20.0, "w": 10.0});
        let (off, _) = at(&listed, beside, [100.0; 3], true).await;
        assert_eq!(off.unwrap_err(), "the rectangle is off the window");
        let (moved, _) = at(&listed, whole.clone(), [100.0, 150.0, 100.0], true).await;
        assert_eq!(moved.unwrap_err(), WINDOW_NOT_SHOWN);
        let (cut, _) = at(&listed, whole.clone(), [-100.0, -100.0, 100.0], true).await;
        assert_eq!(cut.unwrap_err(), WINDOW_OFF_SCREEN);
        let shown =
            json!({"window": "Untitled - Notepad", "x": 100.0, "y": 0.0, "w": 400.0, "h": 400.0});
        let (out, _) = at(&listed, shown, [-100.0, -100.0, 100.0], true).await;
        assert!(out.unwrap().text.contains(r#""origin":[100,0]"#));
        let low =
            json!({"window": "Untitled - Notepad", "x": 100.0, "y": 100.0, "w": 400.0, "h": 400.0});
        let (out, _) = at(&listed, low, [100.0; 3], true).await;
        assert!(out.unwrap().text.contains(r#""origin":[100,100]"#));
        let (above, _) = at(&listed, whole.clone(), [100.0, 100.0, -100.0], true).await;
        assert_eq!(above.unwrap_err(), WINDOW_OFF_SCREEN);
        for xs in [[2000.0, 2000.0, 0.0], [100.0, 100.0, 2000.0]] {
            let (past, _) = at(&listed, whole.clone(), xs, true).await;
            assert_eq!(past.unwrap_err(), WINDOW_OFF_SCREEN, "{xs:?}");
        }
        for (allow, composited) in [(&listed[..], false), (&[], true)] {
            let (out, grabs) = at(allow, whole.clone(), [100.0; 3], composited).await;
            let out = out.unwrap();
            assert!(pixels(&out).iter().all(|p| *p == [255; 3]), "{composited}");
            assert!(out.text.contains(r#""width":10"#), "{}", out.text);
            assert_eq!(grabs, 0, "{composited}");
            assert_eq!(out.text.contains(SCREEN_COPY), composited, "{}", out.text);
        }
    }

    #[tokio::test]
    async fn a_shot_tells_the_backend_whether_the_driver_may_show_its_overlay() {
        for shown in [true, false] {
            let desk = Desk::new(|| Ok(Stub::default()), Desktop(Arc::default()), Os::Linux)
                .overlay(shown);
            desk.run("desk_shot", json!({})).await.unwrap();
            let seen = desk
                .access
                .run(CALL_LIMIT, (), |b| Ok(b.overlays.clone()))
                .await
                .unwrap();
            assert_eq!(seen, [shown]);
        }
    }

    #[tokio::test]
    async fn a_linux_shot_from_the_driver_answers_the_image_and_writes_no_file() {
        let desk = Desk::new(|| Ok(Apps), Desktop(Arc::default()), Os::Linux);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot.png");
        let shot = desk
            .run("desk_shot", json!({"path": path.to_string_lossy()}))
            .await
            .unwrap();
        let text: Value = serde_json::from_str(&shot.text).unwrap();
        assert_eq!(text, json!({"ok": true, "width": 10, "height": 10}));
        assert!(shot.image_b64.is_some());
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn a_drag_in_a_window_reads_the_screen_scale_once() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), Sized(calls.clone()), Os::Mac);
        let drag = json!({"window": "Untitled - Notepad", "x": 10.0, "y": 10.0, "to_x": 50.0, "to_y": 20.0});
        desk.run("desk_drag", drag).await.unwrap();
        let calls = calls.lock().unwrap();
        let sizes = calls
            .iter()
            .filter(|(t, _)| t == "get_desktop_state")
            .count();
        assert_eq!(sizes, 1, "{calls:?}");
        assert!(calls.iter().any(|(t, _)| t == "drag"), "{calls:?}");
    }

    #[tokio::test]
    async fn a_macos_click_targets_the_top_window_under_the_point_in_its_pixels() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(notepad()), Screen(calls.clone()), Os::Mac);
        desk.run("desk_click", json!({"x": 300.0, "y": 200.0}))
            .await
            .unwrap();
        desk.run("desk_click", json!({"x": 260.0, "y": 300.0, "count": 2}))
            .await
            .unwrap();
        desk.run("desk_click", json!({"x": 5000.0, "y": 5000.0}))
            .await
            .unwrap();
        let sent: Vec<(String, Value)> = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t == "click" || t == "get_window_state" || t == "bring_to_front")
            .cloned()
            .collect();
        let window = |pid: u32, id: u32| json!({"session": WINDOW_SESSION, "pid": pid, "window_id": id, "include_accessibility_tree": false});
        assert_eq!(
            sent,
            [
                ("bring_to_front".to_owned(), front(8, 41)),
                ("get_window_state".to_owned(), window(8, 41)),
                (
                    "click".to_owned(),
                    json!({"x": 20.0, "y": 80.0, "session": WINDOW_SESSION, "pid": 8, "window_id": 41, "delivery_mode": "foreground", "post_action_wait": "none"})
                ),
                ("bring_to_front".to_owned(), front(7, 40)),
                ("get_window_state".to_owned(), window(7, 40)),
                (
                    "click".to_owned(),
                    json!({"x": 45.0, "y": 150.0, "count": 2, "session": WINDOW_SESSION, "pid": 7, "window_id": 40, "delivery_mode": "foreground", "post_action_wait": "none"})
                ),
                (
                    "click".to_owned(),
                    json!({"x": 5000.0, "y": 5000.0, "scope": "desktop"})
                ),
            ]
        );
        let sizes = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t == "get_desktop_state")
            .count();
        assert_eq!(sizes, 3);
    }

    #[tokio::test]
    async fn a_macos_foreground_click_under_another_apps_window_goes_in_the_background_and_says_so()
    {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fake = || {
            let mut f = notepad();
            f.top = Some(9);
            Ok(f)
        };
        let desk = Desk::new(fake, Screen(calls.clone()), Os::Mac);
        let text = ran(&desk, "desk_click", json!({"x": 300.0, "y": 200.0})).await;
        assert_eq!(
            text["unverified"].as_str(),
            Some(format!("Panel {COVERED}").as_str()),
            "{text}"
        );
        let click = sent(&calls, "click");
        assert_eq!(click[0]["delivery_mode"], "background", "{click:?}");
        assert_eq!(sent(&calls, "bring_to_front").len(), 1);
    }

    #[tokio::test]
    async fn a_macos_foreground_click_where_the_hit_test_fails_goes_in_the_background_and_says_so()
    {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fake = || {
            let mut f = notepad();
            f.blind = true;
            Ok(f)
        };
        let desk = Desk::new(fake, Screen(calls.clone()), Os::Mac);
        let text = ran(&desk, "desk_click", json!({"x": 300.0, "y": 200.0})).await;
        assert_eq!(text["unverified"].as_str(), Some(COVER_UNKNOWN), "{text}");
        let click = sent(&calls, "click");
        assert_eq!(click[0]["delivery_mode"], "background", "{click:?}");
    }

    #[tokio::test]
    async fn a_macos_foreground_click_where_the_hit_test_fails_follows_the_window_list() {
        fn listing(top: u32) -> Result<Fake, String> {
            let mut f = notepad();
            f.blind = true;
            f.listed = Some(top);
            Ok(f)
        }
        async fn click(fake: fn() -> Result<Fake, String>) -> (Value, Value) {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let desk = Desk::new(fake, Screen(calls.clone()), Os::Mac);
            let text = ran(&desk, "desk_click", json!({"x": 300.0, "y": 200.0})).await;
            (text, sent(&calls, "click")[0].clone())
        }
        let (text, sent_click) = click(|| listing(8)).await;
        assert!(text.get("unverified").is_none(), "{text}");
        assert_eq!(sent_click["delivery_mode"], "foreground", "{sent_click}");
        let (text, sent_click) = click(|| listing(9)).await;
        assert_eq!(
            text["unverified"].as_str(),
            Some(format!("Panel {COVERED}").as_str()),
            "{text}"
        );
        assert_eq!(sent_click["delivery_mode"], "background", "{sent_click}");
    }

    #[tokio::test]
    async fn a_window_names_its_app_when_the_backend_knows_it() {
        let desk = Desk::new(|| Ok(notepad()), Screen(Arc::default()), Os::Mac);
        assert_eq!(
            ran(&desk, "desk_windows", json!({})).await,
            json!([{"id": "w", "title": "Untitled - Notepad", "role": "window", "pid": 4, "active": true, "app": "Notepad"}])
        );
    }

    #[tokio::test]
    async fn a_wait_returns_the_new_window_list_once_a_window_opens() {
        let desk = slow_desk(|| Ok(Stub::opens(3, false, 0)));
        let (out, _) = wait_on(&desk, 2000).await;
        assert_eq!(out["changed"], true);
        assert_eq!(out["windows"][0]["title"], "Save");
        assert_eq!(lists(&desk).await, 3);
    }

    #[tokio::test]
    async fn a_wait_without_a_change_returns_the_same_list_at_its_timeout() {
        let desk = slow_desk(|| Ok(Stub::opens(usize::MAX, false, 0)));
        let (out, took) = wait_on(&desk, 150).await;
        assert_eq!(out["changed"], false);
        assert_eq!(out["windows"][0]["title"], "Untitled");
        assert!(took >= Duration::from_millis(150), "{took:?}");
    }

    #[tokio::test]
    async fn slow_window_lists_count_against_a_waits_timeout() {
        let desk = clocked(slow_desk(|| Ok(Stub::opens(usize::MAX, false, 200)))).await;
        let (out, took) = wait_on(&desk, 300).await;
        assert_eq!(out["changed"], false);
        assert!(took >= Duration::from_millis(300), "{took:?}");
        let read = lists(&desk).await;
        assert!((2..=3).contains(&read), "{read}");
    }

    #[tokio::test]
    async fn a_read_with_web_adds_the_page_address_and_dom_id_and_a_plain_read_does_not() {
        let desk = Desk::new(|| Ok(Page), Slow(Arc::default()), Os::Mac);
        let read = |args: Value| ran(&desk, "desk_read", args);
        let web = read(json!({"id": "form", "web": true})).await;
        assert_eq!(
            (&web["url"], &web["dom_id"]),
            (&json!("https://shop.test/form"), &json!("pay"))
        );
        let plain = read(json!({"id": "form"})).await;
        assert!(
            plain.get("url").is_none() && plain.get("dom_id").is_none(),
            "{plain}"
        );
    }

    #[tokio::test]
    async fn a_launch_the_driver_refuses_by_name_retries_once_by_the_running_apps_bundle() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Page), Launches(sent.clone()), Os::Mac);
        let args = json!({"app": "Chrome", "args": ["https://shop.test/form"]});
        desk.run("desk_launch", args).await.unwrap();
        desk.run("desk_launch", json!({"app": "TextEdit"}))
            .await
            .unwrap();
        let names: Vec<Value> = sent
            .lock()
            .unwrap()
            .iter()
            .map(|a| a["name"].clone())
            .collect();
        assert_eq!(
            names,
            [json!("Chrome"), json!("Google Chrome"), json!("TextEdit")]
        );
        assert_eq!(
            sent.lock().unwrap()[1]["urls"],
            json!(["https://shop.test/form"])
        );
        for (n, url) in [
            "https://closed.test",
            "https://cut.test",
            "https://failed.test",
        ]
        .iter()
        .enumerate()
        {
            let args = json!({"app": "Chrome", "args": [url]});
            desk.run("desk_launch", args).await.unwrap_err();
            assert_eq!(sent.lock().unwrap().len(), 4 + n, "{url}");
        }
        let args = json!({"app": "Chrome", "args": ["https://several.test"]});
        desk.run("desk_launch", args).await.unwrap();
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 8);
        assert_eq!(sent[7]["name"], "Google Chrome");
    }

    #[tokio::test]
    async fn a_page_tree_stays_on_while_anyone_holds_it_and_goes_off_with_the_last_hold() {
        let desk = Desk::new(|| Ok(Page), Slow(Arc::default()), Os::Mac)
            .allow(&["Google Chrome".to_owned()]);
        let switch = |pid: u32, on: bool, holder: &str| {
            desk.run("desk_web", json!({"pid": pid, "on": on, "holder": holder}))
        };
        let lit = || PAGE_LIT.load(Ordering::SeqCst);
        let off = r#"{"ok":true,"was":false}"#;
        assert_eq!(switch(7, true, "run-1").await.unwrap().text, off);
        assert_eq!(switch(7, true, "record").await.unwrap().text, off);
        assert!(lit());
        assert_eq!(switch(7, false, "run-1").await.unwrap().text, off);
        assert!(lit(), "the recording still holds it");
        desk.release("record");
        for _ in 0..50 {
            if !lit() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!lit());
        let refused = switch(9, true, "run-2").await.unwrap_err();
        assert!(refused.contains("1Password"), "{refused}");
        assert!(!lit());
        let (go, held) = std::sync::mpsc::channel::<()>();
        desk.access.post(move |_| {
            let _ = held.recv();
        });
        let first = switch(7, true, "run-3");
        let second = switch(7, true, "run-4");
        tokio::pin!(first, second);
        for pending in [&mut first, &mut second] {
            assert!(tokio::time::timeout(Duration::ZERO, pending).await.is_err());
        }
        go.send(()).unwrap();
        let on = r#"{"ok":true,"was":true}"#;
        assert_eq!(second.await.unwrap().text, on);
        assert_eq!(first.await.unwrap().text, off);
        switch(7, false, "run-4").await.unwrap();
        switch(7, false, "run-3").await.unwrap();
        assert!(
            !lit(),
            "two first holders turned the tree on, so the last one off turns it off"
        );
    }

    #[tokio::test]
    async fn a_read_that_ends_past_the_deadline_ends_the_wait() {
        let desk = clocked(slow_desk(|| Ok(Stub::opens(usize::MAX, false, 300)))).await;
        let (out, _) = wait_on(&desk, 150).await;
        assert_eq!(out["changed"], false);
        assert_eq!(lists(&desk).await, 2);
    }

    #[tokio::test]
    async fn a_zero_timeout_wait_reads_the_list_once() {
        let desk = slow_desk(|| Ok(Stub::opens(usize::MAX, false, 0)));
        let (out, _) = wait_on(&desk, 0).await;
        assert_eq!(out["changed"], false);
        assert_eq!(lists(&desk).await, 2);
    }

    #[tokio::test]
    async fn a_wait_ended_early_frees_the_desk_at_once() {
        let desk = Arc::new(slow_desk(|| Ok(Stub::opens(usize::MAX, true, 0))));
        let wait = tokio::spawn({
            let desk = desk.clone();
            async move { wait_on(&desk, 5000).await }
        });
        let started = Instant::now();
        hint_read(&desk).await;
        wait.abort();
        desk.run("desk_windows", json!({})).await.unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_hint_change_right_after_a_slow_list_reads_the_list_at_once() {
        let desk = clocked(slow_desk(|| Ok(Stub::opens(12, true, 150)))).await;
        let (out, _) = wait_on(&desk, 2000).await;
        assert_eq!(out["changed"], true);
        let seen = desk
            .access
            .run(CALL_LIMIT, (), |b| {
                Ok(b.opens.as_ref().and_then(|o| o.seen))
            })
            .await
            .unwrap();
        assert_eq!(seen, Some(12));
    }

    #[tokio::test]
    async fn a_wait_lists_and_compares_only_the_windows_the_allowlist_admits() {
        let desk =
            Desk::new(|| Ok(Apps), Screen(Arc::default()), Os::Mac).allow(&["notepad.exe".into()]);
        let mut since = ran(&desk, "desk_windows", json!({})).await;
        since.as_array_mut().unwrap().push(json!({"id": "8/1", "title": "Inbox", "role": "window", "pid": 8, "active": false, "app": "Mail"}));
        let out = ran(
            &desk,
            "desk_wait",
            json!({"since": since, "timeout_ms": 50}),
        )
        .await;
        assert_eq!(out["changed"], false);
        assert!(!out.to_string().contains("Inbox"), "{out}");
    }

    #[tokio::test]
    async fn a_wait_keeps_a_localized_window_the_allowlist_admits_by_its_bundle() {
        let desk =
            Desk::new(|| Ok(Localized), Screen(Arc::default()), Os::Mac).allow(&["notepad".into()]);
        let since = ran(&desk, "desk_windows", json!({})).await;
        assert_eq!(since[0]["bundle"], "Notepad", "{since}");
        let out = ran(
            &desk,
            "desk_wait",
            json!({"since": since, "timeout_ms": 50}),
        )
        .await;
        assert_eq!(out["changed"], false, "{out}");
    }

    #[tokio::test]
    async fn a_steady_hint_spares_full_window_lists() {
        let desk = slow_desk(|| Ok(Stub::opens(usize::MAX, true, 0)));
        let (out, _) = wait_on(&desk, 350).await;
        assert_eq!(out["changed"], false);
        assert!(lists(&desk).await <= 5);
        assert_eq!(hints_ended(&desk).await, 1);
    }

    #[tokio::test]
    async fn a_hint_change_reads_the_window_list_at_once() {
        let desk = slow_desk(|| Ok(Stub::opens(2, true, 0)));
        let (out, _) = wait_on(&desk, 2000).await;
        assert_eq!(out["changed"], true);
        assert_eq!(lists(&desk).await, 2);
        let seen = desk
            .access
            .run(CALL_LIMIT, (), |b| {
                Ok(b.opens.as_ref().and_then(|o| o.seen))
            })
            .await
            .unwrap();
        assert_eq!(seen, Some(2));
        assert_eq!(hints_ended(&desk).await, 1);
    }

    #[tokio::test]
    async fn a_dropped_wait_ends_the_backend_hint() {
        let desk = Arc::new(slow_desk(|| Ok(Stub::opens(usize::MAX, true, 0))));
        let wait = tokio::spawn({
            let desk = desk.clone();
            async move { wait_on(&desk, 5000).await }
        });
        hint_read(&desk).await;
        assert_eq!(hints_ended(&desk).await, 0);
        wait.abort();
        assert!(wait.await.unwrap_err().is_cancelled());
        assert_eq!(hints_ended(&desk).await, 1);
    }

    #[tokio::test]
    async fn a_checked_window_the_driver_titles_differently_falls_back_to_its_apps_topmost_window()
    {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk =
            Desk::new(|| Ok(Apps), Renamed(calls.clone()), Os::Windows).allow(&["notepad".into()]);
        desk.run("desk_scroll", json!({"direction": "down"}))
            .await
            .unwrap();
        assert_eq!(
            calls.lock().unwrap().last().cloned().unwrap(),
            (
                "scroll".to_owned(),
                json!({"direction": "down", "amount": 3, "x": 200.0, "y": 450.0, "scope": "desktop"})
            )
        );
    }

    #[tokio::test]
    async fn a_macos_desktop_scroll_reads_the_desktop_once_for_its_session() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let driver = Unread(Behind(Arc::clone(&calls)), AtomicBool::new(false));
        let desk = Desk::new(|| Ok(Apps), driver, Os::Mac);
        for _ in 0..2 {
            desk.run(
                "desk_scroll",
                json!({"direction": "down", "x": 300.0, "y": 250.0}),
            )
            .await
            .unwrap();
        }
        let calls = calls.lock().unwrap();
        let order: Vec<&str> = calls
            .iter()
            .filter(|(_, a)| a["metadata_only"].is_null())
            .map(|(t, _)| t.as_str())
            .filter(|t| ["scroll", "get_desktop_state"].contains(t))
            .collect();
        assert_eq!(order, ["scroll", "get_desktop_state", "scroll", "scroll"]);
    }

    #[tokio::test]
    async fn a_pointless_windows_scroll_refuses_a_front_window_another_window_covers() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), Covered(calls.clone()), Os::Windows)
            .allow(&["notepad".into(), "mail".into()]);
        let err = desk
            .run("desk_scroll", json!({"direction": "down"}))
            .await
            .unwrap_err();
        assert!(err.contains("covers the front window's center"), "{err}");
        {
            let calls = calls.lock().unwrap();
            assert!(!calls.iter().any(|(t, _)| t == "scroll"));
            assert_eq!(calls.iter().filter(|(t, _)| t == "list_windows").count(), 1);
        }
        let linux = Desk::new(|| Ok(Apps), Covered(calls.clone()), Os::Linux)
            .allow(&["notepad".into(), "mail".into()]);
        for named in [
            json!({"direction": "down", "window": "Untitled"}),
            json!({"direction": "down", "window": "Untitled", "pid": 4}),
        ] {
            let raised = sent(&calls, "bring_to_front").len();
            let err = linux.run("desk_scroll", named).await.unwrap_err();
            assert!(err.contains("still covers the point"), "{err}");
            assert!(sent(&calls, "bring_to_front").len() > raised);
        }
        assert!(sent(&calls, "scroll").is_empty());
    }

    #[tokio::test]
    async fn a_scroll_wheels_at_its_point_or_at_the_front_window_and_a_drag_spans_two_points() {
        let no_tree = || Err::<Fake, _>("no accessibility".to_owned());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(no_tree, Wheel(calls.clone()), Os::Windows);
        let last = || calls.lock().unwrap().last().cloned().unwrap();
        desk.run(
            "desk_scroll",
            json!({"direction": "down", "x": 10.0, "y": 20.0}),
        )
        .await
        .unwrap();
        assert_eq!(
            last(),
            (
                "scroll".to_owned(),
                json!({"direction": "down", "amount": 3, "x": 10.0, "y": 20.0, "scope": "desktop"})
            )
        );
        desk.run("desk_scroll", json!({"direction": "up", "amount": 5}))
            .await
            .unwrap();
        assert_eq!(
            last(),
            (
                "scroll".to_owned(),
                json!({"direction": "up", "amount": 5, "x": 200.0, "y": 450.0, "scope": "desktop"})
            )
        );
        for (window, at, key) in [
            ("Inbox", (650.0, 150.0), (8, 2)),
            ("Untitled", (200.0, 150.0), (4, 1)),
        ] {
            let began = Instant::now();
            desk.run("desk_scroll", json!({"direction": "up", "window": window}))
                .await
                .unwrap();
            assert_eq!(began.elapsed() >= WHEEL_SETTLE, key.0 == 8, "{window}");
            assert_eq!(
                sent(&calls, "bring_to_front").last(),
                Some(&json!({"pid": key.0, "window_id": key.1})),
                "{window}"
            );
            assert_eq!(
                last(),
                (
                    "scroll".to_owned(),
                    json!({"direction": "up", "amount": 3, "x": at.0, "y": at.1, "scope": "desktop"})
                ),
                "{window}"
            );
        }
        Desk::new(no_tree, Wheel(calls.clone()), Os::Mac)
            .run("desk_scroll", json!({"direction": "up", "amount": 5}))
            .await
            .unwrap();
        assert_eq!(
            last(),
            (
                "scroll".to_owned(),
                json!({"direction": "up", "amount": 5, "pid": 4, "window_id": 3, "session": WINDOW_SESSION, "post_action_wait": "none"})
            )
        );
        Desk::new(no_tree, Wheel(calls.clone()), Os::Mac)
            .run("desk_scroll", json!({"direction": "up", "window": "Inbox"}))
            .await
            .unwrap();
        assert_eq!(
            last(),
            (
                "scroll".to_owned(),
                json!({"direction": "up", "amount": 3, "pid": 8, "window_id": 2, "session": WINDOW_SESSION, "post_action_wait": "none"})
            )
        );
        assert_eq!(sent(&calls, "bring_to_front").last(), Some(&front(8, 2)));
        let folded = Arc::new(Mutex::new(Vec::new()));
        let err = Desk::new(no_tree, Folded(folded.clone()), Os::Mac)
            .run(
                "desk_scroll",
                json!({"direction": "up", "window": "Folded"}),
            )
            .await
            .unwrap_err();
        assert!(err.contains("is not on screen"), "{err}");
        let err = Desk::new(no_tree, Folded(folded.clone()), Os::Linux)
            .run(
                "desk_scroll",
                json!({"direction": "up", "window": "Folded", "pid": 8}),
            )
            .await
            .unwrap_err();
        assert_eq!(
            err,
            "\"Folded\" is still not on screen after it was brought to the front, so nothing was sent"
        );
        assert!(sent(&folded, "scroll").is_empty());
        let allowed =
            Desk::new(|| Ok(Apps), Wheel(calls.clone()), Os::Windows).allow(&["notepad".into()]);
        allowed
            .run("desk_scroll", json!({"direction": "down"}))
            .await
            .unwrap();
        assert_eq!(
            last(),
            (
                "scroll".to_owned(),
                json!({"direction": "down", "amount": 3, "x": 200.0, "y": 150.0, "scope": "desktop"})
            )
        );
        let half = desk
            .run("desk_scroll", json!({"direction": "up", "x": 1.0}))
            .await
            .unwrap_err();
        assert!(half.contains("both x and y"), "{half}");
        desk.run(
            "desk_drag",
            json!({"x": 1.0, "y": 2.0, "to_x": 300.0, "to_y": 400.0}),
        )
        .await
        .unwrap();
        assert_eq!(
            last(),
            (
                "drag".to_owned(),
                json!({"from_x": 1.0, "from_y": 2.0, "to_x": 300.0, "to_y": 400.0, "scope": "desktop"})
            )
        );
    }

    #[tokio::test]
    async fn an_app_allowlist_gates_both_ends_of_a_drag_and_the_point_of_a_scroll() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk =
            Desk::new(|| Ok(Apps), Desktop(calls.clone()), Os::Windows).allow(&["notepad".into()]);
        let drag = |to: (f64, f64)| json!({"x": 100.0, "y": 800.0, "to_x": to.0, "to_y": to.1});
        assert!(refused(desk.run("desk_drag", drag((50.0, 950.0))).await));
        assert!(refused(desk.run("desk_drag", drag((50.0, 600.0))).await));
        assert!(refused(
            desk.run(
                "desk_scroll",
                json!({"direction": "down", "x": 50.0, "y": 950.0})
            )
            .await
        ));
        assert!(
            !calls
                .lock()
                .unwrap()
                .iter()
                .any(|t| t == "drag" || t == "scroll")
        );
        let mail =
            Desk::new(|| Ok(Apps), Desktop(calls.clone()), Os::Windows).allow(&["mail".into()]);
        assert!(refused(
            mail.run("desk_scroll", json!({"direction": "down"})).await
        ));
        desk.run("desk_drag", drag((200.0, 300.0))).await.unwrap();
        desk.run(
            "desk_scroll",
            json!({"direction": "down", "x": 100.0, "y": 800.0}),
        )
        .await
        .unwrap();
        let done = calls.lock().unwrap().clone();
        assert!(done.contains(&"drag".to_owned()) && done.contains(&"scroll".to_owned()));
    }

    #[tokio::test]
    async fn still_answers_once_the_screen_holds_and_a_churning_region_does_not_hold_it_back() {
        let run = |frames: fn(usize) -> Vec<(usize, u8)>, args: Value| async move {
            let desk = Desk::new(|| Ok(notepad()), Frames(Mutex::new(0), frames), Os::Mac);
            ran(&desk, "desk_still", args).await
        };
        let pair = |v: &Value| (v["still"].clone(), v["changed"].clone());
        let calm = run(|_| vec![], json!({"hold_ms": 30})).await;
        assert_eq!(pair(&calm), (json!(true), json!(false)));
        let settles = run(
            |n| vec![(0, if n < 2 { 0 } else { 200 })],
            json!({"hold_ms": 30}),
        )
        .await;
        assert_eq!(pair(&settles), (json!(true), json!(true)));
        let video = run(
            |n| vec![(5, u8::try_from(n * 40 % 250).unwrap())],
            json!({"hold_ms": 30, "timeout_ms": 2000}),
        )
        .await;
        assert_eq!(pair(&video), (json!(true), json!(true)), "{video}");
        assert_eq!(video["volatile"], 1, "{video}");
        assert!(video["ms"].as_u64().unwrap() < 2000, "{video}");
        let short = run(
            |n| vec![(0, if n < 2 { 0 } else { 200 })],
            json!({"hold_ms": 1000, "timeout_ms": 150}),
        )
        .await;
        assert_eq!(pair(&short), (json!(false), json!(true)), "{short}");
        assert!(
            (150..1000).contains(&short["ms"].as_u64().unwrap()),
            "{short}"
        );
    }

    struct RefusingSheet(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for RefusingSheet {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            lock(&self.0).push((tool.to_owned(), args.clone()));
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": 1.0}}),
                "list_windows" if args["pid"] == 12 => {
                    json!({"structuredContent": {"windows": [{"pid": 12, "window_id": 9, "app_name": "Terminal"}]}})
                }
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 1, "layer": 0, "z_index": 1, "title": "Untitled - Notepad", "app_name": "Notepad", "bounds": {"x": 0.0, "y": 0.0, "width": 800.0, "height": 800.0}}
                ]}}),
                "get_window_state" => json!({"structuredContent": {
                    "screenshot_width": 800, "screenshot_height": 800,
                    "window_bounds": {"width": 800.0, "height": 800.0},
                    "background_input": {"routes": [{"route": "window_pointer", "status": "refused"}]}
                }}),
                _ => json!({}),
            })
        }
    }

    #[tokio::test]
    async fn a_named_window_click_under_another_apps_window_never_falls_back_to_the_desktop() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(|| Ok(Apps), RefusingSheet(Arc::clone(&calls)), Os::Mac)
            .allow(&["notepad".into()]);
        let out = desk
            .run(
                "desk_click",
                json!({"x": 50.0, "y": 600.0, "window": "Untitled"}),
            )
            .await;
        assert_eq!(out.unwrap_err(), COVERED_NO_CLICK);
        assert!(
            sent(&calls, "click").is_empty(),
            "{:?}",
            sent(&calls, "click")
        );
    }

    #[derive(Default)]
    pub(crate) struct Fake {
        nodes: HashMap<String, (Node, Option<String>)>,
        pub(crate) hits: HashMap<(i32, i32), String>,
        pub(crate) acts: Vec<(String, Act)>,
        pub(crate) ancestry: usize,
        pub(crate) covers: Option<(String, Option<u32>)>,
        opened: bool,
        menus: Vec<bool>,
        urls: Vec<bool>,
        untitled: bool,
        top: Option<u32>,
        pub(crate) blind: bool,
        unhit: bool,
        cloaked: Option<i64>,
        pub(crate) listed: Option<u32>,
        pub(crate) behind: bool,
        pub(crate) pid: Option<u32>,
        pub(crate) listings: usize,
        pub(crate) prompt: Option<&'static str>,
        pub(crate) dialogs: bool,
    }

    impl Fake {
        pub(crate) fn add(
            &mut self,
            id: &str,
            parent: Option<&str>,
            role: &'static str,
            states: &[&'static str],
            bounds: Option<[i32; 4]>,
        ) {
            let n = Node {
                id: id.into(),
                role,
                name: id.into(),
                states: states.to_vec(),
                bounds,
                ..Node::default()
            };
            self.nodes.insert(id.into(), (n, parent.map(str::to_owned)));
        }
    }

    impl Access for Fake {
        idle!(close);

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            self.listings += 1;
            let title = if self.untitled {
                ""
            } else {
                "Untitled - Notepad"
            };
            Ok(vec![frame("w", title, 4, !self.behind, Some("Notepad"))])
        }

        fn tree(&mut self, frame: &Frame, extras: Extras) -> Result<Tree, String> {
            self.menus.push(extras.menus);
            self.urls.push(extras.urls);
            Ok(Tree {
                frame: frame.clone(),
                ..Tree::default()
            })
        }

        fn node(&mut self, id: &str, extras: Extras, _: usize) -> Result<Node, String> {
            self.urls.push(extras.urls);
            let (mut n, _) = self.nodes.get(id).cloned().ok_or("gone")?;
            if self.opened && n.role == "menuitem" {
                n.states.push("showing");
            }
            Ok(n)
        }

        fn ancestors(&mut self, id: &str) -> Result<Vec<String>, String> {
            self.ancestry += 1;
            let mut chain = Vec::new();
            let mut at = self.nodes.get(id).and_then(|(_, p)| p.clone());
            while let Some(p) = at {
                at = self.nodes.get(&p).and_then(|(_, p)| p.clone());
                chain.push(p);
            }
            chain.reverse();
            Ok(chain)
        }

        fn at(&mut self, _: &str, x: i32, y: i32) -> Result<Option<String>, String> {
            Ok(self.hits.get(&(x, y)).cloned())
        }

        fn pid_of(&mut self, id: &str) -> Result<Option<u32>, String> {
            let node = self.nodes.get(id);
            Ok(node.map(|(_, parent)| parent.as_ref().and(self.pid).unwrap_or(4)))
        }

        fn runs_dialogs_inside_actions(&mut self, _: &str) -> bool {
            self.dialogs
        }

        fn pid_at(&mut self, _: i32, _: i32) -> Result<Option<u32>, String> {
            if self.unhit {
                return Err("the UI Automation hit test at the point failed".into());
            }
            Ok(self.top)
        }

        fn in_view(&mut self, window: i64) -> Option<bool> {
            Some(self.cloaked != Some(window))
        }

        fn owner_at(&mut self, x: i32, y: i32) -> Result<Option<u32>, String> {
            if self.blind {
                return Err("accessibility hit test failed with -25204".into());
            }
            self.pid_at(x, y)
        }

        fn listed_owner_at(&mut self, _: i32, _: i32) -> Result<Option<u32>, String> {
            Ok(self.listed)
        }

        fn covering(
            &mut self,
            _: &Frame,
            _: i32,
            _: i32,
        ) -> Result<Option<(String, Option<u32>)>, String> {
            if self.blind {
                return Err("-25204".into());
            }
            Ok(self.covers.clone())
        }

        fn menu_at(&mut self, x: i32, y: i32) -> Result<Option<String>, String> {
            Ok(self
                .hits
                .get(&(x, y))
                .filter(|id| {
                    self.nodes
                        .get(*id)
                        .is_some_and(|(n, _)| n.role == "menuitem")
                })
                .cloned())
        }

        fn refuse_prompt(&mut self, id: &str) -> Result<(), String> {
            if self.prompt == Some(id) {
                return Err("prompt".into());
            }
            Ok(())
        }

        fn act(&mut self, id: &str, act: Act) -> Result<bool, String> {
            self.acts.push((id.into(), act));
            self.refuse_prompt(id)?;
            if id == "dead" {
                return Ok(false);
            }
            if id == "slow" {
                return Err("the action timed out".into());
            }
            if id == "stuck" {
                return Err(ACT_TIMED_OUT.into());
            }
            if id == "asks" {
                return Err(ACT_UNCONFIRMED.into());
            }
            if self.nodes.get(id).is_some_and(|(n, _)| n.role == "menu") {
                self.opened = true;
            }
            Ok(act != Act::Select
                || self
                    .nodes
                    .get(id)
                    .is_some_and(|(n, _)| matches!(n.role, "tab" | "treeitem")))
        }
    }

    pub(crate) fn notepad() -> Fake {
        let mut f = Fake::default();
        f.add("w", None, "window", &["showing"], Some([0, 0, 800, 600]));
        f.add(
            "ok",
            Some("w"),
            "button",
            &["showing"],
            Some([100, 100, 80, 20]),
        );
        f.add(
            "hidden",
            Some("w"),
            "button",
            &["showing"],
            Some([300, 100, 80, 20]),
        );
        f.add("tab", Some("w"), "tab", &["showing"], Some([0, 30, 60, 20]));
        f.add(
            "file",
            Some("w"),
            "menu",
            &["showing"],
            Some([0, 0, 40, 20]),
        );
        f.add("save", Some("file"), "menuitem", &[], None);
        f.hits.insert((140, 110), "ok".into());
        f.hits.insert((340, 110), "w".into());
        f
    }

    fn hit_behind() -> Result<Fake, String> {
        let mut f = notepad();
        f.hits.insert((600, 100), "ok".into());
        f.top = Some(4);
        Ok(f)
    }

    struct Capped {
        ids: HashMap<String, ()>,
        last: Vec<Frame>,
    }

    impl Capped {
        fn full() -> Self {
            Self {
                ids: (1..MAX_IDS - 1)
                    .map(|n| (format!("0/{n}"), ()))
                    .chain([("w".to_owned(), ())])
                    .collect(),
                last: Vec::new(),
            }
        }
    }

    impl Access for Capped {
        idle!(at close);

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            self.ids.insert("w".into(), ());
            self.last = vec![frame("w", "Untitled - Notepad", 4, true, Some("Notepad"))];
            Ok(self.last.clone())
        }

        fn evict(&mut self) {
            evict_ids(&mut self.ids, &self.last);
        }

        fn tree(&mut self, frame: &Frame, _: Extras) -> Result<Tree, String> {
            lookup(&self.ids, &frame.id)?;
            self.ids.insert("ok".into(), ());
            Ok(Tree {
                frame: frame.clone(),
                nodes: vec![self.node("ok", Extras::BOUNDS, 0)?],
                ..Tree::default()
            })
        }

        fn node(&mut self, id: &str, _: Extras, _: usize) -> Result<Node, String> {
            lookup(&self.ids, id)?;
            Ok(Node {
                id: id.into(),
                role: if id == "w" { "window" } else { "button" },
                states: vec!["showing"],
                bounds: Some([100, 100, 80, 20]),
                ..Node::default()
            })
        }

        fn ancestors(&mut self, id: &str) -> Result<Vec<String>, String> {
            lookup(&self.ids, id)?;
            Ok(if id == "w" {
                Vec::new()
            } else {
                vec!["w".into()]
            })
        }

        fn pid_of(&mut self, id: &str) -> Result<Option<u32>, String> {
            lookup(&self.ids, id).map(|()| Some(4))
        }

        fn act(&mut self, id: &str, _: Act) -> Result<bool, String> {
            lookup(&self.ids, id).map(|()| true)
        }
    }

    type OpenStub = fn() -> Result<Stub, String>;

    #[derive(Default)]
    pub(crate) struct Stub {
        frames: Vec<Frame>,
        scoped: bool,
        closed: Vec<String>,
        opens: Option<Opens>,
        overlays: Vec<bool>,
        captured: Option<Capture>,
        stalled: bool,
        budgets: Vec<Duration>,
        shells: Vec<u32>,
        modals: Vec<Modal>,
        unanswered: Option<Frame>,
        sheet_opened: Option<fn() -> bool>,
        unread: Option<fn() -> bool>,
        unanswering: Option<fn() -> bool>,
        behind: Option<fn() -> bool>,
        failing: Option<fn() -> bool>,
        hints_ended: usize,
        typed: Option<Result<bool, &'static str>>,
        field_at: Option<(f64, f64)>,
    }

    impl Stub {
        fn of(frames: Vec<Frame>) -> Self {
            Self {
                frames,
                ..Self::default()
            }
        }

        fn typing(typed: Option<Result<bool, &'static str>>) -> Self {
            Self {
                frames: vec![Frame {
                    number: Some(1),
                    ..frame("4/1", "Untitled - Notepad", 4, true, Some("Notepad"))
                }],
                typed,
                ..Self::default()
            }
        }

        fn opens(at: usize, hinted: bool, list_ms: u64) -> Self {
            Self {
                opens: Some(Opens {
                    at,
                    hinted,
                    list_ms,
                    ..Opens::default()
                }),
                ..Self::default()
            }
        }
    }

    impl Access for Stub {
        idle!(tree ancestors at act_no);

        fn focused(&mut self, frame: &Frame, within: Duration) -> Result<Option<String>, String> {
            if !self.stalled {
                let nodes = self.tree(frame, Extras::default())?.nodes;
                return Ok(nodes.into_iter().find(|n| n.has("focused")).map(|n| n.id));
            }
            self.budgets.push(within);
            std::thread::sleep(within);
            Ok(None)
        }

        fn insert_text(&mut self, _: &str, at: (f64, f64)) -> Result<bool, String> {
            if self.field_at.is_some_and(|f| f != at) {
                return Err(format!("no field at {at:?}"));
            }
            self.typed.map_or(Ok(false), |t| t.map_err(str::to_owned))
        }

        fn capture(&mut self, _: [f64; 4], overlay: bool) -> Result<Option<Capture>, String> {
            self.overlays.push(overlay);
            Ok(self.captured.take())
        }

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            if let Some(o) = &mut self.opens {
                return Ok(o.frames());
            }
            if self.scoped {
                return Err("every app was read".into());
            }
            Ok(self.frames.clone())
        }

        fn frames_of(&mut self, pid: u32) -> Result<Vec<Frame>, String> {
            if self.unread.is_some_and(|empty| empty()) {
                return Ok(Vec::new());
            }
            let mut frames = if self.scoped {
                self.frames.clone()
            } else {
                self.frames()?
            };
            if self.failing.is_some_and(|failed| failed()) {
                return Err("the read timed out".into());
            }
            if self.unanswering.is_some_and(|hung| hung()) {
                for f in &mut frames {
                    f.stale = true;
                }
            }
            if self.behind.is_some_and(|left| left()) {
                for f in &mut frames {
                    f.active = false;
                }
            }
            if self.sheet_opened.is_some_and(|opened| opened()) {
                for f in &mut frames {
                    f.active = false;
                }
                frames.push(Frame {
                    role: "dialog",
                    owner: Some("w".into()),
                    ..frame("s", "save", 4, true, Some("Notepad"))
                });
            }
            Ok(frames.into_iter().filter(|f| f.pid == Some(pid)).collect())
        }

        fn hint(&mut self) -> Option<u64> {
            self.opens.as_mut().and_then(Opens::hint)
        }

        fn end_hint(&mut self) {
            self.hints_ended += 1;
        }

        fn node(&mut self, _: &str, _: Extras, _: usize) -> Result<Node, String> {
            Err("no node".into())
        }

        fn close(&mut self, frame: &Frame) -> Result<(), String> {
            self.closed.push(frame.id.clone());
            match frame.id.as_str() {
                "asking" => Err(CLOSE_UNANSWERED.into()),
                "dead" => Err("the close button did not respond".into()),
                _ => Ok(()),
            }
        }

        fn shells(&mut self) -> Vec<u32> {
            self.shells.clone()
        }

        fn modals(&mut self) -> Vec<Modal> {
            self.modals.clone()
        }

        fn unanswered(&mut self) -> Option<Frame> {
            self.unanswered.clone()
        }
    }

    #[derive(Default)]
    struct Opens {
        at: usize,
        hinted: bool,
        list_ms: u64,
        skew: Arc<std::sync::atomic::AtomicU64>,
        t: usize,
        lists: usize,
        seen: Option<usize>,
    }

    impl Opens {
        fn frames(&mut self) -> Vec<Frame> {
            self.lists += 1;
            self.skew.fetch_add(self.list_ms, Ordering::Relaxed);
            if !self.hinted {
                self.t += 1;
            }
            if self.t >= self.at {
                self.seen.get_or_insert(self.t);
            }
            if self.t >= self.at {
                vec![
                    frame("save", "Save", 4, true, None),
                    frame("main", "Untitled", 4, false, None),
                ]
            } else {
                vec![frame("main", "Untitled", 4, true, None)]
            }
        }

        fn hint(&mut self) -> Option<u64> {
            self.hinted.then(|| {
                self.t += 1;
                u64::from(self.t >= self.at)
            })
        }
    }

    fn frame(id: &str, title: &str, pid: u32, active: bool, app: Option<&str>) -> Frame {
        Frame {
            id: id.into(),
            title: title.into(),
            role: "window",
            pid: Some(pid),
            active,
            app: app.map(str::to_owned),
            ..Frame::default()
        }
    }

    fn one_app() -> Stub {
        Stub {
            frames: vec![frame("w", "Untitled - Notepad", 4, true, Some("Notepad"))],
            scoped: true,
            ..Stub::default()
        }
    }

    async fn closed<D: Input + Sync>(desk: &Desk<Stub, D>) -> Vec<String> {
        desk.access
            .run(CALL_LIMIT, (), |b| Ok(b.closed.clone()))
            .await
            .unwrap()
    }

    struct Recorder(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for Recorder {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(json!({}))
        }

        fn spaced<T: Send>(
            &self,
            point: (f64, f64),
            click: impl Future<Output = T> + Send,
        ) -> impl Future<Output = T> + Send {
            self.0
                .lock()
                .unwrap()
                .push(("spaced".to_owned(), json!([point.0, point.1])));
            click
        }
    }

    struct TwoDisplays(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for TwoDisplays {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "get_desktop_state" => {
                    json!({"structuredContent": {"width": 3840, "height": 1080, "scale_factor": 1.0}})
                }
                _ => json!({}),
            })
        }
    }

    struct Ordered;

    impl Input for Ordered {
        async fn call(&self, tool: &str, _: Value) -> Result<Value, String> {
            if tool != "get_desktop_state" {
                SENT_ORDER.lock().unwrap().push(tool.to_owned());
            }
            Ok(json!({}))
        }
    }

    struct HeldWhileClicking(
        Arc<OnceLock<Arc<tokio::sync::Mutex<u64>>>>,
        Arc<Mutex<Vec<bool>>>,
    );

    impl Input for HeldWhileClicking {
        async fn call(&self, tool: &str, _: Value) -> Result<Value, String> {
            if tool == "click"
                && let Some(turn) = self.0.get()
            {
                self.1.lock().unwrap().push(turn.try_lock().is_err());
            }
            Ok(json!({}))
        }
    }

    fn window_state(w: u32, h: u32) -> Value {
        json!({"structuredContent": {
            "screenshot_width": w, "screenshot_height": h,
            "window_bounds": {"width": f64::from(w), "height": f64::from(h)}
        }})
    }

    struct Twins(Arc<Mutex<Vec<(String, Value)>>>, f64, &'static str, f64);

    impl Input for Twins {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": 1.0}}),
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 1, "layer": 0, "z_index": 1, "title": self.2, "bounds": {"x": 0.0, "y": 0.0, "width": 800.0, "height": 600.0}},
                    {"pid": 4, "window_id": 3, "layer": 0, "z_index": 2, "title": self.2, "bounds": {"x": self.1 + self.3, "y": self.3, "width": 800.0 - 2.0 * self.3, "height": 600.0 - 2.0 * self.3}}
                ]}}),
                "get_window_state" => window_state(800, 600),
                _ => json!({}),
            })
        }
    }

    struct SlowRead(Behind);

    impl Input for SlowRead {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let out = self.0.call(tool, args).await;
            if tool == "get_window_state" {
                tokio::time::sleep(Duration::from_millis(50)).await;
                self.0
                    .0
                    .lock()
                    .unwrap()
                    .push(("read_done".to_owned(), json!({})));
            }
            out
        }
    }

    struct SpaceTwins(Twins, i64);

    impl Input for SpaceTwins {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let mut out = self.0.call(tool, args).await?;
            if tool == "click" {
                out = json!({"structuredContent": {"effect": "unverifiable"}});
            }
            if let Value::Array(windows) = &mut out["structuredContent"]["windows"] {
                for w in windows {
                    let here = w["window_id"] == self.1;
                    w["is_on_screen"] = here.into();
                    w["on_current_space"] = here.into();
                    w["space_ids"] = json!([if here { 8 } else { 18 }]);
                }
            }
            Ok(out)
        }
    }

    struct Solo(
        Arc<Mutex<Vec<(String, Value)>>>,
        &'static str,
        f64,
        f64,
        f64,
    );

    impl Input for Solo {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": self.3}}),
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 5, "layer": 0, "z_index": 1, "title": self.1, "bounds": {"x": self.2 + self.4, "y": 0.0, "width": 800.0 / self.3 - 2.0 * self.4, "height": 600.0 / self.3 - self.4}}
                ]}}),
                "get_window_state" => window_state(800, 600),
                _ => json!({}),
            })
        }
    }

    struct Overlaid(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for Overlaid {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": 1.0}}),
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 1, "layer": 0, "z_index": 1, "title": "Untitled - Notepad", "bounds": {"x": 0.0, "y": 0.0, "width": 800.0, "height": 600.0}},
                    {"pid": 8, "window_id": 2, "layer": 0, "z_index": 2, "title": "Inbox", "bounds": {"x": 0.0, "y": 0.0, "width": 1000.0, "height": 1000.0}}
                ]}}),
                "get_window_state" => window_state(800, 600),
                "click" => json!({"structuredContent": {"effect": "unverifiable"}}),
                _ => json!({}),
            })
        }
    }

    struct OffScreen(Behind, AtomicBool, bool);

    impl Input for OffScreen {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let only = args["on_screen_only"] == true;
            let mut out = self.0.call(tool, args).await?;
            if tool == "bring_to_front" {
                self.1.store(true, Ordering::SeqCst);
            }
            let hidden = !(self.2 && self.1.load(Ordering::SeqCst));
            if let (true, true, Value::Array(windows)) =
                (only, hidden, &mut out["structuredContent"]["windows"])
            {
                windows.retain(|w| w["pid"] != 8);
            }
            Ok(out)
        }
    }

    struct BehindCover(Behind, AtomicBool, (i64, &'static str));

    impl Input for BehindCover {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let mut out = self.0.call(tool, args).await?;
            match tool {
                "bring_to_front" => self.1.store(true, Ordering::SeqCst),
                "list_windows" if !self.1.load(Ordering::SeqCst) => {
                    for w in out["structuredContent"]["windows"]
                        .as_array_mut()
                        .into_iter()
                        .flatten()
                        .filter(|w| w["pid"] == 4)
                    {
                        w["z_index"] = 3.into();
                        w["pid"] = self.2.0.into();
                        w["title"] = self.2.1.into();
                    }
                }
                "list_windows" | "get_window_state" | "get_desktop_state" => {}
                _ => self.1.store(false, Ordering::SeqCst),
            }
            Ok(out)
        }
    }

    fn covered_by(
        calls: &Arc<Mutex<Vec<(String, Value)>>>,
        window: (i64, &'static str),
    ) -> BehindCover {
        BehindCover(Behind(Arc::clone(calls)), AtomicBool::new(false), window)
    }

    struct FailsText(Behind, &'static str);

    impl Input for FailsText {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if args["text"] == self.1 {
                return Err(format!("{tool}: refused"));
            }
            self.0.call(tool, args).await
        }
    }

    struct Gone(Behind, &'static str, &'static str);

    impl Input for Gone {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let key = args["key"] == self.1;
            let out = self.0.call(tool, args).await?;
            if tool == "press_key" && key {
                return Err(format!("press_key: {}", self.2));
            }
            Ok(out)
        }
    }

    struct GoneFrom(Behind, AtomicUsize, usize, &'static str);

    impl Input for GoneFrom {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let out = self.0.call(tool, args).await?;
            if tool == "press_key" && self.1.fetch_add(1, Ordering::SeqCst) >= self.2 {
                return Err(format!("press_key: {}", self.3));
            }
            Ok(out)
        }
    }

    struct ModalPanel(Behind, u32, [f64; 4]);

    impl Input for ModalPanel {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let mut out = self.0.call(tool, args).await?;
            if tool == "list_windows"
                && let Some(windows) = out["structuredContent"]["windows"].as_array_mut()
            {
                let [x, y, width, height] = self.2;
                windows.push(json!({"pid": self.1, "window_id": 5, "layer": 8, "z_index": 3, "title": "", "app_name": "Notepad", "bounds": {"x": x, "y": y, "width": width, "height": height}}));
            }
            Ok(out)
        }
    }

    struct Refronts(Behind);

    impl Input for Refronts {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let raised = (tool == "bring_to_front").then(|| args["window_id"].clone());
            let out = self.0.call(tool, args).await?;
            match raised {
                Some(Value::Null) => {
                    Err("No eligible top-level windows found for pid 20.".to_owned())
                }
                Some(id) if (30..=32).any(|raised| id == raised) => Err(format!(
                    "bring_to_front: window_id {id} is layer 3, not an ordinary layer-0 window."
                )),
                _ => Ok(out),
            }
        }
    }

    struct NoBackground(Refronts);

    impl Input for NoBackground {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if tool == "click" && args["delivery_mode"] == "background" {
                return Err("Background pointer press refused at screen (400, 250)".to_owned());
            }
            self.0.call(tool, args).await
        }
    }

    struct Fails(Behind, &'static str, &'static str);

    impl Input for Fails {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if tool == self.1 {
                self.0.0.lock().unwrap().push((tool.to_owned(), args));
                return Err(format!("{tool}: {}", self.2));
            }
            self.0.call(tool, args).await
        }
    }

    struct StaysBehind(Behind, &'static str);

    impl Input for StaysBehind {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if tool == "bring_to_front" {
                self.0.0.lock().unwrap().push((tool.to_owned(), args));
                return Err(format!("{tool}: {}", self.1));
            }
            self.0.call(tool, args).await
        }
    }

    const SYSTEM_PID: u32 = 30;
    const PANEL: [f64; 4] = [300.0, 200.0, 300.0, 150.0];

    type OpenPinned = fn() -> Result<Pinned, String>;
    type Calls = Arc<Mutex<Vec<(String, Value)>>>;

    fn pointer_at_alert() -> [(&'static str, Value); 2] {
        [
            ("desk_click", json!({"x": 400.0, "y": 250.0})),
            (
                "desk_drag",
                json!({"x": 400.0, "y": 250.0, "to_x": 450.0, "to_y": 300.0, "pid": 20}),
            ),
        ]
    }

    fn refronts(open: OpenPinned) -> (Desk<Pinned, Refronts>, Calls) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk = Desk::new(open, Refronts(Behind(Arc::clone(&calls))), Os::Mac);
        (desk, calls)
    }

    #[derive(Default)]
    struct Pinned {
        hit: u32,
        front: bool,
        takes: bool,
        behind: bool,
        then: Option<u32>,
        log: Calls,
    }

    impl Pinned {
        fn hit(hit: u32) -> Self {
            Self {
                hit,
                ..Self::default()
            }
        }

        fn front() -> Self {
            Self {
                front: true,
                ..Self::hit(20)
            }
        }

        fn logged(self, calls: &Calls) -> Self {
            Self {
                log: Arc::clone(calls),
                ..self
            }
        }

        fn taking_focus() -> Self {
            Self {
                takes: true,
                ..Self::hit(20)
            }
        }

        fn staying_behind() -> Self {
            Self {
                behind: true,
                ..Self::hit(20)
            }
        }
    }

    impl Access for Pinned {
        as_apps!();

        fn floating() -> Vec<Value> {
            vec![
                json!({"pid": 4, "window_id": 31, "layer": 3, "z_index": 0, "title": "Colors", "app_name": "Notepad", "bounds": {"x": 700.0, "y": 600.0, "width": 100.0, "height": 50.0}}),
                json!({"pid": SYSTEM_PID, "window_id": 32, "layer": 3, "z_index": 2, "title": "", "app_name": "SecurityAgent", "bounds": {"x": 110.0, "y": 580.0, "width": 100.0, "height": 50.0}}),
                json!({"pid": 20, "window_id": 30, "layer": 3, "z_index": 1, "title": "Hypervisor check failed", "app_name": "Docker Desktop", "bounds": {"x": 300.0, "y": 200.0, "width": 300.0, "height": 150.0}}),
            ]
        }

        fn bring(
            &mut self,
            pid: u32,
            window: u32,
            for_click: bool,
            _: Duration,
        ) -> Result<bool, String> {
            let args = json!({"pid": pid, "window_id": window, "for_click": for_click});
            self.log.lock().unwrap().push(("bring".to_owned(), args));
            self.front |= self.takes;
            self.hit = self.then.unwrap_or(self.hit);
            Ok(!self.behind)
        }

        fn lists_raised(pid: u32) -> bool {
            pid != SYSTEM_PID
        }

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            let numbered = |number, f| Frame {
                number: Some(number),
                ..f
            };
            Ok(vec![
                numbered(
                    1,
                    frame("4/1", "Untitled - Notepad", 4, !self.front, Some("Notepad")),
                ),
                numbered(31, frame("4/2", "Colors", 4, false, Some("Notepad"))),
                numbered(
                    30,
                    frame(
                        "20/1",
                        "Hypervisor check failed",
                        20,
                        self.front,
                        Some("Docker Desktop"),
                    ),
                ),
            ])
        }

        fn pid_at(&mut self, _: i32, _: i32) -> Result<Option<u32>, String> {
            Ok(Some(self.hit))
        }
    }

    struct MenuLeftOpen(Behind);

    impl Input for MenuLeftOpen {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let out = self.0.call(tool, args).await?;
            Ok(match tool {
                "press_key" => json!({
                    "content": [{"type": "text", "text": "The File menu this call opened may still be open: press escape on the window before other input. Saved."}],
                    "structuredContent": {"effect": "confirmed"}
                }),
                _ => out,
            })
        }
    }

    struct Topmost(BehindCover);

    impl Input for Topmost {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let out = self.0.call(tool, args).await;
            if tool == "bring_to_front" {
                self.0.1.store(false, Ordering::SeqCst);
            }
            out
        }
    }

    struct SameApp(Behind);

    impl Input for SameApp {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let mut out = self.0.call(tool, args).await?;
            for w in out["structuredContent"]["windows"]
                .as_array_mut()
                .into_iter()
                .flatten()
                .filter(|w| w["pid"] == 8)
            {
                w["pid"] = 4.into();
                w["title"] = "Cloaked".into();
            }
            Ok(out)
        }
    }

    struct Busy(Behind);

    impl Input for Busy {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.call(tool, args).await
        }

        async fn admitted<T: Send>(
            &self,
            _: &str,
            _: impl Future<Output = Result<T, String>> + Send,
        ) -> Result<T, String> {
            Err(crate::driver::USER_BUSY.to_owned())
        }
    }

    struct Behind(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for Behind {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let pid = args["pid"].as_i64();
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": 1.0}}),
                "list_windows" => {
                    let windows = [
                        json!({"pid": 4, "window_id": 1, "layer": 0, "z_index": 1, "title": "Untitled - Notepad", "app_name": "Notepad", "bounds": {"x": 100.0, "y": 50.0, "width": 800.0, "height": 600.0}}),
                        json!({"pid": 8, "window_id": 2, "layer": 0, "z_index": 2, "title": "Inbox", "app_name": "Mail", "bounds": {"x": 500.0, "y": 0.0, "width": 500.0, "height": 500.0}}),
                    ];
                    let windows: Vec<Value> = windows
                        .into_iter()
                        .filter(|w| pid.is_none_or(|p| w["pid"] == p))
                        .collect();
                    json!({"structuredContent": {"windows": windows}})
                }
                "get_window_state" if pid == Some(8) => json!({"structuredContent": {
                    "screenshot_width": 500, "screenshot_height": 500,
                    "window_bounds": {"width": 500.0, "height": 500.0},
                    "background_input": {"routes": [{"route": "window_pointer", "status": "refused"}]}
                }}),
                "get_window_state" => window_state(800, 600),
                "type_text" => json!({
                    "content": [{"type": "text", "text": "Sent 1 char(s) via PostMessage (not verified)."}],
                    "structuredContent": {
                        "effect": "unverifiable",
                        "escalation": {"reason": "delivery_failed", "target": "foreground"}
                    }
                }),
                "press_key" => json!({"structuredContent": {"effect": "confirmed"}}),
                _ => json!({}),
            })
        }
    }

    struct LaunchedWindow(Behind);

    impl Input for LaunchedWindow {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let out = self.0.call(tool, args).await?;
            Ok(match tool {
                "launch_app" => json!({
                    "content": [{"type": "text", "text": "Launched mousepad (pid 9)."}],
                    "structuredContent": {"windows": [
                        {"pid": 9, "window_id": 4, "z_index": 1, "title": "Untitled 2", "app_name": "Mousepad", "bounds": {"x": 0, "y": 0, "width": 800, "height": 600}},
                        {"pid": 9, "window_id": 5, "z_index": 2, "title": "Untitled 1", "app_name": "Mousepad", "bounds": {"x": 40, "y": 40, "width": 800, "height": 600}}
                    ]}
                }),
                _ => out,
            })
        }
    }

    struct Chooser(Behind, &'static str, bool, &'static str);

    impl Input for Chooser {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let out = self.0.call(tool, args).await?;
            Ok(match tool {
                "get_window_state" => json!({"structuredContent": {"elements": [
                    {"element_index": 40, "element_token": "t40", "role": "ComboBox", "label": "File name:"},
                    {"element_index": 41, "element_token": "t41", "role": "Edit", "label": "File name:", "value": "w98pre.txt"},
                    {"element_index": 42, "element_token": "t42", "role": "Button", "label": "Open", "parent_index": 40},
                    {"element_index": 43, "element_token": "t43", "role": "ListItem", "label": "Save"},
                    {"element_index": 50, "element_token": "t50", "role": "Button", "label": self.3},
                    {"element_index": 51, "element_token": "t51", "role": "Button", "label": "Cancel"}
                ]}}),
                "set_value" if self.2 => json!({"structuredContent": {
                    "effect": "confirmed",
                    "evidence": [{"kind": "value_readback", "detail": format!("combo box reads back '{}' (index None)", self.1)}]
                }}),
                "set_value" | "click" => json!({"structuredContent": {"effect": "unverifiable"}}),
                _ => out,
            })
        }
    }

    struct Unpressed(Chooser);

    impl Input for Unpressed {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if tool == "click" {
                return Err("element click timed out".to_owned());
            }
            self.0.call(tool, args).await
        }
    }

    struct Undesked(Chooser, &'static str);

    impl Input for Undesked {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if tool == self.1 {
                return Err(format!(
                    "{tool}: Background input refused: Windows has not assigned the background window to a desktop. No input was sent."
                ));
            }
            self.0.call(tool, args).await
        }
    }

    struct Bare(Behind, bool);

    impl Input for Bare {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let out = self.0.call(tool, args).await?;
            Ok(match tool {
                "get_window_state" if self.1 => json!({"structuredContent": {"elements": [
                    {"element_index": 41, "element_token": "t41", "role": "Edit", "label": "File name:"},
                    {"element_index": 51, "element_token": "t51", "role": "Button", "label": "Cancel"}
                ]}}),
                "get_window_state" => json!({"structuredContent": {"elements": [
                    {"element_index": 41, "element_token": "t41", "role": "Edit", "label": "Search"},
                    {"element_index": 50, "element_token": "t50", "role": "Button", "label": "Save"}
                ]}}),
                _ => out,
            })
        }
    }

    struct Cloaked(Behind);

    impl Input for Cloaked {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let mut v = self.0.call(tool, args).await?;
            if tool == "list_windows"
                && let Some(windows) = v["structuredContent"]["windows"].as_array_mut()
            {
                windows.push(json!({"pid": 9, "window_id": 3, "layer": 0, "z_index": 3, "title": "Ghost", "app_name": "Ghost", "is_on_screen": false, "bounds": {"x": 500.0, "y": 0.0, "width": 500.0, "height": 500.0}}));
            }
            Ok(v)
        }
    }

    type OpenFocus = fn() -> Result<Focus, String>;

    struct Focus(bool);

    impl Access for Focus {
        as_apps!();

        fn foreground(&mut self) -> Option<i64> {
            Apps.foreground()
        }

        fn focus_within(&mut self, window: i64) -> Option<bool> {
            Some(self.0 && window == 2)
        }

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Apps.frames()
        }
    }

    struct Terminals(Behind);

    impl Input for Terminals {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let mut out = self.0.call(tool, args).await?;
            if let Some(ws) = out["structuredContent"]["windows"].as_array_mut() {
                for w in ws {
                    w["app_name"] = "WindowsTerminal.exe".into();
                }
            }
            Ok(out)
        }
    }

    const LOCK_HINT: &str = "the screen is locked or showing the screen saver, which also happens when the screen saver starts or the display sleeps with no password required. While it lasts, macOS hides every app's windows from accessibility and sends input to the lock screen, so Cua Driver refuses instead of acting; screenshots still work. Wake and unlock the Mac, then retry.";

    struct Locked(Behind);

    impl Input for Locked {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if tool == "press_key" {
                return Err(format!(
                    "{tool}: window 1 cannot receive input: {LOCK_HINT}"
                ));
            }
            self.0.call(tool, args).await
        }
    }

    struct LoginWindow(Behind);

    impl Input for LoginWindow {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if tool == "list_windows" && args["pid"] == 776 {
                return Ok(json!({"structuredContent": {"windows": [
                    {"pid": 776, "window_id": 692, "layer": 2002, "title": "", "app_name": "loginwindow", "bounds": {"x": 0.0, "y": 0.0, "width": 1280.0, "height": 800.0}}
                ]}}));
            }
            self.0.call(tool, args).await
        }
    }

    struct Unread(Behind, AtomicBool);

    impl Input for Unread {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if tool == "get_desktop_state" && args["max_image_dimension"] == 0 {
                self.1.store(true, Ordering::SeqCst);
            }
            let refused = tool == "scroll" && !self.1.load(Ordering::SeqCst);
            let out = self.0.call(tool, args).await?;
            if refused {
                return Err(format!(
                    "scroll: desktop_never_read: {DESKTOP_NEVER_READ}: scroll with scope:\"desktop\" takes coordinates from get_desktop_state"
                ));
            }
            Ok(out)
        }
    }

    struct Refuses(Behind, fn(&str, &Value) -> bool, &'static str);

    impl Input for Refuses {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if args["delivery_mode"] == "background" && (self.1)(tool, &args) {
                self.0.0.lock().unwrap().push((tool.to_owned(), args));
                return Err(format!("{tool}: {}", self.2));
            }
            self.0.call(tool, args).await
        }
    }

    fn order(calls: &Arc<Mutex<Vec<(String, Value)>>>) -> Vec<String> {
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| {
                ["press_key", "type_text", "drag", "bring_to_front"].contains(&t.as_str())
            })
            .map(|(t, a)| {
                format!(
                    "{t} {}",
                    a["delivery_mode"]
                        .as_str()
                        .or(a["scope"].as_str())
                        .unwrap_or("-")
                )
            })
            .collect()
    }

    struct Spaces(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for Spaces {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 1, "layer": 0, "title": "Untitled - Notepad", "app_name": "Notepad", "is_on_screen": true, "on_current_space": true, "space_ids": [8]},
                    {"pid": 9, "window_id": 84080, "layer": 0, "title": "\u{5fae}\u{4fe1}", "app_name": "WeChat", "is_on_screen": false, "on_current_space": false, "space_ids": [18]},
                    {"pid": 9, "window_id": 727, "layer": 0, "title": "\u{5fae}\u{4fe1}", "app_name": "WeChat", "is_on_screen": false, "on_current_space": null, "space_ids": null},
                    {"pid": 9, "window_id": 151, "layer": 0, "title": "\u{5fae}\u{4fe1}", "app_name": "WeChat", "is_on_screen": false, "on_current_space": true, "space_ids": [8], "bounds": {"x": 0, "y": 0, "width": 280, "height": 380}},
                    {"pid": 9, "window_id": 37333, "layer": 3, "title": "", "app_name": "WeChat", "is_on_screen": false, "on_current_space": false, "space_ids": [18]},
                    {"pid": 5, "window_id": 2, "layer": 0, "title": "Untitled", "app_name": "TextEdit", "is_on_screen": true, "on_current_space": true, "space_ids": [8]},
                    {"pid": 5, "window_id": 3, "layer": 0, "title": "Untitled", "app_name": "TextEdit", "is_on_screen": false, "on_current_space": false, "space_ids": [18]}
                ]}}),
                "type_text" | "press_key" => json!({
                    "content": [{"type": "text", "text": "Sent (unverified) 1 char(s) via CGEvent."}],
                    "structuredContent": {"effect": "unverifiable"}
                }),
                _ => json!({}),
            })
        }
    }

    struct SecondDisplay(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for SecondDisplay {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if args["metadata_only"] == "display" {
                return Ok(json!({"structuredContent": {"scale_factor": 1.0}}));
            }
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 1, "layer": 0, "z_index": 2, "title": "Untitled - Notepad", "app_name": "Notepad", "is_on_screen": true, "on_current_space": true, "space_ids": [8], "bounds": {"x": 0.0, "y": 0.0, "width": 800.0, "height": 600.0}},
                    {"pid": 9, "window_id": 100, "layer": 0, "z_index": 1, "title": "\u{5fae}\u{4fe1}", "app_name": "WeChat", "is_on_screen": true, "on_current_space": true, "space_ids": [8], "bounds": {"x": -1416.0, "y": 0.0, "width": 846.0, "height": 774.0}}
                ]}}),
                "get_window_state" => {
                    let mut v = json!({"structuredContent": {"screenshot_width": 846, "screenshot_height": 774}});
                    v["content"] = png_content(846, 774, 200);
                    v
                }
                "get_desktop_state" => {
                    let mut v = json!({"structuredContent": {"screenshot_width": 100, "screenshot_original_width": 100}});
                    v["content"] = png_content(100, 60, 200);
                    v
                }
                _ => json!({}),
            })
        }
    }

    fn png_content(w: u32, h: u32, tone: u8) -> Value {
        png_of(w, h, &vec![tone; (w * h * 3) as usize])
    }

    fn png_of(w: u32, h: u32, rgb: &[u8]) -> Value {
        let mut png = Vec::new();
        let mut enc = png::Encoder::new(&mut png, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.write_header().unwrap().write_image_data(rgb).unwrap();
        json!([{"type": "image", "data": B64.encode(&png)}])
    }

    struct Wide {
        calls: Mutex<Vec<(String, Value)>>,
        main: f64,
        titles: (&'static str, Option<&'static str>),
        slow: bool,
        ratio: Mutex<f64>,
        landed: Mutex<Vec<(f64, f64)>>,
        bounds: Mutex<[f64; 4]>,
        backing: Mutex<f64>,
    }

    impl Wide {
        const BOUNDS: [f64; 4] = [-1300.0, 100.0, 1000.0, 600.0];
        const BACKING: f64 = 2.0;
        const CAP: f64 = 1280.0;

        fn new(main: f64) -> Arc<Self> {
            Self::with(main, ("Wide", None), false)
        }

        fn with(main: f64, titles: (&'static str, Option<&'static str>), slow: bool) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                main,
                titles,
                slow,
                ratio: Mutex::new(0.0),
                landed: Mutex::new(Vec::new()),
                bounds: Mutex::new(Self::BOUNDS),
                backing: Mutex::new(Self::BACKING),
            })
        }

        fn sent(&self, tool: &str) -> Vec<Value> {
            sent(&self.calls, tool)
        }

        fn landed(&self) -> Vec<(f64, f64)> {
            self.landed.lock().unwrap().clone()
        }
    }

    impl Input for Arc<Wide> {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.calls
                .lock()
                .unwrap()
                .push((tool.to_owned(), args.clone()));
            let [x, y, w, h] = *self.bounds.lock().unwrap();
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": self.main}}),
                "list_windows" => {
                    let window = |id: i64, z: i64, title: &str| json!({"pid": 7, "window_id": id, "layer": 0, "z_index": z, "title": title, "is_on_screen": true, "bounds": {"x": x, "y": y, "width": w, "height": h}});
                    let mut windows = vec![window(40, 5, self.titles.0)];
                    if let Some(title) = self.titles.1 {
                        windows.push(window(41, 4, title));
                    }
                    json!({"structuredContent": {"windows": windows}})
                }
                "get_window_state" => {
                    let native = w * *self.backing.lock().unwrap();
                    let shown = if args["max_image_dimension"] == 0 {
                        native
                    } else {
                        Wide::CAP
                    };
                    *self.ratio.lock().unwrap() = native / shown;
                    if self.slow && shown < native {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    let k = shown / w;
                    json!({"structuredContent": {
                        "screenshot_width": shown, "screenshot_height": h * k,
                        "window_bounds": {"x": x, "y": y, "width": w, "height": h}
                    }, "content": [{"type": "image", "data": B64.encode(rgb_png(vec![0; 3], [0, 0, 1, 1], None).unwrap())}]})
                }
                "click" => {
                    let ratio = *self.ratio.lock().unwrap();
                    let backing = *self.backing.lock().unwrap();
                    let at = |v: &Value| v.as_f64().unwrap() * ratio / backing;
                    self.landed
                        .lock()
                        .unwrap()
                        .push((x + at(&args["x"]), y + at(&args["y"])));
                    json!({})
                }
                _ => json!({}),
            })
        }
    }

    struct Duo {
        calls: Mutex<Vec<(String, Value)>>,
        windows: Mutex<Vec<Placed>>,
        frames: Mutex<HashMap<i64, f64>>,
        landed: Mutex<Vec<(f64, f64)>>,
    }

    #[derive(Clone, Copy)]
    struct Placed {
        pid: i64,
        id: i64,
        title: &'static str,
        bounds: [f64; 4],
        backing: f64,
    }

    impl Duo {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                windows: Mutex::new(vec![
                    Placed {
                        pid: 7,
                        id: 40,
                        title: "abC",
                        bounds: [0.0, 0.0, 800.0, 600.0],
                        backing: 2.0,
                    },
                    Placed {
                        pid: 8,
                        id: 50,
                        title: "abD",
                        bounds: [900.0, 0.0, 800.0, 600.0],
                        backing: 2.0,
                    },
                ]),
                frames: Mutex::new(HashMap::new()),
                landed: Mutex::new(Vec::new()),
            })
        }

        fn place(&self, id: i64, bounds: [f64; 4], backing: f64) {
            for w in self
                .windows
                .lock()
                .unwrap()
                .iter_mut()
                .filter(|w| w.id == id)
            {
                (w.bounds, w.backing) = (bounds, backing);
            }
        }

        fn forget(&self) {
            self.frames.lock().unwrap().clear();
        }

        fn sent(&self, tool: &str) -> Vec<Value> {
            sent(&self.calls, tool)
        }

        fn reads(&self) -> usize {
            self.sent("get_window_state").len()
        }

        fn landed(&self) -> Vec<(f64, f64)> {
            self.landed.lock().unwrap().clone()
        }
    }

    impl Input for Arc<Duo> {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.calls
                .lock()
                .unwrap()
                .push((tool.to_owned(), args.clone()));
            let id = args["window_id"]
                .as_i64()
                .or(args["target"]["window_id"].as_i64());
            let window = self
                .windows
                .lock()
                .unwrap()
                .iter()
                .find(|w| Some(w.id) == id)
                .copied();
            Ok(match (tool, window) {
                ("get_desktop_state", _) => json!({"structuredContent": {"scale_factor": 1.0}}),
                ("list_windows", _) => {
                    let windows: Vec<Value> = self
                        .windows
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|&Placed { pid, id, title, bounds: [x, y, w, h], .. }| json!({"pid": pid, "window_id": id, "layer": 0, "z_index": id, "title": title, "is_on_screen": true, "bounds": {"x": x, "y": y, "width": w, "height": h}}))
                        .collect();
                    json!({"structuredContent": {"windows": windows}})
                }
                ("get_window_state", Some(p)) => {
                    let [x, y, w, h] = p.bounds;
                    let native = w * p.backing;
                    let shown = if args["max_image_dimension"] == 0 {
                        native
                    } else {
                        native.min(Wide::CAP)
                    };
                    self.frames.lock().unwrap().insert(p.id, native / shown);
                    let k = shown / w;
                    json!({"structuredContent": {
                        "screenshot_width": shown, "screenshot_height": h * k,
                        "window_bounds": {"x": x, "y": y, "width": w, "height": h}
                    }, "content": [{"type": "image", "data": B64.encode(rgb_png(vec![0; 3], [0, 0, 1, 1], None).unwrap())}]})
                }
                ("click" | "scroll" | "drag", Some(p)) => {
                    let Some(ratio) = self.frames.lock().unwrap().get(&p.id).copied() else {
                        return Err(format!(
                            "{tool}: window_never_read: No screenshot of window {} in this session: it has not been read yet. Call get_window_state(pid:{}, window_id:{}) and take x,y from that window's own screenshot; pixels read off another window's screenshot do not apply to it.",
                            p.id, p.pid, p.id
                        ));
                    };
                    let ([x, y, ..], backing) = (p.bounds, p.backing);
                    for (kx, ky) in [("x", "y"), ("from_x", "from_y"), ("to_x", "to_y")] {
                        if let Some((lx, ly)) = args[kx].as_f64().zip(args[ky].as_f64()) {
                            self.landed
                                .lock()
                                .unwrap()
                                .push((x + lx * ratio / backing, y + ly * ratio / backing));
                        }
                    }
                    json!({})
                }
                _ => json!({}),
            })
        }
    }

    async fn alternate<B: Access + 'static>(desk: &Desk<B, Arc<Duo>>, driver: &Duo, case: &str) {
        for window in ["abC", "abD"] {
            desk.run("desk_shot", json!({"window": window}))
                .await
                .unwrap();
        }
        for window in ["abC", "abD", "abC", "abD"] {
            desk.run(
                "desk_click",
                json!({"x": 400.0, "y": 300.0, "window": window}),
            )
            .await
            .unwrap();
        }
        for x in [300.0, 1300.0, 300.0, 1300.0] {
            desk.run("desk_click", json!({"x": x, "y": 200.0}))
                .await
                .unwrap();
        }
        assert_eq!(
            driver.landed(),
            [
                (200.0, 150.0),
                (1100.0, 150.0),
                (200.0, 150.0),
                (1100.0, 150.0),
                (300.0, 200.0),
                (1300.0, 200.0),
                (300.0, 200.0),
                (1300.0, 200.0)
            ],
            "{case}"
        );
    }

    struct Stack(Arc<Mutex<Vec<(String, Value)>>>, Mutex<Value>);

    impl Input for Stack {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": 1.0}}),
                "list_windows" => {
                    let mut doc = json!({"pid": 5, "window_id": 3, "layer": 0, "z_index": 1, "title": "Doc", "app_name": "TextEdit", "is_on_screen": true, "on_current_space": true, "space_ids": [8]});
                    for (k, v) in self.1.lock().unwrap().as_object().unwrap() {
                        doc[k] = v.clone();
                    }
                    json!({"structuredContent": {"windows": [
                        {"pid": 4, "window_id": 1, "layer": 0, "z_index": 3, "title": "Untitled - Notepad", "app_name": "Notepad", "is_on_screen": true, "on_current_space": true, "space_ids": [8], "bounds": {"x": 0.0, "y": 0.0, "width": 300.0, "height": 600.0}},
                        {"pid": 8, "window_id": 2, "layer": 0, "z_index": 2, "title": "Inbox", "app_name": "Mail", "is_on_screen": true, "on_current_space": true, "space_ids": [8], "bounds": {"x": 250.0, "y": 0.0, "width": 550.0, "height": 600.0}},
                        doc
                    ]}})
                }
                "get_window_state" => {
                    let mut v = window_state(400, 300);
                    v["content"] = png_content(400, 300, 200);
                    v
                }
                "click" | "type_text" => json!({
                    "content": [{"type": "text", "text": "Posted via CGEvent."}],
                    "structuredContent": {"effect": "unverifiable"}
                }),
                _ => json!({}),
            })
        }
    }

    fn doc_at(x: f64) -> Value {
        json!({"bounds": {"x": x, "y": 100.0, "width": 400.0, "height": 300.0}})
    }

    struct HiddenTty(Tty);

    impl Input for HiddenTty {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let mut out = self.0.call(tool, args).await?;
            if tool == "list_windows" {
                out["structuredContent"]["windows"][0]["is_on_screen"] = false.into();
            }
            Ok(out)
        }
    }

    struct Tty(Arc<Mutex<Vec<(String, Value)>>>, &'static str, &'static str);

    impl Input for Tty {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let quiet = args["text"] == self.1;
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 5, "window_id": 3, "layer": 0, "z_index": 1, "title": "Doc", "app_name": "TextEdit", "is_on_screen": true, "on_current_space": true, "space_ids": [8]}
                ]}}),
                "type_text" if quiet => json!({
                    "content": [{"type": "text", "text": self.2}],
                    "structuredContent": {"effect": "unverifiable"}
                }),
                "type_text" => json!({
                    "content": [{"type": "text", "text": if self.2.contains(TERMINAL) { "Typed 1 char(s) (terminal emulator)." } else { "Typed 1 char(s)." }}],
                    "structuredContent": {"effect": "confirmed"}
                }),
                _ => json!({}),
            })
        }
    }

    struct HiddenTwin(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for HiddenTwin {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let window = args["window_id"].as_i64();
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": 1.0}}),
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 9, "window_id": 100, "layer": 0, "z_index": 2, "title": "\u{5fae}\u{4fe1}", "app_name": "WeChat", "is_on_screen": true, "on_current_space": true, "space_ids": [8], "bounds": {"x": -1416.0, "y": 0.0, "width": 846.0, "height": 774.0}},
                    {"pid": 9, "window_id": 200, "layer": 0, "z_index": 1, "title": "\u{5fae}\u{4fe1}", "app_name": "WeChat", "is_on_screen": false, "on_current_space": true, "space_ids": [8], "bounds": {"x": 0.0, "y": 0.0, "width": 280.0, "height": 380.0}},
                    {"pid": 5, "window_id": 300, "layer": 0, "z_index": 0, "title": "Doc", "app_name": "TextEdit", "is_on_screen": false, "on_current_space": true, "space_ids": [8], "bounds": {"x": 0.0, "y": 0.0, "width": 500.0, "height": 400.0}}
                ]}}),
                "get_window_state" if window == Some(200) => json!({"structuredContent": {
                    "background_input": {"routes": [{"route": "window_pointer", "status": "refused"}]}
                }}),
                "get_window_state" => window_state(846, 774),
                "click" => json!({"structuredContent": {"effect": "unverifiable"}}),
                _ => json!({}),
            })
        }
    }

    fn tools(calls: &Mutex<Vec<(String, Value)>>) -> Vec<String> {
        calls
            .lock()
            .unwrap()
            .iter()
            .map(|(t, _)| t.clone())
            .filter(|t| t != "get_desktop_state")
            .collect()
    }

    fn sent(calls: &Mutex<Vec<(String, Value)>>, tool: &str) -> Vec<Value> {
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t == tool)
            .map(|(_, a)| a.clone())
            .collect()
    }

    fn whole_lists(calls: &Mutex<Vec<(String, Value)>>) -> Vec<Value> {
        let mut lists = sent(calls, "list_windows");
        lists.retain(|a| a["pid"].is_null());
        lists
    }

    fn front(pid: i64, window: i64) -> Value {
        json!({"pid": pid, "window_id": window})
    }

    fn inbox_pointers() -> [(&'static str, Value); 3] {
        [
            (
                "desk_click",
                json!({"x": 300.0, "y": 250.0, "window": "Inbox", "pid": 8}),
            ),
            (
                "desk_scroll",
                json!({"direction": "down", "x": 300.0, "y": 250.0, "window": "Inbox", "pid": 8}),
            ),
            (
                "desk_drag",
                json!({"x": 200.0, "y": 100.0, "to_x": 400.0, "to_y": 150.0, "window": "Inbox", "pid": 8}),
            ),
        ]
    }

    async fn focus_id<B: Access + 'static, D: Input + Sync>(
        desk: &Desk<B, D>,
        id: &str,
    ) -> Result<Output, String> {
        let args = json!({"window": "Untitled - Notepad", "pid": 4, "id": id});
        desk.run("desk_focus", args).await
    }

    async fn ran<B: Access + 'static, D: Input + Sync>(
        desk: &Desk<B, D>,
        tool: &str,
        args: Value,
    ) -> Value {
        let call = format!("{tool} {args}");
        match desk.run(tool, args).await {
            Ok(out) => serde_json::from_str(&out.text).unwrap(),
            Err(e) => panic!("{call}: {e}"),
        }
    }

    fn refused(r: Result<Output, String>) -> bool {
        r.err()
            .is_some_and(|e| e.contains("not in the app allowlist"))
    }

    fn note(out: Output) -> String {
        let v: Value = serde_json::from_str(&out.text).unwrap();
        v["unverified"].as_str().unwrap_or_default().to_owned()
    }

    const LOCKED_REFUSAL: &str = "locked_input cannot focus by x,y: the focus click is pointer input, which the lock leaves blind. Address the window alone";

    async fn click_one_of_twins(title: &'static str, fake: fn() -> Result<Fake, String>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk =
            Desk::new(fake, Twins(Arc::clone(&calls), 900.0, title, 0.0), Os::Mac).background(true);
        desk.run("desk_act", json!({"id": "ok", "action": "click"}))
            .await
            .unwrap();
        let clicks = sent(&calls, "click");
        assert_eq!(
            (clicks.len(), &clicks[0]["window_id"]),
            (1, &json!(1)),
            "{title:?} {clicks:?}"
        );
        let calls = Arc::new(Mutex::new(Vec::new()));
        let desk =
            Desk::new(fake, Twins(Arc::clone(&calls), 0.0, title, 0.0), Os::Mac).background(true);
        let err = desk
            .run("desk_act", json!({"id": "ok", "action": "click"}))
            .await
            .unwrap_err();
        assert!(err.contains("own window is ambiguous"), "{title:?} {err}");
        assert!(sent(&calls, "click").is_empty(), "{title:?}");
    }

    struct Slow(Arc<Mutex<Vec<String>>>);

    impl Input for Slow {
        async fn call(&self, _: &str, args: Value) -> Result<Value, String> {
            let typed = args["key"]
                .as_str()
                .or(args["text"].as_str())
                .unwrap_or_default();
            let n = typed.chars().count().max(1) as u64;
            self.0.lock().unwrap().push(typed.to_owned());
            tokio::time::sleep(Duration::from_millis(5 * n)).await;
            Ok(json!({}))
        }
    }

    struct NoFront(Behind);

    impl Input for NoFront {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if tool == "bring_to_front" {
                return Err(format!(
                    "bring_to_front: foreground_unavailable{}1",
                    crate::driver::ACTUAL_FRONT
                ));
            }
            self.0.call(tool, args).await
        }
    }

    struct Screen(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for Screen {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args.clone()));
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": 2.0}}),
                "list_windows" if args["pid"] == 9 => json!({"structuredContent": {"windows": [
                    {"pid": 9, "window_id": 43, "app_name": "Panel", "layer": 3, "z_index": 31, "bounds": {"x": 100.0, "y": 50.0, "width": 200.0, "height": 100.0}}
                ]}}),
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 7, "window_id": 40, "layer": 0, "z_index": 5, "bounds": {"x": 100.0, "y": 50.0, "width": 300.0, "height": 200.0}},
                    {"pid": 8, "window_id": 41, "layer": 0, "z_index": 9, "bounds": {"x": 140.0, "y": 60.0, "width": 50.0, "height": 50.0}},
                    {"pid": 9, "window_id": 42, "layer": 25, "z_index": 30, "bounds": {"x": 0.0, "y": 0.0, "width": 2000.0, "height": 30.0}}
                ]}}),
                "get_window_state" if args["window_id"] == 40 => json!({"structuredContent": {
                    "screenshot_width": 450, "screenshot_height": 300,
                    "window_bounds": {"x": 100.0, "y": 50.0, "width": 300.0, "height": 200.0}
                }}),
                "get_window_state" => json!({"structuredContent": {
                    "screenshot_width": 100, "screenshot_height": 100,
                    "window_bounds": {"x": 140.0, "y": 60.0, "width": 50.0, "height": 50.0}
                }}),
                _ => json!({}),
            })
        }
    }

    struct Sized(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for Sized {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": 2.0}}),
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 40, "title": "Untitled - Notepad", "app_name": "Notepad", "bounds": {"x": 100.0, "y": 50.0, "width": 300.0, "height": 200.0}}
                ]}}),
                "get_window_state" => json!({"structuredContent": {
                    "screenshot_width": 600, "screenshot_height": 400,
                    "window_bounds": {"x": 100.0, "y": 50.0, "width": 300.0, "height": 200.0}
                }}),
                _ => json!({}),
            })
        }
    }

    #[derive(Default)]
    struct Reads {
        reads: Mutex<usize>,
        clicks: Mutex<usize>,
        forget: Mutex<bool>,
        scale: Mutex<Option<f64>>,
    }

    impl Input for Arc<Reads> {
        async fn call(&self, tool: &str, _: Value) -> Result<Value, String> {
            Ok(match tool {
                "get_desktop_state" => {
                    json!({"structuredContent": {"scale_factor": *self.scale.lock().unwrap()}})
                }
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 7, "window_id": 40, "layer": 0, "z_index": 5, "bounds": {"x": 0.0, "y": 0.0, "width": 300.0, "height": 200.0}}
                ]}}),
                "get_window_state" => {
                    *self.reads.lock().unwrap() += 1;
                    json!({"structuredContent": {
                        "screenshot_width": 300, "screenshot_height": 200,
                        "window_bounds": {"x": 0.0, "y": 0.0, "width": 300.0, "height": 200.0}
                    }})
                }
                "click" => {
                    *self.clicks.lock().unwrap() += 1;
                    if std::mem::take(&mut *self.forget.lock().unwrap()) {
                        return Err("screenshot_context_missing: window_never_read".into());
                    }
                    json!({})
                }
                _ => json!({}),
            })
        }
    }

    struct Sheet(Arc<Mutex<Vec<Value>>>);

    impl Input for Sheet {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            Ok(match tool {
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 7, "window_id": 491, "layer": 0, "z_index": 7, "bounds": {"x": 0.0, "y": 0.0, "width": 390.0, "height": 332.0}}
                ]}}),
                "get_window_state" => json!({"structuredContent": {
                    "screenshot_width": 390, "screenshot_height": 332,
                    "window_bounds": {"x": 0.0, "y": 0.0, "width": 390.0, "height": 332.0},
                    "background_input": {"routes": [
                        {"route": "accessibility", "status": "refused"},
                        {"route": "window_pointer", "status": "refused"}
                    ]}
                }}),
                "click" => {
                    self.0.lock().unwrap().push(args);
                    json!({})
                }
                _ => json!({}),
            })
        }
    }

    struct NoConnection(Arc<Mutex<Vec<Value>>>);

    impl Input for NoConnection {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            Ok(match tool {
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 7, "window_id": 40, "layer": 0, "z_index": 5, "bounds": {"x": 0.0, "y": 0.0, "width": 300.0, "height": 200.0}}
                ]}}),
                "get_window_state" => json!({"structuredContent": {
                    "screenshot_width": 300, "screenshot_height": 200,
                    "window_bounds": {"x": 0.0, "y": 0.0, "width": 300.0, "height": 200.0}
                }}),
                "click" if args.get("window_id").is_some() => {
                    return Err(
                        "click: Background input is not available for pid 7: the WindowServer \
                        connection is invalid (SLPSPostEventRecordTo returned 1002). Run the \
                        app-bundle daemon: `open -n -g -a CuaDriver --args serve`."
                            .into(),
                    );
                }
                "click" => {
                    self.0.lock().unwrap().push(args);
                    json!({})
                }
                _ => json!({}),
            })
        }
    }

    struct Launches(Arc<Mutex<Vec<Value>>>);

    impl Input for Launches {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if tool == "launch_app" {
                self.0.lock().unwrap().push(args.clone());
                match args["urls"][0].as_str() {
                    Some("https://closed.test") => {
                        return Err(format!("launch_app: {}", crate::driver::CLOSED));
                    }
                    Some("https://cut.test") => {
                        return Err(format!(
                            "cua-driver launch_app {}",
                            crate::driver::TIMED_OUT
                        ));
                    }
                    Some("https://failed.test") => {
                        return Err(
                            "launch_app: Launch failed: the launch callback timed out".into()
                        );
                    }
                    Some("https://several.test") if args["name"] == "Chrome" => {
                        return Err("launch_app: The name 'Chrome' matches several installed macOS apps: Google Chrome, Google Chrome Canary. Pass one of these names or a bundle_id.".into());
                    }
                    _ => {}
                }
                if args["name"] == "Chrome" {
                    return Err(
                        "launch_app: No installed macOS app found for name 'Chrome'.".into(),
                    );
                }
            }
            Ok(json!({"content": [{"type": "text", "text": "Launched"}]}))
        }
    }

    struct Page;

    impl Access for Page {
        idle!(tree ancestors at act_ok close);

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Ok(vec![
                frame("7/1", "Form - Chrome", 7, true, Some("Google Chrome")),
                frame("9/1", "Vault", 9, false, Some("1Password")),
            ])
        }

        fn node(&mut self, id: &str, _: Extras, _: usize) -> Result<Node, String> {
            Ok(Node {
                id: id.into(),
                role: "document",
                ..Node::default()
            })
        }

        fn web_of(&mut self, id: &str) -> Result<(Option<String>, Option<String>), String> {
            Ok((Some(format!("https://shop.test/{id}")), Some("pay".into())))
        }

        fn web(&mut self, _: u32, on: bool) -> Result<bool, String> {
            Ok(PAGE_LIT.swap(on, Ordering::SeqCst))
        }

        fn bundle_name(&mut self, app: &str) -> Result<Option<String>, String> {
            Ok((app == "Chrome").then(|| "Google Chrome".to_owned()))
        }
    }

    struct Scrollback;

    impl Access for Scrollback {
        idle!(ancestors at act_ok close);

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Ok(Vec::new())
        }

        fn tree(&mut self, _: &Frame, _: Extras) -> Result<Tree, String> {
            Err("no tree".into())
        }

        fn node(&mut self, id: &str, extras: Extras, chars: usize) -> Result<Node, String> {
            Ok(Node {
                id: id.into(),
                role: "document",
                value: Some(clip(
                    match id {
                        "long" => format!("{}中🙂end", "a".repeat(READ_CHARS)),
                        _ => "b".repeat(READ_CHARS),
                    },
                    chars,
                    extras.tail,
                )),
                name: "n".repeat(100),
                ..Node::default()
            })
        }
    }

    struct Sibling;

    impl Access for Sibling {
        as_apps!();

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            let mut frames = Apps.frames()?;
            frames.push(frame("8/3", "Other - Mail", 8, false, Some("Mail")));
            Ok(frames)
        }
    }

    struct Apps;

    struct Localized;

    impl Access for Localized {
        as_apps!();

        fn foreground(&mut self) -> Option<i64> {
            Apps.foreground()
        }

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            let mut frames = Apps.frames()?;
            frames[0].app = Some("记事本".into());
            frames[0].bundle = Some("Notepad".into());
            frames[0].number = Some(1);
            Ok(frames)
        }

        fn chromium(&mut self, pid: u32) -> bool {
            Apps.chromium(pid)
        }

        fn off_space(&mut self) -> Vec<Frame> {
            Apps.off_space()
        }

        fn keyboard_focus(&mut self, pid: u32) -> Result<Option<Node>, String> {
            Apps.keyboard_focus(pid)
        }

        fn menu_at(&mut self, x: i32, y: i32) -> Result<Option<String>, String> {
            Apps.menu_at(x, y)
        }

        fn pid_at(&mut self, x: i32, y: i32) -> Result<Option<u32>, String> {
            Apps.pid_at(x, y)
        }

        fn pid_of(&mut self, id: &str) -> Result<Option<u32>, String> {
            Apps.pid_of(id)
        }
    }

    impl Access for Apps {
        idle!(tree act_ok close);

        fn foreground(&mut self) -> Option<i64> {
            Some(1)
        }

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Ok(vec![
                frame("4/1", "Untitled - Notepad", 4, true, Some("Notepad.exe")),
                frame("8/1", "Inbox", 8, false, Some("Mail")),
            ])
        }

        fn chromium(&mut self, pid: u32) -> bool {
            pid == 8
        }

        fn off_space(&mut self) -> Vec<Frame> {
            vec![Frame {
                space: Some("other"),
                ..frame("84080", "\u{5fae}\u{4fe1}", 9, false, Some("WeChat"))
            }]
        }

        fn node(&mut self, id: &str, _: Extras, _: usize) -> Result<Node, String> {
            match id {
                "4/5" => Ok(Node {
                    id: id.into(),
                    role: "button",
                    states: vec!["showing"],
                    bounds: Some([680, 190, 40, 20]),
                    ..Node::default()
                }),
                "4/1" => Ok(Node {
                    id: id.into(),
                    role: "window",
                    states: vec!["showing"],
                    ..Node::default()
                }),
                _ => Err(format!("no node {id}")),
            }
        }

        fn keyboard_focus(&mut self, _: u32) -> Result<Option<Node>, String> {
            Ok(Some(Node {
                role: "textbox",
                ..Node::default()
            }))
        }

        fn ancestors(&mut self, id: &str) -> Result<Vec<String>, String> {
            Ok(if id == "4/5" {
                vec!["4/1".into()]
            } else {
                Vec::new()
            })
        }

        fn at(&mut self, _: &str, x: i32, y: i32) -> Result<Option<String>, String> {
            Ok(match (x, y) {
                (5, 5) => Some("8/3".into()),
                (700, 200) => Some("4/5".into()),
                _ => None,
            })
        }

        fn menu_at(&mut self, x: i32, y: i32) -> Result<Option<String>, String> {
            Ok(((x, y) == (100, 800)).then(|| "8/9".into()))
        }

        fn pid_at(&mut self, x: i32, y: i32) -> Result<Option<u32>, String> {
            Ok(Some(if (x, y) == (50, 600) { 12 } else { 4 }))
        }

        fn pid_of(&mut self, id: &str) -> Result<Option<u32>, String> {
            Ok(id.split('/').next().and_then(|p| p.parse().ok()))
        }
    }

    #[derive(Default)]
    struct Decorated(Vec<Vec<u32>>);

    impl Access for Decorated {
        as_apps!();

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Apps.frames()
        }

        fn frame_extents(&mut self, windows: &[u32]) -> Vec<[u32; 4]> {
            self.0.push(windows.to_vec());
            windows.iter().map(|_| [100, 0, 0, 100]).collect()
        }
    }

    fn long() -> Stub {
        Stub::of(vec![
            Frame {
                number: Some(41),
                ..frame("4/1", LONG_TITLE, 4, false, Some("Google Chrome"))
            },
            Frame {
                number: Some(42),
                ..frame(
                    "4/2",
                    "New Tab - Google Chrome \u{2013} Home",
                    4,
                    false,
                    Some("Google Chrome"),
                )
            },
        ])
    }

    struct Elided(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for Elided {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 41, "layer": 0, "z_index": 1, "is_on_screen": true, "title": "Example Competitive Analy\u{2026}(October 2026) - Example Docs", "app_name": "Google Chrome", "bounds": {"x": 0.0, "y": 0.0, "width": 800.0, "height": 600.0}},
                    {"pid": 4, "window_id": 42, "layer": 0, "z_index": 2, "is_on_screen": true, "title": "New Tab", "app_name": "Google Chrome", "bounds": {"x": 40.0, "y": 40.0, "width": 800.0, "height": 600.0}}
                ]}}),
                _ => json!({}),
            })
        }
    }

    struct Chat(&'static str);

    impl Access for Chat {
        idle!(tree ancestors at act_ok close);

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Ok(vec![frame(
                "4/1",
                "Untitled - Notepad",
                4,
                false,
                Some("Notepad"),
            )])
        }

        fn node(&mut self, id: &str, _: Extras, _: usize) -> Result<Node, String> {
            Err(format!("no node {id}"))
        }

        fn keyboard_focus(&mut self, pid: u32) -> Result<Option<Node>, String> {
            Ok((pid == 4).then(|| Node {
                id: "4/7".into(),
                role: self.0,
                name: "Message".into(),
                bounds: Some([100, 500, 800, 100]),
                ..Node::default()
            }))
        }
    }

    struct Secret(bool, usize);

    impl Secret {
        fn field(&self) -> Node {
            Node {
                id: "4/7".into(),
                role: "textbox",
                name: "Password".into(),
                states: if self.0 {
                    vec!["focused", "protected"]
                } else {
                    vec!["focused"]
                },
                value: (!self.0).then(|| "hello".to_owned()),
                bounds: Some([100, 500, 800, 100]),
                ..Node::default()
            }
        }
    }

    impl Access for Secret {
        idle!(tree ancestors at act_ok close);

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Ok(vec![frame(
                "4/1",
                "Untitled - Notepad",
                4,
                true,
                Some("Notepad"),
            )])
        }

        fn focused(&mut self, _: &Frame, _: Duration) -> Result<Option<String>, String> {
            Ok(Some("4/7".into()))
        }

        fn node(&mut self, _: &str, _: Extras, _: usize) -> Result<Node, String> {
            self.1 += 1;
            Ok(self.field())
        }

        fn keyboard_focus(&mut self, pid: u32) -> Result<Option<Node>, String> {
            Ok((pid == 4).then(|| self.field()))
        }
    }

    struct Desktop(Arc<Mutex<Vec<String>>>);

    impl Input for Desktop {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if args["metadata_only"] == "display" {
                return Ok(json!({"structuredContent": {"scale_factor": 1.0}}));
            }
            self.0.lock().unwrap().push(tool.to_owned());
            Ok(match tool {
                "launch_app" => {
                    json!({"content": [{"type": "text", "text": "Launched TextEdit (pid 7) in background."}], "structuredContent": {"pid": 7}})
                }
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 98, "window_id": 4, "layer": 0, "z_index": 4, "title": "Cua.AgentCursorOverlay.default", "bounds": {"x": 0.0, "y": 900.0, "width": 100.0, "height": 100.0}},
                    {"pid": 4, "window_id": 1, "layer": 0, "z_index": 1, "bounds": {"x": 0.0, "y": 0.0, "width": 1000.0, "height": 1000.0}},
                    {"pid": 8, "window_id": 2, "layer": 0, "z_index": 2, "bounds": {"x": 500.0, "y": 0.0, "width": 500.0, "height": 500.0}}
                ]}}),
                "get_desktop_state" => {
                    let mut v = json!({"structuredContent": {"screenshot_width": 10, "screenshot_original_width": 1000}});
                    v["content"] = png_content(10, 10, 255);
                    v
                }
                _ => json!({}),
            })
        }
    }

    struct Layered;

    impl Access for Layered {
        as_apps!();

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Apps.frames()
        }

        fn floating() -> Vec<Value> {
            vec![
                floating(8, 3, [400.0, 0.0, 100.0, 100.0]),
                floating(4, 2, [100.0, 0.0, 500.0, 100.0]),
                floating(8, 1, [0.0, 0.0, 300.0, 200.0]),
                floating(30, 0, [0.0, 500.0, 200.0, 100.0]),
            ]
        }
    }

    struct Scripted;

    impl Access for Scripted {
        as_apps!();

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Apps.frames()
        }

        fn floating() -> Vec<Value> {
            lock(&FLOATING).pop_front().unwrap()
        }
    }

    fn floating(pid: u32, z: i64, [x, y, width, height]: [f64; 4]) -> Value {
        json!({"pid": pid, "window_id": 30 + z, "layer": 3, "z_index": z, "bounds": {"x": x, "y": y, "width": width, "height": height}})
    }

    struct Titled(Desktop, [f64; 3], AtomicUsize, bool);

    impl Input for Titled {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            match tool {
                "list_windows" => {
                    self.0.0.lock().unwrap().push(tool.to_owned());
                    let x = self.1[usize::from(self.2.fetch_add(1, Ordering::SeqCst) > 0)];
                    Ok(json!({"structuredContent": {"windows": [
                        {"pid": 4, "window_id": 1, "layer": 0, "z_index": 1, "title": "Untitled - Notepad", "bounds": {"x": x, "y": self.1[2], "width": 800.0, "height": 800.0}},
                        {"pid": 8, "window_id": 2, "layer": 0, "z_index": 2, "title": "Inbox", "bounds": {"x": 500.0, "y": 0.0, "width": 500.0, "height": 500.0}}
                    ]}}))
                }
                "get_window_state" => {
                    let mut v = self.0.call("get_desktop_state", args).await?;
                    v["structuredContent"] = json!({
                        "screenshot_width": 10, "screenshot_height": 10,
                        "window_bounds": {"x": self.1[0], "y": self.1[2], "width": 800.0, "height": 800.0},
                        "screenshot_composited": self.3
                    });
                    self.0.0.lock().unwrap().pop();
                    Ok(v)
                }
                _ => self.0.call(tool, args).await,
            }
        }
    }

    struct Retina(Desktop, Arc<Mutex<Vec<Value>>>);

    impl Input for Retina {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.1
                .lock()
                .unwrap()
                .push(json!({"tool": tool, "args": args}));
            match tool {
                "get_desktop_state" if args["metadata_only"] == "display" => Ok(
                    json!({"structuredContent": {"width": 1280, "height": 800, "scale_factor": 2.0}}),
                ),
                _ => self.0.call(tool, args).await,
            }
        }
    }

    struct Launched;

    impl Access for Launched {
        idle!(tree ancestors at act_no close);

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Ok(if LAUNCHED.load(Ordering::SeqCst) {
                vec![frame("7/1", "Untitled", 7, true, Some("TextEdit"))]
            } else {
                Vec::new()
            })
        }

        fn node(&mut self, id: &str, _: Extras, _: usize) -> Result<Node, String> {
            Err(format!("element {id} is gone"))
        }
    }

    struct Launcher(Arc<Mutex<Vec<String>>>);

    impl Input for Launcher {
        async fn call(&self, tool: &str, _: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push(tool.to_owned());
            Ok(match tool {
                "launch_app" => {
                    LAUNCHED.store(true, Ordering::SeqCst);
                    json!({"content": [{"type": "text", "text": "Launched TextEdit (pid 7) in background."}]})
                }
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 7, "window_id": 9, "title": "Untitled", "app_name": "TextEdit"}
                ]}}),
                "bring_to_front" => json!({"structuredContent": {
                    "path": "already_front", "observed": {"workspace_frontmost_pid": 3}
                }}),
                _ => json!({}),
            })
        }
    }

    fn pixels(out: &Output) -> Vec<[u8; 3]> {
        let png = B64.decode(out.image_b64.as_deref().unwrap()).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(png))
            .read_info()
            .unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        buf[..info.buffer_size()]
            .chunks(3)
            .map(|p| [p[0], p[1], p[2]])
            .collect()
    }

    async fn wait_on<B: Access + 'static>(
        desk: &Desk<B, Slow>,
        timeout_ms: u64,
    ) -> (Value, Duration) {
        let since = ran(desk, "desk_windows", json!({})).await;
        let started = desk.now();
        let out = desk
            .run(
                "desk_wait",
                json!({"since": since, "timeout_ms": timeout_ms}),
            )
            .await
            .unwrap();
        (
            serde_json::from_str(&out.text).unwrap(),
            desk.now() - started,
        )
    }

    fn slow_desk(open: fn() -> Result<Stub, String>) -> Desk<Stub, Slow> {
        Desk::new(open, Slow(Arc::default()), Os::Mac)
    }

    async fn clocked(mut desk: Desk<Stub, Slow>) -> Desk<Stub, Slow> {
        desk.skew = desk
            .access
            .run(CALL_LIMIT, (), |b| {
                Ok(b.opens.as_ref().map(|o| o.skew.clone()).unwrap_or_default())
            })
            .await
            .unwrap();
        desk
    }

    async fn hints_ended(desk: &Desk<Stub, Slow>) -> usize {
        desk.access
            .run(CALL_LIMIT, (), |b| Ok(b.hints_ended))
            .await
            .unwrap()
    }

    async fn hint_read(desk: &Desk<Stub, Slow>) {
        tokio::time::timeout(WAIT_MAX, async {
            while desk
                .access
                .run(CALL_LIMIT, (), |b| Ok(b.opens.as_ref().map_or(0, |o| o.t)))
                .await
                .unwrap()
                == 0
            {
                tokio::time::sleep(WAIT_POLL).await;
            }
        })
        .await
        .expect("the wait never read the hint");
    }

    async fn drop_once_set(set: &AtomicBool, call: impl Future, what: &str) {
        let mut call = std::pin::pin!(call);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !set.load(Ordering::SeqCst) {
                assert!(
                    tokio::time::timeout(Duration::from_millis(10), &mut call)
                        .await
                        .is_err()
                );
            }
        })
        .await
        .expect(what);
    }

    async fn lists(desk: &Desk<Stub, Slow>) -> usize {
        desk.access
            .run(CALL_LIMIT, (), |b| {
                Ok(b.opens.as_ref().map_or(0, |o| o.lists))
            })
            .await
            .unwrap()
    }

    struct Pair;

    impl Input for Pair {
        async fn call(&self, tool: &str, _: Value) -> Result<Value, String> {
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": 1.0}}),
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 5, "window_id": 1, "layer": 0, "z_index": 1, "title": "Untitled", "bounds": {"x": 0.0, "y": 0.0, "width": 400.0, "height": 300.0}},
                    {"pid": 5, "window_id": 2, "layer": 0, "z_index": 2, "title": "Untitled", "bounds": {"x": 500.0, "y": 0.0, "width": 400.0, "height": 300.0}},
                    {"pid": 5, "window_id": 3, "layer": 0, "z_index": 3, "title": "Untitled", "bounds": {"x": 400.0, "y": 0.0, "width": 100.0, "height": 300.0}}
                ]}}),
                _ => json!({}),
            })
        }
    }

    struct TwinFrames;

    impl Access for TwinFrames {
        idle!(tree ancestors act_no close);

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Ok(vec![
                frame("5/a", "Untitled", 5, true, Some("Mousepad")),
                frame("5/b", "Untitled", 5, false, Some("Mousepad")),
            ])
        }

        fn node(&mut self, id: &str, _: Extras, _: usize) -> Result<Node, String> {
            let bounds = match id {
                "5/a" => Some([0, 0, 400, 300]),
                "5/b" => Some([500, 0, 400, 300]),
                _ => None,
            };
            Ok(Node {
                id: id.into(),
                role: "button",
                bounds,
                ..Node::default()
            })
        }

        fn at(&mut self, window: &str, _: i32, _: i32) -> Result<Option<String>, String> {
            Ok((window == "5/b").then(|| "5/b1".into()))
        }

        fn pid_of(&mut self, _: &str) -> Result<Option<u32>, String> {
            Ok(Some(5))
        }
    }

    async fn at_window(desk: &Desk<Apps, Desktop>, x: i32, y: i32) -> Result<Value, String> {
        let out = desk.run("desk_at", json!({"x": x, "y": y})).await?;
        let v: Value = serde_json::from_str(&out.text).unwrap();
        Ok(v["window"]["title"].clone())
    }

    struct Shifting(std::sync::atomic::AtomicUsize);

    impl Input for Shifting {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            if args["metadata_only"] == "display" {
                return Ok(json!({"structuredContent": {"scale_factor": 1.0}}));
            }
            let captures = self.0.load(Ordering::Relaxed);
            Ok(match tool {
                "list_windows" => {
                    let pid = if captures == 0 { 8 } else { 4 };
                    json!({"structuredContent": {"windows": [
                        {"pid": pid, "window_id": pid, "layer": 0, "z_index": 1, "bounds": {"x": 0.0, "y": 0.0, "width": 10.0, "height": 10.0}}
                    ]}})
                }
                "get_desktop_state" => {
                    self.0.fetch_add(1, Ordering::Relaxed);
                    let shade = if captures == 0 { 255 } else { 128 };
                    let mut v = json!({"structuredContent": {"screenshot_width": 10}});
                    v["content"] = png_content(10, 10, shade);
                    v
                }
                _ => json!({}),
            })
        }
    }

    struct Churning(Desktop, AtomicUsize);

    impl Input for Churning {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let mut v = self.0.call(tool, args).await?;
            if tool == "list_windows" {
                let x = self.1.fetch_add(1, Ordering::SeqCst) as f64;
                v["structuredContent"]["windows"][1]["bounds"]["x"] = x.into();
            }
            Ok(v)
        }
    }

    struct Listed(
        Arc<Mutex<Vec<(String, Value)>>>,
        &'static [(i64, &'static str, f64)],
    );

    impl Input for Listed {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": 1.0}}),
                "list_windows" => {
                    let windows: Vec<Value> = self
                        .1
                        .iter()
                        .map(|&(id, title, x)| json!({"pid": 4, "window_id": id, "layer": 0, "z_index": id, "title": title, "bounds": {"x": x, "y": 0.0, "width": 800.0, "height": 600.0}}))
                        .collect();
                    json!({"structuredContent": {"windows": windows}})
                }
                "get_window_state" => window_state(800, 600),
                _ => json!({}),
            })
        }
    }

    struct LoneDoc;

    impl Access for LoneDoc {
        idle!(tree ancestors at act_ok close);

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Ok(vec![frame(
                "w1",
                "Untitled - Notepad",
                4,
                true,
                Some("Notepad"),
            )])
        }

        fn node(&mut self, id: &str, _: Extras, _: usize) -> Result<Node, String> {
            Ok(Node {
                id: id.into(),
                role: "window",
                bounds: Some([0, 0, 800, 600]),
                ..Node::default()
            })
        }
    }

    struct ParentDialog;

    impl Access for ParentDialog {
        idle!(tree act_ok close);

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            Ok(vec![
                frame("main", "Untitled - Notepad", 4, true, Some("Notepad")),
                Frame {
                    role: "dialog",
                    ..frame("dlg", "", 4, false, Some("Notepad"))
                },
            ])
        }

        fn node(&mut self, id: &str, _: Extras, _: usize) -> Result<Node, String> {
            Ok(Node {
                id: id.into(),
                role: "button",
                ..Node::default()
            })
        }

        fn ancestors(&mut self, id: &str) -> Result<Vec<String>, String> {
            Ok(id
                .split_once('/')
                .map(|(w, _)| vec![w.to_owned()])
                .unwrap_or_default())
        }

        fn pid_of(&mut self, _: &str) -> Result<Option<u32>, String> {
            Ok(Some(4))
        }

        fn at(&mut self, window: &str, _: i32, _: i32) -> Result<Option<String>, String> {
            Ok(Some(format!("{window}/ok")))
        }
    }

    struct DialogOver;

    impl Input for DialogOver {
        async fn call(&self, tool: &str, _: Value) -> Result<Value, String> {
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": 1.0}}),
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 1, "layer": 0, "z_index": 1, "title": "Untitled - Notepad", "bounds": {"x": 0.0, "y": 0.0, "width": 800.0, "height": 600.0}},
                    {"pid": 4, "window_id": 2, "layer": 0, "z_index": 2, "title": "", "bounds": {"x": 0.0, "y": 0.0, "width": 200.0, "height": 100.0}}
                ]}}),
                _ => json!({}),
            })
        }
    }

    struct TwinDocs {
        numbered: bool,
        apart: bool,
        flipped: bool,
        closed: Vec<(String, Option<u32>)>,
    }

    impl TwinDocs {
        fn new(numbered: bool, apart: bool, flipped: bool) -> Self {
            Self {
                numbered,
                apart,
                flipped,
                closed: Vec::new(),
            }
        }
    }

    impl Access for TwinDocs {
        idle!(tree act_ok);

        fn frames(&mut self) -> Result<Vec<Frame>, String> {
            let doc = |id: &str, n: u32, active| Frame {
                number: self.numbered.then_some(n),
                ..frame(id, "Untitled - Notepad", 4, active, Some("Notepad"))
            };
            let mut frames = vec![doc("w1", 1, true), doc("w3", 3, false)];
            if self.flipped {
                frames.reverse();
            }
            Ok(frames)
        }

        fn node(&mut self, id: &str, _: Extras, _: usize) -> Result<Node, String> {
            let x = if id == "w3" && self.apart { 900 } else { 0 };
            Ok(Node {
                id: id.into(),
                role: "window",
                bounds: Some([x, 0, 800, 600]),
                states: vec!["showing"],
                ..Node::default()
            })
        }

        fn ancestors(&mut self, id: &str) -> Result<Vec<String>, String> {
            Ok(match id.strip_prefix('b') {
                Some(n) => vec![format!("w{n}")],
                None => Vec::new(),
            })
        }

        fn pid_of(&mut self, _: &str) -> Result<Option<u32>, String> {
            Ok(Some(4))
        }

        fn foreground(&mut self) -> Option<i64> {
            (!self.numbered).then_some(1)
        }

        fn at(&mut self, window: &str, _: i32, _: i32) -> Result<Option<String>, String> {
            Ok(window.strip_prefix('w').map(|n| format!("b{n}")))
        }

        fn close(&mut self, frame: &Frame) -> Result<(), String> {
            self.closed.push((frame.id.clone(), frame.number));
            Ok(())
        }
    }

    struct TwoWindows(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for TwoWindows {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"window_id": 1, "title": "Report - Writer", "pid": 4},
                    {"window_id": 2, "title": "Report - Writer", "pid": 8}
                ]}}),
                _ => json!({}),
            })
        }
    }

    struct Pathed(Wheel);

    impl Input for Pathed {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let out = self.0.call(tool, args).await?;
            Ok(match tool {
                "bring_to_front" => json!({"structuredContent": {
                    "path": "activate",
                    "observed": {"workspace_frontmost_pid": 4}
                }}),
                _ => out,
            })
        }
    }

    struct Wheel(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for Wheel {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let own = args["pid"] == 4;
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": 2.0}}),
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 1, "layer": 0, "z_index": 1, "title": "Untitled - Notepad", "bounds": {"x": 0.0, "y": 0.0, "width": 400.0, "height": 300.0}},
                    {"pid": 8, "window_id": 2, "layer": 0, "z_index": 2, "title": "Inbox", "bounds": {"x": 500.0, "y": 0.0, "width": 300.0, "height": 300.0}},
                    {"pid": 4, "window_id": 3, "layer": 0, "z_index": 3, "title": "Find", "bounds": {"x": 100.0, "y": 400.0, "width": 200.0, "height": 100.0}},
                    {"pid": 98, "window_id": 9, "layer": 25, "z_index": 9, "title": "Menu"}
                ]}}),
                "bring_to_front" => json!({"structuredContent": {
                    "previous_fg_hwnd": "0x1", "now_fg_hwnd": if own { "0x1" } else { "0x2" }
                }}),
                _ => json!({}),
            })
        }
    }

    struct Folded(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for Folded {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let shown = args["on_screen_only"] == true;
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "list_windows" if shown => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 3, "layer": 0, "z_index": 1, "title": "Front", "bounds": {"x": 0.0, "y": 0.0, "width": 400.0, "height": 300.0}}
                ]}}),
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 3, "layer": 0, "z_index": 1, "title": "Front", "bounds": {"x": 0.0, "y": 0.0, "width": 400.0, "height": 300.0}},
                    {"pid": 8, "window_id": 2, "layer": 0, "z_index": 2, "title": "Folded", "is_on_screen": false, "on_current_space": true, "bounds": {"x": 500.0, "y": 0.0, "width": 300.0, "height": 300.0}}
                ]}}),
                _ => json!({}),
            })
        }
    }

    struct Renamed(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for Renamed {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "get_desktop_state" => json!({"structuredContent": {"scale_factor": 2.0}}),
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 1, "layer": 0, "z_index": 1, "title": "Notepad", "bounds": {"x": 0.0, "y": 0.0, "width": 400.0, "height": 300.0}},
                    {"pid": 4, "window_id": 3, "layer": 0, "z_index": 3, "title": "Find", "bounds": {"x": 100.0, "y": 400.0, "width": 200.0, "height": 100.0}},
                    {"pid": 8, "window_id": 2, "layer": 0, "z_index": 5, "title": "Inbox", "bounds": {"x": 500.0, "y": 0.0, "width": 300.0, "height": 300.0}}
                ]}}),
                _ => json!({}),
            })
        }
    }

    struct Covered(Arc<Mutex<Vec<(String, Value)>>>);

    impl Input for Covered {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_owned(), args));
            Ok(match tool {
                "list_windows" => json!({"structuredContent": {"windows": [
                    {"pid": 4, "window_id": 1, "layer": 0, "z_index": 1, "title": "Untitled - Notepad", "bounds": {"x": 0.0, "y": 0.0, "width": 400.0, "height": 300.0}},
                    {"pid": 8, "window_id": 2, "layer": 0, "z_index": 2, "title": "Inbox", "bounds": {"x": 150.0, "y": 100.0, "width": 100.0, "height": 100.0}}
                ]}}),
                _ => json!({}),
            })
        }
    }

    struct Frames(Mutex<usize>, fn(usize) -> Vec<(usize, u8)>);

    impl Input for Frames {
        async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            assert_eq!(
                (tool, &args),
                (
                    "get_desktop_state",
                    &json!({"max_image_dimension": 320, "session": CAPTURE_SESSION})
                )
            );
            let mut n = self.0.lock().unwrap();
            *n += 1;
            let (w, h) = (32, 16);
            let mut rgb = vec![0u8; w * h * 3];
            for (block, tone) in (self.1)(*n) {
                for y in 0..8 {
                    for x in 0..8 {
                        let at = ((y + block / 4 * 8) * w + x + block % 4 * 8) * 3;
                        rgb[at..at + 3].fill(tone);
                    }
                }
            }
            Ok(json!({"content": png_of(w as u32, h as u32, &rgb)}))
        }
    }
}
