//! `accessos mcp`: the tools over MCP, one JSON message per line on standard input and output.

use std::io::{self, BufRead, Write};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::control::{Control, Start};
use crate::desktop::{Desktop, Output};
use crate::tools::{self, Action};

const PROTOCOL: &str = "2025-06-18";
/// Calls sent together arrive this close after one another's answers. An agent that read the
/// failure and thought about it takes much longer.
const TOGETHER: Duration = Duration::from_millis(200);
const SKIPPED: &str = "Not done: a call before this one failed. Read its result first.";
const STOPPED: &str = "The user pressed Esc to stop you. Nothing was done. Stop here, and call resume \
                       only when the user tells you to go on.";

struct Call {
    id: Value,
    name: String,
    arguments: Value,
    arrived: Instant,
}

/// Serves until the agent closes standard input.
pub fn serve() {
    let agent = Arc::new(Mutex::new(String::from("An agent")));
    let (calls, receive) = mpsc::channel::<Call>();
    let (send_control, control) = mpsc::channel();
    let (end, ended) = mpsc::channel();
    let name = Arc::clone(&agent);
    thread::spawn(move || {
        // Made here, because it must stay on the thread that uses it.
        let mut desktop = Desktop::new(name);
        let control = Arc::new(Control::new(desktop.canceller()));
        let _ = send_control.send(Arc::clone(&control));
        let mut failed_at = None;
        for call in receive {
            if let Some(answer) = run(&call, &mut desktop, &control, &mut failed_at) {
                write(&answer);
            }
        }
        let _ = end.send(());
    });
    let control: Arc<Control> = control.recv().expect("the thread starts");
    let on_escape = Arc::clone(&control);
    if !accessos_input::escape::listen(move || on_escape.escape()) {
        eprintln!("accessos: macOS does not let AccessOS notice Esc. Run `accessos check`.");
    }

    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            write(&error(&Value::Null, -32700, "This is not JSON"));
            continue;
        };
        if let Some(name) = message
            .pointer("/params/clientInfo/name")
            .and_then(Value::as_str)
        {
            *agent.lock().unwrap() = display_name(name);
        }
        match message["method"].as_str() {
            Some("tools/call") => {
                let call = Call {
                    id: message["id"].clone(),
                    name: message["params"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .into(),
                    arguments: message["params"]["arguments"].clone(),
                    arrived: Instant::now(),
                };
                control.arrived(&call.id.to_string());
                if calls.send(call).is_err() {
                    break;
                }
            }
            Some("notifications/cancelled") => {
                control.withdraw(&message["params"]["requestId"].to_string());
            }
            _ => {
                if let Some(answer) = answer(&message) {
                    write(&answer);
                }
            }
        }
    }
    // Nobody is left to read an answer, so what still runs stops.
    control.shut_down();
    drop(calls);
    let _ = ended.recv_timeout(Duration::from_secs(2));
}

/// `claude-code` becomes `Claude Code`.
fn display_name(name: &str) -> String {
    let words: Vec<_> = name
        .split(['-', '_', ' '])
        .filter_map(|word| {
            let mut letters = word.chars();
            let first = letters.next()?;
            Some(first.to_uppercase().chain(letters).collect::<String>())
        })
        .collect();
    if words.is_empty() {
        "An agent".into()
    } else {
        words.join(" ")
    }
}

/// Answers everything but tool calls. Notifications get no answer.
fn answer(message: &Value) -> Option<Value> {
    let id = message.get("id")?;
    let result = match message["method"].as_str()? {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "accessos", "title": "AccessOS", "version": env!("CARGO_PKG_VERSION") },
            "instructions": tools::INSTRUCTIONS,
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools::definitions() }),
        method => return Some(error(id, -32601, &format!("Unknown method {method}"))),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn run(
    call: &Call,
    desktop: &mut Desktop,
    control: &Control,
    failed_at: &mut Option<Instant>,
) -> Option<Value> {
    let start = control.start(&call.id.to_string());
    if start == Start::Withdrawn {
        return None;
    }
    let output = match Action::parse(&call.name, &call.arguments) {
        Err(error) => Output::error(error),
        Ok(Action::Resume {}) => resume(desktop, control, start),
        Ok(_) if start == Start::Stopped => Output::error(STOPPED),
        Ok(_) if failed_at.is_some_and(|failed| call.arrived < failed + TOGETHER) => {
            Output::error(SKIPPED)
        }
        Ok(action) => {
            let output = desktop.act(action);
            if control.is_stopped() {
                Output::error(
                    "The user pressed Esc to stop you, so this may be half done. Stop \
                               here, and call resume only when the user tells you to go on.",
                )
            } else {
                output
            }
        }
    };
    if !control.end() {
        return None;
    }
    // A skipped call keeps the time of the failure before it, so the wait does not grow.
    if output.text != SKIPPED {
        *failed_at = output.failed.then(Instant::now);
    }
    Some(json!({
        "jsonrpc": "2.0",
        "id": call.id,
        "result": { "content": [{ "type": "text", "text": output.text }], "isError": output.failed },
    }))
}

fn resume(desktop: &Desktop, control: &Control, start: Start) -> Output {
    if start == Start::Go {
        return Output::text("You were not stopped. Go on.");
    }
    if desktop.ask_to_resume() {
        control.resume();
        Output::text("The user lets you go on. Take a new snapshot first: things may have changed.")
    } else {
        Output::error("The user does not want you to go on. Stop here.")
    }
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn write(message: &Value) {
    let mut out = io::stdout().lock();
    // A failure means the agent is gone, and standard input ends then too.
    let _ = writeln!(out, "{message}").and_then(|()| out.flush());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop() -> Desktop {
        Desktop::new(Arc::new(Mutex::new("Test".into())))
    }

    fn call(control: &Control, id: u32, name: &str, arguments: Value) -> Call {
        control.arrived(&id.to_string());
        Call {
            id: json!(id),
            name: name.into(),
            arguments,
            arrived: Instant::now(),
        }
    }

    // spec: accessos.R-001
    #[test]
    fn introduces_itself_and_lists_its_tools() {
        let hello = json!({ "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } });
        let hello = answer(&hello).unwrap();
        assert_eq!(hello["result"]["protocolVersion"], "2025-03-26");
        assert!(
            hello["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("snapshot")
        );
        let list = answer(&json!({ "id": 2, "method": "tools/list" })).unwrap();
        assert_eq!(list["result"]["tools"][0]["name"], "run_code");
        assert!(answer(&json!({ "method": "notifications/initialized" })).is_none());
        let unknown = answer(&json!({ "id": 3, "method": "resources/list" })).unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
        assert_eq!(display_name("claude-code"), "Claude Code");
    }

    // spec: accessos.AC-001
    #[test]
    fn calls_sent_with_a_failed_one_are_skipped() {
        let mut desktop = desktop();
        let control = Control::new(desktop.canceller());
        let mut failed_at = None;
        let first = call(&control, 1, "press", json!({ "target": "e1" }));
        let second = call(&control, 2, "key", json!({ "combo": "Return" }));
        let first = run(&first, &mut desktop, &control, &mut failed_at).unwrap();
        assert_eq!(first["result"]["isError"], true);
        let second = run(&second, &mut desktop, &control, &mut failed_at).unwrap();
        assert_eq!(second["result"]["content"][0]["text"], SKIPPED);

        thread::sleep(TOGETHER);
        let later = call(&control, 3, "key", json!({ "combo": "Return" }));
        let later = run(&later, &mut desktop, &control, &mut failed_at).unwrap();
        assert_ne!(later["result"]["content"][0]["text"], SKIPPED);
    }

    // spec: accessos.R-010
    #[test]
    fn nothing_runs_after_esc() {
        let mut desktop = desktop();
        let control = Control::new(desktop.canceller());
        let mut failed_at = None;
        let first = call(&control, 1, "resume", json!({}));
        run(&first, &mut desktop, &control, &mut failed_at).unwrap();
        control.escape();
        let next = call(&control, 2, "snapshot", json!({}));
        let next = run(&next, &mut desktop, &control, &mut failed_at).unwrap();
        assert_eq!(next["result"]["content"][0]["text"], STOPPED);
        assert_eq!(next["result"]["isError"], true);
    }

    #[test]
    fn a_withdrawn_call_gets_no_answer() {
        let mut desktop = desktop();
        let control = Control::new(desktop.canceller());
        let taken_back = call(&control, 1, "snapshot", json!({}));
        control.withdraw("1");
        assert!(run(&taken_back, &mut desktop, &control, &mut None).is_none());
    }
}
