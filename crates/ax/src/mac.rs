//! The macOS Accessibility API. Everything here belongs to one thread: AX calls block until the
//! other app answers, and [`Waiter`] receives its events on the run loop of the thread that made it.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use objc2_application_services::{
    AXCopyMultipleAttributeOptions, AXError, AXIsProcessTrusted, AXObserver, AXUIElement, AXValue,
    AXValueType,
};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFOptionFlags, CFRetained, CFRunLoop,
    CFRunLoopRunResult, CFRunLoopSource, CFRunLoopSourceContext, CFString, CFType,
    CFUserNotification, CGPoint, CGSize, kCFRunLoopDefaultMode, kCFUserNotificationAlertHeaderKey,
    kCFUserNotificationAlertMessageKey, kCFUserNotificationAlternateButtonTitleKey,
    kCFUserNotificationAlternateResponse, kCFUserNotificationCautionAlertLevel,
    kCFUserNotificationDefaultButtonTitleKey,
};

use crate::tree::{Attrs, Node, Rect};

pub use objc2_application_services::AXError as AxError;

/// How long one AX call may wait for the other app.
const CALL_TIMEOUT: f32 = 1.5;

/// Whether macOS lets this process use the Accessibility API.
pub fn is_trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// Another app's element.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Element(CFRetained<AXUIElement>);

/// How an action ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Done {
    Yes,
    /// The app did not answer in time. It often did act: a button that opens a dialog answers only
    /// once the dialog closes.
    NoAnswer,
}

const ATTRIBUTES: [&str; 14] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXValue",
    "AXPlaceholderValue",
    "AXHelp",
    "AXEnabled",
    "AXFocused",
    "AXSelected",
    "AXPosition",
    "AXSize",
    "AXChildren",
    "AXVisibleRows",
];

thread_local! {
    // Making 14 strings for each of thousands of elements would cost more than reading them.
    static NAMES: CFRetained<CFArray<CFString>> = {
        let names = ATTRIBUTES.map(CFString::from_static_str);
        CFArray::from_retained_objects(&names)
    };
}

impl Element {
    pub fn app(pid: i32) -> Self {
        let app = Self(unsafe { AXUIElement::new_application(pid) });
        unsafe { app.0.set_messaging_timeout(CALL_TIMEOUT) };
        app
    }

    fn get(&self, name: &str) -> Option<CFRetained<CFType>> {
        let mut value: *const CFType = std::ptr::null();
        let error = unsafe {
            self.0
                .copy_attribute_value(&CFString::from_str(name), NonNull::from(&mut value))
        };
        let value = NonNull::new(value.cast_mut())?;
        (error == AXError::Success).then(|| unsafe { CFRetained::from_raw(value) })
    }

    fn element(&self, name: &str) -> Option<Self> {
        self.get(name)?.downcast::<AXUIElement>().ok().map(Self)
    }

    fn flag(&self, name: &str) -> bool {
        self.get(name).is_some_and(|value| boolean(&value))
    }

    fn set(&self, name: &str, value: &CFType) -> Result<Done, AXError> {
        outcome(unsafe { self.0.set_attribute_value(&CFString::from_str(name), value) })
    }

    /// The window that takes the keyboard, or the app's first window.
    pub fn focused_window(&self) -> Option<Self> {
        self.element("AXFocusedWindow")
            .or_else(|| self.element("AXMainWindow"))
            .or_else(|| elements(&*self.get("AXWindows")?).into_iter().next())
    }

    pub fn focused_element(&self) -> Option<Self> {
        self.element("AXFocusedUIElement")
    }

    /// Whether this app is in front, asked of the app itself.
    pub fn is_frontmost(&self) -> bool {
        self.flag("AXFrontmost")
    }

    pub fn bring_to_front(&self) -> Result<Done, AXError> {
        self.set("AXFrontmost", CFBoolean::new(true))
    }

    /// Asks an Electron app to build its AX tree, which it otherwise leaves empty.
    pub fn request_tree(&self) {
        let _ = self.set("AXManualAccessibility", CFBoolean::new(true));
    }

    pub fn is_secure(&self) -> bool {
        ["AXSubrole", "AXRole"].iter().any(|name| {
            self.get(name)
                .is_some_and(|value| string(&value) == "AXSecureTextField")
        })
    }

    pub fn is_focused(&self) -> bool {
        self.flag("AXFocused")
    }

    pub fn is_enabled(&self) -> bool {
        self.get("AXEnabled").is_none_or(|value| boolean(&value))
    }

    /// Where the element is now. It may have moved since the snapshot.
    pub fn frame(&self) -> Option<Rect> {
        rect(&*self.get("AXPosition")?, &*self.get("AXSize")?)
    }

    pub fn value(&self) -> Option<String> {
        self.get("AXValue").map(|value| string(&value))
    }

    /// Whether the element still exists.
    pub fn exists(&self) -> bool {
        self.get("AXRole").is_some()
    }

    /// Whether it offers this action, such as `AXPress`.
    pub fn can(&self, action: &str) -> bool {
        let mut names: *const CFArray = std::ptr::null();
        let error = unsafe { self.0.copy_action_names(NonNull::from(&mut names)) };
        let Some(names) = NonNull::new(names.cast_mut()) else {
            return false;
        };
        let names = unsafe { CFRetained::from_raw(names) };
        let names = unsafe { names.cast_unchecked::<CFType>() };
        error == AXError::Success && names.iter().any(|name| string(&name) == action)
    }

    pub fn perform(&self, action: &str) -> Result<Done, AXError> {
        outcome(unsafe { self.0.perform_action(&CFString::from_str(action)) })
    }

    /// Moves the scroll area around this element by `pages` of what it shows, down or to the right if
    /// positive. Returns whether it moved, or `None` if nothing here can scroll.
    pub fn scroll(&self, sideways: bool, pages: f64) -> Option<bool> {
        let bar_name = if sideways {
            "AXHorizontalScrollBar"
        } else {
            "AXVerticalScrollBar"
        };
        let (area, bar) = std::iter::successors(Some(self.clone()), Self::parent)
            .take(40)
            .find_map(|area| {
                let bar = area.element(bar_name)?;
                Some((area, bar))
            })?;
        let length = |element: &Self| {
            let frame = element.frame()?;
            Some(if sideways { frame.width } else { frame.height })
        };
        let shown = length(&area)?;
        let content = elements(&*area.get("AXContents").or_else(|| area.get("AXChildren"))?)
            .iter()
            .filter_map(length)
            .fold(0.0, f64::max);
        if content <= shown {
            return Some(false);
        }
        let before = bar.get("AXValue")?.downcast_ref::<CFNumber>()?.as_f64()?;
        // Keeps a little of the old page in view, as the Page Down key does.
        let after = (before + pages * 0.9 * shown / (content - shown)).clamp(0.0, 1.0);
        bar.set("AXValue", &CFNumber::new_f64(after)).ok()?;
        Some((after - before).abs() > f64::EPSILON)
    }

    pub fn is_row(&self) -> bool {
        self.get("AXRole")
            .is_some_and(|role| string(&role) == "AXRow")
    }

    /// Selects a row of a list.
    pub fn select(&self) -> Result<Done, AXError> {
        self.set("AXSelected", CFBoolean::new(true))
    }

    pub fn focus(&self) -> Result<Done, AXError> {
        self.set("AXFocused", CFBoolean::new(true))
    }

    /// The button that Return presses in this window.
    pub fn default_button(&self) -> Option<Self> {
        self.element("AXDefaultButton")
    }

    pub fn parent(&self) -> Option<Self> {
        self.element("AXParent")
    }

    pub fn menu_bar(&self) -> Option<Self> {
        self.element("AXMenuBar")
    }

    /// The names of this element and of the few that hold it, such as `text "Send"` and then
    /// `button "Send"`.
    pub fn names(&self) -> Vec<String> {
        std::iter::successors(Some(self.clone()), Self::parent)
            .take(3)
            .filter_map(|element| crate::tree::own_name_of(&element))
            .collect()
    }

    /// The app's windows and panels, and whatever else it shows, such as an open menu or the desktop.
    pub fn windows(&self) -> Vec<Self> {
        let list = |name| {
            self.get(name)
                .map_or_else(Vec::new, |value| elements(&value))
        };
        let mut windows = list("AXWindows");
        for child in list("AXChildren") {
            let role = child
                .get("AXRole")
                .map_or_else(String::new, |role| string(&role));
            if !windows.contains(&child)
                && !matches!(
                    role.as_str(),
                    "" | "AXMenuBar" | "AXFunctionRowTopLevelElement"
                )
            {
                windows.push(child);
            }
        }
        windows
    }

    /// The window or panel around this element.
    pub fn window(&self) -> Option<Self> {
        self.element("AXWindow")
    }

    /// Whether this element is `other` or is inside it.
    pub fn is_in(&self, other: &Self) -> bool {
        std::iter::successors(Some(self.clone()), Self::parent)
            .take(200)
            .any(|element| element == *other)
    }

    /// Makes this the window of its app that takes the keyboard.
    pub fn make_main(&self) {
        // An app may know only one of them. Whether it worked shows in its focused window.
        let _ = self.set("AXMain", CFBoolean::new(true));
        let _ = self.perform("AXRaise");
    }

    /// Sets a text value, or a number if the element holds one (a slider, a check box).
    pub fn set_value(&self, text: &str) -> Result<Done, AXError> {
        let number = self
            .get("AXValue")
            .filter(|value| value.downcast_ref::<CFNumber>().is_some())
            .and_then(|_| text.trim().parse::<f64>().ok());
        match number {
            Some(number) => self.set("AXValue", &CFNumber::new_f64(number)),
            None => self.set("AXValue", &CFString::from_str(text)),
        }
    }
}

impl Node for Element {
    type Key = Self;

    fn key(&self) -> Self {
        self.clone()
    }

    fn read(&self) -> Option<(Attrs, Vec<Self>)> {
        let mut values: *const CFArray = std::ptr::null();
        let error = NAMES.with(|names| unsafe {
            self.0.copy_multiple_attribute_values(
                names.as_opaque(),
                AXCopyMultipleAttributeOptions(0),
                NonNull::from(&mut values),
            )
        });
        let values = unsafe { CFRetained::from_raw(NonNull::new(values.cast_mut())?) };
        if error != AXError::Success {
            return None;
        }
        let values: Vec<_> = unsafe { values.cast_unchecked::<CFType>() }
            .iter()
            .collect();
        let [
            role,
            subrole,
            title,
            description,
            value,
            placeholder,
            help,
            enabled,
            focused,
            selected,
            position,
            size,
            children,
            rows,
        ] = values.as_slice()
        else {
            return None;
        };

        let role = string(role);
        let mut attrs = Attrs {
            subrole: string(subrole),
            title: string(title),
            description: string(description),
            placeholder: string(placeholder),
            help: string(help),
            disabled: enabled
                .downcast_ref::<CFBoolean>()
                .is_some_and(|on| !on.as_bool()),
            focused: boolean(focused),
            selected: boolean(selected),
            frame: rect(position, size),
            role,
            value: String::new(),
        };
        if !attrs.is_secure() {
            attrs.value = string(value);
        }

        let mut children = elements(children);
        let rows = elements(rows);
        if !rows.is_empty() {
            // A table lists every row it has, thousands included, and repeats them per column.
            children.retain(|child| {
                child
                    .get("AXRole")
                    .is_some_and(|role| !matches!(string(&role).as_str(), "AXRow" | "AXColumn"))
            });
            children.extend(rows);
        }
        Some((attrs, children))
    }

    fn title_element(&self) -> Option<String> {
        let label = self.element("AXTitleUIElement")?;
        ["AXValue", "AXTitle"]
            .iter()
            .filter_map(|name| label.get(name))
            .map(|value| string(&value))
            .find(|text| !text.trim().is_empty())
    }
}

fn outcome(error: AXError) -> Result<Done, AXError> {
    match error {
        AXError::Success => Ok(Done::Yes),
        AXError::CannotComplete => Ok(Done::NoAnswer),
        error => Err(error),
    }
}

/// What an AX error means, in words Claude can act on.
pub fn explain(error: AXError) -> &'static str {
    match error {
        AXError::InvalidUIElement => "the element no longer exists",
        AXError::AttributeUnsupported | AXError::ActionUnsupported => {
            "the element does not support this"
        }
        AXError::IllegalArgument => "the element does not accept this value",
        AXError::APIDisabled => "the app or macOS refused Accessibility access",
        AXError::NotImplemented => "the app does not support Accessibility",
        AXError::NoValue => "the element has no value",
        _ => "the app reported a failure",
    }
}

fn string(value: &CFType) -> String {
    if let Some(text) = value.downcast_ref::<CFString>() {
        text.to_string()
    } else if let Some(on) = value.downcast_ref::<CFBoolean>() {
        if on.as_bool() { "on" } else { "off" }.to_owned()
    } else if let Some(number) = value.downcast_ref::<CFNumber>() {
        number.as_f64().map_or_else(String::new, |n| n.to_string())
    } else {
        String::new()
    }
}

fn boolean(value: &CFType) -> bool {
    value
        .downcast_ref::<CFBoolean>()
        .is_some_and(CFBoolean::as_bool)
}

fn elements(value: &CFType) -> Vec<Element> {
    let Some(array) = value.downcast_ref::<CFArray>() else {
        return Vec::new();
    };
    unsafe { array.cast_unchecked::<CFType>() }
        .iter()
        .filter_map(|item| item.downcast::<AXUIElement>().ok().map(Element))
        .collect()
}

fn rect(position: &CFType, size: &CFType) -> Option<Rect> {
    let mut point = CGPoint::default();
    let mut area = CGSize::default();
    let read = unsafe {
        position
            .downcast_ref::<AXValue>()?
            .value(AXValueType::CGPoint, NonNull::from(&mut point).cast())
            && size
                .downcast_ref::<AXValue>()?
                .value(AXValueType::CGSize, NonNull::from(&mut area).cast())
    };
    read.then_some(Rect {
        x: point.x,
        y: point.y,
        width: area.width,
        height: area.height,
    })
}

/// Stops a [`Waiter`] from another thread, at once, until it is reset.
#[derive(Clone)]
pub struct Canceller(Arc<CancelState>);

struct CancelState {
    cancelled: AtomicBool,
    source: CFRetained<CFRunLoopSource>,
    run_loop: CFRetained<CFRunLoop>,
}

// SAFETY: Apple documents CFRunLoopSourceSignal and CFRunLoopWakeUp as safe to call from any
// thread, and nothing else is done with the two objects outside the thread that made them.
unsafe impl Send for CancelState {}
unsafe impl Sync for CancelState {}

impl Canceller {
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::SeqCst);
        // A signalled source stays signalled until a run loop handles it, so a wait that starts
        // right after this still ends at once.
        self.0.source.signal();
        self.0.run_loop.wake_up();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }

    /// Lets waits wait again.
    pub fn reset(&self) {
        self.0.cancelled.store(false, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    /// The watched app reported a change.
    Changed,
    TimeUp,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    Cancelled,
}

thread_local! {
    /// The button pressed in the dialog of [`Waiter::ask`]. macOS passes no context along with it.
    static ANSWER: Cell<Option<CFOptionFlags>> = const { Cell::new(None) };
}

unsafe extern "C-unwind" fn on_answer(_dialog: *mut CFUserNotification, response: CFOptionFlags) {
    ANSWER.set(Some(response));
}

/// Waits for changes in the watched app, on the current thread's run loop.
pub struct Waiter {
    run_loop: CFRetained<CFRunLoop>,
    cancel: Canceller,
    changed: Box<Cell<bool>>,
    watched: Option<(i32, CFRetained<AXObserver>)>,
}

/// What an app reports when its windows change. An app may not support all of them.
const NOTIFICATIONS: [&str; 17] = [
    "AXApplicationActivated",
    "AXFocusedWindowChanged",
    "AXFocusedUIElementChanged",
    "AXMainWindowChanged",
    "AXWindowCreated",
    "AXSheetCreated",
    "AXCreated",
    "AXUIElementDestroyed",
    "AXValueChanged",
    "AXTitleChanged",
    "AXSelectedChildrenChanged",
    "AXSelectedRowsChanged",
    "AXRowCountChanged",
    "AXLayoutChanged",
    "AXLoadComplete",
    "AXMenuOpened",
    "AXMenuClosed",
];

unsafe extern "C-unwind" fn on_cancel(_info: *mut c_void) {}

unsafe extern "C-unwind" fn on_change(
    _observer: NonNull<AXObserver>,
    _element: NonNull<AXUIElement>,
    _name: NonNull<CFString>,
    changed: *mut c_void,
) {
    // SAFETY: `watch` passes a pointer to `Waiter::changed`, a box that outlives the observer.
    unsafe { &*changed.cast::<Cell<bool>>() }.set(true);
}

impl Waiter {
    pub fn new() -> Self {
        let run_loop = CFRunLoop::current().expect("every thread has a run loop");
        let mut context = CFRunLoopSourceContext {
            version: 0,
            info: std::ptr::null_mut(),
            retain: None,
            release: None,
            copyDescription: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: Some(on_cancel),
        };
        let source = unsafe { CFRunLoopSource::new(None, 0, &raw mut context) }
            .expect("the source's context is valid");
        run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        Self {
            cancel: Canceller(Arc::new(CancelState {
                cancelled: AtomicBool::new(false),
                source,
                run_loop: run_loop.clone(),
            })),
            run_loop,
            changed: Box::new(Cell::new(false)),
            watched: None,
        }
    }

    pub fn canceller(&self) -> Canceller {
        self.cancel.clone()
    }

    /// Watches the app `pid` instead of the one before.
    pub fn watch(&mut self, pid: i32) {
        if self.watched.as_ref().is_some_and(|(old, _)| *old == pid) {
            return;
        }
        self.unwatch();
        let mut observer: *mut AXObserver = std::ptr::null_mut();
        let error =
            unsafe { AXObserver::create(pid, Some(on_change), NonNull::from(&mut observer)) };
        let Some(observer) = NonNull::new(observer).filter(|_| error == AXError::Success) else {
            return; // waits then last until their time is up
        };
        let observer = unsafe { CFRetained::from_raw(observer) };
        let app = Element::app(pid);
        let changed: *const Cell<bool> = &raw const *self.changed;
        for name in NOTIFICATIONS {
            unsafe {
                observer.add_notification(
                    &app.0,
                    &CFString::from_static_str(name),
                    changed.cast_mut().cast(),
                )
            };
        }
        let source = unsafe { observer.run_loop_source() };
        self.run_loop
            .add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        self.watched = Some((pid, observer));
    }

    fn unwatch(&mut self) {
        if let Some((_, observer)) = self.watched.take() {
            let source = unsafe { observer.run_loop_source() };
            self.run_loop
                .remove_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        }
    }

    /// Waits until the watched app reports a change, but no longer than `limit`.
    pub fn next_change(&self, limit: Duration) -> Wake {
        let end = Instant::now() + limit;
        loop {
            if self.cancel.is_cancelled() {
                return Wake::Cancelled;
            }
            if self.changed.replace(false) {
                return Wake::Changed;
            }
            let left = end.saturating_duration_since(Instant::now());
            let result =
                CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, left.as_secs_f64(), true);
            if result == CFRunLoopRunResult::TimedOut && !self.changed.get() {
                return Wake::TimeUp;
            }
        }
    }

    /// Waits for `time`, whatever the app reports.
    pub fn pause(&self, time: Duration) -> Wake {
        let end = Instant::now() + time;
        loop {
            match self.next_change(end.saturating_duration_since(Instant::now())) {
                Wake::Changed => {}
                wake => return wake,
            }
        }
    }

    /// Waits until the app has reported nothing for `quiet`, but no longer than `limit`.
    pub fn settle(&self, quiet: Duration, limit: Duration) -> Wake {
        let end = Instant::now() + limit;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.next_change(quiet.min(left)) {
                Wake::Changed if !left.is_zero() => {}
                Wake::Cancelled => return Wake::Cancelled,
                _ => return Wake::TimeUp,
            }
        }
    }

    /// Shows a dialog over all apps and waits for the user. Return, Esc and no answer within
    /// `limit` all mean no. Cancelling takes the dialog away.
    pub fn ask(&self, header: &str, message: &str, allow: &str, limit: Duration) -> Answer {
        let keys = unsafe {
            [
                kCFUserNotificationAlertHeaderKey,
                kCFUserNotificationAlertMessageKey,
                kCFUserNotificationDefaultButtonTitleKey,
                kCFUserNotificationAlternateButtonTitleKey,
            ]
        }
        .map(|key| key.expect("macOS defines the key"));
        let texts = [header, message, "Don\u{2019}t Allow", allow].map(CFString::from_str);
        let texts = texts.each_ref().map(|text| &**text);
        let content = CFDictionary::<CFString, CFString>::from_slices(&keys, &texts);
        let mut error = 0;
        let dialog = unsafe {
            CFUserNotification::new(
                None,
                limit.as_secs_f64(),
                kCFUserNotificationCautionAlertLevel,
                &raw mut error,
                Some(content.as_opaque()),
            )
        };
        let Some(dialog) = dialog.filter(|_| error == 0) else {
            return Answer::No;
        };
        let source = unsafe {
            CFUserNotification::new_run_loop_source(None, Some(&dialog), Some(on_answer), 0)
        };
        ANSWER.set(None);
        self.run_loop
            .add_source(source.as_deref(), unsafe { kCFRunLoopDefaultMode });
        let end = Instant::now() + limit + Duration::from_secs(1);
        let answer = loop {
            if self.cancel.is_cancelled() {
                dialog.cancel();
                break Answer::Cancelled;
            }
            if let Some(response) = ANSWER.take() {
                break if response & 0b11 == kCFUserNotificationAlternateResponse {
                    Answer::Yes
                } else {
                    Answer::No
                };
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                dialog.cancel();
                break Answer::No;
            }
            CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, left.as_secs_f64(), true);
        };
        self.run_loop
            .remove_source(source.as_deref(), unsafe { kCFRunLoopDefaultMode });
        answer
    }
}

impl Default for Waiter {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        self.unwatch();
        self.run_loop
            .remove_source(Some(&self.cancel.0.source), unsafe {
                kCFRunLoopDefaultMode
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_ends_waits_until_it_is_reset() {
        let waiter = Waiter::new();
        let canceller = waiter.canceller();
        let start = Instant::now();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            canceller.cancel();
        });
        assert_eq!(waiter.pause(Duration::from_secs(5)), Wake::Cancelled);
        assert!(start.elapsed() < Duration::from_millis(250));
        assert_eq!(waiter.pause(Duration::from_secs(5)), Wake::Cancelled);
        thread.join().unwrap();
        waiter.canceller().reset();
        assert_eq!(waiter.pause(Duration::from_millis(20)), Wake::TimeUp);
    }

    #[test]
    fn a_wait_without_changes_lasts_its_time() {
        let waiter = Waiter::new();
        let start = Instant::now();
        assert_eq!(waiter.pause(Duration::from_millis(60)), Wake::TimeUp);
        assert!(start.elapsed() >= Duration::from_millis(59));
    }
}
