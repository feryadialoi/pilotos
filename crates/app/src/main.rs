mod apps;
mod codemode;
mod control;
mod desktop;
mod jobs;
mod mcp;
mod risk;
mod tools;

use std::process::exit;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use clap::{Parser, Subcommand};
use objc2_core_foundation::CFRunLoop;

use crate::control::Control;
use crate::desktop::Desktop;
use crate::jobs::Jobs;

/// The version of the release, which the release workflow sets.
pub const VERSION: &str = match option_env!("PILOTOS_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// Lets AI agents operate your Mac.
#[derive(Parser)]
#[command(version = VERSION)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serves the tools to an agent over MCP. The agent starts this itself.
    #[command(
        after_help = "Add it to Claude Code:\n  claude mcp add --scope user pilotos -- pilotos mcp"
    )]
    Mcp,
    /// Runs a saved job, without an agent
    Run {
        /// The name of the job, as pilotos jobs lists it
        name: String,
        /// Words for the job, such as the items of a list
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        words: Vec<String>,
    },
    /// Lists the saved jobs
    Jobs,
    /// Shows whether macOS lets PilotOS work in this terminal
    Check,
}

fn main() {
    match Cli::parse().command {
        Command::Check => exit(if check() { 0 } else { 1 }),
        Command::Jobs => println!("{}", Jobs::open().summary()),
        Command::Mcp => on_run_loop(|| {
            mcp::serve();
            0
        }),
        Command::Run { name, words } => on_run_loop(move || run_job(&name, &words)),
    }
}

/// Does `work` beside the main thread's run loop, through which alone macOS tells this process
/// which app is in front, and exits with its code.
fn on_run_loop(work: impl FnOnce() -> i32 + Send + 'static) {
    thread::spawn(|| exit(work()));
    loop {
        CFRunLoop::run();
        thread::park(); // the loop had nothing to wait for
    }
}

fn run_job(name: &str, words: &[String]) -> i32 {
    let start = Instant::now();
    let script = match Jobs::open().script(name, words) {
        Ok(script) => script,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    let asker = format!("The job \"{name}\"");
    let mut desktop = Desktop::new(Arc::new(Mutex::new(asker)));
    let control = Arc::new(Control::new(desktop.canceller()));
    let on_escape = Arc::clone(&control);
    if !pilotos_input::escape::listen(move || on_escape.escape()) {
        eprintln!("macOS does not let PilotOS notice Esc. Run `pilotos check`.");
    }
    control.arrived(name);
    control.start(name);
    let output = desktop.run_job(&script);
    if control.is_stopped() {
        eprintln!("Stopped. The job may be half done.");
        return 130;
    }
    if output.failed {
        // Without the places in the script, which say nothing to someone who only runs it.
        let lines = output.text.lines();
        for line in lines.filter(|line| !line.trim_start().starts_with("at ")) {
            eprintln!("{line}");
        }
        return 1;
    }
    print!("{}", output.text);
    eprintln!("Done in {} ms.", start.elapsed().as_millis());
    0
}

fn check() -> bool {
    let results = [
        (
            pilotos_ax::mac::is_trusted(),
            "Accessibility",
            "to read and operate apps",
        ),
        (
            pilotos_input::escape::listen(|| {}),
            "Input Monitoring",
            "so that Esc stops an agent",
        ),
    ];
    for (allowed, name, purpose) in results {
        let state = if allowed { "granted" } else { "MISSING" };
        println!("{state}  {name} ({purpose})");
    }
    let all = results.iter().all(|(allowed, ..)| *allowed);
    if !all {
        println!(
            "\nTurn on what is missing for your terminal in System Settings > Privacy & Security, \
             then restart the terminal."
        );
    }
    all
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_command_line_is_valid() {
        use clap::CommandFactory;
        super::Cli::command().debug_assert();
    }
}
