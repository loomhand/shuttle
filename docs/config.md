# Configuration

The daemon reads this file when it starts. After an edit, quit it (`pkill -f 'shuttle serve'`; Windows: end `shuttle.exe` in Task Manager) and the next tool call other than `status` starts it with the new settings.

shuttle reads one TOML file:

| OS | Path |
|---|---|
| macOS, Linux | `$XDG_CONFIG_HOME/loomhand/shuttle/config.toml`, else `~/.config/loomhand/shuttle/config.toml` |
| Windows | `%APPDATA%\loomhand\shuttle\config.toml` |

## Models (bring your own key)

shuttle calls models through one OpenAI-compatible endpoint with one key. The default is [OpenRouter](https://openrouter.ai), so the quickstart is:

1. Create a key at <https://openrouter.ai/settings/keys>.
2. `export OPENROUTER_API_KEY=sk-or-...` in the environment the daemon starts from (on macOS, see [Keys](#keys)).
3. Done: no configuration file is needed. Any OpenRouter key reaches every default model; the `decide` model, `typesafe/jev-1.14`, answers on OpenRouter's Decisions API, so its public model list shows it under `?output_modalities=decisions` and not in the default chat list.

The desk runtime calls models in four roles, each a model name on that endpoint:

| Role | Default model | What it does | Used by |
|---|---|---|---|
| `decide` | `typesafe/jev-1.14` | Picks one element from candidates, or answers a yes/no question, with probabilities, over text | `gui_plan` window checks, `expect` steps, `find`, and the text pick when the screenshot pick fails; `desk.decide` in scripts |
| `verify` | the `decide` model | Answers the same over a screenshot; the runtime's `desk.look` caps the call at 5 s | `gui_plan` when a step's target matches no single element (none, or more than one), and its check after a grounded click; `desk.look` in scripts |
| `ground` | `qwen/qwen3-vl-235b-a22b-instruct` | Returns the point of a described element in a screenshot, as `point_2d` from 0 to 1000 | `gui_plan` when the accessibility tree has no match, for a point where the accessibility tree has an element (an app with no tree, such as desktop Chrome without accessibility on Linux, goes to `computer_act`), not a window or document root (a click a recording made on one may land there, [wire.md](wire.md#recorded-steps)), and inside the plan window or a window it owns, judged by the element's ancestors when they name a window and by its process when they name none (a UWP app shows its content from another process than its frame's); and not under another window, which `desk.at` reports as `covered` on Linux and macOS (on Windows the hit test is already the top window's); `desk.ground` |
| `ask` | `anthropic/claude-sonnet-5` | Answers a free-form question about screenshots | `gui_plan` `expect` steps the text check does not confirm, and toggle states the accessibility tree does not report; `desk.ask` |

The screenshot a `gui_plan` step shows these models is the screen shot of 0.1.60 for a window wholly on the main display, and on Windows, Linux and Android. For a macOS plan window that does not lie wholly on the main display, such as one on an agent's hidden screen, it is the window's own shot (`desk shot` with `window`): for an `expect` step, a pick among same-named elements, a recorded crop, grounding and its checks, and a toggle state, with the window's bounds mapping the shot's pixels to desk coordinates; a point found that way is clicked only when the window list, read again, still places the window where its shot was taken, else the step grounds once more on a new shot and stops when the window moved again, and stops at once when the list repeats the window as `stale` because its app did not answer in time, and a grounded point whose hit check fails, as when the window moved so far that the point lies outside it, gets the same read before the step reports no match; on macOS, Windows and Linux a point found in a screen shot is checked the same way when the window list gives the window's bounds (a GTK 4 window on Linux gives its X window's, and none when another window of its process has its title, when two of its X clients share the title, or when its X client gives another process), on macOS a sheet by the window it hangs on. A sheet, whose shot its window's does not hold, and a window that shares its title with another window of its process take the screen shot instead. On macOS an `expect` whose plan window or sheet closed during its tree check stops with `"<title>" closed before the condition was checked: <condition>` (`the sheet listed as "<title>" closed …` for a sheet, which the list names by its own title or, untitled, by its window's) before any shot. The step stops so even when the closing may itself be the answer, as for "the dialog is gone": read the window list or run the `expect` again. An `expect` on a window off the main display shoots it alone only while it holds the focus with no untitled window of its app over it, and otherwise stops as unverifiable (`the condition cannot be checked: the screen shot of the main display cannot show every window the check needs: <condition>`) before any screenshot or vision-model call; a plan window that extends past a screen edge, or a sheet of one, counts as off the main display, and so does one whose bounds the list does not give, as just after a Space switch. A popup of a window off the main display that lies outside the window's rect is not in the window shot.

Every field is optional; this file spells out the defaults:

```toml
base_url = "https://openrouter.ai/api/v1"                 # POST {base_url}/chat/completions
decisions_url = "https://openrouter.ai/api/alpha/decisions"
api_key_env = "OPENROUTER_API_KEY"
timeout_ms = 60000
decide_api = "decisions"                                 # decisions | chat
# decide_build = "typesafe/jev-1.14-########"           # only these builds may answer decide and verify

[models]
decide = "typesafe/jev-1.14"
# verify = "..."                                         # defaults to decide
ground = "qwen/qwen3-vl-235b-a22b-instruct"
ask = "anthropic/claude-sonnet-5"
```

- shuttle makes two calls, both non-streaming: `POST {base_url}/chat/completions` for `ask`, `ground`, `decide` and `verify` with `decide_api = "chat"`, and `POST {decisions_url}` with `{model, state, questions}` for `decide` and `verify` with `decide_api = "decisions"`. Chat bodies carry `max_tokens` (100 for `ground`, 400 for `ask`, 800 for `decide` over chat), which OpenRouter accepts for every model.
- **A local server** (vLLM, llama.cpp, Ollama's OpenAI API): set `base_url` to its `/v1` root, `decide_api = "chat"` and the model names it serves. A server without a key needs none: with no key shuttle sends no `Authorization` header.
- **Your own gateway**: set `base_url` to its OpenAI-compatible root and `decisions_url` to its decisions route, such as `base_url = "https://gw.example/v1"` and `decisions_url = "https://gw.example/v1/decisions"`.
- `decide_build` pins the builds a `decide` or `verify` answer may come from: `#` stands for one digit and every other character for itself, so `typesafe/jev-1.14-########` takes any dated jev-1.14 build and refuses an alias or another version. The build is the `model` the endpoint names in its reply; once `decide_build` is set, an answer that names no build, or another, fails the call with that build in the error. Unset, any build answers; an empty value fails the file.
- `timeout_ms` bounds each call; the runtime's `desk.look`, the screenshot judgment of `gui_plan` and scripts, caps it at 5 s, and a `model_decide` call that passes no `timeout_ms` gets this one. One call is one request: shuttle does not retry it.

### `decide` without a decisions endpoint

`gui_plan` was tuned against a decisions endpoint, which returns calibrated probabilities per answer. With `decide_api = "chat"`, shuttle asks the chat model for the same answers as JSON and reads the probabilities it writes. Those numbers are self-reported, not calibrated, and the plan executor's thresholds (a 0.7 bar for a pick, 0.5 for a `set` field, a 0.6 runner-up margin, 0.9 for the 640x400 crop check of a grounded click, 0.65 for its zoomed crop, 0.95 for its full-screen check) were set on calibrated ones. Expect more escalations and more wrong picks than with a decisions endpoint.

## Keys

- The key comes from `api_key` in the file when set, else from the variable `api_key_env` names. Prefer the variable: the file then holds no secret.
- On macOS the daemon starts from `Shuttle.app` through LaunchServices and does not see your shell's environment: there, set the variable with `launchctl setenv OPENROUTER_API_KEY ...` (until logout) or put `api_key` in the file.
- On macOS and Linux, a file that holds an `api_key` must be readable by its owner only (mode 0600); shuttle refuses it otherwise, as ssh refuses a readable private key. On Windows, `%APPDATA%` is per user; shuttle does not check its ACL.
- Keys stay in the daemon: scripts call models through it over the desk wire, run without `OPENROUTER_API_KEY`, the configured `api_key_env` and `SHUTTLE_MCP_TOKEN` in their environment, as plugins and services do, and errors and logs print a key as `***`. That keeps a key out of what a script prints and passes on, not out of its reach: a script runs with your user's rights, so it can read the key in this file, in the daemon's environment (`/proc/<pid>/environ` on Linux, `ps -E` on macOS) or with `launchctl getenv`.

## Saved flows

`gui_plan` saves passing plans as flows in a `flows` directory next to `config.toml`, as one JSON file per flow, an `INDEX`, a run log `.runs.jsonl` (one line per plan that runs, with its steps' times, and for a plan that stopped, `escalate` with the step and its reason, the reason left out for a password step), `.pending.json` (the steps of the last plans of each MCP session, which a later `save` of that session stores) and a git history of the changes when git is installed (on macOS, when the Command Line Tools are: the flow history never runs the `git` stub that would open their installer; git that a `script_run` script runs is that script's own call). A save rebuilds `INDEX` from every flow file and runs `git add` and `git commit`, each bounded at 5 s, before the plan answers, so a plan that saves waits for them, and a plan that passes again saves and commits again. A save turns each typed or set text into a `{{param}}`, named as a param that holds the same value, else after its field or `text`, and every copy of a param's value longer than two characters in a step's `wait`, `expect`, `verify`, `window`, `after`, `url` and `web.url`, outside the placeholders already there and not part of a longer word or number, into the same placeholder, or, where a path's whole value is not there, its file name into `{{name:base}}`, longer values first; a typed `{{name}}` or `{{name:base}}` stays as it is. Flows hold the values plans typed, so the directory is readable by its owner only (0700) and its files are created 0600. A value a step types or sets into a password field (a step with `secret: true` or `focus.secure`, a `set` whose field has the `protected` state, or a `type` that the desk reply, the step's own read, or under background input a click, press or `set` on that field in an earlier step of the same plan, with only `wait`, `expect`, `verify` or skipped `if_shown` steps between, shows to be one) stays out of the flow, `.pending.json` and `.runs.jsonl`, so a replay passes it in `params`. Some types are not seen: in the foreground on macOS and Windows, a single line with no dialog and a text with an inner line break and no trailing one; under Windows background input, a field reached another way: by a key, by a press in an earlier `gui_plan` call or through the `desk` tool, or by a click at a point with no element. Mark such a step `secret: true`.

When a replayed flow stops at a step, the next plan of that session run from the window it left within 10 minutes continues it, as a plan continues the last plan of its session that stopped. When that plan passes, the flow is saved again as its steps before the one that stopped followed by the plan's steps: a plan of the fix and the flow's steps from the failing one on repairs the flow, and its next replay runs the fix.

## Safety

```toml
[safety]
apps = []                             # app allowlist; empty allows every app
kill_hotkey = "ctrl+alt+cmd+escape"   # ctrl+alt+shift+escape off macOS; "off" registers none
indicator = true                      # menu-bar item; tray icon on Windows
confirm = "off"                       # "coordinate" or "every" asks first

[tools]
script_run = true                     # false turns script_run off, and the plugin tools with it; services stay
# plugins = "/etc/shuttle/tools.d"    # plugin and service directory, relative to this file's; default tools.d

[driver]
overlay = true                        # false: no agent cursor; no effect on macOS
```

The safety controls live in this file, so while it fails to load every tool call except `status` and `usage` answers with its error, desk calls included; only `shuttle stop` and `resume` still work. `kill_hotkey` takes modifiers (`ctrl`, `alt`, `shift`, `cmd`, which is the Windows key on Windows) and one key (a letter, a digit, `f1`–`f12`, `escape`, `space`, `return` or `tab`), or is `off` for no global hotkey; on macOS and Windows a value that does not parse fails the file like any other error. [safety.md](safety.md) describes each control. They are guard rails for the `desk`, `screenshot` and `gui_plan` tools that hold only with `script_run = false` and no service plugin installed: a `script_run` script and a service plugin are your own user's code and can change or bypass them, as [safety.md](safety.md#what-these-controls-are) explains.

The MCP server reads the plugin directory and `script_run` when the agent starts it: after adding, changing or removing a plugin, or turning `script_run` on or off, restart the MCP client (the agent) for its tool list to follow. The daemon reads them when it starts, and refuses a plugin call while `script_run` is off whatever the list shows. The same directory holds [service plugins](wire.md#service-plugins), long-lived programs the daemon starts with itself whatever `script_run` is; after adding, changing or removing one, restart the daemon, and the agent for its tool list.

`[driver] overlay = false` starts the bundled cua-driver with `--no-overlay`, for a desktop nobody watches, such as a cloud box. It has no effect on macOS, since the driver's front-window tracking needs its overlay, and the daemon says so in its log.

## Desk input

```toml
[desk]
input = "foreground"                  # or "background", "auto"
# locked_input = true                 # macOS: background typing and single keys go through a locked screen
```

`input` says how desk input reaches an app:
- `foreground`, the default, works as a person does: a click brings its window to the front, and keys and typed text go to the focused window. Foreground keys and typed text that name a window on macOS or Windows, or a pid or an app on any OS (with or without a window title), first bring that window to the front, and refuse if they cannot, naming the window that stayed in front.
- `background` sends input to the window a call names (`window`, `pid` or `app`, required for keys, typing, scrolls and drags) without moving the pointer or focus, and never falls back to the foreground; the computer actions refuse, and `gui_plan` refuses on Linux. [safety.md](safety.md#background-input) lists what it cannot do, and [wire.md](wire.md#desk-calls) how each call behaves.
- `auto` sends input as `background` does, and runs an action in the foreground, its window brought to the front, when the call asks with `delivery_mode = "foreground"` or when background input refused it before anything was sent; the result of such a rerun says `"input": "foreground"`. On Linux and with `[android]`, `auto` is `foreground`. [safety.md](safety.md#background-input) lists the refusals that take the foreground.

`locked_input = true`, off by default, lets background `type` and a single-key `key` on macOS reach their window while the screen is locked; without it the driver refuses them there, as it refuses every other action. The lock hides every window from accessibility, so:
- place the keyboard focus before you lock: the keys go to the app's key window as it was then, and shuttle can neither read nor move the focus;
- it never reaches the lock screen itself: shuttle cannot click, focus or type into the macOS password field, and a refused action says so; unlock over Screen Sharing or at the machine;
- only typing and single keys work: key combinations, clicks, presses, menus and every other action still refuse, and `gui_plan` cannot read the window;
- the result is unverified: confirm it in a screenshot of the window;
- a window screenshot works only while the display is on. The bundled driver keeps the display on for 10 minutes after each call, so an agent that keeps working keeps it on; after a longer pause the display turns off within about 30 seconds, and window screenshots fail until the Mac is woken.

It needs the cua-driver bundled with this shuttle; an older driver refuses before anything is sent.

With an [`[android]`](#android-over-adb) section, `background` fails to load: input on a device always reaches its screen.

[safety.md](safety.md#background-input) lists what background input cannot do.

## Daemon endpoint

```toml
[daemon]
socket_group = "agents"
```

`socket_group`, a group name or number, opens the daemon's unix socket to the members of that group (on Windows, see the end of this section): the daemon gives the socket to the group with mode 0660 when it starts. Unset, the socket stays with its user (mode 0600). The daemon's user must be a member of the group. The endpoint must be an absolute path with no link anywhere on it. Its directory must belong to the daemon's user and be writable by no one else, and every directory above it must belong to root or the daemon's user and be writable by no one else unless it carries the sticky bit (as `/tmp` does); otherwise the daemon refuses to start and names the directory, its owner and its mode, since a member who could write or rename there could swap the socket. A layout such as `/run` (root, 0755) above `/run/agents` (your user, group `agents`, 2750) passes. The group needs search permission on that directory and those above it, never write; for example a directory of mode 0750, owner your user, group the shared group, named by `SHUTTLE_SOCKET` when the default cache directory sits in a private home. The daemon binds the socket under a temporary name, sets its group and mode there, starts listening only then, and renames it into place, so no connection reaches it before its final mode. The endpoint must fit a unix socket path with two bytes to spare for the temporary `.n` name: at most 105 bytes on Linux and 101 on macOS, since the system's 108- and 104-byte limits count the terminating NUL. A longer endpoint fails at start with that limit named. The lock file beside the socket stays 0600. On Windows the daemon's named pipe admits SYSTEM and its own user only, local clients only; `socket_group` there names one more account, an account name such as `NT SERVICE\agent` or `HOST\agents`, or a SID string such as `S-1-5-32-545`, which may then read and write the pipe but not create instances of it. An account that does not resolve fails the daemon at start with that name. The pipe name carries the daemon user's SID (`\\.\pipe\loomhand-shuttle-desk-<SID>`), so a member sets `SHUTTLE_SOCKET` to that name, and its client refuses a pipe that belongs to another user than that SID; it takes one that belongs to Administrators, as the pipe of a daemon run elevated does, only when that SID is the client's own user's. [safety.md](safety.md#a-shared-endpoint) says what the group can then do.

## Android over adb

```toml
[android]
adb = "adb"                                       # the adb program; default adb on PATH
serial = "127.0.0.1:5555"                         # the device; unset takes adb's own choice, such as ANDROID_SERIAL
# ui_jar = "/path/to/shuttle-ui.jar"              # the UI server, built from android/ui; unset takes android/shuttle-ui.jar beside the program
scrcpy_jar = "/usr/local/share/scrcpy/scrcpy-server.jar"   # required
su = "/usr/local/share/scrcpy/su1000"             # runs the paste server as the system uid; needs adb root; unset runs it as adb's shell uid
```

With an `[android]` section the daemon's desk is that device instead of this desktop. The desk verbs `windows`, `wait`, `snapshot`, `find`, `read`, `press`, `act`, `at`, `key`, `type`, `click`, `focus`, `close`, `launch`, `screen` and `shot` answer from the device's UiAutomation tree and screenshot (`screencap` when the UI server cannot give one), taps and single keys injected by the UI server, `adb shell input` for the rest, and a scrcpy clipboard paste, after which the device clipboard is emptied, also when the call is cancelled or stopped while it types; `scroll`, `drag`, `still`, `unanswered`, `web`, `title_at` and `computer_scale` answer `unknown desk tool` on a device. `key`, `type` and `click` take a `window` or `pid` only when it names the front window, since input on a device reaches only that window, and `click` refuses a `button` other than `left` and any `modifiers`. `close` refuses a window that is not in front, since back closes only the front window; with the soft keyboard up it first sends a back that hides it, waiting up to 1 s for the keyboard to go, then the closing back, and reads the window list every 100 ms for 1 s after it: it answers ok once the window has left the list while another app's window, or a full-screen window of its own app, is in front, and otherwise ok with `unverified`, as the `focus`, `close` row of [wire.md](wire.md#desk-calls) says. A `click` with a `count` above one, and a `computer_act` double tap, tap through the UI server 100 ms apart, inside Android's double-tap window, and fail before any tap when the UI server cannot inject touches, since `adb shell input` taps too slowly for one gesture. `press` on an element that is off the screen asks the element to scroll itself into view, and swipes its list when the element does not move. `press` needs a window in front but not the element's own: it taps the middle of the part of the element that no bar, keyboard or window above covers, so when an inset dialog of another package is in front, a press on the window behind it outside the dialog's bounds is sent, and the device decides whether the dialog takes the touch. A window's `pid` is a stand-in that names no process: an FNV-1a hash of its package from 4,194,304 to 8,388,607, above Linux's pid range, the same for every window of the package and across daemon restarts; its `title` is `<title> - <package>`, or the package alone for a window with no title of its own; every node of a device tree carries `showing`, on the screen or not. The daemon then starts no cua-driver, no indicator and no stop hotkey, since none of them reaches a phone. The device's screen tools `computer_state`, `computer_act`, `computer_end` and `look` answer any desk-wire caller, such as `shuttle desk computer_state` or a script; the MCP `desk` tool leaves them out. From `shuttle desk`, state, act and look write their screenshot to a `shuttle-*.png` file in the temporary directory, whose path follows the answer, and `computer_end` forgets a session's element indexes, the default session's when it names none. An action that reached the device is reported even when the screenshot after it fails, and a type that fails after some of its lines says how many went in, so neither is sent again. The natural screen size is what `wm size` reports, read once when the daemon first needs it: after a `wm size` override, restart the daemon. A device on its side has that size turned, which the window list shows: `desk screen`, element points, list swipes and a `computer_act` scroll follow the rotation, an element index from a `computer_state` before a turn is refused, and `desk shot` and the screenshots give the size of the capture. On a stock phone, which has no adb root, leave `su` out and point `scrcpy_jar` at the upstream `scrcpy-server-v4.1` release: its server sets the clipboard as the shell uid, where a server built for the system uid is refused. The linux release archives carry the UI server as `android/shuttle-ui.jar` beside the program, which `install.sh` puts at `~/.local/lib/loomhand/shuttle/android/shuttle-ui.jar`, or `$SHUTTLE_PREFIX/lib/loomhand/shuttle/android/shuttle-ui.jar` with a custom prefix. Without `ui_jar` the daemon takes that jar, and does not start when there is none; a set `ui_jar` wins. Only the Linux archives carry the jar, so a macOS or Windows host sets `ui_jar` to the one in the Linux archive of the same release. The app allowlist does not apply to a device yet: a configuration with `[android]` and a nonempty `[safety] apps` fails to load, since the daemon would neither limit the calls to those apps nor mask the others in screenshots.
