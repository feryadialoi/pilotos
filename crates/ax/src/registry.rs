//! Element ids. An id means the same element for as long as AccessOS runs.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::hash::Hash;

/// The most elements remembered. The oldest go first.
const MAX_ENTRIES: usize = 20_000;

/// An element that was listed.
#[derive(Clone, Debug)]
pub struct Entry<N> {
    pub pid: i32,
    pub node: N,
    /// How it was listed, such as `button "Save"`.
    pub name: String,
    pub secure: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum IdError {
    /// Nothing was ever listed with this id.
    Unknown(String),
    /// It was listed long ago and is forgotten.
    Forgotten(String),
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(id) => write!(
                f,
                "Unknown element id {id:?}: nothing was listed with it. Nothing was done."
            ),
            Self::Forgotten(id) => write!(
                f,
                "Element id {id:?} is too old. Nothing was done. Take a new snapshot."
            ),
        }
    }
}

impl std::error::Error for IdError {}

pub struct Registry<K, N> {
    entries: BTreeMap<u64, Entry<N>>,
    ids: HashMap<K, u64>,
    next: u64,
}

impl<K, N> Default for Registry<K, N> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            ids: HashMap::new(),
            next: 1,
        }
    }
}

impl<K: Eq + Hash, N> Registry<K, N> {
    /// Returns the element's id: the one it already has, or a new one.
    pub fn add(&mut self, key: K, entry: Entry<N>) -> String {
        let id = *self.ids.entry(key).or_insert_with(|| {
            self.next += 1;
            self.next - 1
        });
        self.entries.insert(id, entry);
        if self.entries.len() > MAX_ENTRIES {
            let keep_from = *self
                .entries
                .keys()
                .nth(MAX_ENTRIES / 2)
                .expect("there are more");
            self.entries = self.entries.split_off(&keep_from);
            self.ids.retain(|_, id| *id >= keep_from);
        }
        format!("e{id}")
    }

    /// Whether the text has the form of an id, such as `e12`.
    pub fn is_id(text: &str) -> bool {
        text.strip_prefix('e')
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    }

    pub fn get(&self, id: &str) -> Result<&Entry<N>, IdError> {
        let number = id
            .strip_prefix('e')
            .and_then(|digits| digits.parse::<u64>().ok())
            .filter(|number| (1..self.next).contains(number))
            .ok_or_else(|| IdError::Unknown(id.to_owned()))?;
        self.entries
            .get(&number)
            .ok_or_else(|| IdError::Forgotten(id.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> Entry<()> {
        Entry {
            pid: 1,
            node: (),
            name: name.into(),
            secure: false,
        }
    }

    // spec: accessos.AC-004
    #[test]
    fn an_id_that_was_never_listed_is_unknown() {
        let mut registry = Registry::default();
        registry.add("save", entry("save"));
        for id in ["e2", "e0", "1", "save", "", "e-1"] {
            assert_eq!(registry.get(id).unwrap_err(), IdError::Unknown(id.into()));
        }
    }

    // spec: accessos.R-005
    #[test]
    fn an_element_keeps_its_id_and_no_other_gets_it() {
        let mut registry = Registry::default();
        let save = registry.add("save", entry("Save"));
        let delete = registry.add("delete", entry("Delete"));
        assert_ne!(save, delete);
        assert_eq!(registry.add("save", entry("Saved")), save);
        assert_eq!(registry.get(&save).unwrap().name, "Saved");
    }

    #[test]
    fn forgets_the_oldest_first() {
        let mut registry = Registry::default();
        for number in 0..=MAX_ENTRIES {
            registry.add(number, entry("x"));
        }
        assert_eq!(
            registry.get("e1").unwrap_err(),
            IdError::Forgotten("e1".into())
        );
        assert!(registry.get(&format!("e{}", MAX_ENTRIES + 1)).is_ok());
        assert_ne!(registry.add(0, entry("x")), "e1");
    }

    #[test]
    fn tells_an_id_from_a_label() {
        assert!(Registry::<u8, u8>::is_id("e12"));
        for label in ["e", "edit", "e1 2", "Save", "12"] {
            assert!(!Registry::<u8, u8>::is_id(label), "{label}");
        }
    }
}
