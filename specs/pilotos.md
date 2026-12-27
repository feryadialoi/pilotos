# PilotOS

Lets your AI agents drive your Mac, fast and in the background. An agent (Claude
Code, Codex, AgentOS or any other MCP client) calls PilotOS to read apps and act in them,
through the macOS Accessibility (AX) API. It never takes screenshots. Asked by 兴来大人 on
2026-12-17. Status: approved. Named AccessOS until 2026-12-25.

Decided on 2026-12-25 by 兴来大人:

- The agent calls PilotOS, and PilotOS calls no AI. This replaces the first design, a menu
  bar app that called the Claude API and needed an API key.
- No screenshots, not even as a fallback.
- Code mode, so that a whole job takes one round trip to the agent.
- Everything happens in the background: the user keeps their keyboard and their pointer.

## Requirements

### Server

- R-001: `pilotos mcp` serves its tools over MCP on standard input and output. It needs no
  API key and no login, and it sends nothing over the network.
- R-002: The tools are `run_code` (R-016), `open_app`, `snapshot` (compact AX tree of an
  app's focused window: id, kind, label, value and state per element), `find`, `press`,
  `set_value`, `type_text`, `key` (combo such as `cmd+shift+n`), `menu` (a path such as
  File, New, chosen without opening the menu), `scroll`, `wait_for` (up to 10 s), `confirm`
  (R-009), `resume` (R-010), `run_job` and `save_job` (R-018).
- R-003: Calls run one at a time, in the order they arrive.
  - AC-001: Given an agent sends several calls together, when one fails, then the calls sent
    with it that come after it do not run, and their results say so.
    Why: the agent planned them on the first one working.
- R-004: A call that needs a missing macOS permission does nothing and returns a message
  naming it. `pilotos check` lists the permissions and whether each is granted.
  - AC-002: Given Accessibility is not granted, when a tool is called, then nothing happens
    and the message names Accessibility.
- R-022: Every push to `main` that passes its tests becomes a GitHub release with a prebuilt
  binary, and `pilotos --version` names that release. `install.sh` installs the latest one
  without Rust, and installs nothing if the download does not match its checksum.

### Reading

- R-005: An element id always means the same element. If that element is gone, or the app
  now uses it for something with another name, nothing is done and the result says so.
  - AC-004: Given nothing was listed with an id, when `press` is called with it, then
    nothing is pressed and the result says the id is unknown.
- R-006: A compact snapshot leaves out invisible, zero-size and decorative elements and
  caps at 400 elements, saying how many were left out.
- R-019: A snapshot shows which elements belong together. A row without a label is named by
  the first text in it. A toolbar, list, table or other group without a label is listed if it
  holds at least two listed elements, and a plain group only if something is beside it. These
  unnamed holders do not count towards the cap of R-006.
  Why: in a flat list nobody can tell which of ten Like buttons belongs to which post.
- R-020: A snapshot of the focused window also names the app's menus and its other windows and
  panels. `snapshot` and `find` read one of those when told its title or id. A name is never
  looked up in another window by itself: if it is only there, nothing is done and the result
  says where it is.
  Why: all of an app must be in reach, and a Save in the wrong window must not be pressed.
- R-014: PilotOS never captures the screen and never asks for the Screen Recording
  permission. For an app that gives no AX data, `snapshot` says so.

### Acting

- R-015: An element can be named as people see it (Save, button "Save", text area) instead
  of by id. What is in view is searched first, and only then what is scrolled out of view. A
  named element is waited for, up to 3 s. If the name fits several, nothing is done and the
  result lists them.
  Why: naming saves the round trip that reads ids, and guessing would press the wrong one.
- R-016: `run_code` runs a JavaScript function body that calls the other tools as
  `await tools.<name>(args)`. It returns the script's return value and logs, and then what
  changed in the app since the agent last read it.
  Why: a round trip to the agent takes over a second, and a step in PilotOS milliseconds.
- R-017: A script reaches nothing but `tools` and `console`, and is limited to 30 s of its
  own running time, 200 calls, 64 MB and 100 KiB of output. All safety rules hold in it.
- R-008: PilotOS acts in the background. Keys go straight to the app the agent works in,
  the pointer never moves, and the app the user has in front stays there unless the agent
  is told to bring one to the front.
- R-021: Text for an element goes only to the window that holds it. If the app does not give
  that window the keyboard, nothing is typed.
- R-018: An agent can save a script that worked as a job, with a name and a sentence on what
  it does, and the user is asked to allow it. `pilotos run <name> [words]` runs it without an
  agent, `pilotos jobs` lists the jobs, and `run_job` runs one for an agent. The script finds
  the words in `args`. All safety rules hold. A job is a file the user can read and change,
  `~/.config/pilotos/jobs/<name>.js`, and its name cannot lead out of that folder.
  Why: most of a job's time is the agent thinking, and a known job needs none.

### Safety

- R-007: Password fields (`AXSecureTextField`) are listed without their value, and PilotOS
  never types into one: `type_text`, `set_value` and single keys are refused.
  Why: PilotOS cannot see whether a password came from the user or from the agent.
- R-009: PilotOS itself asks the user, in a macOS dialog, before it presses something
  labelled as consequential (send, delete, buy, pay, post and the like, in English, Bahasa
  Indonesia and Chinese), chooses such a menu command, or presses Return on such a default
  button. The agent can ask the same way with `confirm`. No answer in 60 s means no. Return
  in the dialog means no.
  Why: this must hold even if the agent forgets to ask or was tricked by text on a screen.
- R-010: Esc, pressed by the user in any app while a call runs or within 10 s after one,
  stops PilotOS within 200 ms, a running script included. Every later call is refused until
  the agent calls `resume` and the user allows it in a dialog. An Esc that PilotOS itself
  sends does not count.
  - AC-005: Given a call is waiting, when the user presses Esc, then the call returns
    within 200 ms and the next call does nothing.

### Later, optional

- R-011: A menu bar app with a hotkey input bar passes what the user types to an agent.
- R-012: Push-to-talk: speech is transcribed on the Mac (English, Bahasa Indonesia and
  Mandarin) and passed to an agent.
- R-013: While calls run, a click-through overlay shows the current step and a box around
  the element about to be acted on.

## Success criteria

- SC-001: From Claude Code, "open TextEdit and type hello" takes at most two rounds and
  under 5 s.
- SC-002: `snapshot`, `press` and `set_value` on a normal window each take under 100 ms.
- SC-003: A script that makes a new TextEdit document and types a word takes under 400 ms, of
  which TextEdit itself needs over 100 ms. Only keys are
  followed by a wait, until the app is quiet for 25 ms.

- SC-004: A saved job that makes a new TextEdit document with a list takes under 500 ms from
  the command to the end.

## Assumptions

- AS-001: macOS 14 or later on Apple silicon.
- AS-002: macOS grants the permissions to the app the agent runs in (the terminal).
