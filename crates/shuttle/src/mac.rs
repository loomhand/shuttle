//! The macOS controls on the main thread's AppKit loop: the kill hotkey, the menu-bar indicator with Stop, Resume and the recording toggle, the confirm dialog, and the app's quit, which ends the daemon first.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::Arc;
use std::thread::JoinHandle;

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSAlert, NSAlertSecondButtonReturn, NSApplication, NSApplicationActivationOptions,
    NSApplicationActivationPolicy, NSApplicationDelegate, NSApplicationTerminateReply, NSImage,
    NSMenu, NSMenuItem, NSSquareStatusItemLength, NSStatusBar, NSStatusItem, NSWorkspace,
};
use objc2_foundation::{
    NSData, NSObject, NSObjectProtocol, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSTimer,
};
use tokio::sync::oneshot;

use crate::daemon::{Asker, Controls, Ui};
use crate::hotkey::{Hotkey, UNREGISTERED};
use crate::log;

const POLL_S: f64 = 0.25;
const KEYBOARD_CLASS: u32 = u32::from_be_bytes(*b"keyb");
const HOT_KEY_PRESSED: u32 = 5;
const SIGNATURE: u32 = u32::from_be_bytes(*b"shtl");
const ICON_PT: f64 = 18.0;
const STATES: [(&str, &[u8]); 4] = [
    ("idle", include_bytes!("../assets/idle.pdf")),
    ("acting", include_bytes!("../assets/acting.pdf")),
    ("stopped", include_bytes!("../assets/stopped.pdf")),
    ("recording", include_bytes!("../assets/recording.pdf")),
];
const RECORD: [&str; 2] = ["Start recording", "Stop recording"];

type Handler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "LoomhandShuttleConfirmWatch"]
    #[ivars = RefCell<Option<oneshot::Sender<bool>>>]
    struct Watch;

    impl Watch {
        #[unsafe(method(watch:))]
        fn watch(&self, _timer: Option<&AnyObject>) {
            if self
                .ivars()
                .borrow()
                .as_ref()
                .is_none_or(oneshot::Sender::is_closed)
            {
                NSApplication::sharedApplication(self.mtm()).abortModal();
            }
        }
    }
);

impl Watch {
    fn new(mtm: MainThreadMarker, tx: oneshot::Sender<bool>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::new(Some(tx)));
        // SAFETY: NSObject's init on a freshly allocated object with its ivars set.
        unsafe { msg_send![super(this), init] }
    }
}

struct Indicator {
    _target: Retained<Target>,
    _timer: Retained<NSTimer>,
}

struct Shown {
    controls: Arc<dyn Controls>,
    item: Retained<NSStatusItem>,
    icons: [Retained<NSImage>; 4],
    about: String,
    record: Retained<NSMenuItem>,
    state: Cell<Option<(usize, bool)>>,
}

impl Shown {
    fn show(&self, mtm: MainThreadMarker) {
        let recording = self.controls.recording();
        let state = if self.controls.halted() {
            2
        } else if recording {
            3
        } else {
            usize::from(self.controls.acting())
        };
        if self.state.replace(Some((state, recording))) == Some((state, recording)) {
            return;
        }
        self.record
            .setTitle(&NSString::from_str(RECORD[usize::from(recording)]));
        if let Some(button) = self.item.button(mtm) {
            button.setImage(Some(&self.icons[state]));
            button.setToolTip(Some(&NSString::from_str(&format!(
                "{}: {}",
                self.about, STATES[state].0
            ))));
        }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "LoomhandShuttleControls"]
    #[ivars = Shown]
    struct Target;

    impl Target {
        #[unsafe(method(stop:))]
        fn stop(&self, _sender: Option<&AnyObject>) {
            self.ivars().controls.halt(true);
        }

        #[unsafe(method(resume:))]
        fn resume(&self, _sender: Option<&AnyObject>) {
            self.ivars().controls.halt(false);
        }

        #[unsafe(method(record:))]
        fn record(&self, _sender: Option<&AnyObject>) {
            let on = !self.ivars().controls.recording();
            match self.ivars().controls.record(on) {
                Ok(Some(note)) => tell(self.mtm(), &note),
                Ok(None) => {}
                Err(e) => {
                    log(&e);
                    tell(self.mtm(), &e);
                }
            }
            self.ivars().show(self.mtm());
        }

        #[unsafe(method(tick:))]
        fn tick(&self, _timer: Option<&AnyObject>) {
            self.ivars().show(self.mtm());
        }
    }
);

impl Target {
    fn new(mtm: MainThreadMarker, shown: Shown) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(shown);
        // SAFETY: NSObject's init on a freshly allocated object with its ivars set.
        unsafe { msg_send![super(this), init] }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "LoomhandShuttleAppDelegate"]
    #[ivars = JoinHandle<()>]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _sender: &NSApplication) -> NSApplicationTerminateReply {
            reply(self.ivars())
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, serving: JoinHandle<()>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(serving);
        // SAFETY: NSObject's init on a freshly allocated object with its ivars set.
        unsafe { msg_send![super(this), init] }
    }
}

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

#[repr(C)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

/// Runs the controls on this, the main, thread until the process exits.
pub fn run(ui: Ui, serving: JoinHandle<()>) -> ! {
    #[allow(clippy::expect_used)]
    let mtm = MainThreadMarker::new().expect("the macOS controls run on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let delegate = Delegate::new(mtm, serving);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    let missed = ui
        .hotkey
        .is_some_and(|hotkey| !register(hotkey, Arc::clone(&ui.controls)));
    let stop = if missed {
        "Stop".to_owned()
    } else {
        ui.stop_label
    };
    let _indicator = ui
        .indicator
        .then(|| indicator(mtm, &ui.controls, &stop, ui.about));
    if missed {
        tell(mtm, UNREGISTERED);
    }
    app.run();
    std::process::exit(0)
}

/// The asker that shows each question as a dialog on the main thread.
pub fn asker() -> Asker {
    Arc::new(|question| {
        let (tx, rx) = oneshot::channel();
        DispatchQueue::main().exec_async(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                ask(mtm, &question, tx);
            }
        });
        rx
    })
}

fn reply(serving: &JoinHandle<()>) -> NSApplicationTerminateReply {
    if !serving.is_finished() && crate::signal_pid(std::process::id(), libc::SIGTERM) > 0 {
        NSApplicationTerminateReply::TerminateLater
    } else {
        NSApplicationTerminateReply::TerminateNow
    }
}

fn ask(mtm: MainThreadMarker, question: &str, tx: oneshot::Sender<bool>) {
    let front = NSWorkspace::sharedWorkspace().frontmostApplication();
    let alert = alert(mtm, question);
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str("Allow"));
    let watch = Watch::new(mtm, tx);
    // SAFETY: `watch` is a `Watch`, whose `watch:` method takes the timer, and there is no user info; the timer joins this thread's run loop in the common modes, which include the dialog's modal mode.
    let timer = unsafe {
        let timer = NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
            POLL_S,
            &watch,
            sel!(watch:),
            None,
            true,
        );
        NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
        timer
    };
    let allowed = alert.runModal() == NSAlertSecondButtonReturn;
    timer.invalidate();
    if let Some(front) = front {
        front.activateWithOptions(NSApplicationActivationOptions::empty());
    }
    if let Some(tx) = watch.ivars().take() {
        let _ = tx.send(allowed);
    }
}

fn tell(mtm: MainThreadMarker, text: &str) {
    alert(mtm, text).runModal();
}

fn alert(mtm: MainThreadMarker, text: &str) -> Retained<NSAlert> {
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Shuttle"));
    alert.setInformativeText(&NSString::from_str(text));
    alert
}

fn indicator(
    mtm: MainThreadMarker,
    controls: &Arc<dyn Controls>,
    stop: &str,
    about: String,
) -> Indicator {
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSSquareStatusItemLength);
    #[allow(clippy::expect_used)]
    let icons = STATES.map(|(name, pdf)| icon(name, pdf).expect("the bundled icons are PDFs"));
    let menu = NSMenu::new(mtm);
    let header = NSMenuItem::new(mtm);
    header.setTitle(&NSString::from_str(&about));
    menu.addItem(&header);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    let record = entry(mtm, RECORD[0], sel!(record:));
    let target = Target::new(
        mtm,
        Shown {
            controls: Arc::clone(controls),
            item: item.clone(),
            icons,
            about,
            record: record.clone(),
            state: Cell::new(None),
        },
    );
    for e in [
        entry(mtm, stop, sel!(stop:)),
        entry(mtm, "Resume", sel!(resume:)),
        record,
    ] {
        // SAFETY: `target` outlives the menu: the indicator holds both until the process exits.
        unsafe { e.setTarget(Some(&target)) };
        menu.addItem(&e);
    }
    item.setMenu(Some(&menu));
    target.ivars().show(mtm);
    // SAFETY: `target` is a `Target`, whose `tick:` method takes the timer, and there is no user info; the timer joins this thread's run loop in the common modes, which include the confirm dialog's modal mode.
    let timer = unsafe {
        let timer = NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
            POLL_S,
            &target,
            sel!(tick:),
            None,
            true,
        );
        NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
        timer
    };
    Indicator {
        _target: target,
        _timer: timer,
    }
}

fn entry(mtm: MainThreadMarker, title: &str, action: Sel) -> Retained<NSMenuItem> {
    // SAFETY: the item is a fresh NSMenuItem; the action names a method `Target` defines.
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(""),
        )
    }
}

fn icon(name: &str, pdf: &[u8]) -> Option<Retained<NSImage>> {
    let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(pdf))?;
    image.setTemplate(true);
    image.setSize(NSSize::new(ICON_PT, ICON_PT));
    image.setAccessibilityDescription(Some(&NSString::from_str(&format!("Shuttle {name}"))));
    Some(image)
}

extern "C" fn pressed(_: *mut c_void, _: *mut c_void, user: *mut c_void) -> i32 {
    // SAFETY: `user` is the leaked controls and key code box that `register` installs for the life of the process.
    let (controls, code) = unsafe { &*(user as *const (Arc<dyn Controls>, u32)) };
    controls.hotkey(*code);
    0
}

fn register(hotkey: Hotkey, controls: Arc<dyn Controls>) -> bool {
    let user = Box::into_raw(Box::new((controls, hotkey.code))).cast::<c_void>();
    let spec = EventTypeSpec {
        class: KEYBOARD_CLASS,
        kind: HOT_KEY_PRESSED,
    };
    let mut handler = std::ptr::null_mut();
    let mut key = std::ptr::null_mut();
    // SAFETY: the application event target lives as long as the process; `spec` and the out pointers are valid for the calls; `user` is never freed.
    let (installed, registered) = unsafe {
        let target = GetApplicationEventTarget();
        (
            InstallEventHandler(target, pressed, 1, &spec, user, &mut handler),
            RegisterEventHotKey(
                hotkey.code,
                hotkey.modifiers,
                EventHotKeyId {
                    signature: SIGNATURE,
                    id: 1,
                },
                target,
                0,
                &mut key,
            ),
        )
    };
    if installed != 0 || registered != 0 {
        log(format_args!(
            "the kill hotkey did not register (handler {installed}, hotkey {registered}); shuttle stop still works"
        ));
        return false;
    }
    true
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: Handler,
        count: usize,
        types: *const EventTypeSpec,
        user: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: EventHotKeyId,
        target: *mut c_void,
        options: u32,
        out: *mut *mut c_void,
    ) -> i32;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::signal::unix::{Signal, SignalKind, signal};

    use super::*;

    #[test]
    fn a_quit_raises_sigterm_and_waits_while_the_serve_thread_runs_and_ends_at_once_after_it() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let mut term = signal(SignalKind::terminate()).unwrap();
        let received = |term: &mut Signal| {
            runtime
                .block_on(tokio::time::timeout(
                    Duration::from_millis(500),
                    term.recv(),
                ))
                .is_ok()
        };
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let serving = std::thread::spawn(move || {
            let _ = rx.recv();
        });
        for _ in 0..2 {
            assert_eq!(reply(&serving), NSApplicationTerminateReply::TerminateLater);
            assert!(received(&mut term), "a later answer raises SIGTERM");
        }
        drop(tx);
        while !serving.is_finished() {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(reply(&serving), NSApplicationTerminateReply::TerminateNow);
        assert!(!received(&mut term), "a now answer raises nothing");
    }

    struct Pressed(std::sync::Mutex<Vec<u32>>);

    impl Controls for Pressed {
        fn halt(&self, _: bool) {}

        fn halted(&self) -> bool {
            false
        }

        fn acting(&self) -> bool {
            false
        }

        fn recording(&self) -> bool {
            false
        }

        fn record(&self, _: bool) -> Result<Option<String>, String> {
            Ok(None)
        }

        fn hotkey(&self, code: u32) {
            self.0.lock().unwrap().push(code);
        }
    }

    #[test]
    fn the_hotkey_handler_hands_its_key_to_the_controls() {
        let controls = Arc::new(Pressed(std::sync::Mutex::default()));
        let user = Box::into_raw(Box::new((controls.clone() as Arc<dyn Controls>, 53u32)));
        pressed(std::ptr::null_mut(), std::ptr::null_mut(), user.cast());
        // SAFETY: `user` came from Box::into_raw above and is freed once.
        drop(unsafe { Box::from_raw(user) });
        assert_eq!(*controls.0.lock().unwrap(), [53]);
    }

    #[test]
    fn each_state_has_an_18_point_template_icon() {
        for (name, pdf) in STATES {
            let image = icon(name, pdf).unwrap_or_else(|| panic!("{name} icon does not load"));
            assert!(image.isTemplate(), "{name}");
            assert_eq!(image.size(), NSSize::new(ICON_PT, ICON_PT), "{name}");
            assert!(image.isValid(), "{name}");
        }
    }
}
