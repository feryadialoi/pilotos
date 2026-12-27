<div align="center">

# 🧑‍✈️ PilotOS

**Lets your AI agents drive your Mac, fast and in the background.**

![Rust 2024](https://img.shields.io/badge/rust-2024-b7410e?logo=rust)
![macOS 14+](https://img.shields.io/badge/platform-macOS%2014%2B-lightgrey?logo=apple)
![MCP](https://img.shields.io/badge/MCP-server-8a63d2)
![MIT](https://img.shields.io/badge/license-MIT-61afef)

[Why PilotOS](#-why-pilotos) · [Install](#-install) · [Use it](#-use-it) · [Saved jobs](#-saved-jobs) · [Tools](#-tools) · [Safety](#-safety) · [Limits](#-limits)

</div>

## ✨ Why PilotOS

Most computer use works from pictures: take a screenshot, send it to the model, guess where to
click, and repeat. PilotOS reads apps the way a screen reader does, through the macOS
Accessibility API. The app itself says which buttons, fields and text it has, and PilotOS
operates them directly.

| | What you get |
|---|---|
| ⚡ **One round trip** | The agent sends a whole job as one script. "Open TextEdit and type hello" took 3.9 s in Claude Code, 3.0 s of it the model |
| 🎯 **Exact** | Elements are named as you see them (`Save`, `text area`). If a name fits several, nothing is pressed and the agent gets the list |
| 🫥 **In the background** | Keys go straight to the app. Your own app stays in front, and your pointer never moves |
| 🪶 **Small** | The agent reads text, and after each job only what changed. There are no screenshots |
| 🔌 **Any agent** | An MCP server, for Claude Code, Codex and others. It needs no API key and no login, and makes no network requests |

## 🚀 Install

You need macOS 14 or later on Apple silicon. The script downloads the
[latest release](https://github.com/feryadialoi/pilotos/releases/latest) and checks its SHA-256 sum.
Run it again to update.

```sh
curl -fsSL https://raw.githubusercontent.com/feryadialoi/pilotos/main/install.sh | sh -s -- --claude
```

| Option (`sh -s -- ...`) | Does |
|---|---|
| `--claude` | Also add it to Claude Code, for all your projects |
| `--codex` | Also add it to Codex |
| `--dir DIR` | Install into DIR (default: where pilotos already is, else `~/.local/bin`) |
| `--build` | Build `main` from source instead, with [Rust](https://rustup.rs) 1.95 or later |

For another MCP client, let it start `pilotos mcp`. From a clone, `./install.sh` builds the local
checkout.

macOS gives permissions to the app your agent runs in, which is usually your terminal. Turn both on
in System Settings > Privacy & Security, then restart the terminal:

- **Accessibility**, to read and operate apps
- **Input Monitoring**, so that Esc can stop an agent

`pilotos check` shows whether they are granted.

## 👣 Use it

Start a new session of your agent and say what you want:

> In TextEdit, make a new document with a shopping list of milk, eggs and rice, one per line.

The agent then sends something like this in one call:

```js
await tools.open_app({app: 'TextEdit'});
await tools.menu({path: ['File', 'New']});
await tools.type_text({target: 'text area', text: 'milk\neggs\nrice'});
```

## ⚡ Saved jobs

Most of the time goes to the agent thinking. For something you do often, let it work the job out
once and save it:

> Save that as the job shopping-list, so that I can give the items when I run it.

A dialog asks you to allow it. From then on it runs without an agent:

```sh
pilotos run shopping-list tea "olive oil" rice   # 320 to 440 ms, program start included
pilotos jobs                                     # lists your jobs
```

A job is a small script you can read and change, in `~/.config/pilotos/jobs`. Delete its file to
remove it. The safety rules below hold for jobs too.

## 🧰 Tools

| Tool | Does |
|---|---|
| `run_code` | Runs a JavaScript script that calls the other tools, and reports what changed |
| `open_app` | Opens an app in the background, or in front if asked |
| `snapshot` | Lists what the focused window or another one shows, as a tree, and the app's windows and menus |
| `find` | Finds elements by label or kind in a window, also those scrolled out of view |
| `press` | Presses a button, link or check box, or selects a row |
| `set_value` | Replaces the value of a field at once |
| `type_text`, `key` | Type text, or press a key or shortcut, in that app only |
| `menu` | Runs a menu bar command without opening the menu |
| `scroll`, `wait_for` | Scroll an area, or wait until a text appears |
| `save_job`, `run_job` | Save a script that worked, or run a saved one |
| `confirm`, `resume` | Ask you to allow something, or to go on after you pressed Esc |

## 🛟 Safety

PilotOS operates your real Mac with your real accounts. These rules are in PilotOS itself, so they
hold even if the agent forgets them:

- **It asks you first.** Before it presses a button or menu command labelled like Send, Delete, Buy
  or Post (in English, Indonesian or Chinese), a macOS dialog asks you. No answer means no.
- **It never fills in passwords.** Password fields are listed without their value, and typing into
  them is refused.
- **Esc stops it**, from any app, while it works and for 10 seconds after. It goes on only when you
  allow it.

They have limits. PilotOS knows a risky button by its label, so a button with an icon and no label,
or with an unusual word, is pressed without asking. Text on a screen can also try to trick an agent.
Watch it when something important is open.

## 🚧 Limits

- It works only with apps that describe themselves to the Accessibility API. Games and drawings do
  not, and some apps show only part: in Spotify, the menu bar works and the page does not.
- It cannot drag or right-click.
- An app in the background can switch off menu commands for its windows, such as Close and Save. The
  agent is told so and can bring the app to the front.
- An app may still come to the front by itself. PilotOS then puts yours back.

## 📄 License

[MIT](LICENSE). The requirements are in [specs/pilotos.md](specs/pilotos.md).
