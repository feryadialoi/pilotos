//! Notices when the user presses Esc, in any app.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc;
use std::thread;

use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopDefaultMode};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};

const ESCAPE: i64 = 53;

struct Listener {
    pressed: Box<dyn Fn()>,
    tap: Option<CFRetained<CFMachPort>>,
}

unsafe extern "C-unwind" fn on_event(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    listener: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: `listen` passes a listener that lives as long as its thread, which never ends.
    let listener = unsafe { &*listener.cast::<Listener>() };
    if kind == CGEventType::KeyDown {
        // SAFETY: macOS passes a valid event.
        let key = unsafe { event.as_ref() };
        let code = CGEvent::integer_value_field(Some(key), CGEventField::KeyboardEventKeycode);
        if code == ESCAPE && !crate::is_ours(key) {
            (listener.pressed)();
        }
    } else if let Some(tap) = &listener.tap {
        // macOS turned the tap off, which it does when the Mac was too busy to answer in time.
        CGEvent::tap_enable(tap, true);
    }
    event.as_ptr()
}

/// Calls `pressed` whenever the user presses Esc. The key still reaches the app in front.
/// Returns whether macOS allows it.
pub fn listen(pressed: impl Fn() + Send + 'static) -> bool {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let listener = Box::into_raw(Box::new(Listener {
            pressed: Box::new(pressed),
            tap: None,
        }));
        let tap = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::SessionEventTap,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::ListenOnly,
                1 << CGEventType::KeyDown.0,
                Some(on_event),
                listener.cast(),
            )
        };
        let source = CFMachPort::new_run_loop_source(None, tap.as_deref(), 0);
        let (Some(run_loop), Some(source), Some(tap)) = (CFRunLoop::current(), source, tap) else {
            let _ = send.send(false);
            return;
        };
        // SAFETY: no event arrives before the run loop below starts.
        unsafe { (*listener).tap = Some(tap) };
        run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        let _ = send.send(true);
        CFRunLoop::run();
    });
    receive.recv().unwrap_or(false)
}
