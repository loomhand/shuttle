//! The macOS desk backend: window trees by a budgeted AX walk with one batched attribute read per element.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{CStr, c_void};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use core_foundation::array::{CFArray, CFArrayCreate, CFArrayRef};
use core_foundation::base::{CFGetTypeID, CFHash, CFType, CFTypeID, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use core_foundation::url::CFURL;
use desk_core::text::clip;
use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_foundation::NSString;
use serde_json::{Value, json};

use crate::ax_roles::{self, Facts, Kind};
use crate::desk::CLOSE_UNANSWERED;
use crate::keys::ax_combo;
use crate::lock;
use crate::model::{
    APP_LAYERS, Access, Act, Extras, Frame, LAUNCH_GRACE, MAX_DEPTH, MAX_NODES, Node, Tree,
    VALUE_CHARS, evict_ids, format_number, hung, is_active, lookup, place,
};
use crate::press::ACT_UNCONFIRMED;

const WALK_BUDGET: Duration = Duration::from_secs(4);
const MESSAGING_TIMEOUT: Duration = Duration::from_millis(500);
const HUNG_SKIP: Duration = Duration::from_secs(10);
const SELECT_SETTLE: Duration = Duration::from_millis(300);
const SELECT_POLL: Duration = Duration::from_millis(25);
const FRONT_POLL: Duration = Duration::from_millis(10);
const AX_SUCCESS: i32 = 0;
const AX_CANNOT_COMPLETE: i32 = -25204;
const AX_ATTRIBUTE_UNSUPPORTED: i32 = -25205;
const AX_NO_VALUE: i32 = -25212;

const POINT_TYPE: u32 = 1;
const SIZE_TYPE: u32 = 2;
const RANGE_TYPE: u32 = 4;
const ON_SCREEN_ONLY: u32 = 1;
const EXCLUDE_DESKTOP: u32 = 1 << 4;
const FLOATING_LEVEL: i64 = 3;
const DOCK_LEVEL: i64 = 20;
const OVERLAY_LEVEL: i64 = 102;
const MIN_PANEL_EDGE: f64 = 40.0;
const PROMPT_OWNERS: [&str; 6] = [
    "UserNotificationCenter",
    "SecurityAgent",
    "universalAccessAuthWarn",
    "coreautha",
    "CoreServicesUIAgent",
    "CoreLocationAgent",
];
const OWNER_UNREAD: &str = "the process that owns the element could not be read, so shuttle did not act on it: take a new snapshot";
const INSERT_UNSET: &str = "the focused field answered the accessibility write of the text with an error and may still take it, so no keys were sent: read the field before typing again; the next type into this app sends keys";
const INSERT_UNREAD: &str = "the focused field read back otherwise after the accessibility write of the text and may still take it, so no keys were sent: read the field before typing again; the next type into this app sends keys";
const SELECTED_TEXT: &str = "AXSelectedText";
const SELECTED_RANGE: &str = "AXSelectedTextRange";
const TEXT_ROLES: [&str; 2] = ["AXTextField", "AXTextArea"];
const FIELD_ATTRS: [&str; 4] = ["AXRole", "AXSubrole", "AXPosition", "AXSize"];
const KEYED_SUBROLES: [&str; 2] = ["AXSecureTextField", "AXSearchField"];
const VCL_EXE: &str = "soffice";
const PATH_MAX: usize = 4096;
const PATH_MAX_DEPTH: usize = 16;
const NAME_CHARS: usize = 200;
const WEB_SWITCHES: [&str; 2] = ["AXManualAccessibility", "AXEnhancedUserInterface"];
const ATTRS: [&str; 18] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXHelp",
    "AXValue",
    "AXEnabled",
    "AXFocused",
    "AXSelected",
    "AXExpanded",
    "AXPosition",
    "AXSize",
    "AXChildren",
    "AXMenuItemCmdChar",
    "AXMenuItemCmdModifiers",
    "AXMenuItemMarkChar",
    "AXModal",
    "AXURL",
];
const APP_ATTRS: [&str; 5] = [
    "AXTitle",
    "AXFrontmost",
    "AXFocusedWindow",
    "AXMainWindow",
    "AXWindows",
];
const CLIMB_ATTRS: [&str; 2] = ["AXRole", "AXParent"];
const PATH_ATTRS: [&str; 6] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXValue",
    "AXParent",
];
const FRAME_ATTRS: [&str; 7] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXChildren",
    "AXPosition",
    "AXSize",
    "AXModal",
];

const PALETTES: [&str; 2] = ["AXFloatingWindow", "AXSystemFloatingWindow"];
const SECURE_ENTRY: [(&str, &str, &str, &str); 2] = [
    (
        "Terminal",
        "Terminal",
        "com.apple.Terminal",
        "SecureKeyboardEntry",
    ),
    ("iTerm2", "iTerm", "com.googlecode.iterm2", "Secure Input"),
];

static PROMPTED: AtomicBool = AtomicBool::new(false);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static HANG: Mutex<Hang> = Mutex::new(Hang {
    hung: BTreeMap::new(),
    slow: BTreeMap::new(),
    last: BTreeMap::new(),
    listed_at: BTreeMap::new(),
});
static CGS: OnceLock<Option<Cgs>> = OnceLock::new();
static DRIVER: LazyLock<Option<PathBuf>> = LazyLock::new(driver_exe);

/// The AX backend: element ids are `pid/n`, `n` unique in this process, kept while this backend lives.
pub struct Ax {
    names: CFArray<CFString>,
    app_names: CFArray<CFString>,
    frame_names: CFArray<CFString>,
    climb_names: CFArray<CFString>,
    field_names: CFArray<CFString>,
    ids: HashMap<String, CFType>,
    hashes: HashMap<usize, Vec<(CFType, String)>>,
    keyed: HashSet<i32>,
}

impl Ax {
    /// The backend, once this process holds the Accessibility permission.
    pub fn open() -> Result<Self, String> {
        if !trusted(!PROMPTED.swap(true, Ordering::Relaxed)) {
            let exe = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            return Err(format!(
                "no Accessibility permission for {exe}: allow it in System Settings > Privacy & Security > Accessibility"
            ));
        }
        set_timeout(&system_wide());
        Ok(Self {
            names: names(ATTRS),
            app_names: names(APP_ATTRS),
            frame_names: names(FRAME_ATTRS),
            climb_names: names(CLIMB_ATTRS),
            field_names: names(FIELD_ATTRS),
            ids: HashMap::new(),
            hashes: HashMap::new(),
            keyed: HashSet::new(),
        })
    }

    fn listed(&mut self, only: Option<u32>) -> Vec<(i32, Vec<Shown>)> {
        let shown = shown_windows(&on_screen(), exe_path);
        let has = |p: &i32| shown.iter().any(|(q, _)| q == p);
        let mut hang = lock(&HANG);
        hang.hung.retain(|_, at| at.elapsed() < HUNG_SKIP);
        hang.last.retain(|p, _| has(p));
        hang.slow.retain(|p, _| has(p));
        hang.listed_at.retain(|p, _| has(p));
        for (p, _) in &shown {
            hang.listed_at.entry(*p).or_insert_with(Instant::now);
        }
        drop(hang);
        shown
            .into_iter()
            .filter(|(p, _)| only.is_none_or(|o| *p as u32 == o))
            .filter(|(p, _)| !is_driver(*p))
            .collect()
    }

    fn app_frames(&mut self, apps: impl IntoIterator<Item = (i32, Vec<Shown>)>) -> Vec<Frame> {
        let mut frames = Vec::new();
        let mut answered = None;
        let scale = display_scale();
        let system = front_app();
        for (p, shown) in apps {
            {
                let hang = lock(&HANG);
                if hang.hung.contains_key(&p) {
                    frames.extend(kept(&hang.last, p));
                    continue;
                }
            }
            let app = application(p);
            let asked = Instant::now();
            let read = values(&self.app_names, &app);
            if unread(&read, asked.elapsed()) {
                self.missed(p, asked, &mut frames);
                continue;
            }
            let from = frames.len();
            let [name, front, focused, main, windows] = read;
            let name = name
                .and_then(|v| v.downcast::<CFString>())
                .map(|s| s.to_string());
            let bundle = exe_path(p)
                .and_then(|e| main_bundle(&e))
                .filter(|b| name.as_deref().is_none_or(|n| !n.eq_ignore_ascii_case(b)));
            let front = frontmost(boolean(front).unwrap_or(false), p as u32, system);
            if front {
                answered.get_or_insert(p as u32);
            }
            let focused = focused.or(main);
            let windows = windows.map(|w| items(&w)).unwrap_or_default();
            let mut cut = false;
            for w in windows.iter() {
                let [role, subrole, title, children, pos, size, modal] =
                    values(&self.frame_names, w);
                if role.is_none() && late(asked.elapsed()) {
                    cut = true;
                    break;
                }
                let sheets = sheets(children.map(|c| items(&c)).unwrap_or_default());
                let mine = focused
                    .as_ref()
                    .is_some_and(|f| f == w || sheets.iter().any(|(s, _)| s == f));
                let mut active = front && mine;
                let title = string(title).trim().to_owned();
                let number = number_of(w);
                let owner = match number {
                    Some(n) => self.window_id(w, n),
                    None => self.id_of(w),
                };
                let ids: Vec<String> = sheets.iter().map(|(s, _)| self.id_of(s)).collect();
                for (k, (sheet, parent)) in sheets.iter().enumerate().rev() {
                    let s = attrs(&self.names, sheet);
                    frames.push(Frame {
                        id: ids[k].clone(),
                        title: [s.title, s.description]
                            .into_iter()
                            .find(|t| !t.is_empty())
                            .unwrap_or_else(|| title.clone()),
                        role: "dialog",
                        pid: Some(p as u32),
                        active,
                        app: name.clone(),
                        bundle: bundle.clone(),
                        owner: Some(parent.map_or_else(|| owner.clone(), |at| ids[at].clone())),
                        ..Frame::default()
                    });
                    active = false;
                }
                let (role, subrole) = (string(role), string(subrole));
                let kind = Kind {
                    role: &role,
                    subrole: &subrole,
                    ..Kind::default()
                };
                let frame = pos
                    .and_then(|v| pair(&v, POINT_TYPE))
                    .zip(size.and_then(|v| pair(&v, SIZE_TYPE)))
                    .map(|((x, y), (w, h))| [x, y, w, h]);
                let layer = layer_of(&shown, frame);
                frames.push(Frame {
                    id: owner,
                    title,
                    role: frame_role(kind, layer, mine || boolean(modal).unwrap_or(false)),
                    pid: Some(p as u32),
                    active,
                    app: name.clone(),
                    bundle: bundle.clone(),
                    hidden: layer.is_none() && frame.is_some(),
                    number,
                    bounds: frame.map(|f| f.map(|v| (v * scale).round() as i32)),
                    ..Frame::default()
                });
            }
            if cut {
                frames.truncate(from);
                self.missed(p, asked, &mut frames);
                continue;
            }
            let mut hang = lock(&HANG);
            hang.slow.remove(&p);
            hang.last.insert(p, frames[from..].to_vec());
        }
        if frames.iter().any(|f| f.stale) {
            stale_front(&mut frames, answered.or(system));
        }
        frames
    }

    fn missed(&mut self, p: i32, asked: Instant, frames: &mut Vec<Frame>) {
        let mut hang = lock(&HANG);
        let slow = hang.slow.entry(p).or_insert(asked).elapsed();
        let listed = hang
            .listed_at
            .get(&p)
            .map_or(LAUNCH_GRACE, Instant::elapsed);
        if hung(slow, listed) {
            hang.hung.insert(p, Instant::now());
        }
        frames.extend(kept(&hang.last, p));
    }

    fn id_of(&mut self, el: &CFType) -> String {
        let hash = hash_of(el);
        if let Some((_, id)) = self
            .hashes
            .get(&hash)
            .and_then(|v| v.iter().find(|(e, _)| e == el))
        {
            return id.clone();
        }
        let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let id = format!("{}/{n}", pid(el).unwrap_or(0));
        self.ids.insert(id.clone(), el.clone());
        self.hashes
            .entry(hash)
            .or_default()
            .push((el.clone(), id.clone()));
        id
    }

    fn window_id(&mut self, w: &CFType, number: u32) -> String {
        let id = number.to_string();
        let held = self.hashes.entry(hash_of(w)).or_default();
        held.retain(|(e, _)| e != w);
        held.push((w.clone(), id.clone()));
        self.ids.insert(id.clone(), w.clone());
        id
    }

    fn element(&self, id: &str) -> Result<CFType, String> {
        lookup(&self.ids, id)
    }

    fn node_of(
        &mut self,
        el: &CFType,
        a: &mut Attrs,
        extras: Extras,
        chars: usize,
        scale: f64,
    ) -> Node {
        let kind = kind_of(a);
        let mapped = ax_roles::role(kind);
        let role = mapped.unwrap_or("generic");
        let shown = a.role != "AXMenuItem" && a.size.is_some_and(|(w, h)| w > 0.0 && h > 0.0);
        let number = a
            .value
            .as_ref()
            .and_then(|v| v.downcast::<CFNumber>())
            .and_then(|n| n.to_i64());
        let facts = Facts {
            enabled: a.enabled.unwrap_or(true),
            focused: a.focused,
            selected: a.selected,
            expanded: a.expanded,
            modal: a.modal,
            editable: matches!(a.role.as_str(), "AXTextField" | "AXTextArea"),
            shown,
            value: if kind.marked { Some(1) } else { number },
            secure: a.secure(),
        };
        let name = name_of(a, chars);
        let bounds = match (a.pos, a.size) {
            (Some((x, y)), Some((w, h)))
                if extras.bounds && shown && (extras.frame || is_active(role)) =>
            {
                Some([x, y, w, h].map(|v| (v * scale).round() as i32))
            }
            _ => None,
        };
        Node {
            id: self.id_of(el),
            role,
            native_role: mapped.is_none().then(|| std::mem::take(&mut a.role)),
            name,
            description: std::mem::take(&mut a.help),
            states: ax_roles::states(role, facts),
            value: extras
                .values
                .then(|| a.value.as_ref().map(|v| text(v, chars, extras.tail)))
                .flatten()
                .filter(|v| !v.is_empty()),
            shortcut: extras
                .keys
                .then(|| ax_combo(&a.cmd_char, a.cmd_modifiers.unwrap_or(0)))
                .flatten(),
            bounds,
            url: (extras.urls && role == "link")
                .then(|| a.url.take().and_then(url_text))
                .flatten(),
            ..Node::default()
        }
    }

    fn walk(&mut self, w: &mut Walk, el: &CFType, parent: Option<usize>, depth: usize) -> bool {
        let asked = Instant::now();
        if w.nodes.len() >= MAX_NODES || asked >= w.deadline {
            return true;
        }
        if depth > MAX_DEPTH || w.path.contains(el) {
            return false;
        }
        let mut a = attrs(&self.names, el);
        let silent = a.role.is_empty() && late(asked.elapsed());
        let node = self.node_of(el, &mut a, w.extras, VALUE_CHARS, w.scale);
        let (parent, depth) = place(&mut w.nodes, node, parent, depth);
        if silent {
            w.cut = true;
            return false;
        }
        w.path.push(el.clone());
        let truncated = a.children.iter().any(|c| self.walk(w, c, parent, depth));
        w.path.pop();
        truncated
    }
}

impl Access for Ax {
    fn frames(&mut self) -> Result<Vec<Frame>, String> {
        let apps = self.listed(None);
        Ok(self.app_frames(apps))
    }

    fn frames_of(&mut self, pid: u32) -> Result<Vec<Frame>, String> {
        let apps = self.listed(Some(pid));
        Ok(self.app_frames(apps))
    }

    fn floating() -> Vec<Value> {
        floating_rows(&on_screen(), |pid| i32::try_from(pid).is_ok_and(is_driver))
    }

    fn bring(
        &mut self,
        pid: u32,
        window: u32,
        for_click: bool,
        within: Duration,
    ) -> Result<bool, String> {
        let app = application(pid as i32);
        let until = Instant::now() + within;
        set_bool(&app, "AXFrontmost", true);
        while !frontmost(
            boolean(attr(&app, "AXFrontmost")).unwrap_or(false),
            pid,
            front_app(),
        ) {
            if Instant::now() >= until {
                return Ok(false);
            }
            std::thread::sleep(FRONT_POLL);
        }
        let windows = attr(&app, "AXWindows").map(|w| items(&w));
        if let Some(w) = windows
            .iter()
            .flatten()
            .find(|w| number_of(w) == Some(window))
            .filter(|w| !for_click || !PALETTES.contains(&string(attr(w, "AXSubrole")).as_str()))
        {
            set_bool(w, "AXMain", true);
            set_bool(w, "AXFocused", true);
        }
        Ok(true)
    }

    fn lists_raised(pid: u32) -> bool {
        i32::try_from(pid).is_ok_and(|p| exe_path(p).is_some_and(|e| user_app(&e)))
    }

    fn evict(&mut self) {
        if evict_ids(&mut self.ids, lock(&HANG).last.values().flatten()) {
            let ids = &self.ids;
            self.hashes.retain(|_, held| {
                held.retain(|(_, id)| ids.contains_key(id));
                !held.is_empty()
            });
        }
    }

    fn off_space(&mut self) -> Vec<Frame> {
        let own = std::process::id();
        let exe = |pid: u32| exe_path(i32::try_from(pid).ok()?);
        off_space_frames(
            &off_space_windows(),
            |pid| pid == own || i32::try_from(pid).is_ok_and(is_driver),
            |pid| exe(pid).and_then(|e| main_bundle(&e)),
        )
    }

    fn tree(&mut self, frame: &Frame, extras: Extras) -> Result<Tree, String> {
        let started = Instant::now();
        let deadline = started + WALK_BUDGET;
        let el = self.element(&frame.id)?;
        if string(attr(&el, "AXRole")).is_empty() {
            return Err(format!(
                "no accessibility answer within {} ms from window {:?}: it closed or its app is busy; take a new snapshot",
                MESSAGING_TIMEOUT.as_millis(),
                frame.title
            ));
        }
        let mut w = Walk {
            extras,
            scale: display_scale(),
            deadline,
            nodes: Vec::new(),
            path: Vec::new(),
            cut: false,
        };
        let mut truncated = self.walk(&mut w, &el, None, 0);
        let walked = started.elapsed().as_micros();
        if frame.role == "window" && !truncated && !w.cut && extras.menus {
            let app = frame.pid.map(|p| application(p as i32));
            if let Some(bar) = app.as_ref().and_then(|a| attr(a, "AXMenuBar")) {
                let root = (!w.nodes.is_empty()).then_some(0);
                truncated = self.walk(&mut w, &bar, root, 1);
            }
        }
        let phases = vec![
            ("walk", walked),
            ("menubar", started.elapsed().as_micros() - walked),
        ];
        Ok(Tree {
            frame: frame.clone(),
            nodes: w.nodes,
            truncated: truncated || w.cut,
            phases,
        })
    }

    fn node(&mut self, id: &str, extras: Extras, chars: usize) -> Result<Node, String> {
        let el = self.element(id)?;
        let mut a = attrs(&self.names, &el);
        if a.role.is_empty() {
            return Err(format!("element {id} is gone"));
        }
        Ok(self.node_of(&el, &mut a, extras, chars, display_scale()))
    }

    fn keyboard_focus(&mut self, pid: u32) -> Result<Option<Node>, String> {
        let pid = i32::try_from(pid).map_err(|_| format!("no process {pid}"))?;
        let Some(el) = attr(&application(pid), "AXFocusedUIElement") else {
            return Ok(None);
        };
        let mut a = attrs(&self.names, &el);
        if a.role.is_empty() {
            return Ok(None);
        }
        Ok(Some(self.node_of(
            &el,
            &mut a,
            Extras::FRAME,
            VALUE_CHARS,
            display_scale(),
        )))
    }

    fn ancestors(&mut self, id: &str) -> Result<Vec<String>, String> {
        let mut chain = Vec::new();
        let mut up = attr(&self.element(id)?, "AXParent");
        while chain.len() < MAX_DEPTH {
            let Some(parent) = up.take() else {
                break;
            };
            let [role, next] = values(&self.climb_names, &parent);
            if string(role) == "AXApplication" {
                break;
            }
            chain.push(self.id_of(&parent));
            up = next;
        }
        chain.reverse();
        Ok(chain)
    }

    fn at(&mut self, window: &str, x: i32, y: i32) -> Result<Option<String>, String> {
        let w = self.element(window)?;
        let app = application(pid(&w).ok_or("the window has no process")?);
        Ok(hit(&app, x, y, display_scale()).map(|h| self.id_of(&h)))
    }

    fn hint(&mut self) -> Option<u64> {
        let mut h = DefaultHasher::new();
        let (owner, window, name) = (
            CFString::from_static_string("kCGWindowOwnerPID"),
            CFString::from_static_string("kCGWindowNumber"),
            CFString::from_static_string("kCGWindowName"),
        );
        for d in on_screen() {
            let title = d.find(&name).and_then(|v| v.downcast::<CFString>());
            let title = title.as_ref().map(Cow::from).unwrap_or_default();
            (number(&d, &owner), number(&d, &window), &*title).hash(&mut h);
        }
        Some(h.finish())
    }

    fn pid_of(&mut self, id: &str) -> Result<Option<u32>, String> {
        Ok(pid(&self.element(id)?).and_then(|p| u32::try_from(p).ok()))
    }

    fn web_of(&mut self, id: &str) -> Result<(Option<String>, Option<String>), String> {
        let el = self.element(id)?;
        let dom_id = Some(string(attr(&el, "AXDOMIdentifier"))).filter(|d| !d.is_empty());
        Ok((attr(&el, "AXURL").and_then(url_text), dom_id))
    }

    fn chromium(&mut self, pid: u32) -> bool {
        chromium(pid)
    }

    fn insert_text(&mut self, text: &str, at: (f64, f64)) -> Result<bool, String> {
        let Some(el) = attr(&system_wide(), "AXFocusedUIElement") else {
            return Ok(false);
        };
        let Some(owner) = pid(&el).filter(|p| !self.keyed.contains(p)) else {
            return Ok(false);
        };
        let [role, subrole, position, size] = values(&self.field_names, &el);
        let frame = position
            .and_then(|v| pair(&v, POINT_TYPE))
            .zip(size.and_then(|v| pair(&v, SIZE_TYPE)));
        let scale = display_scale();
        let can_set = || settable(&el, SELECTED_TEXT);
        if !frame.is_some_and(|f| within(f, (at.0 / scale, at.1 / scale)))
            || !inserts(&string(role), &string(subrole), text, can_set)
            || vcl(exe_path(owner).as_deref())
            || in_web(&self.climb_names, &el)
        {
            return Ok(false);
        }
        let before = attr(&el, "AXValue").and_then(|v| v.downcast::<CFString>());
        let Some((before, selected)) =
            before.zip(attr(&el, SELECTED_RANGE).and_then(|v| range(&v)))
        else {
            return Ok(false);
        };
        let before = before.to_string();
        let Some(want) = spliced(&before, selected, text).filter(|want| *want != before) else {
            return Ok(false);
        };
        if !set_attr(&el, SELECTED_TEXT, &CFString::new(text).as_CFType()) {
            self.keyed.insert(owner);
            return Err(INSERT_UNSET.to_owned());
        }
        if attr(&el, "AXValue")
            .and_then(|v| v.downcast::<CFString>())
            .is_some_and(|after| after.to_string() == want)
        {
            return Ok(true);
        }
        self.keyed.insert(owner);
        Err(INSERT_UNREAD.to_owned())
    }

    fn web(&mut self, pid: u32, on: bool) -> Result<bool, String> {
        if !chromium(pid) {
            return Err(format!("process {pid} is no Chromium app"));
        }
        let app = application(i32::try_from(pid).map_err(|_| format!("no process {pid}"))?);
        let read: Vec<(&str, bool)> = WEB_SWITCHES
            .into_iter()
            .filter_map(|s| Some((s, boolean(attr(&app, s))?)))
            .collect();
        if read.is_empty() {
            return Err(format!("process {pid} takes no web accessibility switch"));
        }
        let was = read.iter().any(|(_, now)| *now);
        if !on {
            for (switch, _) in read.iter().filter(|(_, now)| *now) {
                set_bool(&app, switch, false);
            }
            return Ok(was);
        }
        if was {
            return Ok(true);
        }
        for (switch, _) in &read {
            // chrome answers the set with kAXErrorNotImplemented and applies it, so the read back decides
            set_bool(&app, switch, true);
            if boolean(attr(&app, switch)) == Some(true) {
                return Ok(false);
            }
        }
        Err(format!(
            "process {pid} kept its web accessibility switches off"
        ))
    }

    fn owner_at(&mut self, x: i32, y: i32) -> Result<Option<u32>, String> {
        Ok(checked_hit(&system_wide(), x, y, display_scale())
            .map_err(|e| format!("accessibility hit test at ({x}, {y}) failed with {e}"))?
            .and_then(|h| pid(&h))
            .and_then(|p| u32::try_from(p).ok()))
    }

    fn listed_owner_at(&mut self, x: i32, y: i32) -> Result<Option<u32>, String> {
        let scale = display_scale();
        let point = (f64::from(x) / scale, f64::from(y) / scale);
        let own = std::process::id();
        Ok(top_listed(&stacked(), point, |pid| {
            pid == own || i32::try_from(pid).is_ok_and(is_driver)
        }))
    }

    fn pid_at(&mut self, x: i32, y: i32) -> Result<Option<u32>, String> {
        Ok(hit(&system_wide(), x, y, display_scale())
            .and_then(|h| pid(&h))
            .and_then(|p| u32::try_from(p).ok()))
    }

    fn covering(
        &mut self,
        frame: &Frame,
        x: i32,
        y: i32,
    ) -> Result<Option<(String, Option<u32>)>, String> {
        let Some(mut at) =
            checked_hit(&system_wide(), x, y, display_scale()).map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        let target = self.element(&frame.id)?;
        let foreign = pid(&at).filter(|&p| Some(p) != pid(&target));
        let mut window = None;
        for _ in 0..MAX_DEPTH {
            if at == target {
                return Ok(None);
            }
            let [role, parent] = values(&self.climb_names, &at);
            if window.is_none() && string(role) == "AXWindow" {
                window = Some(at.clone());
            }
            let Some(parent) = parent else {
                break;
            };
            at = parent;
        }
        Ok(match window {
            Some(w) => {
                let pid = pid(&w).and_then(|p| u32::try_from(p).ok());
                Some((string(attr(&w, "AXTitle")), pid))
            }
            None => foreign.map(|p| (String::new(), u32::try_from(p).ok())),
        })
    }

    fn menu_at(&mut self, x: i32, y: i32) -> Result<Option<String>, String> {
        Ok(hit(&system_wide(), x, y, display_scale())
            .filter(|h| string(attr(h, "AXRole")) == "AXMenuItem")
            .map(|h| self.id_of(&h)))
    }

    fn refuse_prompt(&mut self, id: &str) -> Result<(), String> {
        no_prompt(self.element(id)?, owner_exe).map(drop)
    }

    fn act(&mut self, id: &str, act: Act) -> Result<bool, String> {
        let el = no_prompt(self.element(id)?, owner_exe)?;
        Ok(match act {
            Act::Action => first_taken(&el, &["AXPress", "AXConfirm", "AXPick"])?,
            Act::Select if string(attr(&el, "AXRole")) == "AXRadioButton" => {
                first_taken(&el, &["AXPress"])?
            }
            Act::Select => set_bool(&el, "AXSelected", true) && took_selection(&el),
            Act::Focus => set_bool(&el, "AXFocused", true),
        })
    }

    fn close(&mut self, frame: &Frame) -> Result<(), String> {
        let w = no_prompt(self.element(&frame.id)?, owner_exe)?;
        let button = attr(&w, "AXCloseButton").ok_or("the window has no close button")?;
        match perform_code(&button, "AXPress") {
            AX_SUCCESS => Ok(()),
            AX_CANNOT_COMPLETE => Err(CLOSE_UNANSWERED.to_owned()),
            _ => Err("the close button did not respond".to_owned()),
        }
    }
}

/// An element a hit test found, as a snapshot names it, with its ancestors up to its window, innermost first.
pub struct Seen {
    pub role: &'static str,
    pub name: String,
    pub description: String,
    pub pid: Option<u32>,
    pub path: Vec<(&'static str, String)>,
    /// A secure text field: a password, whose keys no listener sees.
    pub secret: bool,
    pub page: Option<Page>,
}

/// Where a web element is: the address of its page and the element's DOM id, when it has one.
pub struct Page {
    pub url: String,
    pub dom_id: Option<String>,
}

/// The focused element as a snapshot names it, with its window or sheet.
pub struct Focused {
    pub role: &'static str,
    pub name: String,
    pub frame: &'static str,
    pub window: String,
    pub secure: bool,
    pub page: Option<Page>,
}

/// Per pid: when it was marked hung, when its reads turned slow, its last frames and when it was first listed; kept across backend restarts.
struct Hang {
    hung: BTreeMap<i32, Instant>,
    slow: BTreeMap<i32, Instant>,
    last: BTreeMap<i32, Vec<Frame>>,
    listed_at: BTreeMap<i32, Instant>,
}

struct Walk {
    extras: Extras,
    scale: f64,
    deadline: Instant,
    nodes: Vec<Node>,
    path: Vec<CFType>,
    cut: bool,
}

/// One element's attributes from a batched read; an attribute it lacks stays empty.
#[derive(Default)]
struct Attrs {
    role: String,
    subrole: String,
    title: String,
    description: String,
    help: String,
    value: Option<CFType>,
    enabled: Option<bool>,
    focused: bool,
    selected: bool,
    expanded: Option<bool>,
    pos: Option<(f64, f64)>,
    size: Option<(f64, f64)>,
    children: Vec<CFType>,
    cmd_char: String,
    cmd_modifiers: Option<i64>,
    mark: String,
    modal: bool,
    url: Option<CFType>,
}

impl Attrs {
    fn secure(&self) -> bool {
        self.role == "AXSecureTextField" || self.subrole == "AXSecureTextField"
    }
}

#[repr(C)]
#[derive(Default)]
struct Pair {
    a: f64,
    b: f64,
}

#[repr(C)]
#[derive(Default)]
struct Range {
    location: isize,
    length: isize,
}

struct Cgs {
    main_connection: unsafe extern "C" fn() -> i32,
    managed_spaces: unsafe extern "C" fn(i32) -> CFArrayRef,
    windows: unsafe extern "C" fn(i32, u32, CFArrayRef, u32, *mut u64, *mut u64) -> CFArrayRef,
}

impl Cgs {
    fn get() -> Option<&'static Self> {
        CGS.get_or_init(|| {
            Some(Self {
                // SAFETY: the symbol is CGSMainConnectionID, which has this signature.
                main_connection: unsafe {
                    std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(symbol(
                        c"CGSMainConnectionID",
                    )?)
                },
                // SAFETY: the symbol is CGSCopyManagedDisplaySpaces, which has this signature.
                managed_spaces: unsafe {
                    std::mem::transmute::<*mut c_void, unsafe extern "C" fn(i32) -> CFArrayRef>(
                        symbol(c"CGSCopyManagedDisplaySpaces")?,
                    )
                },
                // SAFETY: the symbol is CGSCopyWindowsWithOptionsAndTags, which has this signature.
                windows: unsafe {
                    std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(
                            i32,
                            u32,
                            CFArrayRef,
                            u32,
                            *mut u64,
                            *mut u64,
                        ) -> CFArrayRef,
                    >(symbol(c"CGSCopyWindowsWithOptionsAndTags")?)
                },
            })
        })
        .as_ref()
    }
}

type Shown = (i64, [f64; 4]);

/// An on-screen window as the window server lists it: process, level, alpha and bounds in points.
struct Listed {
    pid: u32,
    layer: i64,
    alpha: f64,
    bounds: [f64; 4],
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> bool;
    fn AXUIElementGetTypeID() -> CFTypeID;
    fn AXValueGetTypeID() -> CFTypeID;
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementCreateSystemWide() -> CFTypeRef;
    fn AXUIElementCopyAttributeValue(e: CFTypeRef, attr: CFStringRef, out: *mut CFTypeRef) -> i32;
    fn AXUIElementCopyMultipleAttributeValues(
        e: CFTypeRef,
        attrs: CFArrayRef,
        options: u32,
        out: *mut CFArrayRef,
    ) -> i32;
    fn AXUIElementPerformAction(e: CFTypeRef, action: CFStringRef) -> i32;
    fn AXUIElementSetAttributeValue(e: CFTypeRef, attr: CFStringRef, value: CFTypeRef) -> i32;
    fn AXUIElementIsAttributeSettable(e: CFTypeRef, attr: CFStringRef, out: *mut u8) -> i32;
    fn AXUIElementCopyElementAtPosition(app: CFTypeRef, x: f32, y: f32, out: *mut CFTypeRef)
    -> i32;
    fn AXUIElementGetPid(e: CFTypeRef, pid: *mut i32) -> i32;
    fn _AXUIElementGetWindow(e: CFTypeRef, window: *mut u32) -> i32;
    fn AXUIElementSetMessagingTimeout(e: CFTypeRef, seconds: f32) -> i32;
    fn AXValueGetValue(v: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
}

unsafe extern "C" {
    fn proc_name(pid: i32, buffer: *mut c_void, size: u32) -> i32;
    fn proc_pidpath(pid: i32, buffer: *mut c_void, size: u32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFPreferencesAppSynchronize(app: CFStringRef) -> bool;
    fn CFPreferencesCopyAppValue(key: CFStringRef, app: CFStringRef) -> CFTypeRef;
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> bool;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFArrayRef;
    fn CGWindowListCreateDescriptionFromArray(windows: CFArrayRef) -> CFArrayRef;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayCopyDisplayMode(display: u32) -> *mut c_void;
    fn CGDisplayModeGetPixelWidth(mode: *mut c_void) -> usize;
    fn CGDisplayModeGetWidth(mode: *mut c_void) -> usize;
    fn CGDisplayModeRelease(mode: *mut c_void);
}

/// What the hit test finds at desk point `(x, y)` now, with its ancestors up to its window, read before its app handles the click.
pub fn seen_at(x: i32, y: i32) -> Option<Seen> {
    let (names, climb) = (names(ATTRS), names(PATH_ATTRS));
    let mut el = hit(&system_wide(), x, y, display_scale())?;
    let mut a = attrs(&names, &el);
    // the text of a link or button answers the hit test, and the control is what a click means
    if a.role == "AXStaticText"
        && let Some(p) = attr(&el, "AXParent")
    {
        let pa = attrs(&names, &p);
        if matches!(pa.role.as_str(), "AXLink" | "AXButton") {
            (el, a) = (p, pa);
        }
    }
    let mut path = Vec::new();
    let mut url = None;
    let mut up = attr(&el, "AXParent");
    for _ in 0..MAX_DEPTH {
        let Some(p) = up.take() else { break };
        let [role, subrole, title, description, value, parent] = values(&climb, &p);
        let mut pa = Attrs {
            role: string(role),
            subrole: string(subrole),
            title: string(title),
            description: string(description),
            value,
            ..Attrs::default()
        };
        if path.len() < PATH_MAX_DEPTH || pa.role == "AXWindow" {
            let kind = Kind {
                submenu: pa.role == "AXMenuItem",
                ..kind_of(&pa)
            };
            path.push((
                ax_roles::role(kind).unwrap_or("generic"),
                name_of(&mut pa, NAME_CHARS),
            ));
        }
        if pa.role == "AXWebArea" {
            url = attr(&p, "AXURL").and_then(url_text).or(url);
        }
        if pa.role == "AXWindow" {
            break;
        }
        up = parent;
    }
    Some(Seen {
        role: ax_roles::role(kind_of(&a)).unwrap_or("generic"),
        name: name_of(&mut a, NAME_CHARS),
        secret: a.secure(),
        description: a.help,
        pid: pid(&el).and_then(|p| u32::try_from(p).ok()),
        path,
        page: url.map(|url| page(&el, url)),
    })
}

/// Whether the session's secure input is on: a password field has the keyboard focus.
pub fn secure_input() -> bool {
    // SAFETY: the call only reads the session's secure input state.
    unsafe { IsSecureEventInputEnabled() }
}

/// The first terminal app whose Secure Keyboard Entry setting is on, which hides every key typed in it from an event tap, among those `wanted` accepts by its English name, its bundle name or the localized name of a running copy.
pub fn secure_keyboard_entry(wanted: impl Fn(&str) -> bool) -> Option<&'static str> {
    first_on(
        &SECURE_ENTRY,
        |e| names_entry(e, &wanted, running_names),
        |(_, _, domain, key)| preference_on(domain, key),
    )
    .map(|(app, ..)| *app)
}

/// The process of the focused element, or the app in front when no element is named, and whether typing goes to a password field.
pub fn typing() -> (Option<u32>, bool) {
    let focused = attr(&system_wide(), "AXFocusedUIElement");
    let pid = focused
        .as_ref()
        .and_then(pid)
        .and_then(|p| u32::try_from(p).ok())
        .or_else(front_app);
    let secure = secure_input();
    let field = focused.is_some_and(|f| {
        [attr(&f, "AXSubrole"), attr(&f, "AXRole")]
            .into_iter()
            .any(|a| string(a) == "AXSecureTextField")
    });
    (pid, secure || field)
}

pub fn focused() -> Option<Focused> {
    let (names, climb) = (names(ATTRS), names(CLIMB_ATTRS));
    let el = attr(&system_wide(), "AXFocusedUIElement")?;
    let mut a = attrs(&names, &el);
    let mut frame = None;
    let mut window = String::new();
    let mut url = None;
    let mut up = attr(&el, "AXParent");
    for _ in 0..MAX_DEPTH {
        let Some(p) = up.take() else { break };
        let [role, parent] = values(&climb, &p);
        let role = string(role);
        if role == "AXSheet" {
            frame.get_or_insert("dialog");
        }
        if role == "AXWebArea" {
            url = attr(&p, "AXURL").and_then(url_text).or(url);
        }
        if role == "AXWindow" {
            let subrole = string(attr(&p, "AXSubrole"));
            frame.get_or_insert(
                ax_roles::role(Kind {
                    role: &role,
                    subrole: &subrole,
                    ..Kind::default()
                })
                .unwrap_or("window"),
            );
            window = string(attr(&p, "AXTitle"));
            break;
        }
        up = parent;
    }
    Some(Focused {
        role: ax_roles::role(kind_of(&a)).unwrap_or("generic"),
        name: name_of(&mut a, NAME_CHARS),
        frame: frame.unwrap_or("window"),
        window,
        secure: a.secure(),
        page: url.map(|url| page(&el, url)),
    })
}

/// The main display's backing scale: desk coordinates per point.
pub fn display_scale() -> f64 {
    // SAFETY: the main display id is always valid; the mode is released below when non-null.
    unsafe {
        let mode = CGDisplayCopyDisplayMode(CGMainDisplayID());
        if mode.is_null() {
            return 1.0;
        }
        let (px, pt) = (
            CGDisplayModeGetPixelWidth(mode),
            CGDisplayModeGetWidth(mode),
        );
        CGDisplayModeRelease(mode);
        if pt == 0 { 1.0 } else { px as f64 / pt as f64 }
    }
}

pub fn bundle_stem(pid: i32) -> Option<String> {
    let exe = exe_path(pid)?;
    let bundle = exe
        .ancestors()
        .find(|a| a.extension().is_some_and(|e| e == "app"))?;
    Some(bundle.file_stem()?.to_string_lossy().into_owned())
}

pub fn front_app() -> Option<u32> {
    objc2::rc::autoreleasepool(|_| {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        u32::try_from(app.processIdentifier()).ok()
    })
}

pub fn bound_waits() {
    set_timeout(&system_wide());
}

fn main_bundle(exe: &Path) -> Option<String> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let main = macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app";
    main.then(|| bundle.file_stem().map(|s| s.to_string_lossy().into_owned()))?
}

#[cfg(not(test))]
pub(crate) fn focused_window() -> Option<(i64, i64)> {
    let pid = i32::try_from(front_app()?).ok()?;
    let mut window = attr(&application(pid), "AXFocusedWindow")?;
    while string(attr(&window, "AXRole")) == "AXSheet" {
        window = attr(&window, "AXParent")?;
    }
    Some((i64::from(pid), i64::from(number_of(&window)?)))
}

fn names_entry(
    &(app, bundle, domain, _): &(&str, &str, &str, &str),
    wanted: impl Fn(&str) -> bool,
    running: impl Fn(&str) -> Vec<String>,
) -> bool {
    wanted(app) || wanted(bundle) || running(domain).iter().any(|n| wanted(n))
}

fn first_on<T>(entries: &[T], covered: impl Fn(&T) -> bool, on: impl Fn(&T) -> bool) -> Option<&T> {
    entries.iter().filter(|e| covered(e)).find(|e| on(e))
}

fn running_names(bundle: &str) -> Vec<String> {
    objc2::rc::autoreleasepool(|_| {
        NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(bundle))
            .iter()
            .filter_map(|a| a.localizedName())
            .map(|n| n.to_string())
            .collect()
    })
}

fn preference_on(domain: &str, key: &str) -> bool {
    let (domain, key) = (CFString::new(domain), CFString::new(key));
    // SAFETY: both strings live across the calls, and the copied value is owned by `CFType` under the create rule.
    let value = unsafe {
        CFPreferencesAppSynchronize(domain.as_concrete_TypeRef());
        let v = CFPreferencesCopyAppValue(key.as_concrete_TypeRef(), domain.as_concrete_TypeRef());
        (!v.is_null()).then(|| CFType::wrap_under_create_rule(v))
    };
    value.is_some_and(|v| {
        v.downcast::<CFBoolean>().map(bool::from).or_else(|| {
            v.downcast::<CFNumber>()
                .and_then(|n| n.to_i64())
                .map(|n| n != 0)
        }) == Some(true)
    })
}

/// Whether process `pid` is a Chromium or Electron app, whose bundle holds a framework with helper apps.
fn chromium(pid: u32) -> bool {
    let Some(exe) = i32::try_from(pid).ok().and_then(exe_path) else {
        return false;
    };
    let Some(contents) = exe.ancestors().find(|a| a.ends_with("Contents")) else {
        return false;
    };
    std::fs::read_dir(contents.join("Frameworks")).is_ok_and(|dir| {
        dir.flatten().any(|f| {
            let p = f.path();
            p.extension().is_some_and(|e| e == "framework") && p.join("Helpers").is_dir()
        })
    })
}

fn attrs(names: &CFArray<CFString>, el: &CFType) -> Attrs {
    let [
        role,
        subrole,
        title,
        description,
        help,
        value,
        enabled,
        focused,
        selected,
        expanded,
        pos,
        size,
        children,
        cmd_char,
        cmd_modifiers,
        mark,
        modal,
        url,
    ] = values(names, el);
    Attrs {
        role: string(role),
        subrole: string(subrole),
        title: string(title),
        description: string(description),
        help: string(help),
        value,
        enabled: boolean(enabled),
        focused: boolean(focused).unwrap_or(false),
        selected: boolean(selected).unwrap_or(false),
        expanded: boolean(expanded),
        pos: pos.and_then(|v| pair(&v, POINT_TYPE)),
        size: size.and_then(|v| pair(&v, SIZE_TYPE)),
        children: children.map(|v| items(&v)).unwrap_or_default(),
        cmd_char: string(cmd_char),
        cmd_modifiers: cmd_modifiers
            .and_then(|v| v.downcast::<CFNumber>())
            .and_then(|n| n.to_i64()),
        mark: string(mark),
        modal: boolean(modal).unwrap_or(false),
        url,
    }
}

fn values<const N: usize>(names: &CFArray<CFString>, el: &CFType) -> [Option<CFType>; N] {
    let mut out: CFArrayRef = std::ptr::null();
    // SAFETY: `el` is a live AXUIElement, `names` a live CFArray of CFStrings, `out` a valid out pointer.
    let err = unsafe {
        AXUIElementCopyMultipleAttributeValues(
            el.as_CFTypeRef(),
            names.as_concrete_TypeRef(),
            0,
            &mut out,
        )
    };
    if err != AX_SUCCESS || out.is_null() {
        return std::array::from_fn(|_| None);
    }
    // SAFETY: a successful copy returns the array at +1, wrapped once under the create rule.
    let got: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(out) };
    std::array::from_fn(|i| got.get(i as isize).map(|v| (*v).clone()).filter(is_value))
}

fn names<const N: usize>(attrs: [&'static str; N]) -> CFArray<CFString> {
    CFArray::from_CFTypes(&attrs.map(CFString::from_static_string))
}

fn string(v: Option<CFType>) -> String {
    v.and_then(|v| v.downcast::<CFString>())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn url_text(v: CFType) -> Option<String> {
    v.downcast::<CFURL>().map(|u| u.get_string().to_string())
}

fn boolean(v: Option<CFType>) -> Option<bool> {
    v.and_then(|v| v.downcast::<CFBoolean>()).map(bool::from)
}

fn sheets(children: Vec<CFType>) -> Vec<(CFType, Option<usize>)> {
    let sheet = |c: &CFType| string(attr(c, "AXRole")) == "AXSheet";
    let mut out = Vec::new();
    let mut level: Vec<(CFType, Option<usize>)> = children
        .into_iter()
        .filter(sheet)
        .map(|c| (c, None))
        .collect();
    while !level.is_empty() {
        let mut next = Vec::new();
        for (s, parent) in level {
            let at = Some(out.len());
            let kids = attr(&s, "AXChildren")
                .map(|c| items(&c))
                .unwrap_or_default();
            next.extend(kids.into_iter().filter(sheet).map(|c| (c, at)));
            out.push((s, parent));
        }
        level = next;
    }
    out
}

fn items(v: &CFType) -> Vec<CFType> {
    let Some(list) = v.downcast::<CFArray>() else {
        return Vec::new();
    };
    list.iter()
        // SAFETY: each item of a live CFArray is a live CF object; the get rule retains it.
        .map(|item| unsafe { CFType::wrap_under_get_rule(*item) })
        .collect()
}

fn is_value(v: &CFType) -> bool {
    // SAFETY: both calls only read the type ids of live CF objects.
    let (kind, ax_value) = unsafe { (CFGetTypeID(v.as_CFTypeRef()), AXValueGetTypeID()) };
    kind != ax_value || pair(v, POINT_TYPE).is_some() || pair(v, SIZE_TYPE).is_some()
}

fn pair(v: &CFType, kind: u32) -> Option<(f64, f64)> {
    // SAFETY: only reads the type ids of live CF objects.
    if unsafe { CFGetTypeID(v.as_CFTypeRef()) != AXValueGetTypeID() } {
        return None;
    }
    let mut p = Pair::default();
    // SAFETY: `v` is a live AXValue and `p` matches the layout of CGPoint and CGSize, two f64 fields.
    let ok = unsafe { AXValueGetValue(v.as_CFTypeRef(), kind, (&raw mut p).cast()) };
    ok.then_some((p.a, p.b))
}

fn hit(el: &CFType, x: i32, y: i32, scale: f64) -> Option<CFType> {
    checked_hit(el, x, y, scale).ok().flatten()
}

/// The element at `(x, y)`; none when nothing is there, the AX error code when the hit test fails.
fn checked_hit(el: &CFType, x: i32, y: i32, scale: f64) -> Result<Option<CFType>, i32> {
    let mut hit: CFTypeRef = std::ptr::null();
    let (px, py) = (f64::from(x) / scale, f64::from(y) / scale);
    // SAFETY: `el` is a live AXUIElement and `hit` a valid out pointer for one CF object.
    let err = unsafe {
        AXUIElementCopyElementAtPosition(el.as_CFTypeRef(), px as f32, py as f32, &mut hit)
    };
    match err {
        AX_SUCCESS if !hit.is_null() => {
            // SAFETY: a successful copy returns the element at +1, wrapped once under the create rule.
            Ok(Some(unsafe { CFType::wrap_under_create_rule(hit) }))
        }
        AX_SUCCESS | AX_NO_VALUE => Ok(None),
        e => Err(e),
    }
}

fn attr(el: &CFType, name: &'static str) -> Option<CFType> {
    let name = CFString::from_static_string(name);
    let mut out: CFTypeRef = std::ptr::null();
    // SAFETY: `el` is a live AXUIElement, `name` a live CFString and `out` a valid out pointer.
    let err = unsafe {
        AXUIElementCopyAttributeValue(el.as_CFTypeRef(), name.as_concrete_TypeRef(), &mut out)
    };
    if err != AX_SUCCESS || out.is_null() {
        return None;
    }
    // SAFETY: a successful copy returns the value at +1, wrapped once under the create rule.
    Some(unsafe { CFType::wrap_under_create_rule(out) })
}

fn no_prompt(el: CFType, exe: impl Fn(i32) -> Option<PathBuf>) -> Result<CFType, String> {
    let exe = pid(&el).and_then(exe).ok_or(OWNER_UNREAD)?;
    match PROMPT_OWNERS.iter().find(|o| exe.ends_with(o)) {
        Some(owner) => Err(format!(
            "that element is in a system security or consent prompt ({owner}), so shuttle did not act on it. Answering it grants or refuses access on the user's behalf: leave it to the user."
        )),
        None => Ok(el),
    }
}

fn first_taken(el: &CFType, actions: &[&'static str]) -> Result<bool, String> {
    actions
        .iter()
        .find_map(|action| taken(action, perform_code(el, action)))
        .unwrap_or(Ok(false))
}

/// What `code` says of `action`, `None` when the element did not take it; an app that does not answer a press in time, as one in the modal loop the press opened, has taken it.
fn taken(action: &str, code: i32) -> Option<Result<bool, String>> {
    match code {
        AX_SUCCESS => Some(Ok(true)),
        AX_CANNOT_COMPLETE if action == "AXPress" => Some(Ok(true)),
        AX_CANNOT_COMPLETE | AX_ATTRIBUTE_UNSUPPORTED => Some(Err(ACT_UNCONFIRMED.to_owned())),
        _ => None,
    }
}

fn perform_code(el: &CFType, action: &'static str) -> i32 {
    let action = CFString::from_static_string(action);
    // SAFETY: `el` is a live AXUIElement and `action` a live CFString.
    unsafe { AXUIElementPerformAction(el.as_CFTypeRef(), action.as_concrete_TypeRef()) }
}

fn took_selection(el: &CFType) -> bool {
    let until = Instant::now() + SELECT_SETTLE;
    loop {
        if boolean(attr(el, "AXSelected")) == Some(true) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(SELECT_POLL);
    }
}

fn set_bool(el: &CFType, name: &'static str, on: bool) -> bool {
    set_attr(el, name, &CFBoolean::from(on).as_CFType())
}

fn set_attr(el: &CFType, name: &'static str, value: &CFType) -> bool {
    let name = CFString::from_static_string(name);
    // SAFETY: `el` is a live AXUIElement; `name` and `value` are live CF objects.
    unsafe {
        AXUIElementSetAttributeValue(
            el.as_CFTypeRef(),
            name.as_concrete_TypeRef(),
            value.as_CFTypeRef(),
        ) == AX_SUCCESS
    }
}

fn settable(el: &CFType, name: &'static str) -> bool {
    let name = CFString::from_static_string(name);
    let mut out = 0;
    // SAFETY: `el` is a live AXUIElement, `name` a live CFString and `out` a valid out pointer.
    let err = unsafe {
        AXUIElementIsAttributeSettable(el.as_CFTypeRef(), name.as_concrete_TypeRef(), &mut out)
    };
    err == AX_SUCCESS && out != 0
}

fn in_web(climb: &CFArray<CFString>, el: &CFType) -> bool {
    let mut up = attr(el, "AXParent");
    for _ in 0..MAX_DEPTH {
        let Some(p) = up.take() else { break };
        let [role, parent] = values(climb, &p);
        match string(role).as_str() {
            "AXWebArea" => return true,
            "AXWindow" => break,
            _ => up = parent,
        }
    }
    false
}

fn inserts(role: &str, subrole: &str, text: &str, settable: impl FnOnce() -> bool) -> bool {
    TEXT_ROLES.contains(&role)
        && !KEYED_SUBROLES.contains(&subrole)
        && !text.is_empty()
        && !text.chars().any(char::is_control)
        && settable()
}

fn vcl(exe: Option<&Path>) -> bool {
    exe.is_some_and(|e| e.ends_with(VCL_EXE))
}

fn within(((x, y), (w, h)): ((f64, f64), (f64, f64)), (px, py): (f64, f64)) -> bool {
    px >= x && px < x + w && py >= y && py < y + h
}

fn spliced(before: &str, (at, len): (usize, usize), text: &str) -> Option<String> {
    let units: Vec<u16> = before.encode_utf16().collect();
    let head = String::from_utf16(units.get(..at)?).ok()?;
    let tail = String::from_utf16(units.get(at.checked_add(len)?..)?).ok()?;
    Some(head + text + &tail)
}

fn range(v: &CFType) -> Option<(usize, usize)> {
    // SAFETY: only reads the type ids of live CF objects.
    if unsafe { CFGetTypeID(v.as_CFTypeRef()) != AXValueGetTypeID() } {
        return None;
    }
    let mut r = Range::default();
    // SAFETY: `v` is a live AXValue and `r` matches the layout of CFRange, two CFIndex fields.
    let ok = unsafe { AXValueGetValue(v.as_CFTypeRef(), RANGE_TYPE, (&raw mut r).cast()) };
    if !ok {
        return None;
    }
    Some((
        usize::try_from(r.location).ok()?,
        usize::try_from(r.length).ok()?,
    ))
}

fn pid(el: &CFType) -> Option<i32> {
    // SAFETY: only reads the type id of a live CF object.
    if unsafe { CFGetTypeID(el.as_CFTypeRef()) != AXUIElementGetTypeID() } {
        return None;
    }
    let mut p = 0;
    // SAFETY: `el` is a live AXUIElement and `p` a valid out pointer.
    (unsafe { AXUIElementGetPid(el.as_CFTypeRef(), &mut p) } == AX_SUCCESS).then_some(p)
}

fn number_of(window: &CFType) -> Option<u32> {
    pid(window)?;
    let mut n = 0;
    // SAFETY: `window` is a live AXUIElement and `n` a valid out pointer.
    (unsafe { _AXUIElementGetWindow(window.as_CFTypeRef(), &mut n) } == AX_SUCCESS && n != 0)
        .then_some(n)
}

fn application(p: i32) -> CFType {
    // SAFETY: the application element is returned at +1 and wrapped once under the create rule.
    let app = unsafe { CFType::wrap_under_create_rule(AXUIElementCreateApplication(p)) };
    set_timeout(&app);
    app
}

fn page(el: &CFType, url: String) -> Page {
    Page {
        url,
        dom_id: Some(string(attr(el, "AXDOMIdentifier"))).filter(|d| !d.is_empty()),
    }
}

fn kind_of(a: &Attrs) -> Kind<'_> {
    Kind {
        role: &a.role,
        subrole: &a.subrole,
        named: !a.title.is_empty() || !a.description.is_empty(),
        submenu: a.role == "AXMenuItem" && !a.children.is_empty(),
        marked: !a.mark.is_empty(),
    }
}

fn name_of(a: &mut Attrs, chars: usize) -> String {
    let mut name = if !a.title.is_empty() {
        std::mem::take(&mut a.title)
    } else if !a.description.is_empty() {
        std::mem::take(&mut a.description)
    } else if a.role == "AXStaticText" {
        a.value
            .as_ref()
            .map(|v| text(v, chars, false))
            .unwrap_or_default()
    } else {
        String::new()
    };
    name.truncate(name.trim_end().len());
    name
}

fn system_wide() -> CFType {
    // SAFETY: the system-wide element is returned at +1 and wrapped once under the create rule.
    unsafe { CFType::wrap_under_create_rule(AXUIElementCreateSystemWide()) }
}

fn set_timeout(el: &CFType) {
    // SAFETY: `el` is a live AXUIElement for the duration of the call.
    unsafe { AXUIElementSetMessagingTimeout(el.as_CFTypeRef(), MESSAGING_TIMEOUT.as_secs_f32()) };
}

fn trusted(prompt: bool) -> bool {
    let options = CFDictionary::from_CFType_pairs(&[(
        CFString::from_static_string("AXTrustedCheckOptionPrompt"),
        CFBoolean::from(prompt).as_CFType(),
    )]);
    // SAFETY: `options` is a live CFDictionary; the call reads this process's TCC state and, once, asks the user.
    unsafe { AXIsProcessTrustedWithOptions(options.as_CFTypeRef()) }
}

fn hash_of(el: &CFType) -> usize {
    // SAFETY: `el` is a live CF object for the duration of the call.
    unsafe { CFHash(el.as_CFTypeRef()) }
}

fn exe_path(pid: i32) -> Option<PathBuf> {
    read_path(pid, proc_pidpath)
}

/// The executable of `pid`, or its bare process name once the file is gone, as after an app replaced itself.
fn owner_exe(pid: i32) -> Option<PathBuf> {
    exe_path(pid).or_else(|| read_path(pid, proc_name))
}

fn read_path(
    pid: i32,
    read: unsafe extern "C" fn(i32, *mut c_void, u32) -> i32,
) -> Option<PathBuf> {
    let mut buf = [0u8; PATH_MAX];
    // SAFETY: `read`, a libproc call, writes at most `buf.len()` bytes into `buf` and returns the count written.
    let n = unsafe { read(pid, buf.as_mut_ptr().cast(), PATH_MAX as u32) };
    let n = usize::try_from(n).ok().filter(|&n| n > 0)?;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..n])))
}

fn is_driver(pid: i32) -> bool {
    DRIVER
        .as_ref()
        .is_some_and(|d| exe_path(pid).as_ref() == Some(d))
}

fn driver_exe() -> Option<PathBuf> {
    std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()
        .map(|e| e.with_file_name("cua-driver"))
}

/// The processes with a window in `windows`, in its order, each with the bounds of those windows; one above the normal level counts only for a [`user_app`].
fn shown_windows(
    windows: &[CFDictionary<CFString, CFType>],
    exe: impl Fn(i32) -> Option<PathBuf>,
) -> Vec<(i32, Vec<Shown>)> {
    let mut apps: Vec<(i32, Vec<Shown>)> = Vec::new();
    let (owner, layer) = (
        CFString::from_static_string("kCGWindowOwnerPID"),
        CFString::from_static_string("kCGWindowLayer"),
    );
    for d in windows {
        let Some(p) = number(d, &owner).and_then(|p| i32::try_from(p).ok()) else {
            continue;
        };
        let layer = number(d, &layer).unwrap_or(0);
        if layer != 0 && !exe(p).is_some_and(|e| user_app(&e)) {
            continue;
        }
        let at = apps.iter().position(|(q, _)| *q == p).unwrap_or_else(|| {
            apps.push((p, Vec::new()));
            apps.len() - 1
        });
        apps[at].1.extend(rect(d).map(|r| (layer, r)));
    }
    apps
}

fn user_app(exe: &Path) -> bool {
    exe.ancestors()
        .any(|d| d.extension().is_some_and(|x| x == "app"))
        && !exe.to_string_lossy().contains("/System/Library/")
}

fn late(waited: Duration) -> bool {
    waited >= MESSAGING_TIMEOUT * 9 / 10
}

fn unread<T>(read: &[Option<T>; 5], waited: Duration) -> bool {
    late(waited) && read[4].is_none()
}

fn frontmost(claims: bool, pid: u32, system: Option<u32>) -> bool {
    claims && system.is_none_or(|s| s == pid)
}

fn kept(last: &BTreeMap<i32, Vec<Frame>>, p: i32) -> Vec<Frame> {
    last.get(&p)
        .into_iter()
        .flatten()
        .map(|f| Frame {
            stale: true,
            ..f.clone()
        })
        .collect()
}

fn stale_front(frames: &mut [Frame], front: Option<u32>) {
    let answered = frames.iter().any(|f| f.active && !f.stale);
    let of_front = |f: &Frame| f.stale && f.pid.is_some() && f.pid == front;
    let held = (!answered)
        .then(|| {
            frames
                .iter()
                .position(|f| of_front(f) && f.active)
                .or_else(|| frames.iter().position(of_front))
        })
        .flatten();
    for (i, f) in frames.iter_mut().enumerate() {
        if f.stale {
            f.active = held == Some(i);
        }
    }
}

/// The role of a window; a floating one, or one the list of [`on_screen`] does not hold, is a dialog only when it `takes_input`, as it is modal or has the focus, since a tool panel reports `AXDialog` too.
fn frame_role(kind: Kind, layer: Option<i64>, takes_input: bool) -> &'static str {
    match ax_roles::role(kind) {
        Some("dialog") if !takes_input && layer.is_none_or(|l| l == FLOATING_LEVEL) => "window",
        role => role.unwrap_or("window"),
    }
}

/// The window level of AX window frame `frame` among `shown`, the on-screen windows of its process.
fn layer_of(shown: &[Shown], frame: Option<[f64; 4]>) -> Option<i64> {
    let f = frame?;
    let at = |(_, b): &&Shown| b.iter().zip(f).all(|(a, f)| (a - f).abs() <= 1.0);
    shown.iter().find(at).map(|(layer, _)| *layer)
}

/// The windows on screen on every level, front to back.
fn stacked() -> Vec<Listed> {
    let (owner, layer, alpha) = (
        CFString::from_static_string("kCGWindowOwnerPID"),
        CFString::from_static_string("kCGWindowLayer"),
        CFString::from_static_string("kCGWindowAlpha"),
    );
    window_list()
        .iter()
        .filter_map(|d| {
            Some(Listed {
                pid: u32::try_from(number(d, &owner)?).ok()?,
                layer: number(d, &layer)?,
                alpha: float(d, &alpha).unwrap_or(1.0),
                bounds: rect(d)?,
            })
        })
        .collect()
}

/// The process of the first window in `windows` (front to back) that holds `point` and shows to the user: a visible window below the overlay levels, not one of `skip`'s and not the Dock's, which can fill the screen.
fn top_listed(windows: &[Listed], (px, py): (f64, f64), skip: impl Fn(u32) -> bool) -> Option<u32> {
    windows
        .iter()
        .filter(|w| (0..OVERLAY_LEVEL).contains(&w.layer) && w.layer != DOCK_LEVEL)
        .filter(|w| w.alpha > 0.0)
        .filter(|w| {
            let [x, y, width, height] = w.bounds;
            (x..x + width).contains(&px) && (y..y + height).contains(&py)
        })
        .find(|w| !skip(w.pid))
        .map(|w| w.pid)
}

/// The windows of [`APP_LAYERS`] on screen, the layer-0 ones first, each group front to back.
fn on_screen() -> Vec<CFDictionary<CFString, CFType>> {
    app_windows(window_list())
}

fn app_windows(
    mut list: Vec<CFDictionary<CFString, CFType>>,
) -> Vec<CFDictionary<CFString, CFType>> {
    let (owner, layer, alpha) = (
        CFString::from_static_string("kCGWindowOwnerPID"),
        CFString::from_static_string("kCGWindowLayer"),
        CFString::from_static_string("kCGWindowAlpha"),
    );
    let own = Some(i64::from(std::process::id()));
    list.retain(|d| match number(d, &layer) {
        Some(0) => true,
        Some(l) => {
            APP_LAYERS.contains(&l)
                && number(d, &owner) != own
                && float(d, &alpha).is_none_or(|a| a > 0.0)
                && rect(d).is_some_and(|[_, _, w, h]| w.min(h) >= MIN_PANEL_EDGE)
        }
        None => false,
    });
    list.sort_by_key(|d| number(d, &layer) != Some(0));
    list
}

fn floating_rows(
    list: &[CFDictionary<CFString, CFType>],
    skip: impl Fn(u32) -> bool,
) -> Vec<Value> {
    let (id, owner, layer, app, name) = (
        CFString::from_static_string("kCGWindowNumber"),
        CFString::from_static_string("kCGWindowOwnerPID"),
        CFString::from_static_string("kCGWindowLayer"),
        CFString::from_static_string("kCGWindowOwnerName"),
        CFString::from_static_string("kCGWindowName"),
    );
    let text = |d: &CFDictionary<CFString, CFType>, k| string(d.find(k).map(|v| (*v).clone()));
    list.iter()
        .filter(|d| number(d, &layer) == Some(FLOATING_LEVEL))
        .rev()
        .enumerate()
        .filter_map(|(z, d)| {
            let pid = u32::try_from(number(d, &owner)?).ok()?;
            let [x, y, width, height] = rect(d)?;
            (!skip(pid)).then(|| {
                json!({
                    "window_id": number(d, &id),
                    "pid": pid,
                    "app_name": text(d, &app),
                    "title": text(d, &name),
                    "is_on_screen": true,
                    "bounds": {"x": x, "y": y, "width": width, "height": height},
                    "layer": FLOATING_LEVEL,
                    "z_index": z,
                })
            })
        })
        .collect()
}

fn rect(d: &CFDictionary<CFString, CFType>) -> Option<[f64; 4]> {
    let b = dictionary(&*d.find(CFString::from_static_string("kCGWindowBounds"))?)?;
    let [x, y, w, h] =
        ["X", "Y", "Width", "Height"].map(|k| float(&b, &CFString::from_static_string(k)));
    Some([x?, y?, w?, h?])
}

fn window_list() -> Vec<CFDictionary<CFString, CFType>> {
    // SAFETY: the window list is returned at +1, or null, and wrapped once under the create rule.
    let list = unsafe { CGWindowListCopyWindowInfo(ON_SCREEN_ONLY | EXCLUDE_DESKTOP, 0) };
    if list.is_null() {
        return Vec::new();
    }
    // SAFETY: `list` is a non-null CFArray at +1.
    let list: CFArray<CFDictionary<CFString, CFType>> =
        unsafe { CFArray::wrap_under_create_rule(list) };
    list.iter().map(|d| (*d).clone()).collect()
}

fn off_space_windows() -> Vec<CFDictionary<CFString, CFType>> {
    let Some(cgs) = Cgs::get() else {
        return Vec::new();
    };
    let (current, spaces, managed, kind) = (
        CFString::from_static_string("Current Space"),
        CFString::from_static_string("Spaces"),
        CFString::from_static_string("ManagedSpaceID"),
        CFString::from_static_string("type"),
    );
    // SAFETY: the connection id is a plain integer, and the display list comes at +1 or null, wrapped once under the create rule.
    let (cid, displays) = unsafe {
        let cid = (cgs.main_connection)();
        (cid, (cgs.managed_spaces)(cid))
    };
    if displays.is_null() {
        return Vec::new();
    }
    // SAFETY: `displays` is a non-null CFArray at +1.
    let displays: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(displays) };
    let mut other = Vec::new();
    for display in displays.iter().filter_map(|d| dictionary(&d)) {
        let shown = display
            .find(&current)
            .and_then(|c| dictionary(&c))
            .and_then(|c| number(&c, &managed));
        let listed = display.find(&spaces).map(|s| items(&s)).unwrap_or_default();
        other.extend(
            listed
                .iter()
                .filter_map(dictionary)
                .filter(|s| user_space(number(s, &kind)))
                .filter_map(|s| number(&s, &managed))
                .filter(|&id| Some(id) != shown)
                .map(CFNumber::from),
        );
    }
    if other.is_empty() {
        return Vec::new();
    }
    let other = CFArray::from_CFTypes(&other);
    let (mut set_tags, mut clear_tags) = (0, 0);
    // SAFETY: `other` is a live CFArray of space ids and the tag pointers are valid; the window list comes at +1 or null.
    let windows = unsafe {
        (cgs.windows)(
            cid,
            0,
            other.as_concrete_TypeRef(),
            2,
            &raw mut set_tags,
            &raw mut clear_tags,
        )
    };
    if windows.is_null() {
        return Vec::new();
    }
    // SAFETY: `windows` is a non-null CFArray of CFNumbers at +1.
    let windows: CFArray<CFNumber> = unsafe { CFArray::wrap_under_create_rule(windows) };
    let ids: Vec<*const c_void> = windows
        .iter()
        .filter_map(|n| n.to_i64())
        .map(|id| id as usize as *const c_void)
        .collect();
    // SAFETY: the description call takes a CFArray of raw window ids with no callbacks; the array is released after it, and the descriptions come at +1 or null.
    let described = unsafe {
        let raw = CFArrayCreate(
            std::ptr::null(),
            ids.as_ptr(),
            ids.len() as isize,
            std::ptr::null(),
        );
        let described = CGWindowListCreateDescriptionFromArray(raw);
        core_foundation::base::CFRelease(raw.cast());
        described
    };
    if described.is_null() {
        return Vec::new();
    }
    // SAFETY: `described` is a non-null CFArray of window dictionaries at +1.
    let described: CFArray<CFDictionary<CFString, CFType>> =
        unsafe { CFArray::wrap_under_create_rule(described) };
    described.iter().map(|d| (*d).clone()).collect()
}

fn off_space_frames(
    windows: &[CFDictionary<CFString, CFType>],
    skip: impl Fn(u32) -> bool,
    bundle: impl Fn(u32) -> Option<String>,
) -> Vec<Frame> {
    let (name, owner, layer, shown) = (
        CFString::from_static_string("kCGWindowName"),
        CFString::from_static_string("kCGWindowOwnerName"),
        CFString::from_static_string("kCGWindowLayer"),
        CFString::from_static_string("kCGWindowIsOnscreen"),
    );
    let (id, pid) = (
        CFString::from_static_string("kCGWindowNumber"),
        CFString::from_static_string("kCGWindowOwnerPID"),
    );
    windows
        .iter()
        .filter(|d| {
            number(d, &layer) == Some(0)
                && boolean(d.find(&shown).map(|v| (*v).clone())) != Some(true)
        })
        .filter_map(|d| {
            let pid = u32::try_from(number(d, &pid)?).ok()?;
            if skip(pid) {
                return None;
            }
            let app = string(d.find(&owner).map(|v| (*v).clone()));
            Some(Frame {
                id: number(d, &id)?.to_string(),
                title: string(d.find(&name).map(|v| (*v).clone())),
                role: "window",
                pid: Some(pid),
                bundle: bundle(pid).filter(|b| !b.eq_ignore_ascii_case(&app)),
                app: Some(app),
                space: Some("other"),
                ..Frame::default()
            })
        })
        .collect()
}

fn user_space(kind: Option<i64>) -> bool {
    matches!(kind, Some(0 | 4))
}

fn symbol(name: &CStr) -> Option<*mut c_void> {
    // SAFETY: `name` is a NUL-terminated symbol name; RTLD_DEFAULT searches the loaded images.
    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!p.is_null()).then_some(p)
}

fn dictionary(v: &CFType) -> Option<CFDictionary<CFString, CFType>> {
    let d = v.downcast::<CFDictionary>()?;
    // SAFETY: `d` is a live CFDictionary whose keys are CFStrings; the get rule retains it.
    Some(unsafe { CFDictionary::wrap_under_get_rule(d.as_concrete_TypeRef()) })
}

fn number(d: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<i64> {
    d.find(key)
        .and_then(|v| v.downcast::<CFNumber>())
        .and_then(|n| n.to_i64())
}

fn float(d: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<f64> {
    d.find(key)
        .and_then(|v| v.downcast::<CFNumber>())
        .and_then(|n| n.to_f64())
}

fn text(v: &CFType, chars: usize, tail: bool) -> String {
    if let Some(s) = v.downcast::<CFString>() {
        return clip(s.to_string(), chars, tail);
    }
    v.downcast::<CFNumber>()
        .and_then(|n| n.to_f64())
        .map(format_number)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Os;
    use crate::model::MAX_IDS;
    use crate::press::{hit_centre, plan_press};

    #[test]
    fn only_a_settable_native_text_field_takes_plain_text_by_accessibility() {
        assert!(inserts("AXTextField", "", "report.txt", || true));
        assert!(inserts("AXTextArea", "", "héllo wörld", || true));
        for (role, subrole, settable, text) in [
            ("AXTextField", "", false, "report.txt"),
            ("AXTextField", "AXSecureTextField", true, "hunter2"),
            ("AXTextField", "AXSearchField", true, "report"),
            ("AXComboBox", "", true, "report.txt"),
            ("AXWebArea", "", true, "report.txt"),
            ("AXTextField", "", true, ""),
            ("AXTextArea", "", true, "line\nnext"),
            ("AXTextField", "", true, "a\tb"),
        ] {
            assert!(
                !inserts(role, subrole, text, || settable),
                "{role} {subrole} settable={settable} {text:?} must keep keystrokes"
            );
        }
    }

    #[test]
    fn a_libreoffice_field_keeps_keystrokes() {
        assert!(vcl(Some(Path::new(
            "/Applications/LibreOffice.app/Contents/MacOS/soffice"
        ))));
        for exe in [
            Some(Path::new(
                "/System/Applications/TextEdit.app/Contents/MacOS/TextEdit",
            )),
            Some(Path::new("/opt/soffice.bin")),
            None,
        ] {
            assert!(!vcl(exe), "{exe:?}");
        }
    }

    #[test]
    fn the_expected_value_puts_the_text_in_place_of_the_selected_utf16_range() {
        for (before, range, want) in [
            ("", (0, 0), "report.txt"),
            ("Untitled", (0, 8), "report.txt"),
            ("Untitled.rtf", (0, 8), "report.txt.rtf"),
            ("a😀b", (3, 1), "a😀report.txt"),
        ] {
            assert_eq!(
                spliced(before, range, "report.txt").as_deref(),
                Some(want),
                "{before:?} {range:?}"
            );
        }
    }

    #[test]
    fn a_selected_range_outside_the_value_or_inside_a_surrogate_pair_has_no_expected_value() {
        for (before, range) in [
            ("ab", (3, 0)),
            ("ab", (1, 2)),
            ("a😀b", (2, 1)),
            ("a", (usize::MAX, 1)),
        ] {
            assert_eq!(spliced(before, range, "x"), None, "{before:?} {range:?}");
        }
    }

    #[test]
    fn a_field_holds_a_point_inside_its_frame_only() {
        let frame = ((100.0, 50.0), (200.0, 20.0));
        for (at, held) in [
            ((100.0, 50.0), true),
            ((299.5, 69.5), true),
            ((300.0, 60.0), false),
            ((150.0, 70.0), false),
            ((99.9, 60.0), false),
        ] {
            assert_eq!(within(frame, at), held, "{at:?}");
        }
    }

    #[test]
    fn a_window_takes_the_bundle_of_its_app_only_from_that_bundle_s_main_executable() {
        for (exe, want) in [
            (
                "/System/Applications/TextEdit.app/Contents/MacOS/TextEdit",
                Some("TextEdit"),
            ),
            (
                "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper",
                Some("Google Chrome Helper"),
            ),
            (
                "/Applications/CrossOver.app/Contents/SharedSupport/CrossOver/bin/wineloader",
                None,
            ),
            ("/Applications/Foo.app/Contents/Resources/tool", None),
            ("/usr/bin/python3", None),
            ("/A/Foo.app/X/MacOS/exe", None),
            ("/A/Foo/Contents/MacOS/exe", None),
        ] {
            assert_eq!(main_bundle(Path::new(exe)).as_deref(), want, "{exe}");
        }
    }

    #[test]
    fn a_terminal_whose_keys_secure_entry_hides_is_named_by_its_app_bundle_or_running_name() {
        let [terminal, iterm] = SECURE_ENTRY;
        let none = |_: &str| Vec::new();
        let wants = |name: &'static str| move |a: &str| a.eq_ignore_ascii_case(name);
        assert!(names_entry(&iterm, wants("iTerm"), none));
        assert!(names_entry(&iterm, wants("iTerm2"), none));
        let running = |d: &str| match d {
            "com.apple.Terminal" => vec!["终端".to_owned()],
            _ => Vec::new(),
        };
        assert!(names_entry(&terminal, wants("终端"), running));
        assert!(!names_entry(&terminal, wants("终端"), none));
        assert!(!names_entry(&iterm, wants("Safari"), none));
    }

    #[test]
    fn secure_keyboard_entry_looks_only_at_covered_terminals_by_english_or_localized_name() {
        let entries = [("Terminal", ["终端"], true), ("iTerm2", ["iTerm2"], true)];
        let pick = |apps: &[&str]| {
            let read = std::cell::Cell::new(0);
            let hit = first_on(
                &entries,
                |(app, names, _)| {
                    apps.is_empty()
                        || apps
                            .iter()
                            .any(|a| a.eq_ignore_ascii_case(app) || names.contains(a))
                },
                |(_, _, on)| {
                    read.set(read.get() + 1);
                    *on
                },
            );
            (hit.map(|(app, ..)| *app), read.get())
        };
        assert_eq!(pick(&[]), (Some("Terminal"), 1));
        assert_eq!(pick(&["iTerm2"]), (Some("iTerm2"), 1));
        assert_eq!(pick(&["终端"]), (Some("Terminal"), 1));
        assert_eq!(pick(&["Safari"]), (None, 0));
    }

    #[test]
    fn ids_of_a_walk_that_crosses_the_cap_resolve_and_the_next_walk_keeps_only_window_ids() {
        let mut ax = bare();
        let (window, element) = (application(901), application(902));
        let early = ax.id_of(&window);
        assert_eq!(ax.window_id(&window, 4242), "4242");
        assert_eq!(ax.id_of(&window), "4242");
        let frame = Frame {
            id: "4242".to_owned(),
            ..Frame::default()
        };
        lock(&HANG).last.insert(901, vec![frame]);
        let filler = CFString::new("filler").as_CFType();
        for n in ax.ids.len()..MAX_IDS - 1 {
            ax.ids.insert(format!("0/filler{n}"), filler.clone());
        }
        let walked = [&element, &application(903), &application(904)].map(|e| ax.id_of(e));
        for id in &walked {
            assert!(
                ax.element(id).is_ok(),
                "{id} of the walk that crossed the cap"
            );
        }
        ax.app_frames(Vec::new());
        assert!(ax.ids.len() >= MAX_IDS, "{}", ax.ids.len());
        ax.evict();
        assert!(ax.ids.len() < MAX_IDS, "{}", ax.ids.len());
        assert_ne!(early, "4242");
        assert_eq!(ax.id_of(&window), "4242");
        assert!(ax.element("4242").is_ok());
        assert!(ax.element(&walked[0]).is_err());
        assert_ne!(ax.id_of(&element), walked[0]);
    }

    #[test]
    fn a_window_off_this_space_takes_the_bundle_only_when_its_owner_name_differs() {
        let listed = |owner: &str| {
            let mut pairs = [
                ("kCGWindowNumber", 4244),
                ("kCGWindowOwnerPID", 906),
                ("kCGWindowLayer", 0),
            ]
            .map(|(k, v)| {
                (
                    CFString::from_static_string(k),
                    CFNumber::from(v).as_CFType(),
                )
            })
            .to_vec();
            pairs.push((
                CFString::from_static_string("kCGWindowOwnerName"),
                CFString::new(owner).as_CFType(),
            ));
            CFDictionary::from_CFType_pairs(&pairs)
        };
        let bundle = |_| Some("TextEdit".to_owned());
        let off = off_space_frames(&[listed("文本编辑"), listed("TextEdit")], |_| false, bundle);
        let got: Vec<_> = off
            .iter()
            .map(|f| (f.app.as_deref(), f.bundle.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                (Some("文本编辑"), Some("TextEdit")),
                (Some("TextEdit"), None)
            ]
        );
    }

    #[test]
    fn a_window_listed_on_this_space_and_then_off_it_has_one_id() {
        let mut ax = bare();
        let on = ax.window_id(&application(905), 4243);
        let listed = window(4243, 905, 0, 1.0, [0.0; 4]);
        let off = off_space_frames(&[listed], |_| false, |_| None);
        assert_eq!(off.len(), 1, "{off:?}");
        assert_eq!(off[0].id, on);
    }

    #[test]
    fn a_floating_or_unlisted_window_is_a_dialog_only_when_it_takes_the_input() {
        let role = |subrole, layer, takes_input| {
            let kind = Kind {
                role: "AXWindow",
                subrole,
                ..Kind::default()
            };
            frame_role(kind, layer, takes_input)
        };
        for subrole in ["AXDialog", "AXSystemDialog"] {
            for layer in [Some(FLOATING_LEVEL), None] {
                assert_eq!(role(subrole, layer, false), "window", "{layer:?}");
                assert_eq!(role(subrole, layer, true), "dialog", "{layer:?}");
            }
            for layer in [Some(0), Some(8)] {
                assert_eq!(role(subrole, layer, false), "dialog", "{layer:?}");
            }
        }
        assert_eq!(
            role("AXStandardWindow", Some(FLOATING_LEVEL), true),
            "window"
        );
    }

    #[test]
    fn a_frame_shows_when_it_is_one_of_its_process_s_on_screen_windows() {
        let main = [-1416.0, 0.0, 846.0, 774.0];
        let moved = Some([-1416.4, 0.0, 846.0, 774.6]);
        assert_eq!(layer_of(&[(0, main)], moved), Some(0));
        assert_eq!(layer_of(&[(3, main)], moved), Some(3));
        assert_eq!(layer_of(&[(0, main)], Some([0.0, 0.0, 280.0, 380.0])), None);
        assert_eq!(layer_of(&[], Some(main)), None);
        assert_eq!(layer_of(&[], None), None);
    }

    #[test]
    fn the_top_listed_window_at_a_point_is_the_first_visible_one_below_the_overlays() {
        let windows = [
            listed(5, 2000, 1.0, [0.0, 0.0, 1280.0, 800.0]),
            listed(6, 3, 0.0, [0.0, 0.0, 1280.0, 800.0]),
            listed(7, 25, 1.0, [0.0, 0.0, 1280.0, 30.0]),
            listed(4, 20, 1.0, [0.0, 0.0, 1280.0, 800.0]),
            listed(8, 3, 1.0, [400.0, 300.0, 200.0, 100.0]),
            listed(9, 0, 1.0, [100.0, 100.0, 800.0, 600.0]),
        ];
        let none = |_| false;
        assert_eq!(top_listed(&windows, (500.0, 350.0), none), Some(8));
        assert_eq!(top_listed(&windows, (200.0, 200.0), none), Some(9));
        assert_eq!(top_listed(&windows, (200.0, 10.0), none), Some(7));
        assert_eq!(top_listed(&windows, (1000.0, 750.0), none), None);
        assert_eq!(top_listed(&windows, (500.0, 350.0), |p| p == 8), Some(9));
    }

    #[test]
    fn a_process_path_is_its_canonical_executable_as_the_daemon_finds_its_driver_beside() {
        let own = i32::try_from(std::process::id()).unwrap();
        assert_eq!(
            exe_path(own),
            std::env::current_exe().and_then(std::fs::canonicalize).ok()
        );
        assert_eq!(exe_path(-1), None);
    }

    #[test]
    fn desktop_and_full_screen_spaces_hold_app_windows_and_others_do_not() {
        assert!(user_space(Some(0)) && user_space(Some(4)));
        assert!(!user_space(Some(2)) && !user_space(None));
    }

    #[test]
    fn the_space_calls_resolve_at_run_time_and_a_missing_symbol_is_none() {
        assert!(Cgs::get().is_some());
        assert!(symbol(c"CGSNoSuchCallForShuttle").is_none());
    }

    #[test]
    fn an_app_read_that_ran_into_the_timeout_without_its_windows_is_a_miss() {
        let half = MESSAGING_TIMEOUT / 2;
        assert!(unread(&[None::<u8>; 5], MESSAGING_TIMEOUT));
        assert!(unread(
            &[Some(1), Some(1), None, None, None],
            MESSAGING_TIMEOUT
        ));
        assert!(!unread(&[Some(1); 5], MESSAGING_TIMEOUT));
        assert!(!unread(&[Some(1), Some(1), None, None, None], half));
        assert!(late(MESSAGING_TIMEOUT) && !late(half));
    }

    #[test]
    fn a_stale_window_behind_a_windowless_front_app_is_not_active() {
        let mut frames = vec![
            Frame {
                title: "Notes.rtf".into(),
                pid: Some(7),
                active: true,
                stale: true,
                ..Frame::default()
            },
            Frame {
                title: "Terminal".into(),
                pid: Some(9),
                ..Frame::default()
            },
        ];
        stale_front(&mut frames, Some(50));
        assert!(frames.iter().all(|f| !f.active));
    }

    #[test]
    fn a_stale_window_follows_its_app_into_and_out_of_the_front() {
        let doc = |title: &str, active: bool| Frame {
            title: title.into(),
            pid: Some(7),
            active,
            stale: true,
            ..Frame::default()
        };
        let actives = |mut frames: Vec<Frame>, front: Option<u32>| {
            stale_front(&mut frames, front);
            frames
                .into_iter()
                .filter(|f| f.active)
                .map(|f| f.title)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            actives(vec![doc("Notes.rtf", false)], Some(7)),
            ["Notes.rtf"]
        );
        assert!(actives(vec![doc("Notes.rtf", true)], Some(9)).is_empty());
        assert_eq!(
            actives(vec![doc("a.rtf", false), doc("b.rtf", true)], Some(7)),
            ["b.rtf"]
        );
        assert_eq!(
            actives(vec![doc("a.rtf", false), doc("b.rtf", false)], Some(7)),
            ["a.rtf"]
        );
    }

    #[test]
    fn an_action_error_that_an_opened_alert_gives_is_no_refusal() {
        let unconfirmed = Some(Err(ACT_UNCONFIRMED.to_owned()));
        for action in ["AXPress", "AXConfirm", "AXPick"] {
            assert_eq!(taken(action, AX_SUCCESS), Some(Ok(true)));
            assert_eq!(taken(action, AX_ATTRIBUTE_UNSUPPORTED), unconfirmed);
            for refused in [-25206, -25202, -25200] {
                assert_eq!(taken(action, refused), None, "{action} {refused}");
            }
        }
        assert_eq!(taken("AXPress", AX_CANNOT_COMPLETE), Some(Ok(true)));
        assert_eq!(taken("AXConfirm", AX_CANNOT_COMPLETE), unconfirmed);
    }

    #[test]
    fn an_app_that_claims_the_front_counts_only_when_the_system_names_it() {
        assert!(frontmost(true, 425, Some(425)));
        assert!(!frontmost(true, 425, Some(214)));
        assert!(!frontmost(false, 425, Some(425)));
        assert!(frontmost(true, 425, None));
    }

    #[test]
    fn a_hung_app_keeps_its_last_frames_stale() {
        let doc = Frame {
            title: "Notes.rtf".into(),
            pid: Some(7),
            active: true,
            ..Frame::default()
        };
        let last = BTreeMap::from([(7, vec![doc])]);
        let listed = kept(&last, 7);
        assert_eq!(listed.len(), 1);
        assert!(listed[0].stale && listed[0].active && listed[0].title == "Notes.rtf");
        assert!(kept(&last, 8).is_empty());
    }

    #[test]
    fn a_stale_frame_stays_active_only_while_its_app_is_in_front_and_no_answering_app_is() {
        let frames = || {
            vec![
                Frame {
                    title: "Notes.rtf".into(),
                    pid: Some(7),
                    active: true,
                    stale: true,
                    ..Frame::default()
                },
                Frame {
                    title: "Terminal".into(),
                    pid: Some(9),
                    ..Frame::default()
                },
            ]
        };
        let actives = |front: Option<u32>, terminal: bool| {
            let mut f = frames();
            f[1].active = terminal;
            stale_front(&mut f, front);
            f.iter()
                .filter(|x| x.active)
                .map(|x| x.title.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(actives(Some(7), false), ["Notes.rtf"]);
        assert!(actives(Some(42), false).is_empty());
        assert_eq!(actives(Some(9), true), ["Terminal"]);
        assert_eq!(actives(Some(7), true), ["Terminal"]);
        assert!(actives(None, false).is_empty());
    }

    #[test]
    fn a_still_hung_app_is_marked_again_at_its_first_miss_after_the_skip() {
        let mut ax = bare();
        lock(&HANG)
            .listed_at
            .insert(7, Instant::now() - LAUNCH_GRACE);
        ax.missed(7, Instant::now() - Duration::from_secs(2), &mut Vec::new());
        assert!(lock(&HANG).hung.contains_key(&7));
        lock(&HANG).hung.remove(&7);
        ax.missed(7, Instant::now(), &mut Vec::new());
        assert!(lock(&HANG).hung.contains_key(&7));
    }

    #[test]
    fn the_front_app_is_read_off_the_main_thread_without_asking_an_app() {
        let front = std::thread::spawn(front_app).join().unwrap();
        assert!(front.is_none_or(|p| p > 0));
    }

    #[test]
    fn an_action_is_refused_by_the_process_of_the_element_not_of_its_window() {
        let (window, element, gone) = (application(901), application(902), application(903));
        let (finder, panel) = (application(904), application(905));
        let exe = |p| {
            let path = match p {
                901 => "/System/Applications/System Settings.app/Contents/MacOS/System Settings",
                902 => {
                    "/System/Library/Frameworks/Security.framework/Versions/A/MachServices/SecurityAgent.bundle/Contents/MacOS/SecurityAgent"
                }
                904 => "/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder",
                905 => {
                    "/System/Library/Frameworks/AppKit.framework/Versions/C/XPCServices/com.apple.appkit.xpc.openAndSavePanelService.xpc/Contents/MacOS/com.apple.appkit.xpc.openAndSavePanelService"
                }
                _ => return None,
            };
            Some(path.into())
        };
        for allowed in [window, finder, panel] {
            assert!(no_prompt(allowed, exe).is_ok());
        }
        let refused = no_prompt(element, exe).unwrap_err();
        assert!(
            refused.contains("consent prompt (SecurityAgent), so shuttle did not act on it"),
            "{refused}"
        );
        assert_eq!(no_prompt(gone, exe).unwrap_err(), OWNER_UNREAD);
    }

    #[test]
    fn a_process_whose_file_is_gone_is_judged_by_its_name() {
        let dir = tempfile::tempdir().unwrap();
        for (name, refused) in [("Cursor", false), ("universalAccessAuthWarn", true)] {
            let file = dir.path().join(name);
            std::fs::copy("/bin/sleep", &file).unwrap();
            let mut child = std::process::Command::new(&file).arg("30").spawn().unwrap();
            let pid = child.id().cast_signed();
            std::fs::remove_file(&file).unwrap();
            let (path, owner) = (exe_path(pid), owner_exe(pid));
            let judged = no_prompt(application(pid), owner_exe);
            child.kill().unwrap();
            child.wait().unwrap();
            assert_eq!((path, owner), (None, Some(name.into())));
            assert_eq!(judged.is_err(), refused, "{name}");
        }
    }

    #[test]
    fn every_action_on_an_element_whose_process_cannot_be_read_is_refused() {
        let mut ax = bare();
        let id = ax.id_of(&application(1_000_000));
        for act in [Act::Action, Act::Select, Act::Focus] {
            assert_eq!(ax.act(&id, act).unwrap_err(), OWNER_UNREAD, "{act:?}");
        }
        let window = Frame {
            id: id.clone(),
            ..Frame::default()
        };
        assert_eq!(ax.close(&window).unwrap_err(), OWNER_UNREAD);
        for background in [false, true] {
            let press = plan_press(&mut ax, &id, Os::Mac, background);
            assert_eq!(press.unwrap_err(), OWNER_UNREAD);
            let click = hit_centre(&mut ax, &id, Os::Mac, background);
            assert_eq!(click.unwrap_err(), OWNER_UNREAD);
        }
    }

    #[test]
    fn app_windows_are_the_normal_ones_then_the_visible_panels_of_other_processes() {
        let full = [0.0, 0.0, 1000.0, 800.0];
        let own = std::process::id().cast_signed();
        let list = vec![
            window(1, 60, 1000, 1.0, full),
            window(2, 61, 101, 1.0, [0.0, 40.0, 200.0, 300.0]),
            window(3, 62, 25, 1.0, [900.0, 0.0, 200.0, 40.0]),
            window(4, 63, 20, 1.0, [0.0, 700.0, 900.0, 80.0]),
            window(5, 64, 3, 1.0, [300.0, 200.0, 300.0, 150.0]),
            window(6, 65, 3, 0.0, full),
            window(7, 66, 3, 1.0, [0.0, 0.0, 300.0, 39.0]),
            window(8, 7, 3, 1.0, [300.0, 200.0, 300.0, 150.0]),
            window(9, 67, 3, 1.0, [700.0, 500.0, 100.0, 40.0]),
            window(10, 64, 0, 1.0, full),
            window(11, own, 8, 1.0, [300.0, 200.0, 300.0, 150.0]),
            window(12, own, 3, 1.0, [300.0, 200.0, 300.0, 150.0]),
            window(13, 68, 8, 1.0, [100.0, 100.0, 300.0, 150.0]),
            window(14, 68, 0, 1.0, [0.0, 40.0, 10.0, 10.0]),
        ];
        let shown = app_windows(list);
        let number_key = CFString::from_static_string("kCGWindowNumber");
        let listed: Vec<_> = shown
            .iter()
            .filter_map(|d| number(d, &number_key))
            .collect();
        assert_eq!(listed, [10, 14, 5, 8, 9, 13]);
        let mut rows = floating_rows(&shown, |pid| pid == 7);
        rows.sort_by_key(|r| r["z_index"].as_i64());
        let ids: Vec<_> = rows.iter().map(|r| r["window_id"].as_i64()).collect();
        assert_eq!(ids, [Some(9), Some(5)]);
        assert_eq!(
            rows[1],
            json!({
                "window_id": 5,
                "pid": 64,
                "app_name": "Docker Desktop",
                "title": "Hypervisor check failed",
                "is_on_screen": true,
                "bounds": {"x": 300.0, "y": 200.0, "width": 300.0, "height": 150.0},
                "layer": 3,
                "z_index": 2,
            })
        );
    }

    #[test]
    fn a_panel_puts_its_process_in_the_list_only_for_an_app_outside_the_system_library() {
        let (panel, normal) = ([300.0, 200.0, 300.0, 150.0], [0.0, 40.0, 800.0, 600.0]);
        let cases = [
            (
                "/Applications/Docker.app/Contents/MacOS/com.docker.backend",
                true,
            ),
            (
                "/Applications/Docker.app/Contents/MacOS/Docker Desktop.app/Contents/MacOS/Docker Desktop",
                true,
            ),
            ("/System/Applications/Notes.app/Contents/MacOS/Notes", true),
            (
                "/System/Volumes/Preboot/Cryptexes/App/System/Applications/Safari.app/Contents/MacOS/Safari",
                true,
            ),
            (
                "/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder",
                false,
            ),
            (
                "/System/Library/CoreServices/UserNotificationCenter.app/Contents/MacOS/UserNotificationCenter",
                false,
            ),
            (
                "/System/Library/Frameworks/Security.framework/Versions/A/MachServices/SecurityAgent.bundle/Contents/MacOS/SecurityAgent",
                false,
            ),
            (
                "/System/Volumes/Preboot/Cryptexes/App/System/Library/CoreServices/New Agent.app/Contents/MacOS/New Agent",
                false,
            ),
            ("/usr/local/bin/panel", false),
            ("", false),
        ];
        for (path, counts) in cases {
            let exe = |_| (!path.is_empty()).then(|| path.into());
            let alone = shown_windows(&[window(1, 7, 3, 1.0, panel)], exe);
            assert_eq!(!alone.is_empty(), counts, "{path}");
            let list = [window(1, 7, 8, 1.0, panel), window(2, 7, 0, 1.0, normal)];
            let bounds = if counts {
                vec![(8, panel), (0, normal)]
            } else {
                vec![(0, normal)]
            };
            assert_eq!(shown_windows(&list, exe), [(7, bounds)], "{path}");
        }
    }

    fn window(
        id: i32,
        pid: i32,
        layer: i32,
        alpha: f64,
        bounds: [f64; 4],
    ) -> CFDictionary<CFString, CFType> {
        let key = CFString::from_static_string;
        let rect: Vec<_> = ["X", "Y", "Width", "Height"]
            .into_iter()
            .zip(bounds)
            .map(|(k, v)| (key(k), CFNumber::from(v).as_CFType()))
            .collect();
        CFDictionary::from_CFType_pairs(&[
            (key("kCGWindowNumber"), CFNumber::from(id).as_CFType()),
            (key("kCGWindowOwnerPID"), CFNumber::from(pid).as_CFType()),
            (key("kCGWindowLayer"), CFNumber::from(layer).as_CFType()),
            (key("kCGWindowAlpha"), CFNumber::from(alpha).as_CFType()),
            (key("kCGWindowOwnerName"), key("Docker Desktop").as_CFType()),
            (
                key("kCGWindowName"),
                key("Hypervisor check failed").as_CFType(),
            ),
            (
                key("kCGWindowBounds"),
                CFDictionary::from_CFType_pairs(&rect).as_CFType(),
            ),
        ])
    }

    fn bare() -> Ax {
        Ax {
            names: names(ATTRS),
            app_names: names(APP_ATTRS),
            frame_names: names(FRAME_ATTRS),
            climb_names: names(CLIMB_ATTRS),
            field_names: names(FIELD_ATTRS),
            ids: HashMap::new(),
            hashes: HashMap::new(),
            keyed: HashSet::new(),
        }
    }

    fn listed(pid: u32, layer: i64, alpha: f64, bounds: [f64; 4]) -> Listed {
        Listed {
            pid,
            layer,
            alpha,
            bounds,
        }
    }
}
