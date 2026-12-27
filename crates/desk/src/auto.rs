//! Which refusals of background input auto input takes to the foreground: those raised before any input was sent.

use crate::desk::{
    BACKGROUND_DESKTOP, BACKGROUND_ELEMENT, BACKGROUND_NO_WINDOW, BACKGROUND_TARGET,
    BACKGROUND_TERMINAL, BACKGROUND_UIA,
};
use crate::keys::Os;
use crate::press::BACKGROUND_NO_POINT;

/// The desk verbs auto input tries in the background first.
pub(crate) const VERBS: [&str; 7] = [
    "desk_key",
    "desk_type",
    "desk_click",
    "desk_scroll",
    "desk_drag",
    "desk_press",
    "desk_act",
];
pub(crate) const MAC_MENU_OPEN: &str = "may still be open: press escape";

const SHUTTLE: [&str; 7] = [
    BACKGROUND_TARGET,
    BACKGROUND_TERMINAL,
    BACKGROUND_DESKTOP,
    BACKGROUND_NO_WINDOW,
    BACKGROUND_ELEMENT,
    BACKGROUND_UIA,
    BACKGROUND_NO_POINT,
];
const CLASS: &str = "Background delivery is not available for target window class";
const CLASS_KIND: &str = "on this event kind (";
const CLASS_OCCLUDED: &str = "background coordinate injection cannot reach this target at";
const XAML_HOTKEY: &str = "no UIA AcceleratorKey or";
const WIN_NO_DESKTOP: &str =
    "Background input refused: Windows has not assigned the background window to a desktop";
const MAC_HIDDEN: &str = "is minimized or its application is hidden";
const MAC_OFF_SPACE: &str = "is not among the process's current AXWindows";
const MAC_OCCLUDED: &str = "Background pointer press refused at screen";
const MAC_MENU_BEHIND: &str = "invoke_menu does not activate a background app";
const MAC_MENU_SEGMENT: &str = "invoke_menu: path segment";
const MAC_MENU_RETITLED: &str = "was not found under";
const MAC_CONSENT_PENDING: &str = "automation_consent_pending";
const MAC_MENU_RAISE: [&str; 3] = [
    "popup_menu_would_raise_window",
    "context_menu_would_raise_window",
    "opening its menu brings the browser window above the user's window",
];

/// Whether error `e` of background `tool` on `os` came before anything was delivered, so the foreground may run it once.
pub(crate) fn pre_send(tool: &str, os: Os, e: &str) -> bool {
    if tool == "desk_press" && os != Os::Windows {
        return false;
    }
    if SHUTTLE.iter().any(|s| e.contains(s)) {
        return true;
    }
    if e.contains(CLASS) {
        return class_only(e) || e.contains(CLASS_OCCLUDED);
    }
    e.contains(XAML_HOTKEY)
        || (os == Os::Windows && e.contains(WIN_NO_DESKTOP))
        || (os == Os::Mac
            && (e.contains(MAC_HIDDEN)
                || e.contains(MAC_OFF_SPACE)
                || e.contains(MAC_OCCLUDED)
                || (matches!(tool, "desk_click" | "desk_key" | "desk_act")
                    && MAC_MENU_RAISE.iter().any(|r| e.contains(r)))
                || (tool == "desk_key"
                    && (e.contains(MAC_MENU_BEHIND)
                        || e.contains(MAC_MENU_SEGMENT) && e.contains(MAC_MENU_RETITLED))
                    && !e.contains(MAC_MENU_OPEN)
                    && !e.contains(MAC_CONSENT_PENDING))))
}

fn class_only(e: &str) -> bool {
    e.find(CLASS_KIND)
        .map(|i| &e[i + CLASS_KIND.len()..])
        .and_then(|rest| rest.find(')').map(|j| &rest[j + 1..]))
        .is_some_and(|after| after.starts_with(". Act on the element"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFUSED: &str = "press_key: Background delivery is not available for target window class 'Chrome_WidgetWin_1' on this event kind (key_combo). Act on the element by its element_token from get_window_state if it has one. Retry this action with delivery_mode:\"foreground\" otherwise; Cua Driver will activate the target for the action and restore the previous foreground afterward.";
    const OCCLUDED: &str = "click: Background delivery is not available for target window class 'Chrome_WidgetWin_1' on this event kind (mouse_click): background coordinate injection cannot reach this target at (278,241) — it is occluded by another window (raising it would break the no-foreground contract). Escalate to delivery_mode:\"foreground\".. Act on the element by its element_token from get_window_state if it has one. Retry this action with delivery_mode:\"foreground\" otherwise; Cua Driver will activate the target for the action and restore the previous foreground afterward.";
    const RETITLED: &str = "press_key: invoke_menu: path segment 1 \"Save\" was not found under \"File\". Items there: \"New\", \"Open…\", \"Save…\"";
    const TRIED: &str = "click: Background delivery is not available for target window class 'Foo' on this event kind (mouse_click): coordinate injection failed (x). Act on the element by its element_token from get_window_state if it has one. Retry this action with delivery_mode:\"foreground\" otherwise.";

    #[test]
    fn a_macos_key_whose_menu_item_is_disabled_or_renamed_goes_to_the_foreground() {
        let disabled = "press_key: Select All is disabled. invoke_menu does not activate a background app: macOS keeps this menu item unavailable while the app is behind the user's window.";
        for refused in [disabled, RETITLED] {
            assert!(pre_send("desk_key", Os::Mac, refused));
            for (tool, os) in [
                ("desk_key", Os::Windows),
                ("desk_key", Os::Linux),
                ("desk_click", Os::Mac),
                ("desk_type", Os::Mac),
                ("desk_press", Os::Mac),
                ("desk_act", Os::Mac),
            ] {
                assert!(!pre_send(tool, os, refused), "{tool} {os:?}");
            }
        }
    }

    #[test]
    fn a_macos_key_whose_menu_may_still_be_open_is_not_retried() {
        let open = "The Edit menu this call opened may still be open: press escape on the window before other input. press_key: Select All is disabled. invoke_menu does not activate a background app: macOS keeps this menu item unavailable while the app is behind the user's window.";
        assert!(!pre_send("desk_key", Os::Mac, open));
        let renamed = format!(
            "The File menu this call opened may still be open: press escape on the window before other input. {RETITLED}"
        );
        assert!(!pre_send("desk_key", Os::Mac, &renamed));
    }

    #[test]
    fn a_macos_save_waiting_on_consent_is_not_retried_but_a_denied_one_is() {
        let save = |cause: &str| {
            format!(
                "press_key: cmd+s is the key equivalent of File > Save. Key events do not reach a background app's menus, so no keys were sent. invoke_menu: path segment 1 is disabled while the app is in the background, and saving through TextEdit's scripting interface did not complete ({cause}). Nothing was saved. invoke_menu does not activate a background app: macOS keeps this menu item unavailable while the app is behind the user's window."
            )
        };
        let pending = save(
            "automation_consent_pending: macOS may ask the user for Automation consent for TextEdit; nothing was sent, and the background route works once it is granted",
        );
        let denied = save(
            "automation_denied: macOS does not allow Shuttle to control TextEdit. The user can allow it in System Settings > Privacy & Security > Automation",
        );
        assert!(!pre_send("desk_key", Os::Mac, &pending));
        assert!(pre_send("desk_key", Os::Mac, &denied));
    }

    #[test]
    fn a_macos_click_or_key_that_would_raise_a_menu_goes_to_the_foreground() {
        let popup = "click: popup_menu_would_raise_window: Not changed: clicking on [3] AXPopUpButton \"Team\" opens its menu, and while this app is behind the user's window, macOS brings the window above theirs as the menu opens. Nothing was sent. Its current value is \"Low\".";
        let context = "click: context_menu_would_raise_window: Not changed: right-clicking on [5] AXRow opens a context menu, and while this app is behind the user's window, macOS brings the window above theirs as the menu opens. Nothing was sent.";
        let select = "click: Not opened: [7] AXPopUpButton \"Size\" is a web dropdown (<select>). In the background, opening its menu brings the browser window above the user's window, so nothing was sent. Its current value is \"M\".";
        let key = "press_key: popup_menu_would_raise_window: Not changed: pressing down on [3] AXPopUpButton \"Team\" opens its menu, and while this app is behind the user's window, macOS brings the window above theirs as the menu opens. Nothing was sent.";
        for (tool, e) in [
            ("desk_click", popup),
            ("desk_click", context),
            ("desk_act", popup),
            ("desk_act", context),
            ("desk_click", select),
            ("desk_act", select),
            ("desk_key", key),
        ] {
            assert!(pre_send(tool, Os::Mac, e), "{tool} {e}");
            assert!(!pre_send(tool, Os::Windows, e), "{tool} {e}");
            assert!(!pre_send(tool, Os::Linux, e), "{tool} {e}");
        }
        for tool in ["desk_press", "desk_type"] {
            assert!(!pre_send(tool, Os::Mac, popup), "{tool}");
        }
        let busy = "click: Not done: the user was still using the mouse or keyboard after 8.0 s, and pressing [4] AXMenuButton \"Sort\" would flash a window over theirs, so nothing was sent. This is temporary. Retry the same action; if the user is still busy, do other work first.";
        assert!(!pre_send("desk_click", Os::Mac, busy));
    }

    #[test]
    fn a_refusal_raised_before_any_input_goes_to_the_foreground() {
        for (tool, os, e) in [
            ("desk_key", Os::Windows, BACKGROUND_TARGET),
            ("desk_click", Os::Mac, BACKGROUND_NO_WINDOW),
            ("desk_act", Os::Windows, BACKGROUND_UIA),
            ("desk_type", Os::Windows, BACKGROUND_TERMINAL),
            ("desk_press", Os::Windows, BACKGROUND_NO_POINT),
            ("desk_press", Os::Windows, BACKGROUND_ELEMENT),
            ("desk_key", Os::Windows, REFUSED),
            ("desk_click", Os::Windows, REFUSED),
            ("desk_click", Os::Windows, OCCLUDED),
            (
                "desk_click",
                Os::Windows,
                "click: Background input refused: Windows has not assigned the background window to a desktop. No input was sent.",
            ),
            (
                "desk_type",
                Os::Windows,
                "type_text: Background input refused: Windows has not assigned the background window to a desktop. No input was sent.",
            ),
            (
                "desk_key",
                Os::Windows,
                "press_key: Background delivery of ctrl+s is not available on this modern XAML / UWP target (hwnd 5): no UIA AcceleratorKey or `(Ctrl+X)`-style name hint matches `ctrl+s` (scanned 40 element(s)); the action may sit behind a closed menu. Posted WM_KEYDOWN/UP is ignored by this target. Retry with delivery_mode:\"foreground\" to send the chord through SendInput, or `click` the matching element from get_window_state.",
            ),
            (
                "desk_key",
                Os::Mac,
                "press_key: window 7 is minimized or its application is hidden (or that state could not be proven)",
            ),
            (
                "desk_key",
                Os::Mac,
                "press_key: window 7 is not among the process's current AXWindows (another Space, or its AX surface is unresolved); background input is refused so a sibling window cannot receive it. Observation (capture/list_windows) remains available",
            ),
            (
                "desk_click",
                Os::Mac,
                "click: Background pointer press refused at screen (412, 300): window 81 of pid 7 is drawn over window 80 there",
            ),
        ] {
            assert!(pre_send(tool, os, e), "{tool} {e}");
        }
    }

    #[test]
    fn a_refusal_that_may_follow_delivered_input_stays_an_error() {
        for (tool, os, e) in [
            ("desk_click", Os::Windows, TRIED),
            (
                "desk_click",
                Os::Windows,
                "click: Background input refused: background window changed desktops. No input was sent.",
            ),
            ("desk_press", Os::Mac, BACKGROUND_ELEMENT),
            ("desk_press", Os::Windows, crate::desk::BACKGROUND_TWINS),
            ("desk_act", Os::Mac, crate::desk::BACKGROUND_TWINS),
            (
                "desk_click",
                Os::Windows,
                "click: UIA pixel click timeout for pid 4. No fallback input was sent.",
            ),
            (
                "desk_key",
                Os::Windows,
                "press_key: window 7 is minimized or its application is hidden",
            ),
            (
                "desk_key",
                Os::Mac,
                "press_key: window 7 cannot receive input: the screen is locked",
            ),
            (
                "desk_key",
                Os::Windows,
                "press_key: earlier_call_failed: ctrl+b on hwnd 5: matched AcceleratorKey `Ctrl+B`, but Invoke / Toggle failed: TogglePattern.Toggle: 0x80004005, and an Invoke or Toggle may already have reached the target. No key messages were sent. The effect is unknown; inspect the target state before another action.",
            ),
            (
                "desk_key",
                Os::Windows,
                "press_key: earlier_call_failed: ctrl+b on hwnd 5: the UI Automation accelerator scan did not finish within 4 s; a UIA provider in the target app is likely unresponsive, and an Invoke or Toggle may already have reached the target. No key messages were sent. The effect is unknown; inspect the target state before another action.",
            ),
        ] {
            assert!(!pre_send(tool, os, e), "{tool} {e}");
        }
    }
}
