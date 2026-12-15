//! The Linux desk backend: the AT-SPI client's async calls, run on the worker thread by a runtime of its own so their fan-out stays concurrent, and screen reads over MIT-SHM.

use std::time::Duration;

use desk_core::shot::OFF_SCREEN;
use desk_core::window::{TITLE_TIERS, title_matches};
use tokio::runtime::{Builder, Runtime};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, EventMask,
    Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::atspi::{self, Atspi, Obj};
use crate::model::{Access, Act, Capture, Extras, Frame, Modal, Node, Tree};
use crate::xshm::{Grabber, ask, clip};

const FRAME_ROLES: [u32; 6] = [2, 16, 19, 20, 23, WINDOW_ROLE];
const WINDOW_ROLE: u32 = 69;

pub struct Spi {
    rt: Runtime,
    atspi: Atspi,
    grabber: Option<Grabber>,
    /// The X watch of the running wait; `Some(None)` once it failed to open or read.
    watch: Option<Option<XWatch>>,
    seen: u64,
}

impl Spi {
    pub fn open() -> Result<Self, String> {
        let rt = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("start the AT-SPI runtime: {e}"))?;
        Ok(Self {
            rt,
            atspi: Atspi::default(),
            grabber: None,
            watch: None,
            seen: 0,
        })
    }

    fn twin_of(
        &mut self,
        frames: &[Frame],
        w: u32,
        pid: Option<u32>,
        title: &str,
    ) -> Option<String> {
        let twins: Vec<&Frame> = frames
            .iter()
            .filter(|f| pid.is_some() && f.pid == pid && f.title == title)
            .collect();
        if title.is_empty() || twins.len() < 2 {
            return None;
        }
        let top = self.shm(|g| {
            let top = g.top_level(w)?;
            Ok(g.mapped()?.into_iter().find(|p| p.id == top))
        })??;
        let place = [
            i32::from(top.x),
            i32::from(top.y),
            i32::from(top.width),
            i32::from(top.height),
        ];
        let rects: Vec<(&str, [i32; 4])> = twins
            .iter()
            .filter_map(|f| Some((f.id.as_str(), f.bounds.filter(|_| !f.stale)?)))
            .collect();
        twin_in(&rects, place).map(str::to_owned)
    }

    /// `read` on the grabber; none when MIT-SHM is out of reach.
    fn shm<T>(&mut self, read: impl Fn(&Grabber) -> Result<T, String>) -> Option<T> {
        reuse(&mut self.grabber, Grabber::open, Grabber::current, read)
    }

    fn listed(&self) -> Result<Vec<atspi::Frame>, String> {
        let listed = self.rt.block_on(self.atspi.frames());
        if listed.is_err() {
            self.rt.block_on(self.atspi.reset());
        }
        listed
    }
}

impl Access for Spi {
    fn frames(&mut self) -> Result<Vec<Frame>, String> {
        let mut listed = self.listed()?;
        let pids: Vec<u32> = listed
            .iter()
            .filter(|f| unplaced(f))
            .filter_map(|f| f.pid)
            .collect();
        if !pids.is_empty()
            && let Some(clients) = self.shm(|g| g.clients_of(&pids))
        {
            place(&mut listed, &clients, unplaced);
        }
        let mut frames: Vec<Frame> = listed.into_iter().map(frame).collect();
        let Some(Some((w, pid, title))) =
            self.shm(|g| Ok(g.active().and_then(|w| Some((w, g.pid(w), g.title(w)?)))))
        else {
            return Ok(frames);
        };
        let twin = self.twin_of(&frames, w, pid, &title);
        settle_active(&mut frames, pid, &title, twin.as_deref());
        Ok(frames)
    }

    fn hint(&mut self) -> Option<u64> {
        let Some(slot) = &mut self.watch else {
            let watch = XWatch::open().ok();
            let first = watch.is_some().then_some(self.seen);
            self.watch = Some(watch);
            // the next hint moves, so the first tick reads a change that came before the watch
            self.seen += 1;
            return first;
        };
        match slot.as_mut()?.drain() {
            Ok(n) => {
                self.seen += n;
                Some(self.seen)
            }
            Err(_) => {
                *slot = None;
                None
            }
        }
    }

    fn end_hint(&mut self) {
        self.watch = None;
    }

    fn tree(&mut self, frame: &Frame, extras: Extras) -> Result<Tree, String> {
        let window = Obj::parse(&frame.id)?;
        let t = self.rt.block_on(self.atspi.tree(window, extras))?;
        Ok(Tree {
            frame: frame.clone(),
            nodes: t.nodes.into_iter().map(node).collect(),
            truncated: t.truncated,
            phases: t.phases,
        })
    }

    fn focused(&mut self, frame: &Frame, within: Duration) -> Result<Option<String>, String> {
        let window = Obj::parse(&frame.id)?;
        Ok(answered(&self.rt, within, self.atspi.focused(window))
            .flatten()
            .map(|o| o.id()))
    }

    fn node(&mut self, id: &str, extras: Extras, chars: usize) -> Result<Node, String> {
        let obj = Obj::parse(id)?;
        let n = self.rt.block_on(self.atspi.node(obj, extras, chars))?;
        Ok(node(n))
    }

    fn ancestors(&mut self, id: &str) -> Result<Vec<String>, String> {
        let obj = Obj::parse(id)?;
        let chain = self.rt.block_on(self.atspi.ancestors(&obj))?;
        Ok(chain.iter().map(Obj::id).collect())
    }

    fn at(&mut self, window: &str, x: i32, y: i32) -> Result<Option<String>, String> {
        if self
            .shm(|g| Ok(g.size()))
            .is_some_and(|size| !in_screen(size, x, y))
        {
            return Ok(None);
        }
        let within = Obj::parse(window)?;
        let hit = self.rt.block_on(self.atspi.at_point(&within, x, y))?;
        Ok(hit.as_ref().map(Obj::id))
    }

    fn covering(
        &mut self,
        frame: &Frame,
        x: i32,
        y: i32,
    ) -> Result<Option<(String, Option<u32>)>, String> {
        let bounds = frame.bounds.or_else(|| {
            let obj = Obj::parse(&frame.id).ok()?;
            self.rt.block_on(self.atspi.extents(&obj)).ok()
        });
        Ok(self
            .shm(|g| g.cover_at((x, y), bounds, frame.pid, &frame.title))
            .flatten())
    }

    fn pid_of(&mut self, id: &str) -> Result<Option<u32>, String> {
        let obj = Obj::parse(id)?;
        Ok(self.rt.block_on(self.atspi.pid(&obj.bus)).ok())
    }

    fn runs_dialogs_inside_actions(&mut self, id: &str) -> bool {
        Obj::parse(id).is_ok_and(|obj| atspi::runs_dialogs_inside_actions(&obj.bus))
    }

    fn act(&mut self, id: &str, act: Act) -> Result<bool, String> {
        let obj = Obj::parse(id)?;
        self.rt.block_on(async {
            match act {
                Act::Action => self.atspi.do_action(&obj).await,
                Act::Select => self.atspi.select(&obj).await,
                Act::Focus => self.atspi.grab_focus(&obj).await,
            }
        })
    }

    fn capture(&mut self, rect: [f64; 4], overlay: bool) -> Result<Option<Capture>, String> {
        let Some((size, shown)) = self.shm(|g| Ok((g.size(), overlay && g.overlay_shown()?)))
        else {
            return Ok(None);
        };
        if shown {
            return Ok(None);
        }
        let clipped = clip(rect, size).ok_or(OFF_SCREEN)?;
        let rgb = self.shm(|g| g.region(clipped));
        Ok(rgb.map(|rgb| Capture {
            rect: clipped.map(i32::unsigned_abs),
            rgb,
        }))
    }

    fn modals(&mut self) -> Vec<Modal> {
        self.shm(Grabber::modals).unwrap_or_default()
    }

    fn close(&mut self, frame: &Frame) -> Result<(), String> {
        close(&frame.title, frame.pid, frame.number)
    }

    fn shells(&mut self) -> Vec<u32> {
        self.shm(|g| Ok(g.shell_pids())).unwrap_or_default()
    }

    fn foreground(&mut self) -> Option<i64> {
        self.shm(|g| Ok(g.active())).flatten().map(i64::from)
    }

    fn frame_extents(&mut self, windows: &[u32]) -> Vec<[u32; 4]> {
        self.shm(|g| Ok(g.frame_extents(windows)))
            .unwrap_or_default()
    }

    fn unanswered(&mut self) -> Option<Frame> {
        let (pid, title) =
            self.shm(|g| Ok(g.active().and_then(|w| Some((g.pid(w)?, g.title(w)?)))))??;
        let frames = self.listed().ok()?;
        unlisted(frames.iter().map(|f| f.pid), pid).then(|| Frame {
            title,
            role: "window",
            pid: Some(pid),
            app: app(pid),
            ..Frame::default()
        })
    }
}

/// An X connection that counts the changes of the root and its clients that the window list shows.
struct XWatch {
    conn: RustConnection,
    watched: Watched,
    clients: Vec<Window>,
}

impl XWatch {
    fn open() -> Result<Self, String> {
        let (conn, n) = x11rb::connect(None).map_err(|e| format!("connect X: {e}"))?;
        let root = conn.setup().roots[n].root;
        let [list, active, name] = [
            &b"_NET_CLIENT_LIST"[..],
            b"_NET_ACTIVE_WINDOW",
            b"_NET_WM_NAME",
        ]
        .map(|name| conn.intern_atom(false, name))
        .map(|sent| ask(sent, "intern atom").map(|r| r.atom));
        let mask = EventMask::PROPERTY_CHANGE | EventMask::SUBSTRUCTURE_NOTIFY;
        conn.change_window_attributes(root, &ChangeWindowAttributesAux::new().event_mask(mask))
            .map_err(|e| format!("watch the root: {e}"))?;
        let mut watch = Self {
            conn,
            watched: Watched {
                root,
                list: list?,
                active: active?,
                name: name?,
            },
            clients: Vec::new(),
        };
        watch.follow()?;
        Ok(watch)
    }

    /// Watches the titles of the clients in the root's client list that it does not watch yet.
    fn follow(&mut self) -> Result<(), String> {
        let (root, list) = (self.watched.root, self.watched.list);
        let sent = self
            .conn
            .get_property(false, root, list, AtomEnum::WINDOW, 0, 4096);
        let clients: Vec<Window> = ask(sent, "read the client list")?
            .value32()
            .map(Iterator::collect)
            .unwrap_or_default();
        let aux = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        for &c in clients.iter().filter(|c| !self.clients.contains(c)) {
            self.conn
                .change_window_attributes(c, &aux)
                .map_err(|e| format!("watch a client: {e}"))?;
        }
        self.conn.flush().map_err(|e| format!("flush X: {e}"))?;
        self.clients = clients;
        Ok(())
    }

    /// The window list changes queued since the last call; a client list change also reads that list.
    fn drain(&mut self) -> Result<u64, String> {
        let (mut changes, mut listed) = (0, false);
        while let Some(e) = self
            .conn
            .poll_for_event()
            .map_err(|e| format!("read X events: {e}"))?
        {
            changes += u64::from(self.watched.counts(&e));
            listed |= matches!(&e, Event::PropertyNotify(p)
                if p.window == self.watched.root && p.atom == self.watched.list);
        }
        if listed {
            self.follow()?;
        }
        Ok(changes)
    }
}

struct Watched {
    root: Window,
    list: Atom,
    active: Atom,
    name: Atom,
}

impl Watched {
    fn counts(&self, e: &Event) -> bool {
        match e {
            Event::PropertyNotify(p) if p.window == self.root => {
                p.atom == self.list || p.atom == self.active
            }
            Event::PropertyNotify(p) => {
                p.atom == self.name || p.atom == u32::from(AtomEnum::WM_NAME)
            }
            Event::MapNotify(m) => !m.override_redirect,
            Event::ConfigureNotify(c) => !c.override_redirect,
            Event::UnmapNotify(_) | Event::DestroyNotify(_) => true,
            _ => false,
        }
    }
}

fn frame(f: atspi::Frame) -> Frame {
    Frame {
        id: f.obj.id(),
        role: atspi::role_name(f.role, true),
        pid: f.pid,
        active: f.active(),
        app: f.pid.and_then(app),
        stale: f.stale,
        unlisted: !FRAME_ROLES.contains(&f.role),
        framed: f.role != WINDOW_ROLE,
        title: f.name,
        bounds: f.bounds,
        ..Frame::default()
    }
}

fn in_screen((width, height): (usize, usize), x: i32, y: i32) -> bool {
    usize::try_from(x).is_ok_and(|x| x < width) && usize::try_from(y).is_ok_and(|y| y < height)
}

fn unplaced(f: &atspi::Frame) -> bool {
    f.bounds.is_none() && atspi::placeless(&f.obj.bus)
}

fn place(
    frames: &mut [atspi::Frame],
    clients: &[(u32, String, [i32; 4])],
    wants: impl Fn(&atspi::Frame) -> bool,
) {
    for i in 0..frames.len() {
        let f = &frames[i];
        let twins = frames.iter().filter(|g| g.pid == f.pid && g.name == f.name);
        let mut of = clients
            .iter()
            .filter(|(p, title, _)| f.pid == Some(*p) && *title == f.name);
        if wants(f)
            && twins.count() == 1
            && let (Some((_, _, rect)), None) = (of.next(), of.next())
        {
            frames[i].bounds = Some(*rect);
        }
    }
}

/// Leaves active only the frame of the X active window, since GTK keeps a window's AT-SPI active state after the focus moves to another X window.
fn settle_active(frames: &mut [Frame], pid: Option<u32>, title: &str, twin: Option<&str>) {
    let Some(pid) = pid.filter(|&p| p != 0) else {
        return;
    };
    if !frames.iter().any(|f| f.pid == Some(pid)) {
        for f in frames.iter_mut().filter(|f| f.stale) {
            f.active = false;
        }
        return;
    }
    let named: Vec<usize> = (0..frames.len())
        .filter(|&i| !title.is_empty() && frames[i].pid == Some(pid) && frames[i].title == title)
        .collect();
    let stale = || named.iter().copied().filter(|&i| frames[i].stale);
    let front = match (&named[..], twin) {
        ([one], _) => Some(*one),
        (_, Some(id)) => named.iter().copied().find(|&i| frames[i].id == id),
        _ => stale()
            .find(|&i| frames[i].active)
            .or_else(|| stale().next()),
    };
    for (i, f) in frames.iter_mut().enumerate() {
        f.active = if named.is_empty() {
            f.active && f.pid == Some(pid)
        } else {
            front == Some(i)
        };
    }
}

fn twin_in<'a>(rects: &[(&'a str, [i32; 4])], frame: [i32; 4]) -> Option<&'a str> {
    let overlaps = |r: &[i32; 4]| {
        r[0] < frame[0] + frame[2]
            && frame[0] < r[0] + r[2]
            && r[1] < frame[1] + frame[3]
            && frame[1] < r[1] + r[3]
    };
    let inside = |r: &[i32; 4]| {
        r[0] >= frame[0]
            && r[1] >= frame[1]
            && r[0] + r[2] <= frame[0] + frame[2]
            && r[1] + r[3] <= frame[1] + frame[3]
    };
    let gap = |r: &[i32; 4]| (0..4).map(|i| (r[i] - frame[i]).abs()).sum::<i32>();
    let held: Vec<_> = rects.iter().filter(|(_, r)| inside(r)).collect();
    let pool = if held.is_empty() {
        rects.iter().filter(|(_, r)| overlaps(r)).collect()
    } else {
        held
    };
    let mut near: Vec<(i32, &str)> = pool.iter().map(|(id, r)| (gap(r), *id)).collect();
    near.sort_unstable();
    match near.as_slice() {
        [(_, id)] => Some(id),
        [(a, id), (b, _), ..] if a < b => Some(id),
        _ => None,
    }
}

/// Whether process `pid` owns none of the frames whose processes are `pids`.
fn unlisted(mut pids: impl Iterator<Item = Option<u32>>, pid: u32) -> bool {
    pid != 0 && pids.all(|p| p != Some(pid))
}

fn node(n: atspi::Node) -> Node {
    let (mnemonic, shortcut) = n.keys.as_deref().map_or((None, None), atspi::key_combos);
    Node {
        id: n.obj.id(),
        parent: n.parent,
        depth: n.depth,
        role: n.role(),
        native_role: n.native_role().map(str::to_owned),
        states: n.state_names(),
        shortcut,
        mnemonic,
        bounds: n.bounds,
        name: n.name,
        description: n.description,
        value: n.value,
        keys: n.keys,
        url: n.url,
        truncated: false,
    }
}

/// Asks the window manager to close X window `window`, or without one the managed window titled `want` of process `pid`; refuses a title two windows share.
fn close(want: &str, pid: Option<u32>, window: Option<u32>) -> Result<(), String> {
    let (conn, n) = x11rb::connect(None).map_err(|e| format!("connect X: {e}"))?;
    let root = conn.setup().roots[n].root;
    let atom = |name: &[u8]| ask(conn.intern_atom(false, name), "intern atom").map(|r| r.atom);
    let [supported, list, name, utf8, wm_pid, close] = [
        &b"_NET_SUPPORTED"[..],
        b"_NET_CLIENT_LIST",
        b"_NET_WM_NAME",
        b"UTF8_STRING",
        b"_NET_WM_PID",
        b"_NET_CLOSE_WINDOW",
    ]
    .map(atom);
    let (supported, list, name, utf8, wm_pid, close) =
        (supported?, list?, name?, utf8?, wm_pid?, close?);
    let prop = |w: u32, p: u32, kind: u32| {
        conn.get_property(false, w, p, kind, 0, 1024)
            .ok()
            .and_then(|c| c.reply().ok())
    };
    let closes = prop(root, supported, AtomEnum::ATOM.into())
        .and_then(|r| r.value32().map(|mut v| v.any(|a| a == close)))
        .unwrap_or(false);
    if !closes {
        return Err(format!(
            "close {want:?}: the window manager does not support _NET_CLOSE_WINDOW"
        ));
    }
    let w = match window {
        Some(w) => w,
        None => {
            let clients: Vec<u32> = prop(root, list, AtomEnum::WINDOW.into())
                .and_then(|r| r.value32().map(Iterator::collect))
                .unwrap_or_default();
            let windows: Vec<(u32, String)> = clients
                .into_iter()
                .filter(|&w| {
                    pid.is_none_or(|p| {
                        prop(w, wm_pid, AtomEnum::CARDINAL.into())
                            .and_then(|r| r.value32().and_then(|mut v| v.next()))
                            == Some(p)
                    })
                })
                .map(|w| {
                    let title = prop(w, name, utf8)
                        .map(|r| String::from_utf8_lossy(&r.value).into_owned())
                        .unwrap_or_default();
                    (w, title)
                })
                .collect();
            pick_window(&windows, want)?
        }
    };
    let event = ClientMessageEvent::new(32, w, close, [0, 2, 0, 0, 0]);
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        event,
    )
    .map_err(|e| format!("close {want:?}: {e}"))?;
    // a round trip, not a flush: a connection that ends right after a flush can lose the event
    conn.sync().map_err(|e| format!("close {want:?}: {e}"))
}

/// The one window of `windows` whose title matches `want` at the closest tier; two at that tier are refused.
fn pick_window(windows: &[(u32, String)], want: &str) -> Result<u32, String> {
    let found = (0..TITLE_TIERS)
        .map(|tier| {
            windows
                .iter()
                .filter(|(_, t)| title_matches(tier, t, want))
                .collect::<Vec<_>>()
        })
        .find(|m| !m.is_empty())
        .ok_or_else(|| format!("no window {want:?}"))?;
    match found[..] {
        [(w, _)] => Ok(*w),
        _ => Err(format!(
            "close {want:?}: {} windows of the process have that title; close one with its close button",
            found.len()
        )),
    }
}

/// The file name of process `pid`'s executable, as the allowlist names a Linux app; none when it cannot be read, which the allowlist refuses.
fn app(pid: u32) -> Option<String> {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let name = exe.file_name()?.to_string_lossy();
    Some(name.trim_end_matches(" (deleted)").to_owned()).filter(|n| !n.is_empty())
}

/// What `lookup` answers within `within` on `rt`; none once the time is up, which drops the lookup and frees the runtime.
fn answered<T>(rt: &Runtime, within: Duration, lookup: impl Future<Output = T>) -> Option<T> {
    rt.block_on(async { tokio::time::timeout(within, lookup).await })
        .ok()
}

/// `read` on the grabber in `slot`, opened on first use, after a screen change and once after a failed read.
fn reuse<G, T>(
    slot: &mut Option<G>,
    open: impl Fn() -> Result<G, String>,
    current: impl Fn(&G) -> bool,
    read: impl Fn(&G) -> Result<T, String>,
) -> Option<T> {
    let g = match slot.take() {
        Some(g) if current(&g) => g,
        stale => {
            drop(stale);
            open().ok()?
        }
    };
    let (g, out) = if let Ok(out) = read(&g) {
        (g, out)
    } else {
        drop(g);
        let g = open().ok()?;
        let out = read(&g).ok()?;
        (g, out)
    };
    *slot = Some(g);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_x_active_window_wins_over_a_stale_at_spi_active_state() {
        let mut frames = vec![
            window("a.txt - Mousepad", 7, true),
            window("b.txt - Mousepad", 7, false),
            window("Terminal", 9, false),
        ];
        settle_active(&mut frames, Some(7), "b.txt - Mousepad", None);
        assert_eq!(actives(&frames), ["b.txt - Mousepad"]);
        let mut frames = vec![
            window("a.txt - Mousepad", 7, true),
            window("Terminal", 9, false),
        ];
        settle_active(&mut frames, Some(9), "Terminal", None);
        assert_eq!(actives(&frames), ["Terminal"]);
    }

    #[test]
    fn an_x_active_window_without_a_frame_of_its_title_keeps_only_its_pids_at_spi_actives() {
        let mut frames = vec![
            window("a.txt - Mousepad", 7, true),
            window("Terminal", 9, true),
        ];
        settle_active(&mut frames, Some(9), "Desktop", None);
        assert_eq!(actives(&frames), ["Terminal"]);
        let mut frames = vec![window("a.txt - Mousepad", 7, true)];
        settle_active(&mut frames, None, "a.txt - Mousepad", None);
        assert_eq!(actives(&frames), ["a.txt - Mousepad"]);
    }

    #[test]
    fn title_twins_of_the_x_active_window_leave_no_frame_active() {
        for marked in [[false, false], [false, true], [true, true]] {
            let mut frames = vec![
                window("Untitled", 7, marked[0]),
                window("Untitled", 7, marked[1]),
                window("Terminal", 9, true),
            ];
            settle_active(&mut frames, Some(7), "Untitled", None);
            assert!(actives(&frames).is_empty(), "{marked:?}");
        }
    }

    #[test]
    fn the_title_twin_placed_at_the_x_active_frame_is_the_active_one() {
        let mut frames = vec![
            window("Untitled", 7, false),
            window("Untitled", 7, false),
            window("Terminal", 9, true),
        ];
        frames[0].id = "a".into();
        frames[1].id = "b".into();
        settle_active(&mut frames, Some(7), "Untitled", Some("b"));
        assert_eq!(actives(&frames), ["Untitled"]);
        assert!(frames[1].active);
    }

    #[test]
    fn a_frame_picks_the_twin_inside_it_else_the_closest_overlapping_and_none_on_a_tie() {
        let rects = [("a", [0, 0, 400, 300]), ("b", [500, 100, 400, 300])];
        assert_eq!(twin_in(&rects, [490, 70, 420, 340]), Some("b"));
        assert_eq!(twin_in(&rects, [2000, 0, 10, 10]), None);
        let cascade = [("a", [100, 100, 400, 300]), ("b", [130, 130, 400, 300])];
        assert_eq!(twin_in(&cascade, [125, 100, 410, 335]), Some("b"));
        let xfce = [
            ("40", [0, 27, 827, 517]),
            ("68", [453, 283, 827, 517]),
            ("118", [453, 27, 827, 517]),
        ];
        assert_eq!(twin_in(&xfce, [453, 283, 827, 517]), Some("68"));
        let stacked = [("a", [100, 100, 400, 300]), ("b", [100, 100, 400, 300])];
        assert_eq!(twin_in(&stacked, [95, 75, 410, 330]), None);
    }

    #[test]
    fn an_untitled_x_active_window_never_names_an_untitled_popup_active() {
        let mut frames = vec![
            window("a.txt - Mousepad", 7, true),
            window("", 7, false),
            window("Terminal", 9, true),
        ];
        settle_active(&mut frames, Some(7), "", None);
        assert_eq!(actives(&frames), ["a.txt - Mousepad"]);
    }

    #[test]
    fn only_a_process_with_no_frame_is_unlisted() {
        let pids = [Some(814), Some(1649), None, Some(5151)];
        assert!(unlisted(pids.into_iter(), 5173));
        assert!(!unlisted(pids.into_iter(), 5151));
        assert!(!unlisted(pids.into_iter(), 0));
        assert!(unlisted(std::iter::empty(), 5173));
    }

    #[test]
    fn an_x_pid_of_zero_or_of_no_frame_keeps_the_at_spi_state() {
        for pid in [0, 42] {
            let mut frames = vec![
                window("a.txt - Mousepad", 7, true),
                window("Terminal", 9, true),
            ];
            settle_active(&mut frames, Some(pid), "Terminal", None);
            assert_eq!(actives(&frames), ["a.txt - Mousepad", "Terminal"]);
        }
    }

    #[test]
    fn a_hung_window_loses_its_active_state_once_an_app_without_frames_has_the_x_focus() {
        let mut frames = vec![
            window("Untitled 1 \u{2014} LibreOffice Calc", 7, true),
            window("Terminal", 9, true),
        ];
        frames[0].stale = true;
        settle_active(&mut frames, Some(42), "xterm", None);
        assert_eq!(actives(&frames), ["Terminal"]);
    }

    #[test]
    fn hung_title_twins_of_the_x_active_window_keep_one_frame_active() {
        for marked in [[false, false], [false, true]] {
            let mut frames = vec![
                window("Untitled", 7, marked[0]),
                window("Untitled", 7, marked[1]),
                window("Terminal", 9, true),
            ];
            frames[0].id = "a".into();
            frames[1].id = "b".into();
            frames[0].stale = true;
            frames[1].stale = true;
            settle_active(&mut frames, Some(7), "Untitled", None);
            let active: Vec<&str> = frames
                .iter()
                .filter(|f| f.active)
                .map(|f| f.id.as_str())
                .collect();
            assert_eq!(active, [if marked[1] { "b" } else { "a" }], "{marked:?}");
        }
    }

    #[test]
    fn only_list_active_title_and_structure_x_events_move_the_hint() {
        let watched = Watched {
            root: 1,
            list: 10,
            active: 11,
            name: 12,
        };
        let property = |window, atom| {
            Event::PropertyNotify(x11rb::protocol::xproto::PropertyNotifyEvent {
                window,
                atom,
                ..Default::default()
            })
        };
        for e in [
            property(1, 10),
            property(1, 11),
            property(7, 12),
            property(7, AtomEnum::WM_NAME.into()),
            Event::MapNotify(Default::default()),
            Event::UnmapNotify(Default::default()),
            Event::DestroyNotify(Default::default()),
            Event::ConfigureNotify(Default::default()),
        ] {
            assert!(watched.counts(&e), "{e:?}");
        }
        for e in [
            property(1, 12),
            property(1, 99),
            property(7, 10),
            property(7, 99),
            Event::MapNotify(x11rb::protocol::xproto::MapNotifyEvent {
                override_redirect: true,
                ..Default::default()
            }),
            Event::ConfigureNotify(x11rb::protocol::xproto::ConfigureNotifyEvent {
                override_redirect: true,
                ..Default::default()
            }),
            Event::Expose(Default::default()),
            Event::FocusIn(Default::default()),
            Event::CreateNotify(Default::default()),
        ] {
            assert!(!watched.counts(&e), "{e:?}");
        }
    }

    #[test]
    fn a_lookup_past_its_deadline_is_dropped_and_the_runtime_answers_the_next_call() {
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        let started = std::time::Instant::now();
        let stalled = answered(
            &rt,
            Duration::from_millis(50),
            std::future::pending::<Option<Obj>>(),
        );
        assert_eq!(stalled, None);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            answered(&rt, Duration::from_millis(50), async { Some(7) }),
            Some(Some(7))
        );
    }

    #[test]
    fn a_current_segment_is_kept_and_a_stale_or_failed_one_goes_before_its_replacement_opens() {
        let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let opened = std::cell::Cell::new(0);
        let (stale, fail) = (std::cell::Cell::new(false), std::cell::Cell::new(false));
        let open = || {
            opened.set(opened.get() + 1);
            log.borrow_mut().push(format!("open {}", opened.get()));
            Ok(Logged(opened.get(), log.clone()))
        };
        let current = |_: &Logged| !stale.replace(false);
        let read = |g: &Logged| {
            if fail.replace(false) {
                Err("BadAlloc".to_owned())
            } else {
                Ok(g.0)
            }
        };
        let mut slot = None;
        assert_eq!(reuse(&mut slot, open, current, read), Some(1));
        assert_eq!(reuse(&mut slot, open, current, read), Some(1));
        stale.set(true);
        assert_eq!(reuse(&mut slot, open, current, read), Some(2));
        fail.set(true);
        assert_eq!(reuse(&mut slot, open, current, read), Some(3));
        assert_eq!(
            *log.borrow(),
            ["open 1", "drop 1", "open 2", "drop 2", "open 3"]
        );
    }

    #[test]
    fn a_node_keeps_the_atspi_states_role_and_raw_key_binding() {
        let n = atspi::Node {
            obj: std::rc::Rc::new(Obj::parse("1.17/5").unwrap()),
            role: 43,
            name: "Save".into(),
            states: (1 << 8) | (1 << 25) | (1 << 30),
            ifaces: 0,
            parent: Some(0),
            depth: 2,
            keys: Some("<Alt>s;;<Control>s".into()),
            bounds: Some([1, 2, 3, 4]),
            ..atspi::Node::default()
        };
        let m = node(n);
        assert_eq!(m.id, "1.17/5");
        assert_eq!(m.role, "button");
        assert_eq!(m.states, vec!["showing", "visible"]);
        assert_eq!(m.mnemonic.as_deref(), Some("alt+s"));
        assert_eq!(m.shortcut.as_deref(), Some("ctrl+s"));
        assert_eq!(m.keys.as_deref(), Some("<Alt>s;;<Control>s"));
        assert_eq!(m.bounds, Some([1, 2, 3, 4]));
    }

    #[test]
    fn close_picks_the_one_matching_window_and_refuses_twins() {
        let windows = vec![
            (1, "notes.txt - Mousepad".to_owned()),
            (2, "Save As".to_owned()),
        ];
        assert_eq!(pick_window(&windows, "Save As"), Ok(2));
        assert_eq!(pick_window(&windows, "notes.txt - Mousepad"), Ok(1));
        assert!(pick_window(&windows, "Print").is_err());
        let twins = vec![(1, "Save As".to_owned()), (2, "Save As".to_owned())];
        let err = pick_window(&twins, "Save As").unwrap_err();
        assert!(err.contains("2 windows"), "{err}");
    }

    #[test]
    fn a_hit_test_point_below_right_of_or_before_the_screen_is_off_it() {
        assert!(!in_screen((1280, 800), 1052, 862));
        assert!(in_screen((1280, 1024), 1139, 917));
        assert!(in_screen((1280, 800), 0, 0));
        assert!(in_screen((1280, 800), 1279, 799));
        assert!(!in_screen((1280, 800), 1280, 10));
        assert!(!in_screen((1280, 800), 10, 800));
        assert!(!in_screen((1280, 800), -1, 10));
        assert!(!in_screen((1280, 800), 10, -1));
    }

    #[test]
    fn a_frame_takes_the_window_role_its_id_and_active_state() {
        let f = atspi::Frame {
            states: 1 << 1,
            ..gtk4("Untitled - Mousepad", Some(42))
        };
        let m = frame(f.clone());
        assert_eq!(
            (m.id.as_str(), m.title.as_str(), m.role, m.pid, m.active),
            ("1.17/5", "Untitled - Mousepad", "window", Some(42), true)
        );
        assert!(!m.unlisted && m.framed && !m.stale);
        let own = std::process::id();
        let mine = frame(atspi::Frame {
            role: 69,
            pid: Some(own),
            stale: true,
            ..f
        });
        assert!(!mine.unlisted && !mine.framed && mine.stale);
        assert_eq!(mine.app, app(own));
        assert!(mine.app.is_some());
        assert_eq!(app(u32::MAX), None);
    }

    #[test]
    fn a_qt_window_whose_top_level_is_a_filler_is_listed() {
        let qt = frame(atspi::Frame {
            obj: Obj::parse("1.38/2147483650").unwrap(),
            role: 20,
            states: 1 << 1,
            ..gtk4("waits PyQt", Some(42))
        });
        assert!(!qt.unlisted && qt.framed);
        assert_eq!((qt.title.as_str(), qt.active), ("waits PyQt", true));
    }

    #[test]
    fn a_frame_keeps_its_screen_extents_as_bounds() {
        let f = atspi::Frame {
            bounds: Some([150, 40, 640, 480]),
            ..gtk4("notes.txt - Mousepad", Some(42))
        };
        assert_eq!(frame(f.clone()).bounds, Some([150, 40, 640, 480]));
        assert_eq!(frame(atspi::Frame { bounds: None, ..f }).bounds, None);
    }

    #[test]
    fn a_gtk_4_frame_takes_the_rectangle_of_the_one_x_client_of_its_pid_and_title() {
        let mut frames = vec![
            gtk4("notes - Text Editor", Some(7)),
            gtk4("Preferences", Some(7)),
            atspi::Frame {
                bounds: Some([0, 27, 827, 517]),
                ..gtk4("a.txt - Mousepad", Some(9))
            },
            gtk4("Preferences", None),
        ];
        let clients = [
            (7, "notes - Text Editor".to_owned(), [453, 283, 829, 518]),
            (11, "Preferences".to_owned(), [10, 10, 400, 300]),
            (7, "Preferences".to_owned(), [600, 200, 400, 300]),
            (9, "a.txt - Mousepad".to_owned(), [1, 1, 1, 1]),
        ];
        place(&mut frames, &clients, |f| f.bounds.is_none());
        let got: Vec<_> = frames.iter().map(|f| f.bounds).collect();
        assert_eq!(
            got,
            [
                Some([453, 283, 829, 518]),
                Some([600, 200, 400, 300]),
                Some([0, 27, 827, 517]),
                None
            ]
        );
    }

    #[test]
    fn frames_or_x_clients_that_share_a_process_and_title_take_no_rectangle() {
        let clients = [
            (7, "Untitled".to_owned(), [0, 0, 400, 300]),
            (7, "Untitled".to_owned(), [30, 30, 400, 300]),
            (7, "Notes".to_owned(), [60, 60, 400, 300]),
        ];
        let mut frames = vec![gtk4("Untitled", Some(7))];
        place(&mut frames, &clients, |_| true);
        assert_eq!(frames[0].bounds, None);
        let mut frames = vec![gtk4("Notes", Some(7)), gtk4("Notes", Some(7))];
        place(&mut frames, &clients, |_| true);
        assert_eq!((frames[0].bounds, frames[1].bounds), (None, None));
        let mut frames = vec![gtk4("Notes", Some(7))];
        place(&mut frames, &clients, |_| false);
        assert_eq!(frames[0].bounds, None);
    }

    struct Logged(usize, std::rc::Rc<std::cell::RefCell<Vec<String>>>);

    impl Drop for Logged {
        fn drop(&mut self) {
            self.1.borrow_mut().push(format!("drop {}", self.0));
        }
    }

    fn window(title: &str, pid: u32, active: bool) -> Frame {
        Frame {
            title: title.to_owned(),
            pid: Some(pid),
            active,
            ..Frame::default()
        }
    }

    fn gtk4(name: &str, pid: Option<u32>) -> atspi::Frame {
        atspi::Frame {
            obj: Obj::parse("1.17/5").unwrap(),
            role: 23,
            name: name.into(),
            states: 0,
            pid,
            stale: false,
            bounds: None,
        }
    }

    fn actives(frames: &[Frame]) -> Vec<&str> {
        frames
            .iter()
            .filter(|f| f.active)
            .map(|f| f.title.as_str())
            .collect()
    }
}
