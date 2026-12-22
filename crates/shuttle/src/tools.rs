//! The MCP tools: their schemas, and their answers, the desk tools through the daemon.

use desk_core::wire::{Call, Output};
use serde_json::{Value, json};

use crate::plugins::Plugins;
use crate::{NAME, VERSION, proxy};

/// The built-in MCP tools, whose names no plugin may take.
pub const NAMES: [&str; 9] = [
    "gui_plan",
    "script_run",
    "desk",
    "screenshot",
    "status",
    "usage",
    "record_start",
    "record_note",
    "record_stop",
];

pub const DESK_VERBS: [&str; 21] = [
    "windows",
    "unanswered",
    "wait",
    "snapshot",
    "find",
    "read",
    "press",
    "act",
    "at",
    "key",
    "type",
    "click",
    "scroll",
    "drag",
    "still",
    "focus",
    "close",
    "launch",
    "shot",
    "screen",
    "web",
];

/// The result of `tools/list`: the built-in tools, the script plugins with `script_run`'s arguments, then the service tools the MCP server lists, with their own.
pub fn list(plugins: &Plugins) -> Value {
    let mut listed = builtins();
    let script = listed["tools"][1]["inputSchema"].clone();
    if let Some(tools) = listed["tools"].as_array_mut() {
        if plugins.script_run_off {
            tools.remove(1);
        }
        tools.extend(plugins.runs.iter().map(|p| {
            let mut tool = json!({"name": p.name, "description": p.description});
            tool["inputSchema"] = script.clone();
            tool
        }));
        tools.extend(
            plugins
                .services
                .iter()
                .flat_map(|s| &s.tools)
                .filter(|t| t.mcp)
                .map(|t| json!({"name": t.name, "description": t.description, "inputSchema": t.input_schema})),
        );
    }
    listed
}

/// Answers a `tools/call` of `name` with `args` for caller `agent`: an MCP tool result, or `None` for a tool that is neither built in nor one of `plugins`.
pub async fn call(
    name: &str,
    args: Value,
    agent: &str,
    endpoint: &str,
    plugins: &Plugins,
) -> Option<Value> {
    if name == "status" {
        return Some(result(status().to_string(), false));
    }
    let routed = if plugins.runs.iter().any(|p| p.name == name) {
        Some(Ok((name.to_owned(), absolute_script(args))))
    } else if plugins.lists(name) {
        Some(Ok((name.to_owned(), args)))
    } else {
        route(name, args)
    };
    let (tool, args) = match routed? {
        Ok(routed) => routed,
        Err(e) => return Some(result(e, true)),
    };
    let call = Call {
        agent_id: agent.to_owned(),
        tool,
        args,
    };
    Some(match proxy::call(endpoint, &call).await {
        Ok(out) => output(out),
        Err(e) => result(e, true),
    })
}

/// The MIME type and file suffix of a base64 image: JPEG, WebP, else PNG.
pub fn image_type(b64: &str) -> (&'static str, &'static str) {
    if b64.starts_with("/9j/") {
        ("image/jpeg", ".jpg")
    } else if b64.starts_with("UklGR") && b64.get(12..16) == Some("RUJQ") {
        ("image/webp", ".webp")
    } else {
        ("image/png", ".png")
    }
}

fn builtins() -> Value {
    json!({"tools": [
        {
            "name": "gui_plan",
            "description": "Run a desktop-app GUI plan in one call: each step runs on the accessibility tree, is checked, and the plan stops at the first surprise, also before it acts in a window behind an untitled alert of its app on macOS; caveats lists the steps whose effect no later step read back, such as an accessibility action's reply on Linux or an Android type the device could not check: read their effect before relying on them; unverified lists the steps whose input was sent but not confirmed by their own read, such as a new window matching after, or by the next step, and the plan then ends with ok false, as after a Windows background click that the next step that runs does not confirm with a wait, verify or expect; menu_open lists the steps after which a menu the driver opened on macOS may still be open: press Escape on the window before other input. One op per step: {app}, {menu}, {click}, {check, on}, {set, value}, {type}, {key}, {wait}, {expect}, {verify}, {close: true}. A {wait} takes a window title and waits for that window; a plan has no pause step. A step with if_shown: true and window runs only when a window whose title holds that text, of the front window's app when one is in front or, under background input once the plan has a window, the plan's window or a dialog it owns, is listed within timeout_ms (default 1000), and is otherwise skipped with nothing sent, its trace entry saying skipped: true. The trace entry of a step other than an app step names the app of the window the step used in app, where the desktop names one. A {verify} with timeout_ms re-reads the window until its element shows, with its value, on or enabled when given, and with gone: true until the element is gone. On Linux, a {verify, on} whose trace gives was: \"unknown\" found no check state in the accessibility tree: read that state on a screenshot. A password typed at a terminal prompt (read -s, sudo, ssh) goes in its own step as {type, secret: true}, one line, and a password into a field as {type, secret: true} or {set, value, secret: true}, so it is never quoted back or saved as text. A passing plan can be saved as a flow with save, and replayed with flow and params. One that starts with an app step is usually saved without it too: the reply then names the flow in saved. An error that says what it left reports the steps that ran before it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "steps": {"type": "array", "items": {"type": "object", "properties": {
                        "wait": {"type": "string", "description": "A window title to wait for"},
                        "menu": {"type": "string", "description": "A menu path joined by >"},
                        "check": {"type": "string", "description": "A toggle or menu toggle to set"},
                        "on": {"type": "boolean", "description": "The state check or menu sets, or verify reads"},
                        "set": {"type": "string", "description": "A field to set to value"},
                        "value": {"type": "string", "description": "The text set types or verify reads"},
                        "verify": {"type": "string", "description": "An element to read back"},
                        "timeout_ms": {"type": "integer", "description": "How long a wait or after waits for its window (default 5000), verify re-reads, or if_shown waits (default 1000)"},
                        "window": {"type": "string", "description": "The title of the window the step acts in"}
                    }}, "description": "The plan, one op per step"},
                    "flow": {"type": "string", "description": "Replay this saved flow instead of steps"},
                    "params": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Values for the {{name}} slots"},
                    "save": {"type": "string", "description": "Flow name for this plan"},
                    "start": {"type": "integer", "description": "First step to run, default 0"},
                    "find": {"type": "string", "description": "A request: returns the saved flow that does it"},
                    "timeout_s": {"type": "integer", "description": "Default 90, max 110"}
                }
            }
        },
        {
            "name": "script_run",
            "description": "Run one JavaScript or TypeScript ES module on the bundled Node runtime with the desk API as the global `desk`: windows, accessibility snapshots, find and press elements, keys, typing, clicks, screen crops, and decide, look, ground and ask model calls. A module that exports main(params) is called with params and its return value comes back as result, with the logs, stderr and any error.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "code": {"type": "string", "description": "The script as an ES module"},
                    "script": {"type": "string", "description": "Path of a script file"},
                    "params": {"type": "object", "description": "Passed to the script's exported main(params)"},
                    "timeout_s": {"type": "integer", "description": "Default 90, max 110"}
                }
            }
        },
        {
            "name": "desk",
            "description": "One desk call on this desktop: list windows, name the front window of an app that stopped answering accessibility, or wait for windows to change, snapshot or search a window's accessibility tree, read, press or act on an element, name the element at a screen point, send keys, type, click, scroll or drag, wait for the screen to hold still, focus, close or launch, crop the screen or read its size, or on macOS hold a Chromium app's web tree on. Focus and close by a title several windows share are refused: pass the window's id from desk windows. In args, `window` is a title; `id` is a window id from desk windows for snapshot and find, alone, and for focus and close, next to the window's title, and an element id for read, press and act; find needs `name`, with `role` optional. Key, type, click, scroll and drag by title act only in the one window whose own title matches, and a stale title is refused, naming the window of the same app; a read by a stale title reads that window and names it. In a macOS Qt app with no accessibility focus, such as WeChat, background typing into a search field can land in another field: reach a chat by scrolling its list, or use foreground input. A press, act, key, type, click, scroll or drag result with unverified, a type error that counts the lines typed before it, and a key error that counts the presses sent before it, may have taken effect.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "verb": {"type": "string", "enum": DESK_VERBS},
                    "args": {"type": "object", "description": "The verb's arguments, as the desk wire takes them"}
                },
                "required": ["verb"]
            }
        },
        {
            "name": "screenshot",
            "description": "A PNG of the screen, or of the rectangle x, y, w, h in screen pixels; with window, that window alone on whichever display shows it, and x, y, w, h crop its image. A desk click, scroll or drag that names the same window takes x, y in pixels of the whole image; pixel (px, py) of a cropped one is (origin[0] + px, origin[1] + py). In an app whose list reorders live, such as a chat app, take the shot right before a click at its pixels and confirm the effect after. A window shot with stale: true may show the window as it was before your last action, since its app may not repaint a window on another Space or minimized; do not conclude from it that the action failed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": {"type": "integer"},
                    "y": {"type": "integer"},
                    "w": {"type": "integer"},
                    "h": {"type": "integer"},
                    "window": {"type": "string", "description": "Title of the window to capture by itself"},
                    "pid": {"type": "integer", "description": "With window, the process whose window to capture"}
                }
            }
        },
        {
            "name": "status",
            "description": "This host's version, OS and architecture.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "usage",
            "description": "A summary of this machine's AI use, read from local files on request and sent nowhere: the tokens Claude Code and Codex used per day and model, and per project as an opaque id, with Codex's latest rate limits; and the calls to these tools per tool and client, with their errors, time, reply bytes and images, and for gui_plan its steps, escalations, flow replays and model tokens.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "days": {"type": "integer", "description": "Today and the days before it, 1 to 30, default 7"},
                    "tz_offset_min": {"type": "integer", "description": "The days' time zone in minutes east of UTC, default 0"}
                }
            }
        },
        {
            "name": "record_start",
            "description": "macOS: start recording what the user does on this desktop, so that it can be replayed with other values; the user stops it from the menu bar or you call record_stop. Keys typed into password fields, and input in password managers, Keychain Access, Passwords and System Settings, are left out.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "apps": {"type": "array", "items": {"type": "string"}, "description": "Record only these apps, by the names desk windows lists"}
                }
            }
        },
        {
            "name": "record_note",
            "description": "Add the user's note to the running recording at the point it has reached, such as which typed value changes from run to run.",
            "inputSchema": {
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"]
            }
        },
        {
            "name": "record_stop",
            "description": "Stop the running recording, or take the last one the user stopped, and answer its draft: gui_plan steps with an intent each, the window each step left in front as after, and each click's recorded crop and point for replay where the accessibility tree misses; params maps each typed value you name to {{name}}, and a password the user typed becomes a secret param to pass at replay. Run or save it with gui_plan.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "params": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Parameter names and the values the user typed or clicked for them in the recording"}
                }
            }
        }
    ]})
}

fn route(name: &str, mut args: Value) -> Option<Result<(String, Value), String>> {
    Some(Ok(match name {
        "desk" => match args["verb"].as_str().filter(|v| DESK_VERBS.contains(v)) {
            Some(verb) => (
                format!("desk_{verb}"),
                args.get_mut("args").map_or_else(|| json!({}), Value::take),
            ),
            None => {
                return Some(Err(format!(
                    "desk needs a verb of {}",
                    DESK_VERBS.join(", ")
                )));
            }
        },
        "screenshot" => ("desk_shot".to_owned(), args),
        "script_run" => (name.to_owned(), absolute_script(args)),
        "gui_plan" | "usage" | "record_start" | "record_note" | "record_stop" => {
            (name.to_owned(), args)
        }
        _ => return None,
    }))
}

// a relative script path names a file under the agent's working directory, which the daemon does not share
fn absolute_script(mut args: Value) -> Value {
    let relative = args["script"]
        .as_str()
        .map(std::path::Path::new)
        .filter(|p| p.is_relative());
    if let (Some(path), Ok(cwd)) = (relative, std::env::current_dir()) {
        args["script"] = cwd.join(path).to_string_lossy().into_owned().into();
    }
    args
}

fn status() -> Value {
    json!({
        "name": NAME,
        "version": VERSION,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
    })
}

fn output(out: Output) -> Value {
    let mut r = result(out.text, out.is_error);
    if let (Some(png), Some(content)) = (out.image_b64, r["content"].as_array_mut()) {
        let mut image = json!({"type": "image", "mimeType": image_type(&png).0});
        image["data"] = png.into();
        content.push(image);
    }
    r
}

fn result(text: String, is_error: bool) -> Value {
    let mut out = json!({"content": [{"type": "text"}], "isError": is_error});
    out["content"][0]["text"] = text.into();
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::plugins::Plugin;

    #[test]
    fn no_mcp_tool_reaches_the_safety_controls() {
        let tools = list(&Plugins::default());
        let names = names(&tools);
        let mut routed = Vec::new();
        for name in names.iter().chain(&["safety_stop", "safety_resume"]) {
            let verbs = DESK_VERBS
                .iter()
                .chain(&["../safety_stop", "safety_resume"]);
            for verb in verbs {
                if let Some(Ok((tool, _))) = route(name, json!({"verb": verb})) {
                    routed.push(tool);
                }
            }
        }
        assert!(routed.len() > DESK_VERBS.len(), "{routed:?}");
        assert!(!routed.iter().any(|t| t.contains("safety")), "{routed:?}");
    }

    #[test]
    fn the_gui_plan_tool_marks_a_password_into_a_field_secret() {
        let tools = list(&Plugins::default());
        let plan = tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "gui_plan")
            .unwrap();
        let text = plan["description"].as_str().unwrap();
        assert!(
            text.contains(
                "a password into a field as {type, secret: true} or {set, value, secret: true}"
            ),
            "{text}"
        );
    }

    #[test]
    fn the_gui_plan_steps_name_their_ops_and_keep_other_fields_open() {
        let tools = list(&Plugins::default());
        let step = &tools["tools"][0]["inputSchema"]["properties"]["steps"]["items"];
        assert_eq!(tools["tools"][0]["name"], "gui_plan");
        for op in [
            "wait",
            "menu",
            "check",
            "on",
            "set",
            "value",
            "verify",
            "timeout_ms",
            "window",
        ] {
            assert!(
                step["properties"][op]["description"].is_string(),
                "{op}: {step}"
            );
        }
        assert!(step.get("additionalProperties").is_none(), "{step}");
    }

    #[test]
    fn the_desk_tool_tells_input_by_title_from_reads_by_title() {
        let tools = list(&Plugins::default());
        let desk = tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "desk")
            .unwrap();
        let text = desk["description"].as_str().unwrap();
        assert!(
            text.contains("Key, type, click, scroll and drag by title act only in the one window whose own title matches")
                && text.contains("a read by a stale title reads that window and names it")
                && text.contains("`id` is a window id from desk windows for snapshot and find, alone")
                && text.contains("an element id for read, press and act"),
            "{text}"
        );
    }

    #[test]
    fn the_built_in_names_are_the_listed_tools_and_plugins_follow_with_script_runs_arguments() {
        let plugins = Plugins {
            runs: vec![Plugin {
                name: "demo_run".into(),
                description: "Run a demo script.".into(),
                bin: "/usr/bin/demo".into(),
                resources: Vec::new(),
            }],
            ..Plugins::default()
        };
        let listed = list(&plugins);
        let names = names(&listed);
        assert_eq!(names[..NAMES.len()], NAMES);
        assert_eq!(names[NAMES.len()..], ["demo_run"]);
        assert_eq!(
            listed["tools"][NAMES.len()]["inputSchema"],
            listed["tools"][1]["inputSchema"]
        );
        assert_eq!(listed["tools"][1]["name"], "script_run");
    }

    #[test]
    fn usage_goes_to_the_daemon_with_its_arguments() {
        let routed = route("usage", json!({"days": 3}));
        assert!(
            matches!(&routed, Some(Ok((tool, args))) if tool == "usage" && args["days"] == 3),
            "{routed:?}"
        );
    }

    #[test]
    fn script_run_is_not_listed_while_it_is_off() {
        let off = list(&Plugins {
            script_run_off: true,
            ..Plugins::default()
        });
        let mut without = NAMES.to_vec();
        without.remove(1);
        assert_eq!(names(&off), without);
    }

    #[tokio::test]
    async fn a_service_tool_is_listed_with_its_own_schema_unless_it_is_for_the_wire_only() {
        let plugins = Plugins {
            services: vec![
                serde_json::from_value(json!({
                    "service": "demo",
                    "bin": "/usr/bin/demo",
                    "tools": [
                        {"name": "demo_echo", "description": "Echo.", "input_schema": {"type": "object", "properties": {"say": {"type": "string"}}}},
                        {"name": "demo_stream", "description": "Stream.", "input_schema": {"type": "object"}, "mcp": false}
                    ]
                }))
                .unwrap(),
            ],
            ..Plugins::default()
        };
        let listed = list(&plugins);
        let tools = listed["tools"].as_array().unwrap();
        assert_eq!(tools.len(), NAMES.len() + 1);
        assert_eq!(
            tools[NAMES.len()],
            json!({"name": "demo_echo", "description": "Echo.", "inputSchema": {"type": "object", "properties": {"say": {"type": "string"}}}})
        );
        assert!(
            call("demo_stream", json!({}), "mcp", "unused", &plugins)
                .await
                .is_none()
        );
    }

    #[test]
    fn the_desk_tool_takes_every_verb_the_desk_answers() {
        let (_, dispatch) = include_str!("../../desk/src/desk.rs")
            .split_once("async fn dispatch(")
            .unwrap();
        let (arms, _) = dispatch.split_once("unknown desk tool").unwrap();
        let answered: BTreeSet<&str> = arms
            .lines()
            .filter_map(|l| l.trim().strip_prefix("\"desk_")?.split_once("\" =>"))
            .map(|(verb, _)| verb)
            .collect();
        assert_eq!(answered, BTreeSet::from(DESK_VERBS));
        for verb in answered {
            assert!(
                matches!(route("desk", json!({"verb": verb})), Some(Ok(_))),
                "{verb}"
            );
        }
    }

    fn names(listed: &Value) -> Vec<&str> {
        listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect()
    }
}
