//! Input through XTest: typing text the current keyboard map holds, a person's pointer path, clicks and key presses, and the check for a keyboard grab that would take foreground keys.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::cookie::VoidCookie;
use x11rb::protocol::xkb::{ConnectionExt as _, ID};
use x11rb::protocol::xproto::{
    AtomEnum, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ConnectionExt as _, CreateWindowAux,
    GrabMode, GrabStatus, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT, ModMask, Window,
    WindowClass,
};
use x11rb::protocol::xtest::{self, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::desk::{Clicks, Gesture};
use crate::lock;
use crate::xshm::placement;

const SHIFT_L: u32 = 0xffe1;
const TAB: u32 = 0xff09;
const HOLD_MS: (u64, u64) = (30, 70);
const GAP_MS: (u64, u64) = (40, 120);
const MODIFIER_MS: (u64, u64) = (10, 30);
const SETTLE_MS: (u64, u64) = (40, 120);
const RELEASE_MS: (u64, u64) = (20, 50);
const STOPPED: &str = "stopped by the user";
const CLICK_HOLD_MS: (u64, u64) = (60, 120);
const MULTI_HOLD_MS: (u64, u64) = (40, 80);
const MULTI_GAP_MS: (u64, u64) = (60, 110);
const PATH_STEPS: (u64, u64) = (35, 60);
const PATH_STEP_MS: (u64, u64) = (8, 20);
const PATH_BEND: f64 = 0.25;
const PATH_BEND_PX: (f64, f64) = (120.0, 80.0);

static GRAB: Mutex<Option<Grab>> = Mutex::new(None);

/// One XTest event, its keycode or button, and the pause after it.
type Step = (u8, u8, Option<(u64, u64)>);

#[derive(Clone)]
struct Popup {
    window: Window,
    pid: Option<u32>,
    menu: bool,
}

struct Grab {
    front: Window,
    popups: Vec<Window>,
    windows: Vec<Window>,
}

impl Grab {
    fn begun_in(front: Window, popups: &[Popup], mask: u32, windows: Vec<Window>) -> Self {
        let holds = |p: &&Popup| p.menu || p.window & !mask == front & !mask;
        Self {
            front,
            popups: popups.iter().filter(holds).map(|p| p.window).collect(),
            windows,
        }
    }

    fn seen_with(self, popups: &[Popup], mask: u32) -> Self {
        if self.popups.is_empty() {
            return self;
        }
        Self::begun_in(self.front, popups, mask, self.windows)
    }

    fn passed_to(&self, active: Window, popups: &[Popup]) -> bool {
        active != x11rb::NONE
            && !self.windows.contains(&active)
            && !self.popups.is_empty()
            && popups.iter().all(|p| !self.popups.contains(&p.window))
    }
}

struct Rng(u64);

impl Rng {
    fn seeded() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        Self((nanos ^ (u64::from(std::process::id()) << 32)) | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn between(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * ((self.next() >> 11) as f64 / (1u64 << 53) as f64)
    }

    fn int(&mut self, (lo, hi): (u64, u64)) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }

    fn ms(&mut self, range: (u64, u64)) -> Duration {
        Duration::from_millis(self.int(range))
    }
}

/// Types `text` with the keyboard map's own keycodes; false, typing nothing, when a character or modifier state needs the driver or X is unreachable.
pub fn type_mapped(text: &str, human: bool, stop: &AtomicBool) -> Result<bool, String> {
    let Ok((conn, n)) = x11rb::connect(None) else {
        return Ok(false);
    };
    let setup = conn.setup();
    let root = setup.roots[n].root;
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let _ = conn.prefetch_extension_information(xtest::X11_EXTENSION_NAME);
    let map = conn.get_keyboard_mapping(min, max - min + 1);
    if !plain(&conn) {
        return Ok(false);
    }
    let Some(map) = map.ok().and_then(|c| c.reply().ok()) else {
        return Ok(false);
    };
    let per = usize::from(map.keysyms_per_keycode.max(1));
    let find = |keysym: u32| {
        map.keysyms.chunks(per).enumerate().find_map(|(i, syms)| {
            let code = min.checked_add(u8::try_from(i).ok()?)?;
            match syms.iter().position(|s| *s == keysym) {
                Some(0) => Some((code, false)),
                Some(1) => Some((code, true)),
                _ => None,
            }
        })
    };
    let Some((shift, _)) = find(SHIFT_L) else {
        return Ok(false);
    };
    let keys: Option<Vec<(u8, bool)>> = text.chars().map(|c| find(keysym(c)?)).collect();
    let Some(keys) = keys else {
        return Ok(false);
    };
    send_plan(
        &conn,
        root,
        &type_plan(&keys, shift, human),
        None,
        &mut Rng::seeded(),
        stop,
    )?;
    Ok(true)
}

pub(crate) fn hand(gesture: Gesture, stop: &AtomicBool) -> Result<bool, String> {
    match gesture {
        Gesture::Point(to, clicks) => glide(to, clicks, stop),
        Gesture::Keys(keysyms) => press_keys(&keysyms, stop),
    }
}

pub(crate) fn check_grab(target: Option<(i64, i64)>) -> Result<(), String> {
    let Ok((conn, n)) = x11rb::connect(None) else {
        return Ok(());
    };
    let setup = conn.setup();
    let screen = &setup.roots[n];
    let (root, mask) = (screen.root, setup.resource_id_mask);
    let size = (screen.width_in_pixels, screen.height_in_pixels);
    if !keyboard_held(&conn, root) {
        *lock(&GRAB) = None;
        return Ok(());
    }
    let active = windows(&conn, root, b"_NET_ACTIVE_WINDOW")
        .first()
        .copied()
        .unwrap_or(x11rb::NONE);
    let popups = popups(&conn, root, size);
    let mut grab = lock(&GRAB);
    let seen = match grab.take() {
        Some(g) if !g.passed_to(active, &popups) => g.seen_with(&popups, mask),
        _ => {
            let windows = windows(&conn, root, b"_NET_CLIENT_LIST");
            Grab::begun_in(active, &popups, mask, windows)
        }
    };
    let began_in = grab.insert(seen).front;
    let target = target.map(|(pid, window)| {
        let (pid, window) = (u32::try_from(pid).ok(), u32::try_from(window).ok());
        (pid, window, popups)
    });
    grab_verdict(target, mask, active, began_in)
}

/// Presses `keysyms` in order, each held, and releases them in reverse; false, pressing nothing, when one has no unshifted keycode or X is unreachable.
fn press_keys(keysyms: &[u32], stop: &AtomicBool) -> Result<bool, String> {
    let Ok((conn, n)) = x11rb::connect(None) else {
        return Ok(false);
    };
    let root = conn.setup().roots[n].root;
    if !plain(&conn) {
        return Ok(false);
    }
    let Some(codes) = keycodes(&conn, keysyms) else {
        return Ok(false);
    };
    send_plan(
        &conn,
        root,
        &key_plan(&codes),
        None,
        &mut Rng::seeded(),
        stop,
    )?;
    Ok(true)
}

/// Keycodes `codes` pressed in order, each held, and released in reverse.
fn key_plan(codes: &[u8]) -> Vec<Step> {
    let mut plan: Vec<Step> = codes
        .iter()
        .map(|&c| (KEY_PRESS_EVENT, c, Some(HOLD_MS)))
        .collect();
    plan.extend(codes.iter().rev().enumerate().map(|(i, &c)| {
        (
            KEY_RELEASE_EVENT,
            c,
            (i + 1 < codes.len()).then_some(RELEASE_MS),
        )
    }));
    plan
}

fn type_plan(keys: &[(u8, bool)], shift: u8, human: bool) -> Vec<Step> {
    let mut plan = Vec::new();
    for &(code, shifted) in keys {
        if shifted {
            plan.push((KEY_PRESS_EVENT, shift, Some(MODIFIER_MS)));
        }
        plan.push((KEY_PRESS_EVENT, code, Some(HOLD_MS)));
        plan.push((KEY_RELEASE_EVENT, code, (!shifted).then_some(GAP_MS)));
        if shifted {
            plan.push((KEY_RELEASE_EVENT, shift, Some(GAP_MS)));
        }
    }
    if !human {
        plan.iter_mut().for_each(|step| step.2 = None);
    }
    plan
}

/// Moves the pointer from where it is to `to`, in root-window pixels, along a curved path with a person's speed, then presses `clicks` there with a person's timing; true once it pressed, false when it sent no press and leaves the click to the driver.
fn glide(to: (f64, f64), clicks: Option<Clicks>, stop: &AtomicBool) -> Result<bool, String> {
    let Ok((conn, n)) = x11rb::connect(None) else {
        return Ok(false);
    };
    let root = conn.setup().roots[n].root;
    let Some(at) = conn.query_pointer(root).ok().and_then(|c| c.reply().ok()) else {
        return Ok(false);
    };
    let from = (f64::from(at.root_x), f64::from(at.root_y));
    let mut rng = Rng::seeded();
    let points = path(from, to, &mut rng);
    let rest = points.last().copied().unwrap_or((at.root_x, at.root_y));
    for (x, y) in points {
        if stop.load(Ordering::Relaxed)
            || conn
                .xtest_fake_input(MOTION_NOTIFY_EVENT, 0, x11rb::CURRENT_TIME, root, x, y, 0)
                .is_err()
            || conn.flush().is_err()
        {
            return Ok(false);
        }
        thread::sleep(rng.ms(PATH_STEP_MS));
    }
    thread::sleep(rng.ms(SETTLE_MS));
    let Some(clicks) = clicks else {
        return Ok(false);
    };
    let mods = if clicks.modifiers.is_empty() {
        Some(Vec::new())
    } else {
        keycodes(&conn, &clicks.modifiers)
    };
    let Some(mods) = mods else {
        return Ok(false);
    };
    let plan = press_plan(&clicks, &mods);
    send_plan(&conn, root, &plan, Some(rest), &mut rng, stop)?;
    Ok(true)
}

/// The events of `clicks` with modifier keycodes `mods` held around them, each with the pause after it.
fn press_plan(clicks: &Clicks, mods: &[u8]) -> Vec<Step> {
    let hold = if clicks.count > 1 {
        MULTI_HOLD_MS
    } else {
        CLICK_HOLD_MS
    };
    let mut plan: Vec<_> = mods
        .iter()
        .map(|&m| (KEY_PRESS_EVENT, m, Some(MODIFIER_MS)))
        .collect();
    for i in 0..clicks.count {
        let last = i + 1 == clicks.count;
        let after = if !last {
            Some(MULTI_GAP_MS)
        } else if mods.is_empty() {
            None
        } else {
            Some(MODIFIER_MS)
        };
        plan.push((BUTTON_PRESS_EVENT, clicks.button, Some(hold)));
        plan.push((BUTTON_RELEASE_EVENT, clicks.button, after));
    }
    plan.extend(mods.iter().rev().map(|&m| (KEY_RELEASE_EVENT, m, None)));
    plan
}

/// Sends `plan`, putting the pointer back on `at` before each button press it has left, and releases whatever it still holds when it stops early.
fn send_plan(
    conn: &RustConnection,
    root: Window,
    plan: &[Step],
    at: Option<(i16, i16)>,
    rng: &mut Rng,
    stop: &AtomicBool,
) -> Result<(), String> {
    let mut sent: Vec<VoidCookie<'_, RustConnection>> = Vec::new();
    let mut held: Vec<(u8, u8)> = Vec::new();
    let done = (|| {
        for &(kind, detail, pause) in plan {
            if stop.load(Ordering::Relaxed) {
                return Err(STOPPED.to_owned());
            }
            if let (BUTTON_PRESS_EVENT, Some((x, y))) = (kind, at)
                && conn
                    .query_pointer(root)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .is_none_or(|p| (p.root_x, p.root_y) != (x, y))
            {
                sent.push(
                    conn.xtest_fake_input(
                        MOTION_NOTIFY_EVENT,
                        0,
                        x11rb::CURRENT_TIME,
                        root,
                        x,
                        y,
                        0,
                    )
                    .map_err(|e| format!("XTest: {e}"))?,
                );
            }
            sent.push(
                conn.xtest_fake_input(kind, detail, x11rb::CURRENT_TIME, root, 0, 0, 0)
                    .map_err(|e| format!("XTest: {e}"))?,
            );
            match kind {
                KEY_PRESS_EVENT => held.push((KEY_RELEASE_EVENT, detail)),
                BUTTON_PRESS_EVENT => held.push((BUTTON_RELEASE_EVENT, detail)),
                _ => held.retain(|h| *h != (kind, detail)),
            }
            if let Some(pause) = pause {
                conn.flush().map_err(|e| format!("XTest: {e}"))?;
                thread::sleep(rng.ms(pause));
            }
        }
        Ok(())
    })();
    for &(kind, detail) in held.iter().rev() {
        let _ = conn.xtest_fake_input(kind, detail, x11rb::CURRENT_TIME, root, 0, 0, 0);
    }
    let went = !sent.is_empty();
    let checked = conn
        .sync()
        .map_err(|e| format!("XTest: {e}"))
        .and(done)
        .and_then(|()| {
            sent.into_iter()
                .try_for_each(|c| c.check().map_err(|e| format!("XTest: {e}")))
        });
    checked.map_err(|e| {
        if went && !e.starts_with(STOPPED) {
            format!("{e}, after part of the input went out, so it may still take effect: read the window before sending it again")
        } else {
            e
        }
    })
}

fn keycodes(conn: &RustConnection, keysyms: &[u32]) -> Option<Vec<u8>> {
    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let map = conn
        .get_keyboard_mapping(min, max - min + 1)
        .ok()?
        .reply()
        .ok()?;
    let per = usize::from(map.keysyms_per_keycode.max(1));
    keysyms
        .iter()
        .map(|keysym| {
            let i = map
                .keysyms
                .chunks(per)
                .position(|syms| syms.first() == Some(keysym))?;
            min.checked_add(u8::try_from(i).ok()?)
        })
        .collect()
}

/// The points after `from` on an eased quadratic curve to `to` through a control point a random offset from the midpoint, each but the last a pixel off the curve at most.
fn path(from: (f64, f64), to: (f64, f64), rng: &mut Rng) -> Vec<(i16, i16)> {
    let dist = (to.0 - from.0).hypot(to.1 - from.1);
    if dist < 1.0 {
        return Vec::new();
    }
    let steps = rng.int(PATH_STEPS);
    let (bx, by) = (
        (dist * PATH_BEND).min(PATH_BEND_PX.0),
        (dist * PATH_BEND).min(PATH_BEND_PX.1),
    );
    let (cx, cy) = (
        (from.0 + to.0) / 2.0 + rng.between(-bx, bx),
        (from.1 + to.1) / 2.0 + rng.between(-by, by),
    );
    (1..=steps)
        .map(|i| {
            let t = i as f64 / steps as f64;
            let t = t * t * (3.0 - 2.0 * t);
            let u = 1.0 - t;
            let x = u * u * from.0 + 2.0 * u * t * cx + t * t * to.0;
            let y = u * u * from.1 + 2.0 * u * t * cy + t * t * to.1;
            let jitter = if i < steps { 1.0 } else { 0.0 };
            (
                pixel(x + rng.between(-jitter, jitter)),
                pixel(y + rng.between(-jitter, jitter)),
            )
        })
        .collect()
}

fn pixel(v: f64) -> i16 {
    v.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

/// Whether the core keyboard is on its first group with no lock modifier, so a keycode types its map's first or shifted keysym.
fn plain(conn: &RustConnection) -> bool {
    let (Ok(ext), Ok(state)) = (
        conn.xkb_use_extension(1, 0),
        conn.xkb_get_state(ID::USE_CORE_KBD.into()),
    ) else {
        return false;
    };
    ext.reply().is_ok_and(|e| e.supported)
        && state.reply().is_ok_and(|s| {
            u8::from(s.group) == 0 && !s.locked_mods.intersects(ModMask::LOCK | ModMask::SHIFT)
        })
}

/// The keysym of a printable ASCII character or a tab, whose Latin-1 keysyms equal their code points.
fn keysym(c: char) -> Option<u32> {
    match c {
        ' '..='~' => Some(u32::from(c)),
        '\t' => Some(TAB),
        _ => None,
    }
}

fn keyboard_held(conn: &RustConnection, root: Window) -> bool {
    let Ok(probe) = conn.generate_id() else {
        return false;
    };
    let aux = CreateWindowAux::new();
    let _ = conn.create_window(
        0,
        probe,
        root,
        -1,
        -1,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &aux,
    );
    let (mode, now) = (GrabMode::ASYNC, x11rb::CURRENT_TIME);
    let status = conn
        .grab_keyboard(false, probe, now, mode, mode)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.status);
    let _ = conn.destroy_window(probe);
    let _ = conn.flush();
    matches!(
        status,
        Some(GrabStatus::ALREADY_GRABBED | GrabStatus::FROZEN)
    )
}

fn popups(conn: &RustConnection, root: Window, size: (u16, u16)) -> Vec<Popup> {
    let atoms = [
        &b"_NET_WM_PID"[..],
        b"_NET_WM_WINDOW_TYPE",
        b"_NET_WM_WINDOW_TYPE_TOOLTIP",
        b"_NET_WM_WINDOW_TYPE_NOTIFICATION",
        b"_NET_WM_WINDOW_TYPE_DND",
        b"_NET_WM_WINDOW_TYPE_MENU",
        b"_NET_WM_WINDOW_TYPE_DROPDOWN_MENU",
        b"_NET_WM_WINDOW_TYPE_POPUP_MENU",
    ]
    .map(|name| conn.intern_atom(false, name).ok());
    let tree = conn.query_tree(root).ok();
    let [wm_pid, wm_type, tooltip, notification, dnd, menus @ ..] = atoms.map(|c| {
        c.and_then(|c| c.reply().ok())
            .map_or(x11rb::NONE, |r| r.atom)
    });
    let Some(tree) = tree.and_then(|c| c.reply().ok()) else {
        return Vec::new();
    };
    let asked: Vec<_> = tree
        .children
        .iter()
        .rev()
        .map(|&w| {
            (
                w,
                conn.get_window_attributes(w).ok(),
                conn.get_geometry(w).ok(),
                conn.get_property(false, w, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 16)
                    .ok(),
                conn.get_property(false, w, wm_pid, AtomEnum::CARDINAL, 0, 1)
                    .ok(),
                conn.get_property(false, w, wm_type, AtomEnum::ATOM, 0, 16)
                    .ok(),
            )
        })
        .collect();
    asked
        .into_iter()
        .filter_map(|(w, attrs, geometry, name, pid, kind)| {
            let attrs = attrs?.reply().ok()?;
            let geometry = geometry?.reply().ok()?;
            let p = placement(w, &attrs, &geometry, &name?.reply().ok()?.value)?;
            let kinds: Vec<u32> = kind
                .and_then(|c| c.reply().ok())
                .and_then(|r| Some(r.value32()?.collect()))
                .unwrap_or_default();
            let quiet = [tooltip, notification, dnd]
                .iter()
                .any(|t| kinds.contains(t));
            let menu = menus.iter().any(|t| kinds.contains(t));
            let pid = pid
                .and_then(|c| c.reply().ok())
                .and_then(|r| r.value32()?.next())
                .filter(|p| *p != 0);
            (p.popup && p.drawn && on_screen(p.x, p.y, p.width, p.height, size) && !quiet)
                .then_some(Popup {
                    window: w,
                    pid,
                    menu,
                })
        })
        .collect()
}

fn windows(conn: &RustConnection, root: Window, property: &[u8]) -> Vec<Window> {
    let atom = conn.intern_atom(false, property).ok();
    atom.and_then(|c| c.reply().ok())
        .and_then(|a| {
            conn.get_property(false, root, a.atom, AtomEnum::WINDOW, 0, u32::MAX / 4)
                .ok()
        })
        .and_then(|c| c.reply().ok())
        .and_then(|r| Some(r.value32()?.collect()))
        .unwrap_or_default()
}

fn on_screen(x: i16, y: i16, width: u16, height: u16, (sw, sh): (u16, u16)) -> bool {
    let (x, y, w, h) = (
        i32::from(x),
        i32::from(y),
        i32::from(width),
        i32::from(height),
    );
    w > 1 && h > 1 && x + w > 0 && y + h > 0 && x < i32::from(sw) && y < i32::from(sh)
}

fn grab_verdict(
    target: Option<(Option<u32>, Option<Window>, Vec<Popup>)>,
    mask: u32,
    active: Window,
    began_in: Window,
) -> Result<(), String> {
    let mut kept = active == began_in;
    if let Some((pid, window, popups)) = target {
        let owned = |p: &&Popup| {
            window.is_some_and(|t| p.window & !mask == t & !mask)
                || (p.pid.is_some() && p.pid == pid)
        };
        if let Some(p) = popups.iter().find(|p| !owned(p)) {
            let of = (p.pid).map_or_else(
                || format!("window 0x{:x}", p.window),
                |p| format!("pid {p}"),
            );
            return Err(format!(
                "nothing was sent: another application's menu or popup holds the keyboard ({of}), so keys would go to it; close it (Escape on it or click elsewhere) and retry"
            ));
        }
        kept &= window == Some(active) || !popups.is_empty();
    }
    if kept {
        return Ok(());
    }
    Err("nothing was sent: another window holds the keyboard, as a password prompt does, so keys would go to it; close that prompt or menu and retry (for a remote-desktop viewer, click another window and then the viewer)".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROMPT: &str = "nothing was sent: another window holds the keyboard, as a password prompt does, so keys would go to it; close that prompt or menu and retry (for a remote-desktop viewer, click another window and then the viewer)";

    #[test]
    fn printable_ascii_and_tab_have_keysyms_and_other_text_has_none() {
        assert_eq!(keysym('a'), Some(0x61));
        assert_eq!(keysym('A'), Some(0x41));
        assert_eq!(keysym('/'), Some(0x2f));
        assert_eq!(keysym('\t'), Some(TAB));
        assert_eq!(keysym('é'), None);
        assert_eq!(keysym('\u{8349}'), None);
        assert_eq!(keysym('\n'), None);
    }

    #[test]
    fn a_path_ends_on_its_point_in_bounded_steps_near_the_line_and_a_reached_point_has_none() {
        let mut rng = Rng(7);
        for _ in 0..200 {
            let p = path((10.0, 10.0), (610.0, 410.0), &mut rng);
            assert_eq!(p.last(), Some(&(610, 410)));
            assert!((PATH_STEPS.0..=PATH_STEPS.1).contains(&(p.len() as u64)));
            assert!(
                p.iter()
                    .all(|&(x, y)| (-112..=732).contains(&x) && (-112..=532).contains(&y)),
                "{p:?}"
            );
        }
        let short = path((0.0, 0.0), (3.0, 4.0), &mut rng);
        assert!((PATH_STEPS.0..=PATH_STEPS.1).contains(&(short.len() as u64)));
        assert!(
            short
                .iter()
                .all(|&(x, y)| (-1..=4).contains(&x) && (-1..=5).contains(&y)),
            "{short:?}"
        );
        assert_eq!(short.last(), Some(&(3, 4)));
        assert_eq!(path((5.0, 5.0), (5.4, 5.0), &mut rng), []);
    }

    #[test]
    fn a_click_holds_its_button_and_modifiers_wrap_a_double_click() {
        let one = Clicks {
            button: 1,
            count: 1,
            modifiers: vec![],
        };
        assert_eq!(
            press_plan(&one, &[]),
            [
                (BUTTON_PRESS_EVENT, 1, Some(CLICK_HOLD_MS)),
                (BUTTON_RELEASE_EVENT, 1, None)
            ]
        );
        let two = Clicks {
            button: 3,
            count: 2,
            modifiers: vec![0xffe3],
        };
        assert_eq!(
            press_plan(&two, &[37]),
            [
                (KEY_PRESS_EVENT, 37, Some(MODIFIER_MS)),
                (BUTTON_PRESS_EVENT, 3, Some(MULTI_HOLD_MS)),
                (BUTTON_RELEASE_EVENT, 3, Some(MULTI_GAP_MS)),
                (BUTTON_PRESS_EVENT, 3, Some(MULTI_HOLD_MS)),
                (BUTTON_RELEASE_EVENT, 3, Some(MODIFIER_MS)),
                (KEY_RELEASE_EVENT, 37, None)
            ]
        );
    }

    #[test]
    fn keys_are_held_in_order_and_released_in_reverse() {
        assert_eq!(
            key_plan(&[37, 38]),
            [
                (KEY_PRESS_EVENT, 37, Some(HOLD_MS)),
                (KEY_PRESS_EVENT, 38, Some(HOLD_MS)),
                (KEY_RELEASE_EVENT, 38, Some(RELEASE_MS)),
                (KEY_RELEASE_EVENT, 37, None)
            ]
        );
    }

    #[test]
    fn a_shifted_character_is_typed_inside_shift_and_only_human_typing_pauses() {
        let human = [
            (KEY_PRESS_EVENT, 38, Some(HOLD_MS)),
            (KEY_RELEASE_EVENT, 38, Some(GAP_MS)),
            (KEY_PRESS_EVENT, 50, Some(MODIFIER_MS)),
            (KEY_PRESS_EVENT, 38, Some(HOLD_MS)),
            (KEY_RELEASE_EVENT, 38, None),
            (KEY_RELEASE_EVENT, 50, Some(GAP_MS)),
        ];
        assert_eq!(type_plan(&[(38, false), (38, true)], 50, true), human);
        let fast: Vec<Step> = human.iter().map(|&(k, c, _)| (k, c, None)).collect();
        assert_eq!(type_plan(&[(38, false), (38, true)], 50, false), fast);
        assert_eq!(type_plan(&[], 50, true), []);
    }

    #[test]
    fn a_held_grab_refuses_another_app_s_popup_and_with_no_popup_a_window_that_was_raised() {
        let (mask, target, other) = (0x1f_ffff, 0x0360_0005, 0x0440_0001);
        let verdict = |popups: &[Popup], active: Window| {
            grab_verdict(
                Some((Some(42), Some(target), popups.to_vec())),
                mask,
                active,
                active,
            )
        };
        let foreign = [popup(0x0360_0009, Some(42)), popup(0x0440_0003, Some(77))];
        for active in [target, other] {
            assert_eq!(verdict(&foreign[..1], active), Ok(()));
            assert_eq!(verdict(&[popup(0x0360_0009, None)], active), Ok(()));
            assert_eq!(verdict(&[popup(0x0440_0003, Some(42))], active), Ok(()));
            assert_eq!(
                verdict(&foreign, active),
                Err("nothing was sent: another application's menu or popup holds the keyboard (pid 77), so keys would go to it; close it (Escape on it or click elsewhere) and retry".to_owned())
            );
            let err = verdict(&[popup(0x0440_0003, None)], active).unwrap_err();
            assert!(err.contains("(window 0x4400003)"), "{err}");
            let unread = Some((Some(42), None, vec![popup(0x0360_0009, None)]));
            assert!(grab_verdict(unread, mask, active, active).is_err());
        }
        assert_eq!(verdict(&[], target), Ok(()));
        assert_eq!(verdict(&[], other), Err(PROMPT.to_owned()));
        let unread = Some((Some(42), None, Vec::new()));
        assert_eq!(
            grab_verdict(unread, mask, x11rb::NONE, x11rb::NONE),
            Err(PROMPT.to_owned())
        );
    }

    #[test]
    fn a_held_grab_refuses_keys_once_another_window_than_the_one_it_began_in_is_active() {
        let (mask, target, prompt) = (0x1f_ffff, 0x0360_0005, 0x0440_0001);
        let own = vec![popup(0x0360_0009, Some(42))];
        for popups in [Vec::new(), own] {
            let named = || Some((Some(42), Some(target), popups.clone()));
            assert_eq!(grab_verdict(named(), mask, target, target), Ok(()));
            assert_eq!(
                grab_verdict(named(), mask, target, prompt),
                Err(PROMPT.to_owned())
            );
        }
        assert_eq!(grab_verdict(None, mask, target, target), Ok(()));
        assert_eq!(
            grab_verdict(None, mask, target, prompt),
            Err(PROMPT.to_owned())
        );
        assert_eq!(grab_verdict(None, mask, x11rb::NONE, x11rb::NONE), Ok(()));
    }

    #[test]
    fn a_grab_passes_to_a_window_that_opened_after_it_began_once_its_own_popups_or_a_menu_closed() {
        let (mask, app, other, dialog) = (0x1f_ffff, 0x0360_0005, 0x0440_0001, 0x0360_0010);
        let menu = || popup(0x0360_0009, Some(42));
        let next = || popup(0x0360_000a, Some(42));
        let foreign = || popup(0x0440_0009, Some(77));
        let panel = || Popup {
            menu: true,
            ..foreign()
        };
        let passed = |looks: &[&[Popup]], active, open: &[Popup]| {
            let begun = Grab::begun_in(app, looks[0], mask, vec![app, other]);
            let later = looks[1..].iter();
            let grab = later.fold(begun, |grab, popups| grab.seen_with(popups, mask));
            grab.passed_to(active, open)
        };
        for held in [menu(), panel()] {
            let held = [held];
            assert!(passed(&[&held], dialog, &[]));
            assert!(passed(&[&held], dialog, &[next()]));
            assert!(!passed(&[&held], dialog, &held));
            assert!(!passed(&[&held], other, &[]));
            assert!(!passed(&[&held], x11rb::NONE, &[]));
            assert!(!passed(&[&held, &[]], dialog, &[]));
            assert!(!passed(&[&[], &held], dialog, &[]));
        }
        assert!(passed(&[&[menu()], &[next()]], dialog, &[]));
        assert!(!passed(&[&[]], dialog, &[]));
        assert!(!passed(&[&[foreign()]], dialog, &[]));
    }

    #[test]
    fn a_popup_counts_only_where_it_shows_on_the_screen() {
        let screen = (1280, 800);
        assert!(on_screen(100, 200, 180, 240, screen));
        assert!(on_screen(-50, -50, 60, 60, screen));
        assert!(!on_screen(-1000, -1000, 5, 5, screen));
        assert!(!on_screen(1280, 0, 100, 100, screen));
        assert!(!on_screen(0, 800, 100, 100, screen));
        assert!(!on_screen(10, 10, 1, 1, screen));
    }

    #[test]
    fn pauses_and_offsets_stay_in_their_ranges() {
        let mut rng = Rng(9);
        for _ in 0..1000 {
            assert!((HOLD_MS.0..=HOLD_MS.1).contains(&(rng.ms(HOLD_MS).as_millis() as u64)));
            assert!((-1.0..1.0).contains(&rng.between(-1.0, 1.0)));
        }
    }

    fn popup(window: Window, pid: Option<u32>) -> Popup {
        Popup {
            window,
            pid,
            menu: false,
        }
    }
}
