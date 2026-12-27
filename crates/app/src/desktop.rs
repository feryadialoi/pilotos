//! Does what an agent asks on the real Mac, in the background.
//!
//! All of it happens on one thread, in order: AX calls block, and their events arrive on the run
//! loop of the thread that asked for them.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pilotos_ax::mac::{
    Answer, AxError, Canceller, Done, Element, Waiter, Wake, explain, is_trusted,
};
use pilotos_ax::tree::{join, plain};
use pilotos_ax::{
    Entry, Found, Item, Node, Registry, Snapshot, compact, contains_text, name_of, names_row,
    search, window_item,
};
use pilotos_input::{Combo, type_text};
use serde_json::{Value, json};

use crate::apps::{self, App};
use crate::codemode;
use crate::jobs::Jobs;
use crate::risk::has_consequences;
use crate::tools::{Action, Direction, MAX_WAIT_SECONDS};

/// Keys have arrived once the app reports no change for this long.
const KEYS_QUIET: Duration = Duration::from_millis(25);
const SETTLE_LIMIT: Duration = Duration::from_millis(600);
/// The same before a report of what changed.
const REPORT_QUIET: Duration = Duration::from_millis(30);
const REPORT_LIMIT: Duration = Duration::from_millis(250);
/// How long typed text may take to show up.
const TYPED_LIMIT: Duration = Duration::from_millis(800);
const FOCUS_LIMIT: Duration = Duration::from_millis(400);

const FRONT_LIMIT: Duration = Duration::from_secs(3);
const WINDOW_LIMIT: Duration = Duration::from_millis(1500);
/// How long a named element may take to appear.
const FIND_LIMIT: Duration = Duration::from_secs(3);
const ANSWER_LIMIT: Duration = Duration::from_secs(60);
const DEFAULT_WAIT_SECONDS: f64 = 5.0;
const MAX_FOUND: usize = 50;
/// Changes beyond this are counted, not listed.
const MAX_CHANGES: usize = 80;

const STOPPED: &str = "Stopped before it was done";
const PASSWORD: &str = "This is a password field. PilotOS never types into one. Nothing was typed. Ask \
                        the user to fill it in.";

/// What a call gives back.
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    /// For the agent to read.
    pub text: String,
    /// For a script, if it is more than the text.
    pub data: Option<Value>,
    pub failed: bool,
}

impl Output {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            data: None,
            failed: false,
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self {
            failed: true,
            ..Self::text(text)
        }
    }
}

type Result<T = Output> = std::result::Result<T, String>;

/// What the app may still be busy with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Pending {
    #[default]
    Nothing,
    /// An action asked of it through the Accessibility API.
    Request,
    /// Keys sent to it.
    Keys,
}

pub struct Desktop {
    /// The agent's name, for the dialogs.
    agent: Arc<Mutex<String>>,
    jobs: Jobs,
    waiter: Waiter,
    registry: Registry<<Element as Node>::Key, Element>,
    /// The app the agent works in.
    target: Option<App>,
    pending: Pending,
    /// Whether the running call was told to bring an app to the front.
    asked_for_front: bool,
    /// The lines the agent last read of each app, by id.
    shown: HashMap<i32, HashMap<String, String>>,
}

impl Desktop {
    pub fn new(agent: Arc<Mutex<String>>) -> Self {
        Self {
            agent,
            jobs: Jobs::open(),
            waiter: Waiter::new(),
            registry: Registry::default(),
            target: None,
            pending: Pending::Nothing,
            asked_for_front: false,
            shown: HashMap::new(),
        }
    }

    pub fn canceller(&self) -> Canceller {
        self.waiter.canceller()
    }

    pub fn act(&mut self, action: Action) -> Output {
        if let Some(message) = missing_permission(is_trusted()) {
            return Output::error(message);
        }
        let user_app = apps::frontmost();
        self.asked_for_front = false;
        let output = match action {
            Action::RunCode { code } => self.run_code(&code),
            Action::RunJob { name: None, .. } => Ok(Output::text(self.jobs.summary())),
            Action::RunJob {
                name: Some(name),
                words,
            } => match self.jobs.script(&name, &words) {
                Ok(script) => self.run_code(&script),
                Err(error) => Err(error),
            },
            Action::SaveJob { name, about, code } => self.save_job(&name, &about, &code),
            Action::Snapshot { app, window: None } => {
                self.snapshot(app.as_deref()).map(|(app, snapshot)| {
                    self.remember(&app, &snapshot);
                    self.snapshot_output(&app, &snapshot)
                })
            }
            action => self.step(action),
        };
        if let Some(user_app) = user_app {
            self.keep_in_front(&user_app);
        }
        output.unwrap_or_else(Output::error)
    }

    fn keep_in_front(&mut self, user_app: &App) {
        let Some(app) = self.target.clone().filter(|app| app != user_app) else {
            return;
        };
        if self.asked_for_front || self.settle().is_err() {
            return;
        }
        if Element::app(app.pid).is_frontmost() {
            let _ = Element::app(user_app.pid).bring_to_front(); // nothing better is left to try
        }
    }

    /// Puts the keyboard focus of its app on an element.
    fn focus(&self, node: &Element) -> Result<bool> {
        if node.is_focused() {
            return Ok(true);
        }
        // Pressing a web field focuses it. Setting the focus works too, but brings its app to the
        // front.
        if node.can("AXPress")
            && node.perform("AXPress").is_ok()
            && self.wait_until(FOCUS_LIMIT, || node.is_focused())?
        {
            return Ok(true);
        }
        Ok(node.focus().is_ok() && self.wait_until(FOCUS_LIMIT, || node.is_focused())?)
    }

    /// Makes the window around an element the one of its app that gets the keys. Returns whether it is.
    fn enter_window(&self, node: &Element) -> Result<bool> {
        let (_, app) = self.target()?;
        let has_it = || {
            app.focused_element().as_ref() == Some(node)
                || app
                    .focused_window()
                    .is_none_or(|window| node.is_in(&window))
        };
        if has_it() {
            return Ok(true);
        }
        if let Some(window) = node.window() {
            window.make_main();
        }
        self.wait_until(FOCUS_LIMIT, has_it)
    }

    /// Does one thing, for the agent or for its script.
    fn step(&mut self, action: Action) -> Result {
        match action {
            Action::OpenApp { app, front } => self.open_app(&app, front),
            Action::Snapshot { app, window: None } => {
                let (app, snapshot) = self.snapshot(app.as_deref())?;
                Ok(self.snapshot_output(&app, &snapshot))
            }
            Action::Snapshot {
                app,
                window: Some(name),
            } => {
                let app = self.app_to_read(app.as_deref())?;
                let window = self.window_named(&name, &app)?;
                let snapshot = compact(&window, app.pid, &mut self.registry);
                Ok(self.snapshot_output(&app, &snapshot))
            }
            Action::Find { text, window } => self.find(&text, window.as_deref()),
            Action::Press { target } => self.press(&target),
            Action::SetValue { target, text } => self.set_value(&target, &text),
            Action::TypeText { text, target } => self.type_text(&text, target.as_deref()),
            Action::Key { combo, repeat } => self.key(&combo, repeat.unwrap_or(1)),
            Action::Menu { path } => self.menu(&path),
            Action::Scroll {
                direction,
                pages,
                target,
            } => self.scroll(direction, pages.unwrap_or(1.0), target.as_deref()),
            Action::WaitFor { text, seconds } => {
                self.wait_for(&text, seconds.unwrap_or(DEFAULT_WAIT_SECONDS))
            }
            Action::Confirm { action } => {
                self.confirm(&action)?;
                Ok(Output::text("The user allowed it."))
            }
            Action::Resume {} => Ok(Output::text("You were not stopped. Go on.")),
            Action::RunCode { .. } | Action::RunJob { .. } | Action::SaveJob { .. } => {
                Err("A script cannot run or save other scripts".into())
            }
        }
    }

    fn run_code(&mut self, code: &str) -> Result {
        let mut output = self.run_script(code);
        if self.target.is_some()
            && !self.waiter.canceller().is_cancelled()
            && self.calm_down().is_ok()
            && let Ok((app, snapshot)) = self.snapshot(None)
        {
            output.text.push_str(&self.changes(&app, &snapshot));
            self.remember(&app, &snapshot);
        }
        Ok(output)
    }

    /// Runs a script and gives back what it returned and logged.
    fn run_script(&mut self, code: &str) -> Output {
        let canceller = self.canceller();
        let stopped = canceller.clone();
        let outcome = codemode::run(
            code,
            move || stopped.is_cancelled(),
            &mut |name, arguments| {
                if canceller.is_cancelled() {
                    return Err(STOPPED.into()); // even if the script catches errors
                }
                let output = self.step(Action::parse(name, &arguments)?)?;
                Ok(output.data.unwrap_or(Value::String(output.text)))
            },
        );
        let mut text = String::new();
        if let Some(error) = &outcome.error {
            text.push_str(&format!(
                "The script failed after {} calls: {error}\n",
                outcome.tool_calls
            ));
        }
        if let Some(result) = outcome.result.filter(|result| !result.is_null()) {
            match result {
                Value::String(result) => text.push_str(&result),
                result => text.push_str(&result.to_string()),
            }
            text.push('\n');
        }
        text.push_str(&outcome.logs);
        Output {
            text,
            data: None,
            failed: outcome.error.is_some(),
        }
    }

    /// Runs a saved job for the user. It reports no changes: nobody has to read them.
    pub fn run_job(&mut self, script: &str) -> Output {
        if let Some(message) = missing_permission(is_trusted()) {
            return Output::error(message);
        }
        let user_app = apps::frontmost();
        let output = self.run_script(script);
        if let Some(user_app) = user_app {
            self.keep_in_front(&user_app);
        }
        output
    }

    /// Saves a job if the user allows it, because it can run later with nobody watching.
    fn save_job(&self, name: &str, about: &str, code: &str) -> Result {
        let what = if self.jobs.exists(name)? {
            "Replace the saved job"
        } else {
            "Save the job"
        };
        self.confirm(&format!(
            "{what} \"{name}\"? {about}\n\nIt can then run without an agent."
        ))?;
        let path = self.jobs.save(name, about, code)?;
        Ok(Output::text(format!(
            "Saved. The user can run it with: pilotos run {name}\nIts file is {}",
            path.display()
        )))
    }

    fn remember(&mut self, app: &App, snapshot: &Snapshot) {
        let lines = snapshot
            .items
            .iter()
            .chain(&snapshot.others)
            .map(|item| (item.id.clone(), item.line()));
        self.shown.insert(app.pid, lines.collect());
    }

    /// What the agent has not read yet: the whole window the first time, and then the differences.
    fn changes(&self, app: &App, snapshot: &Snapshot) -> String {
        let Some(shown) = self.shown.get(&app.pid) else {
            return format!("{} now shows:\n{}", app.name, cut(&snapshot.text()));
        };
        let mut lines = Vec::new();
        for item in &snapshot.items {
            let line = item.line();
            match shown.get(&item.id) {
                Some(old) if *old == line => {}
                Some(_) => lines.push(format!("~ {line}")),
                None => lines.push(format!("+ {}{line}", " ".repeat(item.depth))),
            }
        }
        for item in &snapshot.others {
            if !shown.contains_key(&item.id) {
                lines.push(format!("+ {} (another window)", item.line()));
            }
        }
        let gone = shown.iter().filter(|(id, _)| {
            let mut all = snapshot.items.iter().chain(&snapshot.others);
            !all.any(|item| item.id == **id)
        });
        let mut gone: Vec<_> = gone.map(|(_, line)| format!("- {line}")).collect();
        gone.sort_by_key(|line| (line.len(), line.clone())); // by number of the id, roughly
        if gone.len() > 10 {
            let more = gone.len() - 10;
            gone.truncate(10);
            gone.push(format!("- and {more} more"));
        }
        lines.extend(gone);
        if lines.is_empty() {
            return format!("Nothing changed in {}.", app.name);
        }
        format!(
            "Changed in {} (+ new, ~ changed, - gone):\n{}",
            app.name,
            cut(&lines.join("\n"))
        )
    }

    /// Asks the user in a dialog. Anything but a clear yes is an error.
    fn confirm(&self, what: &str) -> Result<()> {
        match self.ask(what, "Allow") {
            Answer::Yes => Ok(()),
            Answer::No => {
                Err("The user did not allow it. Nothing was done. Do not try another way.".into())
            }
            Answer::Cancelled => Err(STOPPED.into()),
        }
    }

    pub fn ask_to_resume(&self) -> bool {
        let what = "You stopped it with Esc. Let it go on operating your Mac?";
        self.ask(what, "Go On") == Answer::Yes
    }

    fn ask(&self, what: &str, allow: &str) -> Answer {
        let agent = self
            .agent
            .lock()
            .map_or_else(|_| "An agent".into(), |agent| agent.clone());
        let header = format!("{agent} needs your OK");
        self.waiter.ask(&header, what, allow, ANSWER_LIMIT)
    }

    fn aim_at(&mut self, app: App) {
        self.waiter.watch(app.pid);
        self.target = Some(app);
    }

    /// The app the agent works in, or an error that says how to choose one.
    fn target(&self) -> Result<(App, Element)> {
        let app = self
            .target
            .clone()
            .ok_or("No app is chosen yet. Call open_app or snapshot first.")?;
        let element = Element::app(app.pid);
        Ok((app, element))
    }

    /// Checks again on every change the app reports, until `ready` or the time is up.
    fn wait_until(&self, limit: Duration, mut ready: impl FnMut() -> bool) -> Result<bool> {
        let end = Instant::now() + limit;
        loop {
            if ready() {
                return Ok(true);
            }
            let left = end.saturating_duration_since(Instant::now());
            match self.waiter.next_change(left) {
                Wake::Changed => {}
                Wake::TimeUp => return Ok(ready()),
                Wake::Cancelled => return Err(STOPPED.into()),
            }
        }
    }

    /// Lets the app finish what it was told last. Every action does this first, so that it meets the
    /// window that came of the one before.
    fn settle(&mut self) -> Result<()> {
        let wake = match std::mem::take(&mut self.pending) {
            Pending::Nothing => return Ok(()),
            Pending::Request => {
                // An app answers in order: once this question is answered, the action before it is
                // done, a new window included.
                if let Some(app) = &self.target {
                    Element::app(app.pid).focused_window();
                }
                return Ok(());
            }
            // Keys take another way into the app than questions do, which could overtake them.
            Pending::Keys => self.waiter.settle(KEYS_QUIET, SETTLE_LIMIT),
        };
        match wake {
            Wake::Cancelled => Err(STOPPED.into()),
            _ => Ok(()),
        }
    }

    /// Lets values that follow an action catch up, so that a report of what changed is complete.
    fn calm_down(&mut self) -> Result<()> {
        if self.pending != Pending::Nothing {
            self.settle()?;
            if self.waiter.settle(REPORT_QUIET, REPORT_LIMIT) == Wake::Cancelled {
                return Err(STOPPED.into());
            }
        }
        Ok(())
    }

    fn open_app(&mut self, name: &str, front: bool) -> Result {
        let app = match apps::running(name) {
            // Opening it again would bring back a window the user closed.
            Some(app) if !front && Element::app(app.pid).focused_window().is_some() => app,
            _ => apps::open(name, front)?,
        };
        let element = Element::app(app.pid);
        if self.target.as_ref() != Some(&app) {
            element.request_tree();
            self.aim_at(app.clone());
        }
        self.pending = Pending::Request;
        self.asked_for_front |= front;
        if front && !element.is_frontmost() {
            let _ = element.bring_to_front(); // whether it worked shows below
            if !self.wait_until(FRONT_LIMIT, || element.is_frontmost())? {
                return Err(format!("{} did not come to the front", app.name));
            }
        }
        let has_window = self.wait_until(WINDOW_LIMIT, || element.focused_window().is_some())?;
        Ok(Output::text(if has_window {
            format!("{} is open.", app.name)
        } else {
            format!(
                "{} is open but shows no window. Its File menu may open one.",
                app.name
            )
        }))
    }

    /// The app to take a snapshot of, once it has done what it was told last.
    fn app_to_read(&mut self, name: Option<&str>) -> Result<App> {
        let app = match name {
            Some(name) => apps::running(name)
                .ok_or_else(|| format!("{name} is not open. Use open_app to open it."))?,
            None => self
                .target
                .clone()
                .or_else(apps::frontmost)
                .ok_or("No app is in front")?,
        };
        let element = Element::app(app.pid);
        if self.target.as_ref() != Some(&app) {
            element.request_tree();
            self.aim_at(app.clone());
        }
        self.settle()?;
        Ok(app)
    }

    /// What the focused window shows, and which other windows there are.
    fn snapshot(&mut self, name: Option<&str>) -> Result<(App, Snapshot)> {
        let app = self.app_to_read(name)?;
        let element = Element::app(app.pid);
        let focused = element.focused_window();
        let mut snapshot = focused.as_ref().map_or_else(Snapshot::default, |window| {
            compact(window, app.pid, &mut self.registry)
        });
        snapshot.others = self
            .other_windows(&app, focused.as_ref())
            .into_iter()
            .map(|(_, item)| item)
            .collect();
        Ok((app, snapshot))
    }

    fn other_windows(&mut self, app: &App, focused: Option<&Element>) -> Vec<(Element, Item)> {
        Element::app(app.pid)
            .windows()
            .into_iter()
            // A sheet can be the focused window, and then the window under it is no other one.
            .filter(|window| focused.is_none_or(|focused| !focused.is_in(window)))
            .filter_map(|window| {
                let item = window_item(&window, app.pid, &mut self.registry)?;
                Some((window, item))
            })
            .collect()
    }

    /// A window of the app by its title or id.
    fn window_named(&mut self, name: &str, app: &App) -> Result<Element> {
        let windows = self.other_windows(app, None);
        let named: Vec<_> = windows
            .iter()
            .filter(|(_, item)| item.id == name || fit(name, &item.kind, &item.label).is_some())
            .collect();
        if let [(window, _)] = named.as_slice() {
            return Ok(window.clone());
        }
        let problem = if named.is_empty() {
            format!("{} has no window named {name:?}.", app.name)
        } else {
            format!("{} windows are named {name:?}. Use the id.", named.len())
        };
        let lines: Vec<_> = windows.iter().map(|(_, item)| item.line()).collect();
        Err(format!("{problem} It has:\n{}", lines.join("\n")))
    }

    /// Says where else in the app there is something the focused window lacks, or nothing.
    fn elsewhere(&mut self, app: &App, wanted: impl Fn(&str, &str) -> bool) -> String {
        let focused = Element::app(app.pid).focused_window();
        let mut lines = Vec::new();
        for (window, item) in self.other_windows(app, focused.as_ref()) {
            let left = 8_usize.saturating_sub(lines.len());
            if left == 0 {
                break;
            }
            let found = search(&window, app.pid, &mut self.registry, false, left, |k, l| {
                wanted(k, l)
            });
            let place = item.line();
            lines.extend(found.iter().map(|found| match found.item.line() {
                line if line == place => line, // the window itself
                line => format!("{line} (in {place})"),
            }));
        }
        if lines.is_empty() {
            return String::new();
        }
        format!("\nIn another window, by id:\n{}", lines.join("\n"))
    }

    fn snapshot_output(&self, app: &App, snapshot: &Snapshot) -> Output {
        let in_front = Element::app(app.pid).is_frontmost();
        let place = if in_front {
            "in front"
        } else {
            "in the background"
        };
        let menus = Element::app(app.pid)
            .menu_bar()
            .map_or_else(Vec::new, |bar| menu_items(&bar));
        let mut text = match snapshot.items.len() {
            0 => format!(
                "{} is {place} and no window of it has the focus.\n{}",
                app.name,
                snapshot.text()
            ),
            1 => format!(
                "{} is {place}, but it does not tell the Accessibility API what its window shows. If \
                 that stays so, PilotOS cannot operate it: tell the user.\n{}",
                app.name,
                snapshot.text()
            ),
            _ => format!("{} is {place}.\n{}", app.name, snapshot.text()),
        };
        if !menus.is_empty() {
            text.push_str(&format!("Menus: {}\n", titles(&menus)));
        }
        let menus: Vec<_> = menus.iter().map(|(title, _)| title.as_str()).collect();
        let elements: Vec<_> = snapshot.items.iter().map(to_json).collect();
        let others: Vec<_> = snapshot.others.iter().map(to_json).collect();
        Output {
            text,
            data: Some(json!({
                "app": app.name,
                "in_front": in_front,
                "elements": elements,
                "other_windows": others,
                "menus": menus,
                "out_of_view": snapshot.out_of_view,
                "left_out": snapshot.left_out,
            })),
            failed: false,
        }
    }

    fn find(&mut self, text: &str, place: Option<&str>) -> Result {
        let wanted = plain(text);
        if wanted.is_empty() {
            return Err("Say what to find".into());
        }
        self.settle()?;
        let (app, element) = self.target()?;
        let window = match place {
            Some(name) => self.window_named(name, &app)?,
            None => window(&app, &element)?,
        };
        let has = |kind: &str, label: &str| plain(&join(kind, label)).contains(&wanted);
        let found = search(&window, app.pid, &mut self.registry, true, MAX_FOUND, has);
        if found.is_empty() {
            let (inside, hint) = match place {
                Some(name) => (format!("the window {name:?} of "), String::new()),
                None => ("the focused window of ".into(), self.elsewhere(&app, has)),
            };
            return Ok(Output {
                data: Some(json!([])),
                ..Output::text(format!(
                    "Nothing in {inside}{} has {text:?}.{hint}",
                    app.name
                ))
            });
        }
        let data = found.iter().map(|found| {
            let mut item = to_json(&found.item);
            item["inside"] = json!(found.inside);
            item
        });
        Ok(Output {
            data: Some(data.collect()),
            ..Output::text(list(&found))
        })
    }

    fn resolve(&mut self, target: &str) -> Result<(Entry<Element>, App)> {
        if Registry::<(), ()>::is_id(target) {
            return self.by_id(target);
        }
        let (app, element) = self.target()?;
        let mut found = Vec::new();
        let mut registry = std::mem::take(&mut self.registry);
        let waited = self.wait_until(FIND_LIMIT, || {
            let Some(window) = element.focused_window() else {
                return false;
            };
            // What is in view first: it is what people mean, and reading a long page takes longer.
            for whole in [false, true] {
                let all = search(
                    &window,
                    app.pid,
                    &mut registry,
                    whole,
                    MAX_FOUND,
                    |kind, label| fit(target, kind, label).is_some(),
                );
                found = best(all, target);
                if !found.is_empty() {
                    return true;
                }
            }
            false
        });
        self.registry = registry;
        waited?;
        match found.as_slice() {
            [one] => {
                let id = one.item.id.clone();
                self.by_id(&id)
            }
            [] => Err(self.nothing_named(target, &app, &element)),
            several => Err(format!(
                "{} elements are named {target:?}. Nothing was done. Use the id of the right one:\n{}",
                several.len(),
                list(several)
            )),
        }
    }

    fn nothing_named(&mut self, target: &str, app: &App, element: &Element) -> String {
        let wanted = plain(target);
        let words: Vec<_> = wanted
            .split(|letter: char| !letter.is_alphanumeric())
            .filter(|word| word.chars().count() > 2)
            .collect();
        let shared = |kind: &str, label: &str| {
            let name = plain(&join(kind, label));
            words.iter().filter(|word| name.contains(**word)).count()
        };
        let mut similar = element.focused_window().map_or_else(Vec::new, |window| {
            search(
                &window,
                app.pid,
                &mut self.registry,
                true,
                500,
                |kind, label| shared(kind, label) > 0,
            )
        });
        similar.sort_by_key(|found| Reverse(shared(&found.item.kind, &found.item.label)));
        similar.truncate(8);
        let hint = if similar.is_empty() {
            "Take a snapshot to see what is there.".to_owned()
        } else {
            format!("Similar:\n{}", list(&similar))
        };
        let elsewhere = self.elsewhere(app, |kind, label| fit(target, kind, label).is_some());
        format!(
            "Nothing in the focused window of {} is named {target:?}. Nothing was done. \
             {hint}{elsewhere}",
            app.name
        )
    }

    fn by_id(&mut self, id: &str) -> Result<(Entry<Element>, App)> {
        let entry = self
            .registry
            .get(id)
            .map_err(|error| error.to_string())?
            .clone();
        // An app may use an element again for something else, as lists do with their rows.
        match name_of(&entry.node) {
            Some(name) if name == entry.name => {}
            Some(name) => {
                return Err(format!(
                    "{id} was {} and is now {name}. Nothing was done. Take a new snapshot.",
                    entry.name
                ));
            }
            None => {
                return Err(format!(
                    "{} ({id}) is no longer there. Nothing was done. Take a new snapshot.",
                    entry.name
                ));
            }
        }
        if !entry.node.is_enabled() {
            return Err(format!(
                "{} ({id}) is disabled. Nothing was done.",
                entry.name
            ));
        }
        let app = match &self.target {
            Some(app) if app.pid == entry.pid => app.clone(),
            _ => apps::by_pid(entry.pid).ok_or("That app is no longer open")?,
        };
        self.aim_at(app.clone());
        Ok((entry, app))
    }

    fn press(&mut self, target: &str) -> Result {
        self.settle()?;
        let (Entry { node, name, .. }, app) = self.resolve(target)?;
        // A row is often pressed through the text or the cell in it.
        let node = names_row(&node).unwrap_or(node);
        self.allow_press(&node.names(), &app)?;
        self.pending = Pending::Request;
        let around: Vec<_> = std::iter::successors(Some(node), Element::parent)
            .take(6)
            .collect();
        for action in ["AXPress", "AXConfirm", "AXOpen"] {
            // What holds a label can often be pressed when the label itself cannot.
            if let Some(element) = around.iter().take(4).find(|element| element.can(action)) {
                return self.try_to(|| element.perform(action), &name, "Pressed");
            }
        }
        if let Some(row) = around.iter().find(|element| element.is_row()) {
            return self.try_to(|| row.select(), &name, "Selected the row of");
        }
        Err(format!(
            "{name} cannot be pressed through the Accessibility API. Nothing was done. A menu command \
             or a keyboard shortcut may do the same."
        ))
    }

    /// Acts, and does not take the app's word for a failure: Finder opens a folder of its sidebar and
    /// says that it cannot. An agent that believes this does it twice.
    fn try_to(
        &self,
        act: impl FnOnce() -> std::result::Result<Done, AxError>,
        name: &str,
        did: &str,
    ) -> Result {
        self.waiter.settle(Duration::ZERO, Duration::ZERO); // forgets what changed before
        let done = act();
        if let Err(error) = done
            && self.waiter.next_change(FOCUS_LIMIT) == Wake::Changed
        {
            return Ok(Output::text(format!(
                "{did} {name}. The app answered that {}, but it changed right after: check that the \
                 result is what you want before you do it again.",
                explain(error)
            )));
        }
        finish(done, name, did)
    }

    /// Asks the user first if one of these names of an element promises consequences.
    fn allow_press(&self, names: &[String], app: &App) -> Result<()> {
        match names.iter().find(|name| has_consequences(name)) {
            Some(name) => self.confirm(&format!("Press {name} in {}?", app.name)),
            None => Ok(()),
        }
    }

    fn set_value(&mut self, target: &str, text: &str) -> Result {
        self.settle()?;
        let (entry, _) = self.resolve(target)?;
        let (node, name) = (entry.node, entry.name);
        if entry.secure || node.is_secure() {
            return Err(PASSWORD.into());
        }
        self.pending = Pending::Request;
        let before = node.value();
        let done = node
            .set_value(text)
            .map_err(|error| format!("Could not set {name}: {}. Try type_text.", explain(error)))?;
        let after = node.value();
        if done == Done::Yes && after == before && after.as_deref() != Some(text) {
            return Err(format!("{name} did not take the value. Use type_text."));
        }
        Ok(Output::text(format!("Set {name}.")))
    }

    fn type_text(&mut self, text: &str, target: Option<&str>) -> Result {
        self.settle()?;
        if let Some(target) = target {
            let (entry, _) = self.resolve(target)?;
            if entry.secure {
                return Err(PASSWORD.into());
            }
            let node = entry.node;
            // An element takes the focus only once its window has the keyboard.
            let entered = self.enter_window(&node)?;
            let focused = self.focus(&node)?;
            if !focused {
                return Err(format!(
                    "{} does not take the keyboard. Nothing was typed.",
                    entry.name
                ));
            }
            if !entered && !self.enter_window(&node)? {
                return Err(format!(
                    "{} is in a window that does not get the keyboard. Nothing was typed. Try \
                     set_value.",
                    entry.name
                ));
            }
        }
        let (app, element) = self.target()?;
        let field = element.focused_element();
        if field.as_ref().is_some_and(Element::is_secure) {
            return Err(PASSWORD.into());
        }
        if text.contains(['\n', '\r']) {
            self.allow_return(&app, &element)?;
        }
        let before = field.as_ref().and_then(Element::value);
        self.pending = Pending::Keys;
        let canceller = self.waiter.canceller();
        let finished = type_text(app.pid, text, || {
            // Tab in the text can move on to a password field.
            canceller.is_cancelled() || focus_is_secure(&element)
        });
        if !finished {
            return Err(
                "Stopped at a password field or by the user, so only a part was typed.".into(),
            );
        }
        if let Some(field) = field.filter(|_| before.is_some() && !text.is_empty())
            && !self.wait_until(TYPED_LIMIT, || field.value() != before)?
        {
            return Err(format!(
                "Typed it, but {} shows no change. It may ignore keys in the background: check, and \
                 if so open it with front: true.",
                app.name
            ));
        }
        Ok(Output::text(format!("Typed it in {}.", app.name)))
    }

    fn key(&mut self, combo: &str, repeat: u32) -> Result {
        let keys = Combo::parse(combo)?;
        self.settle()?;
        let (app, element) = self.target()?;
        if keys.types_a_character() && focus_is_secure(&element) {
            return Err(PASSWORD.into());
        }
        if keys.presses_a_button() {
            self.allow_return(&app, &element)?;
        }
        self.pending = Pending::Keys;
        for _ in 0..repeat.clamp(1, 100) {
            if self.waiter.canceller().is_cancelled() {
                return Err(STOPPED.into());
            }
            keys.press(app.pid);
        }
        Ok(Output::text(format!("Pressed {combo} in {}.", app.name)))
    }

    /// Asks the user first if Return or Space would press a button with consequences.
    fn allow_return(&self, app: &App, element: &Element) -> Result<()> {
        let default = element
            .focused_window()
            .and_then(|window| window.default_button());
        let names: Vec<_> = [default, element.focused_element()]
            .into_iter()
            .flatten()
            .filter_map(|button| name_of(&button))
            .collect();
        self.allow_press(&names, app)
    }

    fn menu(&mut self, path: &[String]) -> Result {
        self.settle()?;
        let (app, element) = self.target()?;
        let bar = element
            .menu_bar()
            .ok_or_else(|| format!("{} has no menu bar", app.name))?;
        let mut items = menu_items(&bar);
        let mut chosen: Option<(Element, String)> = None;
        for step in path {
            let wanted = plain(step);
            let Some((title, item)) = items.iter().find(|(title, _)| plain(title) == wanted) else {
                return Err(format!(
                    "There is no {step:?} in {}. Nothing was done. It has: {}",
                    chosen
                        .as_ref()
                        .map_or("the menu bar", |(_, title)| title.as_str()),
                    titles(&items)
                ));
            };
            chosen = Some((item.clone(), title.clone()));
            items = menu_items(item);
        }
        let Some((item, title)) = chosen.filter(|_| items.is_empty()) else {
            return Ok(Output {
                data: Some(items.iter().map(|(title, _)| title.as_str()).collect()),
                ..Output::text(titles(&items))
            });
        };
        if !item.is_enabled() {
            return Err(format!(
                "{title:?} is disabled now. Nothing was done. An app in the background can switch \
                 off the commands for its windows. If the command should work now, call open_app with \
                 front: true and then this again. To close a window, press \"close window\"."
            ));
        }
        self.allow_press(&[join("menu item", &title)], &app)?;
        self.pending = Pending::Request;
        finish(item.perform("AXPress"), &join("menu item", &title), "Chose")
    }

    fn scroll(&mut self, direction: Direction, pages: f64, target: Option<&str>) -> Result {
        self.settle()?;
        let node = match target {
            Some(target) => self.resolve(target)?.0.node,
            None => {
                let (app, element) = self.target()?;
                largest_scroll_area(&window(&app, &element)?)
                    .ok_or_else(|| format!("Nothing in {} scrolls", app.name))?
            }
        };
        let pages = pages.clamp(0.1, 1000.0);
        let (sideways, pages) = match direction {
            Direction::Down => (false, pages),
            Direction::Up => (false, -pages),
            Direction::Right => (true, pages),
            Direction::Left => (true, -pages),
        };
        self.pending = Pending::Request;
        match node.scroll(sideways, pages) {
            Some(true) => Ok(Output::text("Scrolled.")),
            Some(false) => Ok(Output::text("It is already at the end.")),
            None => Err(
                "Nothing here has a scroll bar: it may all be in view already. find and press reach \
                         what is out of view without scrolling."
                    .into(),
            ),
        }
    }

    fn wait_for(&mut self, text: &str, seconds: f64) -> Result {
        if text.trim().is_empty() {
            return Err("Say which text to wait for".into());
        }
        let (_, element) = self.target()?;
        let start = Instant::now();
        let limit = Duration::from_secs_f64(seconds.clamp(0.0, MAX_WAIT_SECONDS));
        let found = self.wait_until(limit, || {
            element
                .focused_window()
                .is_some_and(|window| contains_text(&window, text))
        })?;
        let waited = start.elapsed().as_secs_f64();
        if found {
            Ok(Output::text(format!("It is there after {waited:.1} s.")))
        } else {
            Err(format!("{text:?} did not appear in {waited:.1} s"))
        }
    }
}

fn window(app: &App, element: &Element) -> Result<Element> {
    element
        .focused_window()
        .ok_or_else(|| format!("{} shows no window", app.name))
}

fn finish(done: std::result::Result<Done, AxError>, name: &str, did: &str) -> Result {
    match done {
        Ok(Done::Yes) => Ok(Output::text(format!("{did} {name}."))),
        Ok(Done::NoAnswer) => Ok(Output::text(format!(
            "{did} {name}. The app has not answered yet, which is usual when it opens a dialog."
        ))),
        Err(error) => Err(format!("Could not press {name}: {}", explain(error))),
    }
}

/// How well a name fits an element: 0 for its label, 1 for its kind alone.
fn fit(target: &str, kind: &str, label: &str) -> Option<u8> {
    let target = plain(target);
    let label = plain(label);
    if !label.is_empty() {
        let full = [
            label.clone(),
            format!("{kind} \"{label}\""),
            format!("{kind} {label}"),
        ];
        if full.contains(&target) {
            return Some(0);
        }
    }
    (target == kind).then_some(1)
}

/// Leaves the elements a person would mean: those with that label before those of that kind, and
/// controls before rows before mere text.
fn best<N>(found: Vec<Found<N>>, target: &str) -> Vec<Found<N>> {
    let rank = |found: &Found<N>| {
        (
            fit(target, &found.item.kind, &found.item.label).unwrap_or(u8::MAX),
            !found.is_control,
            found.item.kind != "row",
            found.item.disabled,
        )
    };
    let Some(lowest) = found.iter().map(rank).min() else {
        return found;
    };
    found
        .into_iter()
        .filter(|found| rank(found) == lowest)
        .collect()
}

fn list<N>(found: &[Found<N>]) -> String {
    let lines: Vec<_> = found
        .iter()
        .map(|found| match found.inside.as_str() {
            "" => found.item.line(),
            inside => format!("{} (in {inside})", found.item.line()),
        })
        .collect();
    lines.join("\n")
}

fn to_json(item: &Item) -> Value {
    json!({
        "id": item.id,
        "parent": item.parent,
        "kind": item.kind,
        "label": item.label,
        "value": item.value,
        "focused": item.focused,
        "selected": item.selected,
        "disabled": item.disabled,
    })
}

fn cut(text: &str) -> String {
    let mut lines: Vec<_> = text.lines().collect();
    let more = lines.len().saturating_sub(MAX_CHANGES);
    lines.truncate(MAX_CHANGES);
    let mut text = lines.join("\n");
    if more > 0 {
        text.push_str(&format!("\n({more} more lines: use snapshot or find)"));
    }
    text
}

/// The titles and elements of a menu, or of the menu that an item opens. Separators are left out.
fn menu_items(holder: &Element) -> Vec<(String, Element)> {
    let Some((attrs, mut children)) = holder.read() else {
        return Vec::new();
    };
    if attrs.role != "AXMenuBar" {
        children = children
            .first()
            .and_then(Node::read)
            .map_or_else(Vec::new, |(_, items)| items);
    }
    children
        .into_iter()
        .filter_map(|item| {
            let title = item.read()?.0.title;
            (!title.trim().is_empty()).then_some((title, item))
        })
        .collect()
}

fn titles(items: &[(String, Element)]) -> String {
    let titles: Vec<_> = items.iter().map(|(title, _)| title.as_str()).collect();
    titles.join(", ")
}

fn largest_scroll_area(root: &Element) -> Option<Element> {
    let mut largest: Option<(f64, Element)> = None;
    let mut open = vec![root.clone()];
    let mut seen = 0;
    while let Some(node) = open.pop() {
        seen += 1;
        let Some((attrs, children)) = node.read().filter(|_| seen < 2000) else {
            continue;
        };
        if attrs.role == "AXScrollArea" {
            let area = attrs.frame.map_or(0.0, |frame| frame.width * frame.height);
            if largest.as_ref().is_none_or(|(most, _)| area > *most) {
                largest = Some((area, node));
            }
            continue; // the areas inside it are smaller
        }
        open.extend(children);
    }
    largest.map(|(_, node)| node)
}

fn focus_is_secure(app: &Element) -> bool {
    app.focused_element().is_some_and(|field| field.is_secure())
}

fn missing_permission(is_trusted: bool) -> Option<&'static str> {
    (!is_trusted).then_some(
        "Nothing was done: PilotOS needs the Accessibility permission. Tell the user to turn it on \
         for the app this agent runs in (their terminal) in System Settings > Privacy & Security > \
         Accessibility.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop() -> Desktop {
        Desktop::new(Arc::new(Mutex::new("Test".into())))
    }

    fn item(id: &str, kind: &str, label: &str) -> Item {
        Item {
            id: id.into(),
            depth: 0,
            parent: None,
            kind: kind.into(),
            label: label.into(),
            value: None,
            secure: false,
            focused: false,
            selected: false,
            disabled: false,
        }
    }

    fn found(id: &str, kind: &str, label: &str) -> Found<()> {
        Found {
            node: (),
            item: item(id, kind, label),
            is_control: !matches!(kind, "text" | "row"),
            inside: String::new(),
        }
    }

    // spec: pilotos.AC-002
    #[test]
    fn a_missing_permission_is_named() {
        assert!(missing_permission(false).unwrap().contains("Accessibility"));
        assert!(missing_permission(true).is_none());
    }

    // spec: pilotos.AC-004
    #[test]
    fn pressing_an_unknown_id_presses_nothing() {
        let mut desktop = desktop();
        let error = desktop.press("e7").unwrap_err();
        assert!(error.contains("e7") && error.contains("Unknown"), "{error}");
        assert_eq!(desktop.pending, Pending::Nothing);
    }

    // spec: pilotos.R-008
    #[test]
    fn nothing_is_typed_before_an_app_is_chosen() {
        let mut desktop = desktop();
        assert!(desktop.type_text("rm -rf", None).is_err());
        assert!(desktop.key("Return", 1).is_err());
        assert_eq!(desktop.pending, Pending::Nothing);
    }

    // spec: pilotos.R-015
    #[test]
    fn a_name_means_the_control_with_that_label() {
        for target in [
            "save as",
            "Save As…",
            "button \"Save As\"",
            "button save as",
        ] {
            assert_eq!(fit(target, "button", "Save As…"), Some(0), "{target}");
        }
        assert_eq!(fit("Save", "button", "Save As…"), None);
        assert_eq!(fit("text area", "text area", ""), Some(1));

        let all = vec![
            found("e1", "text", "Save"),
            found("e2", "button", "Save"),
            found("e3", "button", "Save"),
        ];
        let ids: Vec<_> = best(all, "Save")
            .into_iter()
            .map(|found| found.item.id)
            .collect();
        assert_eq!(ids, ["e2", "e3"]); // two buttons stay two: PilotOS does not guess
    }

    // spec: pilotos.R-019
    #[test]
    fn a_name_means_the_row_before_a_text_and_after_a_button() {
        let first = |all| best(all, "Work").remove(0).item.id;
        let (text, row) = (found("e1", "text", "Work"), found("e2", "row", "Work"));
        assert_eq!(first(vec![text.clone(), row.clone()]), "e2");
        assert_eq!(first(vec![text, row, found("e3", "button", "Work")]), "e3");
    }

    // spec: pilotos.R-020
    #[test]
    fn reports_another_window_that_opened() {
        let mut desktop = desktop();
        let app = App {
            pid: 1,
            name: "Notes".into(),
        };
        let mut snapshot = Snapshot {
            items: vec![item("e1", "window", "Notes")],
            ..Snapshot::default()
        };
        desktop.remember(&app, &snapshot);
        snapshot.others = vec![item("e2", "window", "Fonts")];
        assert!(
            desktop
                .changes(&app, &snapshot)
                .ends_with("+ e2 window \"Fonts\" (another window)")
        );
        desktop.remember(&app, &snapshot);
        assert!(desktop.changes(&app, &snapshot).contains("Nothing changed"));
    }

    // spec: pilotos.R-016
    #[test]
    fn reports_only_what_changed() {
        let mut desktop = desktop();
        let app = App {
            pid: 1,
            name: "Notes".into(),
        };
        let mut snapshot = Snapshot {
            items: vec![
                item("e1", "window", "Notes"),
                item("e2", "button", "New"),
                item("e3", "text", "Old"),
            ],
            ..Snapshot::default()
        };
        assert!(desktop.changes(&app, &snapshot).contains("now shows"));
        desktop.remember(&app, &snapshot);
        assert!(desktop.changes(&app, &snapshot).contains("Nothing changed"));
        snapshot.items[1].disabled = true;
        snapshot.items[2] = item("e4", "text", "Fresh");
        assert_eq!(
            desktop.changes(&app, &snapshot),
            "Changed in Notes (+ new, ~ changed, - gone):\n~ e2 button \"New\" disabled\n+ e4 text \
             \"Fresh\"\n- e3 text \"Old\""
        );
    }
}
