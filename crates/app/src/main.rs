mod apps;
mod codemode;
mod control;
mod desktop;
mod mcp;
mod risk;
mod tools;

use std::process::exit;
use std::thread;

use clap::{Parser, Subcommand};
use objc2_core_foundation::CFRunLoop;

/// Lets AI agents operate your Mac.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serves the tools to an agent over MCP. The agent starts this itself.
    #[command(
        after_help = "Add it to Claude Code:\n  claude mcp add --scope user accessos -- accessos mcp"
    )]
    Mcp,
    /// Shows whether macOS lets AccessOS work in this terminal
    Check,
}

fn main() {
    match Cli::parse().command {
        Command::Check => exit(if check() { 0 } else { 1 }),
        Command::Mcp => {
            thread::spawn(|| {
                mcp::serve();
                exit(0);
            });
        }
    }
    // macOS tells this process which app is in front only through the main thread's run loop.
    loop {
        CFRunLoop::run();
        thread::park(); // the loop had nothing to wait for
    }
}

fn check() -> bool {
    let results = [
        (
            accessos_ax::mac::is_trusted(),
            "Accessibility",
            "to read and operate apps",
        ),
        (
            accessos_input::escape::listen(|| {}),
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
