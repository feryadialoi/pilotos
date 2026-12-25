//! Code mode: `run_code` runs an agent's JavaScript in an embedded QuickJS sandbox, so that a whole
//! job takes one round trip. Ported from CodeOS. The script runs on its own thread, because the
//! desktop must stay on this one, and each tool call crosses a channel to be done here.
//!
//! The sandbox has no network, file, timer or module access: `tools` and `console` are all.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rquickjs::{Context, Ctx, Function, Promise, Runtime};
use serde_json::{Value, json};

pub const RUN_CODE: &str = "run_code";

/// Time the script itself may run. Time inside tool calls is not counted: the user may be reading a
/// dialog.
pub const MAX_SCRIPT_TIME: Duration = Duration::from_secs(30);
const MAX_HEAP_BYTES: usize = 64 * 1024 * 1024;
const MAX_STACK_BYTES: usize = 1024 * 1024;
/// Tool calls one run may make.
pub const MAX_TOOL_CALLS: usize = 200;
/// Combined size of the logs and the returned value.
pub const MAX_OUTPUT_BYTES: usize = 100 * 1024;
const MAX_CODE_BYTES: usize = 64 * 1024;

/// A tool call from the script, answered on `reply`.
struct ToolRequest {
    name: String,
    arguments: Value,
    reply: mpsc::Sender<Result<Value, String>>,
}

/// What one run produced. `error` is set when the script threw, ran out of time or memory,
/// or hit a limit; the logs and the calls made so far are kept.
#[derive(Debug, Default)]
pub struct RunOutcome {
    pub result: Option<Value>,
    pub logs: String,
    pub tool_calls: usize,
    pub error: Option<String>,
}

impl RunOutcome {
    fn failed(error: String) -> Self {
        Self {
            error: Some(error),
            ..Self::default()
        }
    }
}

/// Runs `code`, answering each tool call with `call` on this thread, and returns once the
/// script has finished. `stopped` ends it early, even in a loop that calls nothing.
pub fn run(
    code: &str,
    stopped: impl Fn() -> bool + Send + 'static,
    call: &mut dyn FnMut(&str, Value) -> Result<Value, String>,
) -> RunOutcome {
    run_for(code, MAX_SCRIPT_TIME, stopped, call)
}

fn run_for(
    code: &str,
    max_time: Duration,
    stopped: impl Fn() -> bool + Send + 'static,
    call: &mut dyn FnMut(&str, Value) -> Result<Value, String>,
) -> RunOutcome {
    if code.len() > MAX_CODE_BYTES {
        return RunOutcome::failed(format!("code is longer than {MAX_CODE_BYTES} bytes"));
    }
    let (requests, incoming) = mpsc::channel::<ToolRequest>();
    std::thread::scope(|scope| {
        let script = scope.spawn(move || run_script(code, requests, max_time, stopped));
        // The script's sender drops when it ends, which ends this loop.
        for request in incoming {
            let answer = if request.name == RUN_CODE {
                Err(format!("{RUN_CODE} cannot be called from a program"))
            } else {
                call(&request.name, request.arguments)
            };
            let _ = request.reply.send(answer);
        }
        script
            .join()
            .unwrap_or_else(|_| RunOutcome::failed("the sandbox crashed".into()))
    })
}

/// Runs on the script thread: a fresh QuickJS runtime for this one program.
fn run_script(
    code: &str,
    calls: mpsc::Sender<ToolRequest>,
    max_time: Duration,
    stopped: impl Fn() -> bool + Send + 'static,
) -> RunOutcome {
    let started = Instant::now();
    // Nanoseconds spent waiting for tool calls, left out of the script's time.
    let in_tools = Arc::new(AtomicU64::new(0));
    let script_time = {
        let in_tools = in_tools.clone();
        move || {
            started
                .elapsed()
                .saturating_sub(Duration::from_nanos(in_tools.load(Ordering::Relaxed)))
        }
    };

    let runtime = match Runtime::new() {
        Ok(runtime) => runtime,
        Err(e) => return RunOutcome::failed(format!("sandbox failed to start: {e}")),
    };
    runtime.set_memory_limit(MAX_HEAP_BYTES);
    runtime.set_max_stack_size(MAX_STACK_BYTES);
    let over_time = script_time.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || over_time() >= max_time || stopped())));
    let context = match Context::full(&runtime) {
        Ok(context) => context,
        Err(e) => return RunOutcome::failed(format!("sandbox failed to start: {e}")),
    };

    let state = Rc::new(RefCell::new(RunOutcome::default()));
    let program = wrap_program(code);
    let finished: Result<String, String> = context.with(|ctx| {
        install_host(&ctx, state.clone(), calls, in_tools).map_err(|e| e.to_string())?;
        ctx.eval::<Promise, _>(program.as_bytes())
            .and_then(|promise| promise.finish::<String>())
            .map_err(|e| exception_text(&ctx, e))
    });

    let mut outcome = state.take();
    match finished {
        Ok(settled) => match serde_json::from_str::<Value>(&settled) {
            Ok(Value::Object(mut map)) => match map.remove("error") {
                Some(error) => outcome.error = Some(error.as_str().unwrap_or_default().to_string()),
                None => outcome.result = Some(map.remove("ok").unwrap_or(Value::Null)),
            },
            _ => outcome.error = Some("the program's result could not be read".into()),
        },
        Err(error) => {
            outcome.error = Some(if script_time() >= max_time {
                format!("stopped after {} s of script time", max_time.as_secs_f32())
            } else {
                error
            })
        }
    }

    let result_len = outcome.result.as_ref().map_or(0, |r| r.to_string().len());
    if outcome.logs.len() + result_len > MAX_OUTPUT_BYTES {
        outcome.result = None;
        outcome.error.get_or_insert_with(|| {
            format!("output is larger than {MAX_OUTPUT_BYTES} bytes; return less")
        });
    }
    outcome
}

/// The program as an async function body. Settles to a JSON string: `{ok}` with the return
/// value, or `{error}` with what was thrown.
fn wrap_program(code: &str) -> String {
    format!(
        "{PRELUDE}\n(async () => {{\n{code}\n}})().then(\
         (v) => JSON.stringify({{ ok: v === undefined ? null : v }}),\
         (e) => JSON.stringify({{ error: (e && e.stack) ? String(e) + \"\\n\" + e.stack : String(e) }}))"
    )
}

/// `tools` and `console`, built on the two host functions.
const PRELUDE: &str = r#"
const tools = new Proxy({}, {
  get(_, tool) {
    if (typeof tool !== "string" || tool === "then") return undefined;
    return async (args) => {
      const reply = JSON.parse(__accessos_call(tool, JSON.stringify(args === undefined ? {} : args)));
      if ("error" in reply) throw new Error(reply.error);
      return reply.ok;
    };
  },
});
const console = {
  log: (...items) => __accessos_log(items.map((i) => typeof i === "string" ? i : JSON.stringify(i)).join(" ")),
};
console.error = console.log;
console.warn = console.log;
console.info = console.log;
"#;

fn install_host<'js>(
    ctx: &Ctx<'js>,
    state: Rc<RefCell<RunOutcome>>,
    calls: mpsc::Sender<ToolRequest>,
    in_tools: Arc<AtomicU64>,
) -> rquickjs::Result<()> {
    let globals = ctx.globals();
    let log_state = state.clone();
    globals.set(
        "__accessos_log",
        Function::new(ctx.clone(), move |line: String| {
            let mut state = log_state.borrow_mut();
            if state.logs.len() <= MAX_OUTPUT_BYTES {
                state.logs.push_str(&line);
                state.logs.push('\n');
            }
        })?,
    )?;
    globals.set(
        "__accessos_call",
        Function::new(ctx.clone(), move |name: String, arguments: String| {
            let started = Instant::now();
            let reply = call_tool(&state, &calls, name, &arguments);
            in_tools.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
            match reply {
                Ok(value) => json!({ "ok": value }),
                Err(error) => json!({ "error": error }),
            }
            .to_string()
        })?,
    )?;
    Ok(())
}

fn call_tool(
    state: &Rc<RefCell<RunOutcome>>,
    calls: &mpsc::Sender<ToolRequest>,
    name: String,
    arguments: &str,
) -> Result<Value, String> {
    {
        let mut state = state.borrow_mut();
        if state.tool_calls >= MAX_TOOL_CALLS {
            return Err(format!(
                "a program may make at most {MAX_TOOL_CALLS} tool calls"
            ));
        }
        state.tool_calls += 1;
    }
    let arguments: Value =
        serde_json::from_str(arguments).map_err(|e| format!("arguments are not JSON: {e}"))?;
    if !arguments.is_object() {
        return Err("arguments must be an object".into());
    }
    let (reply, answer) = mpsc::channel();
    calls
        .send(ToolRequest {
            name,
            arguments,
            reply,
        })
        .map_err(|_| "the server stopped the program".to_string())?;
    answer
        .recv()
        .map_err(|_| "the server stopped the program".to_string())?
}

fn exception_text(ctx: &Ctx<'_>, error: rquickjs::Error) -> String {
    if !error.is_exception() {
        return error.to_string();
    }
    let thrown = ctx.catch();
    if let Some(object) = thrown.as_object() {
        let message: Option<String> = object.get("message").ok();
        let name: Option<String> = object.get("name").ok();
        if let Some(message) = message {
            return match name {
                Some(name) if !name.is_empty() => format!("{name}: {message}"),
                _ => message,
            };
        }
    }
    thrown
        .as_string()
        .and_then(|s| s.to_string().ok())
        .unwrap_or_else(|| "the program failed".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs a program against stub tools: `sum` adds, `fail` errors.
    fn stub(name: &str, args: Value) -> Result<Value, String> {
        match name {
            "sum" => Ok(json!(
                args["a"].as_i64().unwrap_or(0) + args["b"].as_i64().unwrap_or(0)
            )),
            "fail" => Err("the server said no".into()),
            other => Err(format!("unknown tool: {other}")),
        }
    }

    fn run_stub(code: &str) -> RunOutcome {
        run(code, || false, &mut stub)
    }

    #[test]
    fn returns_the_value_and_counts_calls() {
        // spec: accessos.R-016
        let outcome = run_stub(
            "const a = await tools.sum({ a: 40, b: 2 });\nconst b = await tools.sum({ a: 1, b: 1 });\nconsole.log('sums', a, b);\nreturn { total: a + b };",
        );
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.result, Some(json!({ "total": 44 })));
        assert_eq!(outcome.tool_calls, 2);
        assert_eq!(outcome.logs, "sums 42 2\n");
    }

    #[test]
    fn a_tool_error_is_thrown_and_catchable() {
        // spec: accessos.R-016
        let caught =
            run_stub("try { await tools.fail({}); } catch (e) { return 'caught: ' + e.message; }");
        assert_eq!(caught.result, Some(json!("caught: the server said no")));
        let thrown = run_stub("await tools.fail({});");
        assert!(
            thrown
                .error
                .as_deref()
                .unwrap()
                .contains("the server said no"),
            "{thrown:?}"
        );
    }

    #[test]
    fn run_code_is_not_callable_from_a_program() {
        // spec: accessos.R-017
        let mut reached = false;
        let outcome = run(
            "return await tools.run_code({ code: 'return 1' });",
            || false,
            &mut |_, _| {
                reached = true;
                Ok(json!(1))
            },
        );
        assert!(!reached);
        assert!(
            outcome
                .error
                .as_deref()
                .unwrap()
                .contains("cannot be called"),
            "{outcome:?}"
        );
    }

    #[test]
    fn the_tool_call_limit_holds() {
        // spec: accessos.R-017
        let outcome =
            run_stub("for (let i = 0; i < 300; i++) { await tools.sum({ a: i, b: 0 }); }");
        assert_eq!(outcome.tool_calls, MAX_TOOL_CALLS);
        assert!(
            outcome.error.as_deref().unwrap().contains("at most"),
            "{outcome:?}"
        );
    }

    #[test]
    fn the_output_limit_holds() {
        // spec: accessos.R-017
        let outcome = run_stub("return 'x'.repeat(200 * 1024);");
        assert_eq!(outcome.result, None);
        assert!(outcome.error.as_deref().unwrap().contains("output"));
    }

    #[test]
    fn syntax_errors_are_reported() {
        let outcome = run_stub("return (;");
        assert!(
            outcome.error.as_deref().unwrap().contains("SyntaxError"),
            "{outcome:?}"
        );
    }

    #[test]
    fn nothing_but_tools_and_console_is_reachable() {
        // spec: accessos.R-017
        let outcome = run_stub(
            "return [typeof fetch, typeof require, typeof setTimeout, typeof std, typeof os, typeof process];",
        );
        assert_eq!(outcome.result, Some(json!(vec!["undefined"; 6])));
    }

    #[test]
    fn the_time_limit_stops_a_busy_loop_but_not_a_slow_tool() {
        // spec: accessos.R-017
        let started = Instant::now();
        let busy = run_for(
            "while (true) {}",
            Duration::from_millis(200),
            || false,
            &mut stub,
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            busy.error.as_deref(),
            Some("stopped after 0.2 s of script time")
        );
        let slow = run_for(
            "return await tools.slow({});",
            Duration::from_millis(200),
            || false,
            &mut |_, _| {
                std::thread::sleep(Duration::from_millis(400));
                Ok(json!("done"))
            },
        );
        assert_eq!(slow.result, Some(json!("done")), "{slow:?}");
    }

    #[test]
    fn the_memory_limit_stops_the_program() {
        let outcome = run_stub("const a = []; while (true) { a.push('x'.repeat(1024 * 1024)); }");
        assert!(outcome.error.is_some(), "{outcome:?}");
    }
}
