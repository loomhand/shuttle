//! Desktop capture over MIT-SHM: the root window of the display read into one shared segment.

use std::collections::{HashMap, HashSet};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use desk_core::window::{TITLE_TIERS, title_matches};
use x11rb::connection::Connection;
use x11rb::cookie::Cookie;
use x11rb::errors::{ConnectionError, ReplyError};
use x11rb::protocol::shape::{ConnectionExt as _, SK};
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xinput::{ConnectionExt as _, DeviceType};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, GetGeometryReply,
    GetPropertyReply, GetWindowAttributesReply, GrabMode, GrabStatus, ImageFormat, ImageOrder,
    MapState, Rectangle, Window, WindowClass,
};
use x11rb::protocol::{ErrorKind, Event};
use x11rb::rust_connection::RustConnection;
use x11rb::x11_utils::TryParse;

use crate::lock;
use crate::model::Modal;
use crate::screen::BLOCK;
pub use crate::screen::{Placement, block_hashes, clip, visible};

const OVERLAY_NAME: &[u8] = b"Cua.AgentCursorOverlay";
const ALL_MASTERS: u16 = 1;
const TITLE_CHUNKS: u32 = 16;
const FRAME_MARGIN: i32 = 64;

/// One X connection and one shared segment the size of the root window.
pub struct Grabber {
    conn: RustConnection,
    root: Window,
    width: u16,
    height: u16,
    seg: u32,
    addr: NonNull<u8>,
    size: usize,
    net_wm_name: Atom,
    utf8: Atom,
    net_active: Atom,
    net_clients: Atom,
    net_workarea: Atom,
    type_dock: Atom,
    type_desktop: Atom,
    net_wm_pid: Atom,
    net_wm_check: Atom,
    net_stacking: Atom,
    net_wm_state: Atom,
    state_modal: Atom,
    state_hidden: Atom,
    net_wm_type: Atom,
    type_dialog: Atom,
    gtk_extents: Atom,
    net_extents: Atom,
    shell: Mutex<Shell>,
    resized: AtomicBool,
}

// SAFETY: the segment is private to this Grabber, and each `image(&self)` slice is dropped before the next request on its connection.
unsafe impl Send for Grabber {}

impl Grabber {
    /// Connects to `$DISPLAY` and attaches a segment for 32-bit little-endian root pixels.
    pub fn open() -> Result<Self, String> {
        let (conn, n) = x11rb::connect(None).map_err(|e| format!("connect X: {e}"))?;
        let setup = conn.setup();
        let screen = &setup.roots[n];
        let (root, width, height) = (screen.root, screen.width_in_pixels, screen.height_in_pixels);
        let bpp = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == screen.root_depth)
            .map(|f| f.bits_per_pixel);
        if screen.root_depth != 24
            || bpp != Some(32)
            || setup.image_byte_order != ImageOrder::LSB_FIRST
        {
            return Err(format!(
                "unsupported root format: depth {} bpp {bpp:?}",
                screen.root_depth
            ));
        }
        ask(conn.shm_query_version(), "MIT-SHM")?;
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new()
                .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE),
        )
        .map_err(|e| format!("watch the root window: {e}"))?;
        let seg = conn.generate_id().map_err(|e| format!("X id: {e}"))?;
        let _ = conn.xinput_xi_query_version(2, 2).map(Cookie::reply);
        let [
            net_wm_name,
            utf8,
            net_active,
            net_wm_pid,
            net_wm_check,
            net_stacking,
            net_wm_state,
            state_modal,
            state_hidden,
            net_wm_type,
            type_dialog,
            net_clients,
            net_workarea,
            type_dock,
            type_desktop,
            gtk_extents,
            net_extents,
        ] = [
            &b"_NET_WM_NAME"[..],
            b"UTF8_STRING",
            b"_NET_ACTIVE_WINDOW",
            b"_NET_WM_PID",
            b"_NET_SUPPORTING_WM_CHECK",
            b"_NET_CLIENT_LIST_STACKING",
            b"_NET_WM_STATE",
            b"_NET_WM_STATE_MODAL",
            b"_NET_WM_STATE_HIDDEN",
            b"_NET_WM_WINDOW_TYPE",
            b"_NET_WM_WINDOW_TYPE_DIALOG",
            b"_NET_CLIENT_LIST",
            b"_NET_WORKAREA",
            b"_NET_WM_WINDOW_TYPE_DOCK",
            b"_NET_WM_WINDOW_TYPE_DESKTOP",
            b"_GTK_FRAME_EXTENTS",
            b"_NET_FRAME_EXTENTS",
        ]
        .map(|name| {
            conn.intern_atom(false, name)
                .ok()
                .and_then(|c| c.reply().ok())
                .map_or_else(|| u32::from(AtomEnum::NONE), |r| r.atom)
        });
        let size = usize::from(width) * usize::from(height) * 4;
        // SAFETY: a plain syscall that creates a private segment of `size` bytes.
        let id = unsafe { libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600) };
        if id < 0 {
            return Err(format!("shmget: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: `id` is the segment just created; the kernel picks the address.
        let addr = unsafe { libc::shmat(id, std::ptr::null(), 0) };
        let attached = conn
            .shm_attach(seg, u32::try_from(id).unwrap_or_default(), false)
            .map_err(|e| format!("shm attach: {e}"))
            .and_then(|c| c.check().map_err(|e| format!("shm attach: {e}")));
        // SAFETY: marks the segment for removal once both this process and the X server detach.
        unsafe { libc::shmctl(id, libc::IPC_RMID, std::ptr::null_mut()) };
        let addr = NonNull::new(addr.cast::<u8>())
            .filter(|a| a.as_ptr() as isize != -1)
            .ok_or_else(|| format!("shmat: {}", std::io::Error::last_os_error()))?;
        let grabber = Self {
            conn,
            root,
            width,
            height,
            seg,
            addr,
            size,
            net_wm_name,
            utf8,
            net_active,
            net_clients,
            net_workarea,
            type_dock,
            type_desktop,
            net_wm_pid,
            net_wm_check,
            net_stacking,
            net_wm_state,
            state_modal,
            state_hidden,
            net_wm_type,
            type_dialog,
            gtk_extents,
            net_extents,
            shell: Mutex::new(Shell::default()),
            resized: AtomicBool::new(false),
        };
        attached?;
        grabber.refresh();
        Ok(grabber)
    }

    /// Whether a cua-driver cursor overlay is mapped with a visible shape; the driver's capture leaves it out.
    pub fn overlay_shown(&self) -> Result<bool, String> {
        let tree = ask(self.conn.query_tree(self.root), "query tree")?;
        let names = tree
            .children
            .iter()
            .map(|&w| {
                let name = self
                    .conn
                    .get_property(false, w, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 16)
                    .map_err(|e| format!("get WM_NAME: {e}"))?;
                Ok((w, name))
            })
            .collect::<Result<Vec<_>, String>>()?;
        for (w, name) in names {
            let Some(name) = alive(name.reply(), "get WM_NAME")? else {
                continue;
            };
            if !name.value.starts_with(OVERLAY_NAME) {
                continue;
            }
            let attrs = self
                .conn
                .get_window_attributes(w)
                .map_err(|e| format!("window attributes: {e}"))?
                .reply();
            let Some(attrs) = alive(attrs, "window attributes")? else {
                continue;
            };
            if attrs.map_state != MapState::VIEWABLE {
                continue;
            }
            let shape = self
                .conn
                .shape_get_rectangles(w, SK::BOUNDING)
                .map_err(|e| format!("shape: {e}"))?
                .reply();
            let Some(shape) = alive(shape, "shape")? else {
                continue;
            };
            if shape.rectangles.iter().any(|r| r.width > 0 && r.height > 0) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The root window as `(width, height, RGB rows)`.
    pub fn rgb(&self) -> Result<(u32, u32, Vec<u8>), String> {
        let rgb = self.region([0, 0, self.width.into(), self.height.into()])?;
        Ok((u32::from(self.width), u32::from(self.height), rgb))
    }

    /// RGB rows of the screen rectangle `[x, y, w, h]`, which lies inside the screen.
    pub fn region(&self, rect: [i32; 4]) -> Result<Vec<u8>, String> {
        self.image(rect).map(bgrx_rgb)
    }

    /// The root window as one hash per 16-pixel square, row-major; the squares docks cover hash as empty.
    pub fn blocks(&self) -> Result<Vec<u64>, String> {
        let (width, height) = self.size();
        let docks = self.docks();
        let all = self.image([0, 0, self.width.into(), self.height.into()])?;
        Ok(block_hashes(all, width, height, &docks))
    }

    /// The root window as BGRX rows.
    pub fn pixels(&mut self) -> Result<&[u8], String> {
        self.image([0, 0, self.width.into(), self.height.into()])
    }

    /// Whether the root window still has the size the segment was made for, by the root configure events a RandR change sends.
    pub fn current(&self) -> bool {
        self.drain();
        !self.resized.load(Ordering::Relaxed)
    }

    /// Which 16-pixel squares a dock window covers, row-major.
    pub fn docks(&self) -> Arc<[bool]> {
        Arc::clone(&self.shell().mask)
    }

    /// The pids that own the desktop shell's windows: the docks and the desktop.
    pub fn shell_pids(&self) -> Vec<u32> {
        self.shell().pids.clone()
    }

    /// The desktop shell's windows, the docks and the desktop, with their window manager frames.
    pub fn shell_windows(&self) -> Vec<Window> {
        self.shell().windows.clone()
    }

    pub fn size(&self) -> (usize, usize) {
        (usize::from(self.width), usize::from(self.height))
    }

    /// The mapped children of the root with their geometry: frames, menus and popups, without the desktop shell.
    pub fn mapped(&self) -> Result<Vec<Placement>, String> {
        self.children(false)
    }

    /// The title of window `w`, or of the client inside it when `w` is a window manager frame; `None` when `w`'s own name is longer than 4 KiB.
    pub fn title(&self, w: Window) -> Option<String> {
        let own = self.name(w)?;
        if !own.is_empty() {
            return Some(own);
        }
        let children = self.kids(w);
        Some(
            children
                .iter()
                .filter_map(|&c| self.name(c))
                .find(|n| !n.is_empty())
                .unwrap_or_default(),
        )
    }

    /// The window `_NET_ACTIVE_WINDOW` names, the one with keyboard focus.
    pub fn active(&self) -> Option<Window> {
        self.first(self.root, self.net_active, AtomEnum::WINDOW)
            .filter(|w| *w != 0)
    }

    /// Whether a window manager runs: the root's `_NET_SUPPORTING_WM_CHECK` names a window that exists.
    pub fn wm(&self) -> Result<bool, String> {
        let check = ask(
            self.conn
                .get_property(false, self.root, self.net_wm_check, AtomEnum::WINDOW, 0, 1),
            "get _NET_SUPPORTING_WM_CHECK",
        )?;
        let Some(w) = check
            .value32()
            .and_then(|mut v| v.next())
            .filter(|w| *w != 0)
        else {
            return Ok(false);
        };
        let attrs = self
            .conn
            .get_window_attributes(w)
            .map_err(|e| format!("window attributes: {e}"))?
            .reply();
        Ok(alive(attrs, "window attributes")?.is_some())
    }

    pub fn dialog(&self, w: Window) -> bool {
        let (kind, dialog) = (self.net_wm_type, self.type_dialog);
        let transient = u32::from(AtomEnum::WM_TRANSIENT_FOR);
        let (window, atom) = (u32::from(AtomEnum::WINDOW), u32::from(AtomEnum::ATOM));
        let asked: Vec<_> = std::iter::once(w)
            .chain(self.kids(w))
            .map(|c| {
                let get = |p, t, len| self.conn.get_property(false, c, p, t, 0, len).ok();
                (get(transient, window, 1), get(kind, atom, 16))
            })
            .collect();
        asked.into_iter().any(|(owner, types)| {
            owner
                .and_then(|r| r.reply().ok())
                .and_then(|r| r.value32().and_then(|mut v| v.next()))
                .is_some_and(|o| o != 0)
                || types
                    .and_then(|r| r.reply().ok())
                    .and_then(|r| r.value32().map(|mut v| v.any(|a| a == dialog)))
                    .unwrap_or(false)
        })
    }

    /// The modal dialogs the screen does not show: hidden, centred off the screen, or under another window at their centre.
    pub fn modals(&self) -> Result<Vec<Modal>, String> {
        let clients = self.clients()?;
        let states = clients
            .iter()
            .map(|&c| {
                self.conn
                    .get_property(false, c, self.net_wm_state, AtomEnum::ATOM, 0, 32)
                    .map_err(|e| format!("get _NET_WM_STATE: {e}"))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let mut out = Vec::new();
        for (&c, state) in clients.iter().zip(states) {
            let Some(state) = alive(state.reply(), "get _NET_WM_STATE")? else {
                continue;
            };
            let atoms: Vec<Atom> = state.value32().map(Iterator::collect).unwrap_or_default();
            if !atoms.contains(&self.state_modal) {
                continue;
            }
            let place = if atoms.contains(&self.state_hidden) {
                "hidden".to_owned()
            } else {
                match self.unseen(c)? {
                    Some(place) => place,
                    None => continue,
                }
            };
            let owner = self
                .transient_for(c)
                .and_then(|w| self.title(w))
                .unwrap_or_default();
            out.push(Modal {
                title: self.title(c).unwrap_or_default(),
                pid: self.pid(c),
                owner,
                place,
            });
        }
        Ok(out)
    }

    /// The WM_CLASS class of `w`, such as `Google-chrome`, or of the client inside it when `w` is a window manager frame.
    pub fn class(&self, w: Window) -> String {
        let asked: Vec<_> = std::iter::once(w)
            .chain(self.kids(w))
            .map(|c| {
                self.conn
                    .get_property(false, c, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64)
                    .ok()
            })
            .collect();
        asked
            .into_iter()
            .find_map(|asked| {
                let value = asked?.reply().ok()?.value;
                let class = value.split(|b| *b == 0).nth(1)?;
                (!class.is_empty()).then(|| String::from_utf8_lossy(class).into_owned())
            })
            .unwrap_or_default()
    }

    /// Whether keys sent to the focus reach `window` of `pid`; a second master keyboard fails it, since Chrome then drops core input.
    pub fn keyboard(&self, window: Window, pid: u32) -> Result<bool, String> {
        if self.active() != Some(window) || self.masters() != Some(1) {
            return Ok(false);
        }
        let focus = ask(self.conn.get_input_focus(), "input focus")?.focus;
        if !self.inside(focus, window)? {
            return Ok(false);
        }
        keys_reach(
            &self.children(true)?,
            (i32::from(self.width), i32::from(self.height)),
            |w| self.pid(w),
            pid,
            || self.grabbed(false),
        )
    }

    /// Whether another client holds an active grab of the keyboard, or of the pointer with `pointer`.
    pub fn grabbed(&self, pointer: bool) -> Result<bool, String> {
        let (async_, now) = (GrabMode::ASYNC, x11rb::CURRENT_TIME);
        let status = if pointer {
            let mask = EventMask::NO_EVENT;
            let grab = self
                .conn
                .grab_pointer(false, self.root, mask, async_, async_, 0u32, 0u32, now);
            ask(grab, "grab pointer")?.status
        } else {
            let grab = self
                .conn
                .grab_keyboard(false, self.root, now, async_, async_);
            ask(grab, "grab keyboard")?.status
        };
        if status == GrabStatus::SUCCESS {
            let released = if pointer {
                self.conn.ungrab_pointer(now)
            } else {
                self.conn.ungrab_keyboard(now)
            };
            released.map_err(|e| format!("ungrab: {e}"))?;
            self.conn.flush().map_err(|e| format!("ungrab: {e}"))?;
        }
        Ok(status != GrabStatus::SUCCESS)
    }

    /// The top drawn child of the root at the screen point `(x, y)`, past a cua-driver cursor overlay, which input passes through.
    pub fn top_at(&self, x: i32, y: i32) -> Result<Option<Placement>, String> {
        Ok(self
            .children(true)?
            .into_iter()
            .rev()
            .find(|p| p.drawn && p.contains(x, y)))
    }

    /// Whether the screen point `(x, y)` shows a window title: a desktop panel or the band of a frame above its client.
    pub fn title_at(&self, x: i32, y: i32) -> Result<bool, String> {
        let Some(top) = self.top_at(x, y)? else {
            return Ok(false);
        };
        if top.popup {
            return Ok(false);
        }
        if self.shell().docks.contains(&top.id) {
            return Ok(true);
        }
        Ok(y < i32::from(top.y) + i32::from(self.client_offset(top.id)))
    }

    /// The child of the root that holds window `w`: its window manager frame, or `w` itself.
    pub fn top_level(&self, mut w: Window) -> Result<Window, String> {
        loop {
            let parent = self.parent(w)?;
            if parent == self.root || parent == x11rb::NONE {
                return Ok(w);
            }
            w = parent;
        }
    }

    pub fn frame_extents(&self, windows: &[Window]) -> Vec<[u32; 4]> {
        let asked: Vec<_> = windows
            .iter()
            .map(|&w| {
                self.conn
                    .get_property(false, w, self.net_extents, AtomEnum::CARDINAL, 0, 4)
                    .ok()
            })
            .collect();
        asked
            .into_iter()
            .map(|c| {
                c.and_then(|c| c.reply().ok())
                    .and_then(|r| <[u32; 4]>::try_from(r.value32()?.collect::<Vec<_>>()).ok())
                    .unwrap_or_default()
            })
            .collect()
    }

    /// The `_NET_WM_PID` of window `w`.
    pub fn pid(&self, w: Window) -> Option<u32> {
        self.first(w, self.net_wm_pid, AtomEnum::CARDINAL)
    }

    pub fn clients_of(&self, pids: &[u32]) -> Result<Vec<(u32, String, [i32; 4])>, String> {
        let clients = self.clients()?;
        let owners: Vec<_> = clients
            .iter()
            .map(|&c| {
                self.conn
                    .get_property(false, c, self.net_wm_pid, AtomEnum::CARDINAL, 0, 1)
                    .ok()
            })
            .collect();
        let owned: Vec<(Window, u32)> = clients
            .into_iter()
            .zip(owners)
            .filter_map(|(c, owner)| {
                let pid = owner?.reply().ok()?.value32()?.next()?;
                pids.contains(&pid).then_some((c, pid))
            })
            .collect();
        Ok(owned
            .into_iter()
            .filter_map(|(c, pid)| Some((pid, self.name(c)?, self.framed_rect(c)?)))
            .collect())
    }

    /// The title and process of the window manager frame on top at the screen point `at` when it is not the frame of the window with accessibility `bounds`, process `pid` and name `title`; past the desktop shell's windows and the frames' shadows.
    pub fn cover_at(
        &self,
        at: (i32, i32),
        bounds: Option<[i32; 4]>,
        pid: Option<u32>,
        title: &str,
    ) -> Result<Option<(String, Option<u32>)>, String> {
        let shell = self.shell().windows.clone();
        let tree = self
            .conn
            .query_tree(self.root)
            .map_err(|e| format!("query tree: {e}"))?;
        let stacking = self
            .conn
            .get_property(
                false,
                self.root,
                self.net_stacking,
                AtomEnum::WINDOW,
                0,
                1024,
            )
            .map_err(|e| format!("get _NET_CLIENT_LIST_STACKING: {e}"))?;
        let children = tree
            .reply()
            .map_err(|e| format!("query tree: {e}"))?
            .children;
        let clients: Vec<Window> = stacking
            .reply()
            .map_err(|e| format!("get _NET_CLIENT_LIST_STACKING: {e}"))?
            .value32()
            .map(Iterator::collect)
            .unwrap_or_default();
        let reads = clients
            .iter()
            .map(|&c| {
                let up = self.conn.query_tree(c)?;
                let owner =
                    self.conn
                        .get_property(false, c, self.net_wm_pid, AtomEnum::CARDINAL, 0, 1)?;
                let extents =
                    self.conn
                        .get_property(false, c, self.gtk_extents, AtomEnum::CARDINAL, 0, 4)?;
                Ok((c, up, owner, extents))
            })
            .collect::<Result<Vec<_>, ConnectionError>>()
            .map_err(|e| format!("read clients: {e}"))?;
        let looks = children
            .iter()
            .map(|&w| {
                Ok((
                    w,
                    self.conn.get_window_attributes(w)?,
                    self.conn.get_geometry(w)?,
                ))
            })
            .collect::<Result<Vec<_>, ConnectionError>>()
            .map_err(|e| format!("read frames: {e}"))?;
        let clients = reads
            .into_iter()
            .map(|(c, up, owner, extents)| {
                let up = up.reply().map_or(x11rb::NONE, |t| t.parent);
                let owner = owner.reply().ok().and_then(|r| r.value32()?.next());
                let extents = extents
                    .reply()
                    .ok()
                    .and_then(|r| <[u32; 4]>::try_from(r.value32()?.collect::<Vec<_>>()).ok())
                    .unwrap_or_default();
                (c, up, owner, extents)
            })
            .collect();
        let looks = looks
            .into_iter()
            .map(|(w, attrs, geometry)| (w, attrs.reply().ok().zip(geometry.reply().ok())))
            .collect();
        let parents = |ws: &[Window]| {
            let asked: Vec<_> = ws.iter().map(|&w| self.conn.query_tree(w).ok()).collect();
            asked
                .into_iter()
                .map(|c| {
                    c.and_then(|c| c.reply().ok())
                        .map_or(x11rb::NONE, |t| t.parent)
                })
                .collect()
        };
        let frames = stack(self.root, looks, clients, &shell, parents);
        let name = |w| self.title(w).unwrap_or_default();
        let inputs = self.inputs(&banded(&frames, at), at);
        let takes = |f: &Framed, _| inputs.get(&f.id).copied().unwrap_or(true);
        Ok(over(&frames, at, bounds, pid, title, name, takes).map(|f| (name(f.client), f.pid)))
    }

    fn inputs(&self, frames: &[Window], (x, y): (i32, i32)) -> HashMap<Window, bool> {
        let asked: Vec<_> = frames
            .iter()
            .map(|&w| {
                let shape = self.conn.shape_get_rectangles(w, SK::INPUT).ok();
                let origin = self.conn.translate_coordinates(w, self.root, 0, 0).ok();
                (w, shape, origin)
            })
            .collect();
        asked
            .into_iter()
            .map(|(w, shape, origin)| {
                let shape = shape.and_then(|r| r.reply().ok());
                let origin = origin.and_then(|r| r.reply().ok());
                let rects = shape
                    .zip(origin)
                    .map(|(s, o)| rooted((o.dst_x, o.dst_y), &s.rectangles));
                (w, in_shape(rects.as_deref(), x, y))
            })
            .collect()
    }

    /// The mapped children of the root with their geometry, past a cua-driver cursor overlay; the desktop shell's only with `shell`.
    fn children(&self, shell: bool) -> Result<Vec<Placement>, String> {
        let tree = ask(self.conn.query_tree(self.root), "query tree")?;
        let cookies = tree
            .children
            .iter()
            .map(|&w| {
                let attrs = self
                    .conn
                    .get_window_attributes(w)
                    .map_err(|e| format!("attributes: {e}"))?;
                let geometry = self
                    .conn
                    .get_geometry(w)
                    .map_err(|e| format!("geometry: {e}"))?;
                let name = self
                    .conn
                    .get_property(false, w, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 16)
                    .map_err(|e| format!("get WM_NAME: {e}"))?;
                Ok((w, attrs, geometry, name))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let known = (!shell).then(|| self.shell());
        let mut mapped = Vec::new();
        for (id, attrs, geometry, name) in cookies {
            let (Ok(attrs), Ok(g)) = (attrs.reply(), geometry.reply()) else {
                continue;
            };
            let name = name.reply().map(|r| r.value).unwrap_or_default();
            if known.as_ref().is_none_or(|k| !k.windows.contains(&id))
                && let Some(p) = placement(id, &attrs, &g, &name)
            {
                mapped.push(p);
            }
        }
        Ok(mapped)
    }

    /// The windows the window manager manages, bottom to top.
    fn clients(&self) -> Result<Vec<Window>, String> {
        let (root, stacking) = (self.root, self.net_stacking);
        let sent = self
            .conn
            .get_property(false, root, stacking, AtomEnum::WINDOW, 0, 1024);
        Ok(ask(sent, "get _NET_CLIENT_LIST_STACKING")?
            .value32()
            .map(Iterator::collect)
            .unwrap_or_default())
    }

    /// Where the screen does not show the client `c`; `None` when it shows or is not mapped.
    fn unseen(&self, c: Window) -> Result<Option<String>, String> {
        let frame = self.top_level(c)?;
        let screen = (i32::from(self.width), i32::from(self.height));
        let opened = |w| self.opened_by(w, c);
        Ok(match cover(frame, &self.children(false)?, screen, opened) {
            Some(Cover::OffScreen) => Some("off the screen".to_owned()),
            Some(Cover::Under(w)) => {
                Some(format!("behind \"{}\"", self.title(w).unwrap_or_default()))
            }
            None => None,
        })
    }

    /// The window `w` is transient for, if any.
    fn transient_for(&self, w: Window) -> Option<Window> {
        self.first(w, AtomEnum::WM_TRANSIENT_FOR, AtomEnum::WINDOW)
            .filter(|w| *w != 0)
    }

    fn first(&self, w: Window, atom: impl Into<Atom>, kind: AtomEnum) -> Option<u32> {
        let sent = self.conn.get_property(false, w, atom, kind, 0, 1);
        sent.ok()?.reply().ok()?.value32()?.next()
    }

    /// Whether frame `w` or the client inside it is transient for `owner`, as a dialog that `owner` opened is.
    fn opened_by(&self, w: Window, owner: Window) -> bool {
        std::iter::once(w)
            .chain(self.kids(w))
            .any(|c| self.transient_for(c) == Some(owner))
    }

    /// The number of master keyboards.
    fn masters(&self) -> Option<usize> {
        let reply = self
            .conn
            .xinput_xi_query_device(ALL_MASTERS)
            .ok()?
            .reply()
            .ok()?;
        Some(
            reply
                .infos
                .iter()
                .filter(|d| d.type_ == DeviceType::MASTER_KEYBOARD)
                .count(),
        )
    }

    /// How far below the top of frame `w` its client starts, the height of its title bar; 0 for a window that is its own client.
    fn client_offset(&self, w: Window) -> i16 {
        let children = self.kids(w);
        children
            .into_iter()
            .find(|&c| {
                self.conn
                    .get_property(false, c, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 1)
                    .ok()
                    .and_then(|r| r.reply().ok())
                    .is_some_and(|r| !r.value.is_empty())
            })
            .and_then(|c| self.conn.get_geometry(c).ok()?.reply().ok())
            .map_or(0, |g| g.y)
    }

    /// Whether `w` is `ancestor` or lies inside it; false for no window and for the pointer root.
    fn inside(&self, mut w: Window, ancestor: Window) -> Result<bool, String> {
        loop {
            if w == ancestor {
                return Ok(true);
            }
            if w == self.root || w <= 1 {
                return Ok(false);
            }
            w = self.parent(w)?;
        }
    }

    /// The parent of `w`; none once `w` is gone.
    fn parent(&self, w: Window) -> Result<Window, String> {
        let tree = self
            .conn
            .query_tree(w)
            .map_err(|e| format!("query tree: {e}"))?
            .reply();
        Ok(alive(tree, "query tree")?.map_or(x11rb::NONE, |t| t.parent))
    }

    /// The desktop shell as the last refresh read it, after the pending events.
    fn shell(&self) -> std::sync::MutexGuard<'_, Shell> {
        self.drain();
        lock(&self.shell)
    }

    /// Drains the pending events without a round trip; a dock or client list change reads the shell again.
    fn drain(&self) {
        let mut changed = false;
        while let Ok(Some(event)) = self.conn.poll_for_event() {
            if resized(&event, self.root, (self.width, self.height)) {
                self.resized.store(true, Ordering::Relaxed);
            }
            changed |= match &event {
                Event::PropertyNotify(p) => [self.net_clients, self.net_workarea].contains(&p.atom),
                Event::ConfigureNotify(c) => c.window != self.root,
                Event::MapNotify(_) | Event::UnmapNotify(_) | Event::DestroyNotify(_) => true,
                _ => false,
            };
        }
        if changed {
            self.refresh();
        }
    }

    /// Reads the shell's windows by type, their pids and frames, and the dock mask, and watches each dock for moves.
    fn refresh(&self) {
        let clients = self.clients().unwrap_or_default();
        let types: Vec<_> = clients
            .iter()
            .map(|&c| {
                self.conn
                    .get_property(false, c, self.net_wm_type, AtomEnum::ATOM, 0, 16)
                    .ok()
            })
            .collect();
        let (mut next, mut rects) = (Shell::default(), Vec::new());
        for (&c, kind) in clients.iter().zip(types) {
            let kinds: Vec<Atom> = kind
                .and_then(|k| k.reply().ok())
                .and_then(|r| r.value32().map(Iterator::collect))
                .unwrap_or_default();
            let dock = kinds.contains(&self.type_dock);
            if !dock && !kinds.contains(&self.type_desktop) {
                continue;
            }
            if let Some(pid) = self.pid(c).filter(|p| !next.pids.contains(p)) {
                next.pids.push(pid);
            }
            let frame = self
                .parent(c)
                .ok()
                .filter(|&f| f != self.root && f != x11rb::NONE);
            let ids: Vec<Window> = std::iter::once(c).chain(frame).collect();
            if dock {
                for &w in &ids {
                    let watch =
                        ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
                    let _ = self.conn.change_window_attributes(w, &watch);
                }
                rects.extend(self.on_root(c));
                next.docks.extend(&ids);
            }
            next.windows.extend(ids);
        }
        let _ = self.conn.flush();
        next.mask = Arc::from(dock_mask(
            &rects,
            (usize::from(self.width), usize::from(self.height)),
        ));
        *lock(&self.shell) = next;
    }

    /// The screen rectangle `[x, y, w, h]` of window `w` while it is mapped.
    fn on_root(&self, w: Window) -> Option<[i32; 4]> {
        let attrs = self.conn.get_window_attributes(w).ok()?;
        let geometry = self.conn.get_geometry(w).ok()?;
        let at = self.conn.translate_coordinates(w, self.root, 0, 0).ok()?;
        if attrs.reply().ok()?.map_state != MapState::VIEWABLE {
            return None;
        }
        let (g, at) = (geometry.reply().ok()?, at.reply().ok()?);
        Some([
            at.dst_x.into(),
            at.dst_y.into(),
            g.width.into(),
            g.height.into(),
        ])
    }

    fn framed_rect(&self, w: Window) -> Option<[i32; 4]> {
        let at = self.conn.translate_coordinates(w, self.root, 0, 0).ok()?;
        let geometry = self.conn.get_geometry(w).ok()?;
        let property = |atom| {
            self.conn
                .get_property(false, w, atom, AtomEnum::CARDINAL, 0, 4)
                .ok()
        };
        let (frame, shadow) = (property(self.net_extents)?, property(self.gtk_extents)?);
        let (at, g) = (at.reply().ok()?, geometry.reply().ok()?);
        let sides = |c: Cookie<'_, RustConnection, GetPropertyReply>| {
            c.reply()
                .ok()
                .and_then(|r| <[u32; 4]>::try_from(r.value32()?.collect::<Vec<_>>()).ok())
                .unwrap_or_default()
                .map(|v| i32::try_from(v).unwrap_or(0))
        };
        let (frame, shadow) = (sides(frame), sides(shadow));
        Some(with_extents(
            [
                at.dst_x.into(),
                at.dst_y.into(),
                g.width.into(),
                g.height.into(),
            ],
            std::array::from_fn(|i| frame[i] - shadow[i]),
        ))
    }

    fn kids(&self, w: Window) -> Vec<Window> {
        self.conn
            .query_tree(w)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|t| t.children)
            .unwrap_or_default()
    }

    fn name(&self, w: Window) -> Option<String> {
        for (atom, kind) in [
            (self.net_wm_name, self.utf8),
            (u32::from(AtomEnum::WM_NAME), u32::from(AtomEnum::STRING)),
        ] {
            let value = whole(|offset| {
                self.conn
                    .get_property(false, w, atom, kind, offset, 64)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| (r.value, r.bytes_after))
            })?;
            if !value.is_empty() {
                return Some(
                    String::from_utf8(value)
                        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
                );
            }
        }
        Some(String::new())
    }

    fn image(&self, [x, y, w, h]: [i32; 4]) -> Result<&[u8], String> {
        let narrow = |v: i32| i16::try_from(v).map_err(|_| format!("rectangle {x},{y} {w}x{h}"));
        let wide = |v: i32| u16::try_from(v).map_err(|_| format!("rectangle {x},{y} {w}x{h}"));
        let (rx, ry, rw, rh) = (narrow(x)?, narrow(y)?, wide(w)?, wide(h)?);
        let format = ImageFormat::Z_PIXMAP.into();
        let sent = self
            .conn
            .shm_get_image(self.root, rx, ry, rw, rh, !0, format, self.seg, 0);
        ask(sent, "shm get image")?;
        let len = usize::from(rw) * usize::from(rh) * 4;
        if len > self.size {
            return Err(format!("rectangle {x},{y} {w}x{h} exceeds the screen"));
        }
        // SAFETY: the reply means the server finished writing `len` bytes; the segment spans `size` bytes for the life of `self`.
        Ok(unsafe { std::slice::from_raw_parts(self.addr.as_ptr(), len) })
    }
}

impl Drop for Grabber {
    fn drop(&mut self) {
        let _ = self.conn.shm_detach(self.seg);
        let _ = self.conn.flush();
        // SAFETY: `addr` came from shmat and is not used after this.
        unsafe { libc::shmdt(self.addr.as_ptr().cast()) };
    }
}

/// The desktop shell as one refresh read it.
#[derive(Default)]
struct Shell {
    mask: Arc<[bool]>,
    pids: Vec<u32>,
    /// The dock windows and their window manager frames.
    docks: Vec<Window>,
    windows: Vec<Window>,
}

/// How the screen hides a mapped window frame.
#[derive(Debug, PartialEq)]
enum Cover {
    OffScreen,
    Under(Window),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Framed {
    id: Window,
    client: Window,
    rect: [i32; 4],
    input: [i32; 4],
    pid: Option<u32>,
}

pub(crate) fn ask<R: TryParse>(
    sent: Result<Cookie<'_, RustConnection, R>, ConnectionError>,
    what: &str,
) -> Result<R, String> {
    sent.map_err(|e| format!("{what}: {e}"))?
        .reply()
        .map_err(|e| format!("{what}: {e}"))
}

/// Which 16-pixel squares of a `width` by `height` screen, row-major, a dock rectangle of `docks` (`[x, y, w, h]`) overlaps.
fn dock_mask(docks: &[[i32; 4]], (width, height): (usize, usize)) -> Vec<bool> {
    let columns = width.div_ceil(BLOCK);
    let mut mask = vec![false; columns * height.div_ceil(BLOCK)];
    let clip = |v: i32, max: usize| usize::try_from(v.max(0)).unwrap_or(0).min(max);
    for &[x, y, w, h] in docks {
        let (x0, x1) = (clip(x, width), clip(x.saturating_add(w), width));
        let (y0, y1) = (clip(y, height), clip(y.saturating_add(h), height));
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        for row in y0 / BLOCK..y1.div_ceil(BLOCK) {
            mask[row * columns + x0 / BLOCK..row * columns + x1.div_ceil(BLOCK)].fill(true);
        }
    }
    mask
}

/// How `mapped`, the drawn root children bottom to top, hide `frame`: off the screen, or under another window.
fn cover(
    frame: Window,
    mapped: &[Placement],
    (width, height): (i32, i32),
    opened: impl Fn(Window) -> bool,
) -> Option<Cover> {
    let own = mapped.iter().find(|p| p.id == frame)?;
    let (cx, cy) = (
        i32::from(own.x) + i32::from(own.width) / 2,
        i32::from(own.y) + i32::from(own.height) / 2,
    );
    if !(0..width).contains(&cx) || !(0..height).contains(&cy) {
        return Some(Cover::OffScreen);
    }
    mapped
        .iter()
        .rev()
        .find(|p| p.drawn && !p.popup && p.contains(cx, cy))
        .filter(|p| p.id != frame && !opened(p.id))
        .map(|p| Cover::Under(p.id))
}

fn keys_reach(
    mapped: &[Placement],
    (width, height): (i32, i32),
    pid_of: impl Fn(Window) -> Option<u32>,
    pid: u32,
    grabbed: impl FnOnce() -> Result<bool, String>,
) -> Result<bool, String> {
    let popups: Vec<Option<u32>> = mapped
        .iter()
        .filter(|p| p.popup && p.drawn)
        .filter(|p| {
            let (x, y) = (i32::from(p.x), i32::from(p.y));
            x < width && y < height && x + i32::from(p.width) > 0 && y + i32::from(p.height) > 0
        })
        .map(|p| pid_of(p.id))
        .collect();
    if popups.iter().any(|p| *p != Some(pid)) {
        return Ok(false);
    }
    Ok(!popups.is_empty() || !grabbed()?)
}

fn framed(
    id: Window,
    attrs: &GetWindowAttributesReply,
    g: &GetGeometryReply,
    client: Option<(Window, Option<u32>, [u32; 4])>,
) -> Option<Framed> {
    let (client, pid, [left, right, top, bottom]) = client?;
    if attrs.map_state != MapState::VIEWABLE || attrs.override_redirect {
        return None;
    }
    let rect = [g.x.into(), g.y.into(), g.width.into(), g.height.into()];
    let [left, right, top, bottom] =
        [left, right, top, bottom].map(|v| i32::try_from(v).unwrap_or(0));
    let input = [
        rect[0] + left,
        rect[1] + top,
        rect[2] - left - right,
        rect[3] - top - bottom,
    ];
    Some(Framed {
        id,
        client,
        rect,
        input,
        pid,
    })
}

fn stack(
    root: Window,
    children: Vec<(Window, Option<(GetWindowAttributesReply, GetGeometryReply)>)>,
    mut pending: Vec<(Window, Window, Option<u32>, [u32; 4])>,
    shell: &[Window],
    parents: impl Fn(&[Window]) -> Vec<Window>,
) -> Vec<Framed> {
    let tops: HashSet<Window> = children.iter().map(|(w, _)| *w).collect();
    let mut managed = HashMap::new();
    loop {
        let mut deeper = Vec::new();
        for (c, up, pid, extents) in pending {
            if up == root {
                managed.insert(c, (c, pid, extents));
            } else if tops.contains(&up) {
                managed.insert(up, (c, pid, extents));
            } else if up != x11rb::NONE {
                deeper.push((c, up, pid, extents));
            }
        }
        if deeper.is_empty() {
            break;
        }
        let ups = parents(&deeper.iter().map(|d| d.1).collect::<Vec<_>>());
        pending = deeper
            .into_iter()
            .zip(ups)
            .map(|((c, _, pid, extents), up)| (c, up, pid, extents))
            .collect();
    }
    children
        .into_iter()
        .rev()
        .filter(|(w, _)| !shell.contains(w))
        .filter_map(|(w, read)| {
            let (attrs, g) = read?;
            framed(w, &attrs, &g, managed.get(&w).copied())
        })
        .collect()
}

fn over(
    frames: &[Framed],
    (x, y): (i32, i32),
    bounds: Option<[i32; 4]>,
    pid: Option<u32>,
    title: &str,
    name: impl Fn(Window) -> String,
    takes: impl Fn(&Framed, (i32, i32)) -> bool,
) -> Option<Framed> {
    let hit = *frames
        .iter()
        .find(|f| holds(f.rect, x, y) && (holds(f.input, x, y) || takes(f, (x, y))))?;
    let mut own: Vec<&Framed> = frames
        .iter()
        .filter(|f| bounds.is_some_and(|b| around(f.rect, b)))
        .collect();
    if own.is_empty() {
        let t = name(hit.client);
        return (hit.pid != pid && (t.is_empty() || t != title)).then_some(hit);
    }
    let of_pid: Vec<&Framed> = own
        .iter()
        .copied()
        .filter(|f| pid.is_some() && f.pid == pid)
        .collect();
    if own.len() > 1 && !of_pid.is_empty() {
        own = of_pid;
    }
    if own.len() > 1 {
        let named: Vec<(&Framed, String)> = own.iter().map(|f| (*f, name(f.client))).collect();
        if let Some(found) = (0..TITLE_TIERS)
            .map(|tier| {
                named
                    .iter()
                    .filter(|(_, t)| title_matches(tier, t, title))
                    .map(|(f, _)| *f)
                    .collect::<Vec<_>>()
            })
            .find(|m| !m.is_empty())
        {
            own = found;
        }
    }
    match own[..] {
        [one] if one.id == hit.id => None,
        _ => Some(hit),
    }
}

fn banded(frames: &[Framed], (x, y): (i32, i32)) -> Vec<Window> {
    frames
        .iter()
        .filter(|f| holds(f.rect, x, y) && !holds(f.input, x, y))
        .map(|f| f.id)
        .collect()
}

fn rooted((ox, oy): (i16, i16), rects: &[Rectangle]) -> Vec<[i32; 4]> {
    rects
        .iter()
        .map(|r| {
            [
                i32::from(ox) + i32::from(r.x),
                i32::from(oy) + i32::from(r.y),
                r.width.into(),
                r.height.into(),
            ]
        })
        .collect()
}

fn in_shape(rects: Option<&[[i32; 4]]>, x: i32, y: i32) -> bool {
    rects.is_none_or(|rects| rects.is_empty() || rects.iter().any(|&r| holds(r, x, y)))
}

fn holds([left, top, w, h]: [i32; 4], x: i32, y: i32) -> bool {
    (left..left + w).contains(&x) && (top..top + h).contains(&y)
}

fn around(frame: [i32; 4], bounds: [i32; 4]) -> bool {
    let spare = [
        bounds[0] - frame[0],
        bounds[1] - frame[1],
        frame[0] + frame[2] - bounds[0] - bounds[2],
        frame[1] + frame[3] - bounds[1] - bounds[3],
    ];
    spare.iter().all(|s| (0..=FRAME_MARGIN).contains(s))
}

fn with_extents([x, y, w, h]: [i32; 4], [left, right, top, bottom]: [i32; 4]) -> [i32; 4] {
    [x - left, y - top, w + left + right, h + top + bottom]
}

pub(crate) fn placement(
    id: Window,
    attrs: &GetWindowAttributesReply,
    g: &GetGeometryReply,
    name: &[u8],
) -> Option<Placement> {
    (attrs.map_state == MapState::VIEWABLE && !name.starts_with(OVERLAY_NAME)).then(|| Placement {
        id,
        x: g.x,
        y: g.y,
        width: g.width,
        height: g.height,
        popup: attrs.override_redirect,
        drawn: attrs.class == WindowClass::INPUT_OUTPUT,
    })
}

fn whole(mut read: impl FnMut(u32) -> Option<(Vec<u8>, u32)>) -> Option<Vec<u8>> {
    let mut value = Vec::new();
    for _ in 0..TITLE_CHUNKS {
        let Some((chunk, after)) = u32::try_from(value.len() / 4).ok().and_then(&mut read) else {
            return Some(value);
        };
        value.extend_from_slice(&chunk);
        if after == 0 || chunk.is_empty() {
            return Some(value);
        }
    }
    None
}

/// The reply to a request about a window; `None` when the window closed after it was listed (BadWindow).
fn alive<T>(reply: Result<T, ReplyError>, what: &str) -> Result<Option<T>, String> {
    match reply {
        Ok(v) => Ok(Some(v)),
        Err(ReplyError::X11Error(e)) if e.error_kind == ErrorKind::Window => Ok(None),
        Err(e) => Err(format!("{what}: {e}")),
    }
}

/// Whether `event` reconfigures the root window `root` to a size other than `size`.
fn resized(event: &Event, root: Window, size: (u16, u16)) -> bool {
    matches!(event, Event::ConfigureNotify(c) if c.window == root && (c.width, c.height) != size)
}

fn bgrx_rgb(px: &[u8]) -> Vec<u8> {
    let mut rgb = vec![0; px.len() / 4 * 3];
    for (d, s) in rgb
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(px.as_chunks::<4>().0)
    {
        *d = [s[2], s[1], s[0]];
    }
    rgb
}

#[cfg(test)]
mod tests {
    use x11rb::x11_utils::X11Error;

    use super::*;

    #[test]
    fn bgrx_pixels_become_rgb_and_a_trailing_partial_pixel_drops() {
        assert_eq!(bgrx_rgb(&[1, 2, 3, 0, 4, 5, 6, 9, 7]), [3, 2, 1, 6, 5, 4]);
    }

    #[test]
    fn a_window_name_longer_than_one_read_comes_back_whole() {
        let title: Vec<u8> = (0..600u32).map(|i| b'a' + (i % 26) as u8).collect();
        let mut offsets = Vec::new();
        let got = whole(|offset| {
            offsets.push(offset);
            property(&title, offset)
        });
        assert_eq!(got, Some(title));
        assert_eq!(offsets, [0, 64, 128]);
        assert_eq!(
            whole(|_| Some((b"short".to_vec(), 0))),
            Some(b"short".to_vec())
        );
        assert_eq!(whole(|_| None), Some(Vec::new()));
    }

    #[test]
    fn a_window_name_over_4_kib_is_unavailable_rather_than_cut() {
        let title = vec![b'a'; 4097];
        let mut reads = 0;
        let got = whole(|offset| {
            reads += 1;
            property(&title, offset)
        });
        assert_eq!((got, reads), (None, 16));
        let fits = vec![b'a'; 4096];
        assert_eq!(whole(|offset| property(&fits, offset)), Some(fits));
    }

    #[test]
    fn a_root_configure_to_another_size_is_a_resize_and_a_dock_configure_is_not() {
        let configure = |window, width, height| {
            Event::ConfigureNotify(x11rb::protocol::xproto::ConfigureNotifyEvent {
                window,
                width,
                height,
                ..Default::default()
            })
        };
        assert!(resized(&configure(1, 1920, 1080), 1, (1280, 800)));
        assert!(!resized(&configure(1, 1280, 800), 1, (1280, 800)));
        assert!(!resized(&configure(7, 306, 49), 1, (1280, 800)));
        assert!(!resized(
            &Event::MapNotify(Default::default()),
            1,
            (1280, 800)
        ));
    }

    #[test]
    fn one_changed_pixel_changes_only_its_block_and_padding_and_masked_blocks_do_not_count() {
        let (w, h) = (40, 120);
        let frame = vec![200u8; w * h * 4];
        let skip = dock_mask(&[[0, 0, 40, 27], [16, 100, 10, 20]], (w, h));
        let base = block_hashes(&frame, w, h, &skip);
        assert_eq!(base.len(), 3 * 8);
        let mut one = frame.clone();
        one[(50 * w + 33) * 4 + 1] = 199;
        let changed: Vec<usize> = (0..base.len())
            .filter(|&i| block_hashes(&one, w, h, &skip)[i] != base[i])
            .collect();
        assert_eq!(changed, [3 * 3 + 2]);
        let mut padding = frame.clone();
        padding[(50 * w + 3) * 4 + 3] = 0;
        padding[(10 * w + 3) * 4] = 0;
        padding[(110 * w + 20) * 4] = 0;
        assert_eq!(block_hashes(&padding, w, h, &skip), base);
        let beside = {
            let mut f = frame.clone();
            f[(110 * w + 3) * 4] = 0;
            f
        };
        assert_ne!(block_hashes(&beside, w, h, &skip), base);
        assert_ne!(
            block_hashes(&padding, w, h, &[]),
            block_hashes(&frame, w, h, &[])
        );
    }

    #[test]
    fn the_mask_covers_the_blocks_a_dock_overlaps_and_nothing_beside_a_centred_dock() {
        let (top, dock, hidden) = ([0, 0, 1280, 27], [487, 751, 306, 49], [-9999, -9999, 3, 3]);
        let mask = dock_mask(&[top, dock, hidden], (1280, 800));
        let columns = 80;
        assert_eq!(mask.len(), columns * 50);
        let masked = |row: usize| -> Vec<usize> {
            (0..columns).filter(|&c| mask[row * columns + c]).collect()
        };
        assert_eq!(masked(0).len(), columns);
        assert_eq!(masked(1).len(), columns);
        assert!(masked(2).is_empty());
        assert!(masked(45).is_empty());
        assert_eq!(masked(46), (30..50).collect::<Vec<_>>());
        assert_eq!(masked(49), (30..50).collect::<Vec<_>>());
        assert_eq!(mask.iter().filter(|m| **m).count(), 2 * columns + 4 * 20);
        assert!(dock_mask(&[], (1280, 800)).iter().all(|m| !m));
    }

    #[test]
    fn a_rectangle_clips_to_the_screen_in_whole_pixels() {
        assert_eq!(
            clip([10.5, 20.2, 30.1, 40.0], (1280, 800)),
            Some([10, 20, 31, 41])
        );
        assert_eq!(
            clip([0.0, 0.0, f64::MAX / 4.0, f64::MAX / 4.0], (1280, 800)),
            Some([0, 0, 1280, 800])
        );
        assert_eq!(clip([-1.5, 0.5, 3.0, 9.0], (4, 2)), Some([0, 0, 2, 2]));
        assert_eq!(clip([1300.0, 0.0, 10.0, 10.0], (1280, 800)), None);
    }

    #[test]
    fn a_block_differs_visibly_only_past_the_step_in_a_colour_channel() {
        let (w, h) = (40, 120);
        let frame = vec![200u8; w * h * 4];
        let mut faint = frame.clone();
        faint[(50 * w + 33) * 4 + 1] = 180;
        faint[(50 * w + 3) * 4 + 3] = 0;
        assert!(!visible(&frame, &faint, w, h, 3 * 3 + 2, 24));
        assert!(!visible(&frame, &faint, w, h, 3 * 3, 24));
        let mut seen = faint.clone();
        seen[(50 * w + 33) * 4 + 2] = 150;
        assert!(visible(&frame, &seen, w, h, 3 * 3 + 2, 24));
        assert!(!visible(&frame, &seen, w, h, 3 * 3 + 1, 24));
        assert!(visible(&frame, &seen[4..], w, h, 0, 24));
    }

    #[test]
    fn a_frame_is_hidden_when_centred_off_the_screen_or_under_another_window() {
        let at = |id: Window, x: i16, y: i16, popup: bool| Placement {
            id,
            x,
            y,
            width: 400,
            height: 300,
            popup,
            drawn: true,
        };
        let screen = (1280, 800);
        let none = |_| false;
        let dialog = at(9, 100, 100, false);
        assert_eq!(
            cover(9, &[at(5, 0, 0, false), dialog.clone()], screen, none),
            None
        );
        assert_eq!(
            cover(9, &[dialog.clone(), at(5, 150, 150, false)], screen, none),
            Some(Cover::Under(5))
        );
        assert_eq!(
            cover(9, &[dialog.clone(), at(5, 150, 150, true)], screen, none),
            None
        );
        assert_eq!(
            cover(9, &[dialog.clone(), at(5, 600, 150, false)], screen, none),
            None
        );
        assert_eq!(
            cover(9, &[at(9, 1100, 100, false)], screen, none),
            Some(Cover::OffScreen)
        );
        assert_eq!(
            cover(9, &[at(9, -250, 100, false)], screen, none),
            Some(Cover::OffScreen)
        );
        assert_eq!(cover(9, &[at(5, 0, 0, false)], screen, none), None);
    }

    #[test]
    fn a_frame_under_a_dialog_its_window_opened_is_not_hidden() {
        let at = |id: Window, x: i16, y: i16| Placement {
            id,
            x,
            y,
            width: 400,
            height: 300,
            popup: false,
            drawn: true,
        };
        let mapped = [at(9, 100, 100), at(5, 150, 150)];
        assert_eq!(cover(9, &mapped, (1280, 800), |w| w == 5), None);
        assert_eq!(
            cover(9, &mapped, (1280, 800), |w| w == 7),
            Some(Cover::Under(5))
        );
    }

    #[test]
    fn background_keys_reach_the_window_only_when_every_open_popup_is_its_own_and_no_other_client_grabs_the_keyboard()
     {
        let at = |id: Window, x: i16, y: i16, width: u16, popup: bool, drawn: bool| Placement {
            id,
            x,
            y,
            width,
            height: width,
            popup,
            drawn,
        };
        let pid_of = |w: Window| match w {
            10 => Some(7924),
            30 => None,
            _ => Some(9061),
        };
        let reach = |mapped: &[Placement], grab: Option<bool>| {
            keys_reach(mapped, (1920, 1080), pid_of, 7924, || {
                grab.ok_or_else(|| "probed".to_owned())
            })
        };
        let frame = at(1, 100, 100, 900, false, true);
        let menu = at(10, 120, 140, 200, true, true);
        let k89 = at(20, 1300, 700, 200, true, true);
        let grab = at(21, -50, -50, 1, true, true);
        let undrawn = at(22, 300, 300, 50, true, false);
        let unowned = at(30, 300, 300, 50, true, true);
        let cases = [
            (vec![frame.clone()], Some(false), Ok(true)),
            (vec![frame.clone()], Some(true), Ok(false)),
            (vec![frame.clone(), menu.clone()], None, Ok(true)),
            (vec![frame.clone(), k89.clone()], None, Ok(false)),
            (vec![frame.clone(), grab.clone()], Some(true), Ok(false)),
            (vec![frame.clone(), k89, grab], None, Ok(false)),
            (vec![frame.clone(), menu, undrawn], None, Ok(true)),
            (vec![frame, unowned], None, Ok(false)),
            (Vec::new(), None, Err("probed".to_owned())),
        ];
        for (i, (mapped, grabbed, want)) in cases.into_iter().enumerate() {
            assert_eq!(reach(&mapped, grabbed), want, "case {i}");
        }
    }

    #[test]
    fn a_window_gone_before_its_reply_is_skipped_and_other_errors_are_not() {
        assert_eq!(alive(Ok(7), "get WM_NAME"), Ok(Some(7)));
        assert_eq!(
            alive::<u8>(Err(x11_error(ErrorKind::Window)), "get WM_NAME"),
            Ok(None)
        );
        let other = alive::<u8>(Err(x11_error(ErrorKind::Match)), "get WM_NAME");
        assert!(
            matches!(&other, Err(e) if e.starts_with("get WM_NAME: ")),
            "{other:?}"
        );
    }

    #[test]
    fn the_cursor_overlay_is_no_child_and_a_menu_and_a_dock_are() {
        let attrs = |popup| GetWindowAttributesReply {
            map_state: MapState::VIEWABLE,
            override_redirect: popup,
            class: WindowClass::INPUT_OUTPUT,
            ..Default::default()
        };
        let at = |x, y, width, height| GetGeometryReply {
            x,
            y,
            width,
            height,
            ..Default::default()
        };
        let screen = at(0, 0, 1280, 800);
        let overlay = b"Cua.AgentCursorOverlay.default";
        assert!(placement(7, &attrs(true), &screen, overlay).is_none());
        let menu = placement(8, &attrs(true), &at(40, 30, 200, 300), b"");
        assert!(menu.is_some_and(|p| p.popup && p.drawn && p.id == 8));
        let dock = placement(9, &attrs(false), &at(0, 0, 1280, 27), b"xfce4-panel");
        assert!(dock.is_some_and(|p| !p.popup && p.drawn && (p.width, p.height) == (1280, 27)));
        let hidden = GetWindowAttributesReply {
            map_state: MapState::UNMAPPED,
            ..attrs(true)
        };
        assert!(placement(8, &hidden, &screen, b"").is_none());
    }

    #[test]
    fn a_frame_over_the_element_covers_it_whatever_its_process() {
        let mousepad = frame(10, [100, 100, 600, 400], Some(7));
        let element = Some([100, 128, 600, 372]);
        let names = |w| match w {
            10 => "a.txt - Mousepad".to_owned(),
            11 => "tmp - Thunar".to_owned(),
            _ => "Find".to_owned(),
        };
        let at = (300, 300);
        for cover in [
            frame(11, [250, 250, 300, 200], Some(9)),
            frame(12, [250, 250, 300, 200], Some(7)),
        ] {
            let got = over(
                &[cover, mousepad],
                at,
                element,
                Some(7),
                "a.txt - Mousepad",
                names,
            );
            assert_eq!(got.map(|f| f.id), Some(cover.id));
        }
        assert_eq!(
            over(
                &[mousepad, frame(11, [250, 250, 300, 200], Some(9))],
                at,
                element,
                Some(7),
                "a.txt - Mousepad",
                names
            ),
            None
        );
        assert_eq!(
            over(
                &[mousepad],
                (900, 900),
                element,
                Some(7),
                "a.txt - Mousepad",
                names
            ),
            None
        );
    }

    #[test]
    fn the_title_bar_of_a_cascaded_window_covers_the_element_under_it() {
        let a = frame(10, [100, 100, 600, 400], Some(7));
        let b = frame(11, [130, 130, 600, 400], Some(7));
        let element = Some([100, 128, 600, 372]);
        let names = |w| {
            if w == 10 {
                "a".to_owned()
            } else {
                "b".to_owned()
            }
        };
        let got = over(&[b, a], (300, 140), element, Some(7), "a", names);
        assert_eq!(got.map(|f| f.id), Some(11));
        let same = |_| "Untitled".to_owned();
        let element = Some([130, 158, 600, 372]);
        assert_eq!(
            over(&[b, a], (300, 300), element, Some(7), "Untitled", same),
            None
        );
    }

    #[test]
    fn a_lone_decorated_or_client_side_window_is_its_own_frame() {
        let names = |_| "w".to_owned();
        let decorated = frame(10, [100, 100, 600, 400], Some(7));
        for bounds in [[100, 100, 600, 400], [104, 128, 592, 368]] {
            assert_eq!(
                over(&[decorated], (300, 300), Some(bounds), Some(7), "w", names),
                None
            );
        }
        let csd = Framed {
            input: [140, 136, 520, 330],
            ..frame(10, [100, 100, 600, 400], Some(7))
        };
        assert_eq!(
            over(
                &[csd],
                (300, 300),
                Some([140, 136, 520, 330]),
                Some(7),
                "w",
                names
            ),
            None
        );
        let far = Some([100, 100, 600, 300]);
        assert_eq!(
            over(&[decorated], (300, 300), far, Some(7), "w", names),
            None
        );
    }

    #[test]
    fn a_point_in_a_client_side_shadow_is_covered_only_where_the_shadows_input_shape_reaches() {
        let names = |w| {
            if w == 10 {
                "a".to_owned()
            } else {
                "b".to_owned()
            }
        };
        let a = frame(10, [100, 100, 600, 400], Some(7));
        let b = Framed {
            input: [700, 140, 400, 300],
            ..frame(11, [660, 100, 480, 380], Some(9))
        };
        let element = Some([100, 100, 600, 400]);
        let asked = std::cell::Cell::new(0);
        let shape = |reach: bool| {
            let asked = &asked;
            move |f: &Framed, at| {
                assert_eq!((f.id, at), (11, (692, 200)));
                asked.set(asked.get() + 1);
                reach
            }
        };
        let got = super::over(
            &[b, a],
            (692, 200),
            element,
            Some(7),
            "a",
            names,
            shape(true),
        );
        assert_eq!(got.map(|f| f.id), Some(11));
        let got = super::over(
            &[b, a],
            (692, 200),
            element,
            Some(7),
            "a",
            names,
            shape(false),
        );
        assert_eq!(got, None);
        assert_eq!(asked.get(), 2);
        let got = super::over(
            &[b, a],
            (720, 200),
            element,
            Some(7),
            "a",
            names,
            shape(false),
        );
        assert_eq!(got.map(|f| f.id), Some(11));
        let c = frame(12, [680, 150, 200, 200], Some(8));
        let elsewhere = Some([100, 100, 500, 400]);
        let got = super::over(
            &[b, c, frame(10, [100, 100, 500, 400], Some(7))],
            (692, 200),
            elsewhere,
            Some(7),
            "a",
            names,
            shape(false),
        );
        assert_eq!(got.map(|f| f.id), Some(12));
        assert_eq!(asked.get(), 3);
        let got = super::over(
            &[b, a],
            (400, 200),
            element,
            Some(7),
            "a",
            names,
            shape(false),
        );
        assert_eq!(got, None);
        assert_eq!(asked.get(), 3);
    }

    #[test]
    fn a_shadow_input_shape_holds_the_point_by_its_root_rectangles_and_an_unread_one_holds_it() {
        let band = [[660, 100, 480, 12], [660, 100, 12, 380]];
        assert!(in_shape(Some(&band), 665, 300));
        assert!(!in_shape(Some(&band), 680, 300));
        assert!(in_shape(Some(&[]), 680, 300));
        assert!(in_shape(None, 680, 300));
        let client = [Rectangle {
            x: 2,
            y: 3,
            width: 10,
            height: 380,
        }];
        assert_eq!(rooted((664, 120), &client), [[666, 123, 10, 380]]);
        assert!(in_shape(Some(&rooted((664, 120), &client)), 670, 200));
        assert!(!in_shape(Some(&rooted((664, 120), &client)), 662, 200));
    }

    #[test]
    fn only_frames_whose_shadow_band_holds_the_point_have_their_input_shape_read() {
        let a = frame(10, [100, 100, 600, 400], Some(7));
        let b = Framed {
            client: 31,
            input: [700, 140, 400, 300],
            ..frame(11, [660, 100, 480, 380], Some(9))
        };
        let c = Framed {
            client: 32,
            input: [690, 130, 200, 200],
            ..frame(12, [650, 90, 260, 260], Some(8))
        };
        assert_eq!(banded(&[c, b, a], (680, 200)), [12, 11]);
        assert!(banded(&[c, b, a], (720, 200)).is_empty());
        assert!(banded(&[c, b, a], (400, 200)).is_empty());
    }

    #[test]
    fn maximized_frames_tie_and_the_elements_process_then_its_title_settle_which_is_its_own() {
        let full = [0, 27, 1280, 773];
        let element = Some(full);
        let names = |w| match w {
            10 => "a.txt - Mousepad".to_owned(),
            11 => "Downloads - Thunar".to_owned(),
            12 => "b.txt - Mousepad".to_owned(),
            _ => "a.txt - Mousepad".to_owned(),
        };
        let mousepad = frame(10, full, Some(7));
        let namesake = frame(14, full, Some(9));
        let thunar = frame(11, full, Some(9));
        let at = (640, 400);
        assert_eq!(
            over(
                &[mousepad, thunar],
                at,
                element,
                Some(7),
                "a.txt - Mousepad",
                names
            ),
            None
        );
        assert_eq!(
            over(
                &[thunar, mousepad],
                at,
                element,
                Some(7),
                "a.txt - Mousepad",
                names
            )
            .map(|f| f.id),
            Some(11)
        );
        let second = frame(12, full, Some(7));
        assert_eq!(
            over(
                &[second, mousepad],
                at,
                element,
                Some(7),
                "a.txt - Mousepad",
                names
            )
            .map(|f| f.id),
            Some(12)
        );
        assert_eq!(
            over(
                &[mousepad, second],
                at,
                element,
                Some(7),
                "a.txt - Mousepad",
                names
            ),
            None
        );
        assert_eq!(
            over(
                &[mousepad, namesake],
                (640, 400),
                element,
                Some(7),
                "a.txt - Mousepad",
                names
            ),
            None
        );
        let twin = frame(13, full, Some(7));
        for stack in [[twin, mousepad], [mousepad, twin]] {
            let got = over(&stack, at, element, Some(7), "a.txt - Mousepad", names);
            assert_eq!(got.map(|f| f.id), Some(stack[0].id));
        }
    }

    #[test]
    fn a_window_whose_process_the_x_server_does_not_name_is_its_own_frame_by_place_then_title() {
        let full = [0, 27, 1280, 773];
        let names = |w| {
            if w == 10 {
                "Notes".to_owned()
            } else {
                "tmp - Thunar".to_owned()
            }
        };
        let flatpak = frame(10, [100, 100, 600, 400], None);
        assert_eq!(
            over(
                &[flatpak],
                (300, 300),
                Some([100, 100, 600, 400]),
                Some(7),
                "Notes",
                names
            ),
            None
        );
        let flatpak = frame(10, full, Some(31));
        let thunar = frame(11, full, Some(9));
        assert_eq!(
            over(
                &[flatpak, thunar],
                (640, 400),
                Some(full),
                Some(7),
                "notes",
                names
            ),
            None
        );
        assert_eq!(
            over(
                &[thunar, flatpak],
                (640, 400),
                Some(full),
                Some(7),
                "Notes",
                names
            )
            .map(|f| f.id),
            Some(11)
        );
    }

    #[test]
    fn with_no_frame_around_the_element_only_another_process_with_another_title_covers_it() {
        let names = |w| match w {
            11 => "tmp - Thunar".to_owned(),
            12 => String::new(),
            _ => "a.txt - Mousepad".to_owned(),
        };
        let popup = Some([300, 300, 200, 100]);
        let at = (320, 320);
        let under = |id, pid| [frame(id, [250, 250, 600, 400], pid)];
        assert_eq!(
            over(&under(11, Some(9)), at, popup, Some(7), "", names).map(|f| f.id),
            Some(11)
        );
        assert_eq!(
            over(&under(12, Some(9)), at, popup, Some(7), "x", names).map(|f| f.id),
            Some(12)
        );
        assert_eq!(
            over(&under(11, Some(7)), at, popup, Some(7), "", names),
            None
        );
        assert_eq!(
            over(
                &under(13, Some(9)),
                at,
                None,
                Some(7),
                "a.txt - Mousepad",
                names
            ),
            None
        );
    }

    #[test]
    fn an_override_redirect_or_unmanaged_root_child_is_no_frame_and_a_shadow_leaves_the_input() {
        let attrs = |popup| GetWindowAttributesReply {
            map_state: MapState::VIEWABLE,
            override_redirect: popup,
            class: WindowClass::INPUT_OUTPUT,
            ..Default::default()
        };
        let screen = GetGeometryReply {
            width: 1280,
            height: 800,
            ..Default::default()
        };
        let client = Some((70, Some(7), [0, 0, 0, 0]));
        assert_eq!(framed(7, &attrs(true), &screen, client), None);
        assert_eq!(framed(8, &attrs(false), &screen, None), None);
        let hidden = GetWindowAttributesReply {
            map_state: MapState::UNMAPPED,
            ..attrs(false)
        };
        assert_eq!(framed(9, &hidden, &screen, client), None);
        let g = GetGeometryReply {
            x: 100,
            y: 100,
            width: 600,
            height: 400,
            ..Default::default()
        };
        let csd = framed(10, &attrs(false), &g, Some((80, None, [40, 40, 36, 34]))).unwrap();
        assert_eq!(
            (csd.client, csd.rect, csd.input, csd.pid),
            (80, [100, 100, 600, 400], [140, 136, 520, 330], None)
        );
    }

    #[test]
    fn a_tie_is_settled_by_the_title_of_the_client_a_nested_frame_holds() {
        let full = [0, 27, 1280, 773];
        let names = |w| match w {
            30 => "a.txt - Mousepad".to_owned(),
            31 => "b.txt - Mousepad".to_owned(),
            _ => String::new(),
        };
        let own = Framed {
            client: 30,
            ..frame(20, full, Some(7))
        };
        let second = Framed {
            client: 31,
            ..frame(21, full, Some(7))
        };
        let at = (640, 400);
        assert_eq!(
            over(
                &[own, second],
                at,
                Some(full),
                Some(7),
                "a.txt - Mousepad",
                names
            ),
            None
        );
        let got = over(
            &[second, own],
            at,
            Some(full),
            Some(7),
            "a.txt - Mousepad",
            names,
        );
        assert_eq!(got.map(|f| (f.id, f.client)), Some((21, 31)));
    }

    #[test]
    fn a_tie_whose_x_titles_carry_the_app_name_is_settled_by_the_one_title_holding_the_window_name()
    {
        let full = [0, 27, 1280, 773];
        let kate = |w| match w {
            30 => "doc — Kate".to_owned(),
            _ => "notes — Kate".to_owned(),
        };
        let own = Framed {
            client: 30,
            ..frame(20, full, Some(7))
        };
        let second = Framed {
            client: 31,
            ..frame(21, full, Some(7))
        };
        let at = (640, 400);
        assert_eq!(
            over(&[own, second], at, Some(full), Some(7), "doc", kate),
            None
        );
        let got = over(&[second, own], at, Some(full), Some(7), "doc", kate);
        assert_eq!(got.map(|f| f.id), Some(21));
        let both = |w| match w {
            30 => "doc — Kate".to_owned(),
            _ => "doc 2 — Kate".to_owned(),
        };
        let got = over(&[own, second], at, Some(full), Some(7), "doc", both);
        assert_eq!(got.map(|f| f.id), Some(20));
    }

    #[test]
    fn a_frame_with_64_pixels_to_spare_is_the_elements_own_and_one_with_65_is_not() {
        let names = |_| "Notes".to_owned();
        let sandboxed = [frame(10, [0, 0, 600, 400], Some(31))];
        let at = (300, 200);
        let snug = Some([64, 64, 472, 272]);
        assert_eq!(over(&sandboxed, at, snug, Some(7), "doc", names), None);
        for loose in [
            [65, 64, 471, 272],
            [64, 65, 472, 271],
            [64, 64, 471, 272],
            [64, 64, 472, 271],
        ] {
            let got = over(&sandboxed, at, Some(loose), Some(7), "doc", names);
            assert_eq!(got.map(|f| f.id), Some(10), "{loose:?}");
        }
    }

    #[test]
    fn an_untitled_window_or_one_of_an_element_with_no_process_covers_by_the_fallback_and_ties() {
        let names = |w| match w {
            11 => String::new(),
            12 => "doc".to_owned(),
            _ => "other".to_owned(),
        };
        let popup = Some([300, 300, 200, 100]);
        let under = |id, pid| [frame(id, [250, 250, 600, 400], pid)];
        let got = over(&under(11, Some(9)), (320, 320), popup, Some(7), "", names);
        assert_eq!(got.map(|f| f.id), Some(11));
        let got = over(&under(13, Some(9)), (320, 320), popup, None, "doc", names);
        assert_eq!(got.map(|f| f.id), Some(13));
        let full = [0, 27, 1280, 773];
        let stack = [frame(13, full, None), frame(12, full, Some(9))];
        let got = over(&stack, (640, 400), Some(full), None, "doc", names);
        assert_eq!(got.map(|f| f.id), Some(13));
    }

    #[test]
    fn the_root_children_become_frames_top_down_past_the_shell_with_nested_clients_found_per_level()
    {
        let attrs = GetWindowAttributesReply {
            map_state: MapState::VIEWABLE,
            class: WindowClass::INPUT_OUTPUT,
            ..Default::default()
        };
        let g = GetGeometryReply {
            width: 400,
            height: 300,
            ..Default::default()
        };
        let read = Some((attrs, g));
        let children = [70, 51, 72, 73, 74]
            .map(|w| (w, read))
            .into_iter()
            .chain([(75, None)])
            .collect();
        let none = [0; 4];
        let clients = vec![
            (50, 60, Some(5), none),
            (51, 1, Some(6), none),
            (52, 72, Some(7), none),
            (53, x11rb::NONE, Some(8), none),
            (55, 73, Some(9), none),
            (57, 75, Some(4), none),
        ];
        let asked = std::cell::RefCell::new(Vec::new());
        let parents = |ws: &[Window]| {
            asked.borrow_mut().push(ws.to_vec());
            ws.iter()
                .map(|w| match w {
                    60 => 61,
                    61 => 70,
                    _ => x11rb::NONE,
                })
                .collect()
        };
        let frames = stack(1, children, clients, &[73], parents);
        let got: Vec<_> = frames.iter().map(|f| (f.id, f.client, f.pid)).collect();
        assert_eq!(
            got,
            [(72, 52, Some(7)), (51, 51, Some(6)), (70, 50, Some(5))]
        );
        assert_eq!(asked.into_inner(), [vec![60], vec![61]]);
    }

    #[test]
    fn a_client_rectangle_grows_by_its_window_manager_frame_and_shrinks_by_its_gtk_shadow() {
        assert_eq!(
            with_extents([454, 311, 827, 489], [1, 1, 28, 1]),
            [453, 283, 829, 518]
        );
        assert_eq!(
            with_extents([100, 100, 600, 400], [0; 4]),
            [100, 100, 600, 400]
        );
        assert_eq!(
            with_extents([100, 100, 652, 458], [-26, -26, -23, -29]),
            [126, 123, 600, 406]
        );
    }

    fn over(
        frames: &[Framed],
        at: (i32, i32),
        bounds: Option<[i32; 4]>,
        pid: Option<u32>,
        title: &str,
        name: impl Fn(Window) -> String,
    ) -> Option<Framed> {
        super::over(frames, at, bounds, pid, title, name, |f, at| {
            panic!("no shape read expected for {} at {at:?}", f.id)
        })
    }

    fn frame(id: Window, rect: [i32; 4], pid: Option<u32>) -> Framed {
        Framed {
            id,
            client: id,
            rect,
            input: rect,
            pid,
        }
    }

    fn property(value: &[u8], offset: u32) -> Option<(Vec<u8>, u32)> {
        let from = (offset as usize * 4).min(value.len());
        let to = (from + 256).min(value.len());
        Some((value[from..to].to_vec(), (value.len() - to) as u32))
    }

    fn x11_error(error_kind: ErrorKind) -> ReplyError {
        ReplyError::X11Error(X11Error {
            error_kind,
            error_code: 3,
            sequence: 37,
            bad_value: 25_165_899,
            minor_opcode: 0,
            major_opcode: 20,
            extension_name: None,
            request_name: Some("GetProperty"),
        })
    }
}
