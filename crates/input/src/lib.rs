//! Keys, sent straight to one app, which may be in the background, and the user's Esc.

pub mod escape;
pub mod keys;

pub use keys::{Combo, type_text};

use objc2_core_graphics::{CGEvent, CGEventField};

/// Marks the events AccessOS sends, to tell them from the user's own.
const MARK: i64 = 0x4163_6365_7373_4f53; // "AccessOS"

/// Sends an event to the app `pid`, wherever the user's own keys go.
fn send(event: Option<&CGEvent>, pid: i32) {
    CGEvent::set_integer_value_field(event, CGEventField::EventSourceUserData, MARK);
    CGEvent::post_to_pid(pid, event);
}

fn is_ours(event: &CGEvent) -> bool {
    CGEvent::integer_value_field(Some(event), CGEventField::EventSourceUserData) == MARK
}
