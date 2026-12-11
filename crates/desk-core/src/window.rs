//! Window choice by title: exact, then ignoring case and outer spaces, then contained, then for a read the window of the app a stale title names; input takes one window of its own title or none.

/// How many title tiers [`title_matches`] has.
pub const TITLE_TIERS: usize = 3;
pub const BY_TITLE: &str = "pass a longer title that only one window matches or the pid of its process, or give the window a title of its own";
pub const BY_ID: &str = "pass the window's id from desk windows";

const TITLE_SEPARATORS: [&str; 2] = [" - ", " — "];

/// A top-level window as the desk matches it.
pub trait Window {
    fn title(&self) -> &str;
    fn active(&self) -> bool;
    fn pid(&self) -> Option<u32>;
    /// Whether the window is a frame a caller may pick at all.
    fn listed(&self) -> bool {
        true
    }
    /// Whether the window may stand for the focused one: a plain window needs a title.
    fn focusable(&self) -> bool;
    /// Whether the window shows on a display; a backend that cannot tell says it does.
    fn shown(&self) -> bool {
        true
    }
}

/// The window named `want` (by [`title_matches`] tiers), else the focused one, or with `pid` that process's window, focused or not; among equals the active one, else the newest shown one, else the newest.
pub fn pick<W: Window>(
    mut windows: Vec<W>,
    want: Option<&str>,
    pid: Option<u32>,
) -> Result<W, String> {
    windows.retain(|w| w.listed() && pid.is_none_or(|p| w.pid() == Some(p)));
    let i = match want {
        None => best(&windows, |w| w.focusable() && (pid.is_some() || w.active()))
            .ok_or_else(|| "no focused window".to_owned())?,
        Some(want) => match (0..TITLE_TIERS)
            .find_map(|tier| best(&windows, |w| title_matches(tier, w.title(), want)))
        {
            Some(i) => i,
            None => app_window(&windows, want)?,
        },
    };
    Ok(windows.swap_remove(i))
}

pub fn pick_input<W: Window>(
    windows: Vec<W>,
    want: &str,
    pid: Option<u32>,
    way_out: &str,
) -> Result<W, String> {
    let rivals = rivals(&windows, want, pid);
    let w = pick(windows, Some(want), pid)?;
    input_to(&w, want, rivals, way_out)?;
    Ok(w)
}

pub fn pick_id<W: Window>(
    windows: Vec<W>,
    id: &str,
    want: &str,
    pid: Option<u32>,
    id_of: impl Fn(&W) -> &str,
) -> Result<W, String> {
    let w = windows
        .into_iter()
        .find(|w| w.listed() && id_of(w) == id)
        .ok_or_else(|| {
            let of = pid.map(|p| format!(" of pid {p}")).unwrap_or_default();
            format!("no window id {id:?}{of} in the window list, so nothing was sent")
        })?;
    if let Some(p) = pid.filter(|&p| w.pid() != Some(p)) {
        return Err(format!(
            "window id {id:?} belongs to pid {}, not {p}, so nothing was sent",
            w.pid()
                .map_or_else(|| "unknown".to_owned(), |p| p.to_string())
        ));
    }
    if !(0..TITLE_TIERS).any(|tier| title_matches(tier, w.title(), want)) {
        return Err(format!(
            "window id {id:?} is titled {:?}, not {want:?}, so nothing was sent",
            w.title()
        ));
    }
    Ok(w)
}

pub fn input_to<W: Window>(w: &W, want: &str, rivals: usize, way_out: &str) -> Result<(), String> {
    if !(0..TITLE_TIERS).any(|tier| title_matches(tier, w.title(), want)) {
        let shown = if w.active() { "in front" } else { "open" };
        return Err(format!(
            "no window titled {want:?}, so nothing was sent; {:?} of the same app is {shown}: name it to send there",
            w.title()
        ));
    }
    if rivals > 1 {
        return Err(format!(
            "{rivals} windows match the title {want:?}, so nothing was sent: {way_out}"
        ));
    }
    Ok(())
}

/// How many of `windows` [`pick`] weighs as equals for `want`: those at the first tier any matches, else those its app part names.
pub fn rivals<'a, W: Window + 'a>(
    windows: impl IntoIterator<Item = &'a W>,
    want: &str,
    pid: Option<u32>,
) -> usize {
    let windows: Vec<&W> = windows
        .into_iter()
        .filter(|w| w.listed() && pid.is_none_or(|p| w.pid() == Some(p)))
        .collect();
    (0..TITLE_TIERS)
        .map(|tier| {
            windows
                .iter()
                .filter(|w| title_matches(tier, w.title(), want))
                .count()
        })
        .find(|&n| n > 0)
        .unwrap_or_else(|| windows.iter().filter(|w| of_app(w.title(), want)).count())
}

/// Whether `title` matches `want` at `tier`: 0 equal, 1 equal ignoring case and outer spaces, 2 containing it ignoring case; an empty `want` names only an untitled window.
pub fn title_matches(tier: usize, title: &str, want: &str) -> bool {
    match tier {
        0 => title == want,
        1 => title.trim().to_lowercase() == want.trim().to_lowercase(),
        _ => match want.trim().to_lowercase() {
            part if part.is_empty() => title.trim().is_empty(),
            part => title.to_lowercase().contains(&part),
        },
    }
}

/// The only, else the active, window titled with the app part of `want` (` - Thunar` of `inbox - Thunar`); else an error naming them.
fn app_window<W: Window>(windows: &[W], want: &str) -> Result<usize, String> {
    let hits: Vec<usize> = (0..windows.len())
        .filter(|&i| of_app(windows[i].title(), want))
        .collect();
    let active: Vec<usize> = hits
        .iter()
        .copied()
        .filter(|&i| windows[i].active())
        .collect();
    match (hits.as_slice(), active.as_slice()) {
        ([one], _) | (_, [one]) => Ok(*one),
        ([], _) => {
            let titles: Vec<&str> = windows.iter().map(Window::title).collect();
            Err(format!("no window {want:?}; windows: {titles:?}"))
        }
        _ => {
            let titles: Vec<&str> = hits.iter().map(|&i| windows[i].title()).collect();
            Err(format!(
                "no window {want:?}; windows of its app: {titles:?}"
            ))
        }
    }
}

fn of_app(title: &str, want: &str) -> bool {
    let lower = want.trim().to_lowercase();
    TITLE_SEPARATORS
        .iter()
        .filter_map(|s| lower.rfind(s))
        .max()
        .is_some_and(|i| title.trim_end().to_lowercase().ends_with(&lower[i..]))
}

fn best<W: Window>(windows: &[W], keep: impl Fn(&W) -> bool) -> Option<usize> {
    let newest = |also: fn(&W) -> bool| {
        (0..windows.len())
            .rev()
            .find(|&i| keep(&windows[i]) && also(&windows[i]))
    };
    newest(W::active)
        .or_else(|| newest(W::shown))
        .or_else(|| newest(|_| true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn among_equal_titles_none_active_the_newest_shown_window_wins_and_a_lone_hidden_one_still_counts()
     {
        let title = |windows: Vec<W>, want| {
            pick(windows, Some(want), None).map(|w| (w.title, w.pid, w.shown))
        };
        let wechat = "\u{5fae}\u{4fe1}";
        let twin = vec![w(wechat, false, 9), hidden(wechat, 9)];
        assert_eq!(title(twin, wechat).unwrap(), (wechat, 9, true));
        let lone = vec![w("Untitled - Notepad", false, 4), hidden("Doc", 5)];
        assert_eq!(title(lone, "Doc").unwrap(), ("Doc", 5, false));
        let both = vec![w("Report", false, 1), w("Report", false, 2)];
        assert_eq!(title(both, "Report").unwrap(), ("Report", 2, true));
        let mut active = vec![hidden("Report", 1), w("Report", false, 2)];
        active[0].active = true;
        assert_eq!(title(active, "Report").unwrap(), ("Report", 1, false));
    }

    #[test]
    fn a_window_is_picked_by_exact_then_trimmed_then_contained_title() {
        let mut panel = w("xfce4-panel", true, 3);
        panel.listed = false;
        let windows = vec![
            w("Untitled 1 - Mousepad", false, 7),
            w("Mousepad Preferences", true, 7),
            w("Settings", false, 9),
            panel,
            w("", true, 4),
        ];
        let title = |want: Option<&str>, pid| pick(windows.clone(), want, pid).map(|w| w.title);
        assert_eq!(title(None, None).unwrap(), "Mousepad Preferences");
        assert_eq!(title(Some("settings"), None).unwrap(), "Settings");
        assert_eq!(
            title(Some("Mousepad"), None).unwrap(),
            "Mousepad Preferences"
        );
        assert_eq!(
            title(Some("Mousepad"), Some(7)).unwrap(),
            "Mousepad Preferences"
        );
        assert!(title(Some("Mousepad"), Some(9)).is_err());
        assert!(title(Some("xfce4-panel"), None).is_err());
    }

    #[test]
    fn a_pid_alone_picks_its_window_while_another_app_has_the_focus() {
        let windows = vec![
            w("Settings", false, 9),
            hidden("Untitled 1 - Mousepad", 7),
            w("Mousepad Preferences", false, 7),
            w("Terminal", true, 4),
            w("", false, 5),
        ];
        let title = |pid| pick(windows.clone(), None, pid).map(|w| w.title);
        assert_eq!(title(Some(7)).unwrap(), "Mousepad Preferences");
        assert_eq!(title(Some(9)).unwrap(), "Settings");
        assert_eq!(title(Some(4)).unwrap(), "Terminal");
        assert_eq!(title(None).unwrap(), "Terminal");
        assert!(title(Some(5)).is_err());
    }

    #[test]
    fn a_stale_title_takes_its_app_window_only_when_that_is_unambiguous() {
        let one = vec![
            w("images - Thunar", false, 4),
            w("notes.txt - Mousepad", true, 7),
        ];
        assert_eq!(
            pick(one, Some("inbox - Thunar"), None).unwrap().title,
            "images - Thunar"
        );
        let active = vec![w("images — Writer", false, 4), w("docs — Writer", true, 5)];
        assert_eq!(
            pick(active, Some("inbox — Writer"), None).unwrap().title,
            "docs — Writer"
        );
        let none_active = vec![
            w("images - Thunar", false, 4),
            w("docs - Thunar", false, 5),
            w("notes.txt - Mousepad", true, 7),
        ];
        assert_eq!(
            pick(none_active, Some("inbox - Thunar"), None).unwrap_err(),
            "no window \"inbox - Thunar\"; windows of its app: [\"images - Thunar\", \"docs - Thunar\"]"
        );
        assert_eq!(
            app_window(&[w("a", false, 1)], "report - Writer").unwrap_err(),
            "no window \"report - Writer\"; windows: [\"a\"]"
        );
    }

    #[test]
    fn input_takes_a_window_only_by_its_own_title_and_only_the_one_that_matches() {
        let windows = || {
            vec![
                w("images - Thunar", true, 4),
                w("Report", false, 5),
                w("Report", false, 6),
                w("notes.txt - Mousepad", false, 7),
            ]
        };
        let title =
            |want, pid| pick_input(windows(), want, pid, BY_TITLE).map(|w| (w.title, w.pid));
        assert_eq!(title("images", None).unwrap(), ("images - Thunar", 4));
        assert_eq!(title("Report", Some(6)).unwrap(), ("Report", 6));
        assert_eq!(
            pick(windows(), Some("inbox - Thunar"), None).unwrap().title,
            "images - Thunar"
        );
        assert_eq!(
            title("inbox - Thunar", None).unwrap_err(),
            "no window titled \"inbox - Thunar\", so nothing was sent; \"images - Thunar\" of the same app is in front: name it to send there"
        );
        assert!(
            title("todo.txt - Mousepad", None)
                .unwrap_err()
                .contains("\"notes.txt - Mousepad\" of the same app is open:")
        );
        assert!(
            title("report", None)
                .unwrap_err()
                .starts_with("2 windows match the title \"report\", so nothing was sent")
        );
        assert!(
            title("letter - Writer", None)
                .unwrap_err()
                .starts_with("no window \"letter - Writer\"; windows:")
        );
    }

    #[test]
    fn input_by_id_takes_that_window_only_with_its_pid_and_title() {
        let windows = || vec![w("Untitled", true, 4), w("Untitled", false, 4)];
        let by_id = |id, want, pid| pick_id(windows(), id, want, pid, |w: &W| w.title);
        assert_eq!(by_id("Untitled", "untitled", Some(4)).unwrap().pid, 4);
        assert_eq!(
            by_id("Draft", "Untitled", None).unwrap_err(),
            "no window id \"Draft\" in the window list, so nothing was sent"
        );
        assert_eq!(
            by_id("Untitled", "Untitled", Some(9)).unwrap_err(),
            "window id \"Untitled\" belongs to pid 4, not 9, so nothing was sent"
        );
        assert_eq!(
            by_id("Untitled", "Report", None).unwrap_err(),
            "window id \"Untitled\" is titled \"Untitled\", not \"Report\", so nothing was sent"
        );
    }

    #[derive(Clone, Debug)]
    struct W {
        title: &'static str,
        active: bool,
        pid: u32,
        listed: bool,
        shown: bool,
    }

    impl Window for W {
        fn title(&self) -> &str {
            self.title
        }
        fn active(&self) -> bool {
            self.active
        }
        fn pid(&self) -> Option<u32> {
            Some(self.pid)
        }
        fn listed(&self) -> bool {
            self.listed
        }
        fn focusable(&self) -> bool {
            !self.title.is_empty()
        }
        fn shown(&self) -> bool {
            self.shown
        }
    }

    fn w(title: &'static str, active: bool, pid: u32) -> W {
        W {
            title,
            active,
            pid,
            listed: true,
            shown: true,
        }
    }

    fn hidden(title: &'static str, pid: u32) -> W {
        W {
            shown: false,
            ..w(title, false, pid)
        }
    }
}
