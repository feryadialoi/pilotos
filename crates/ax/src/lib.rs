//! Reads and acts on other apps through the macOS Accessibility (AX) API.
//!
//! [`tree`] turns an app's window into the compact list agents read, [`registry`] keeps the ids in
//! that list pointing at the right elements, and [`mac`] is the real AX API behind both.

pub mod mac;
pub mod registry;
pub mod tree;

pub use registry::{Entry, IdError, Registry};
pub use tree::{
    Attrs, Found, Item, Node, Rect, Snapshot, compact, contains_text, name_of, names_row, search,
    window_item,
};
