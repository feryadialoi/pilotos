//! Turns a window's AX tree into the short list agents read, and finds elements in it by name.

use std::collections::HashSet;
use std::hash::Hash;

use crate::registry::{Entry, Registry};

/// The most elements one snapshot lists.
pub const MAX_ELEMENTS: usize = 400;
/// The most elements one snapshot reads. A huge web page would otherwise take many seconds.
const MAX_READ: usize = 6000;
/// The same for a search, which has to reach what is out of view.
const MAX_SEARCHED: usize = 40_000;

const MAX_TEXT: usize = 200;
const MAX_LONG_TEXT: usize = 4000;

/// A rectangle in global screen points, with the origin at the top left of the main display.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    /// The part both rectangles cover, or `None` if they share no area.
    pub fn intersection(&self, other: &Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let width = (self.x + self.width).min(other.x + other.width) - x;
        let height = (self.y + self.height).min(other.y + other.height) - y;
        (width > 0.0 && height > 0.0).then_some(Self {
            x,
            y,
            width,
            height,
        })
    }
}

/// What the AX API says about one element.
#[derive(Clone, Debug, Default)]
pub struct Attrs {
    pub role: String,
    pub subrole: String,
    pub title: String,
    pub description: String,
    pub value: String,
    pub placeholder: String,
    pub help: String,
    pub disabled: bool,
    pub focused: bool,
    pub selected: bool,
    pub frame: Option<Rect>,
}

impl Attrs {
    pub fn is_secure(&self) -> bool {
        self.subrole == "AXSecureTextField" || self.role == "AXSecureTextField"
    }

    fn label(&self) -> &str {
        [
            &self.title,
            &self.description,
            &self.placeholder,
            &self.help,
        ]
        .into_iter()
        .map(|text| text.trim())
        .find(|text| !text.is_empty())
        .unwrap_or_default()
    }

    fn is_text(&self) -> bool {
        matches!(self.role.as_str(), "AXStaticText" | "AXHeading")
    }

    fn is_editable(&self) -> bool {
        matches!(
            self.role.as_str(),
            "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField"
        )
    }

    fn is_control(&self) -> bool {
        self.is_editable()
            || self.is_secure()
            || matches!(
                self.role.as_str(),
                "AXButton"
                    | "AXCheckBox"
                    | "AXColorWell"
                    | "AXDateField"
                    | "AXDisclosureTriangle"
                    | "AXIncrementor"
                    | "AXLink"
                    | "AXMenuBarItem"
                    | "AXMenuButton"
                    | "AXMenuItem"
                    | "AXPopUpButton"
                    | "AXRadioButton"
                    | "AXSlider"
                    | "AXSwitch"
                    | "AXTab"
                    | "AXTimeField"
            )
    }

    /// The area in which this element's children can be seen, given its own. `None` if the element
    /// itself is out of view.
    fn clip_children(&self, clip: Option<Rect>) -> Option<Option<Rect>> {
        let Some(frame) = self.frame.filter(|f| f.width > 0.0 && f.height > 0.0) else {
            return Some(clip);
        };
        let seen = match clip {
            Some(clip) => Some(frame.intersection(&clip)?),
            None => None,
        };
        // Only these cut off what they hold. A menu or a popover may stick out of its parent.
        Some(match self.role.as_str() {
            "AXScrollArea" => seen.or(Some(frame)),
            "AXWindow" | "AXSheet" => Some(frame),
            _ => clip,
        })
    }

    /// Whether the element tells an agent something. The others only hold their children.
    fn is_worth_listing(&self) -> bool {
        if self.role == "AXMenuItem" && self.label().is_empty() {
            return false; // a separator
        }
        self.is_control()
            || self.focused
            || match self.role.as_str() {
                "AXStaticText" | "AXHeading" => {
                    !self.value.trim().is_empty() || !self.label().is_empty()
                }
                "AXSheet" | "AXDialog" | "AXWindow" | "AXWebArea" => true,
                "AXRow" | "AXCell" => self.selected || !self.label().is_empty(),
                "AXScrollBar" | "AXValueIndicator" | "AXSplitter" | "AXGrowArea" | "AXMatte"
                | "AXRuler" => false,
                _ => !self.label().is_empty(),
            }
    }
}

/// One AX element. Tests use a fake one.
pub trait Node: Clone {
    type Key: Eq + Hash;
    /// Identifies the element, so that a tree with a loop still ends.
    fn key(&self) -> Self::Key;
    /// Reads the element and its children, or `None` if it no longer exists.
    fn read(&self) -> Option<(Attrs, Vec<Self>)>;
    /// The text of the separate label that names this element, if it has one.
    fn title_element(&self) -> Option<String>;
}

/// One listed element.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: String,
    /// How many listed elements hold it.
    pub depth: usize,
    /// Such as `button`.
    pub kind: String,
    pub label: String,
    pub value: Option<String>,
    pub secure: bool,
    pub focused: bool,
    pub selected: bool,
    pub disabled: bool,
}

impl Item {
    /// The element on one line, such as `e12 button "Save" disabled`.
    pub fn line(&self) -> String {
        let mut line = format!("{} {}", self.id, join(&self.kind, &self.label));
        if self.secure {
            line.push_str(" (secure, value hidden)");
        }
        if let Some(value) = &self.value {
            let long = self.kind == "text area" || self.focused;
            let limit = if long { MAX_LONG_TEXT } else { MAX_TEXT };
            line.push_str(" value=");
            line.push_str(&quote(value, limit));
        }
        for (flag, on) in [
            (" focused", self.focused),
            (" selected", self.selected),
            (" disabled", self.disabled),
        ] {
            if on {
                line.push_str(flag);
            }
        }
        line
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub items: Vec<Item>,
    /// Elements that came after [`MAX_ELEMENTS`].
    pub left_out: usize,
    /// Elements outside the visible part of the window or of a scroll area.
    pub out_of_view: usize,
    /// Whether the tree was too large to read to its end.
    pub cut_short: bool,
}

impl Snapshot {
    /// One element per line, indented under the element that holds it.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for item in &self.items {
            text.push_str(&" ".repeat(item.depth));
            text.push_str(&item.line());
            text.push('\n');
        }
        if self.left_out > 0 {
            let least = if self.cut_short { "at least " } else { "" };
            text.push_str(&format!(
                "({least}{} more elements were left out: use find)\n",
                self.left_out
            ));
        } else if self.cut_short {
            text.push_str("(the window is too large: the rest was not read)\n");
        }
        if self.out_of_view > 0 {
            text.push_str(&format!(
                "({} elements are out of view: press and find reach them, or scroll)\n",
                self.out_of_view
            ));
        }
        text
    }
}

/// An element that [`search`] found.
#[derive(Clone, Debug)]
pub struct Found<N> {
    pub node: N,
    pub item: Item,
    /// Whether it can be operated, and is not only text.
    pub is_control: bool,
    /// The nearest listed element that holds it.
    pub inside: String,
}

struct Visit<'a, N> {
    node: &'a N,
    attrs: &'a Attrs,
    depth: usize,
    inside: &'a str,
}

struct Walk<'a, N: Node> {
    /// Whether to visit what is out of view, too.
    whole: bool,
    seen: HashSet<N::Key>,
    out_of_view: usize,
    cut_short: bool,
    /// Called with each element worth listing. Returns whether to go on.
    on: &'a mut dyn FnMut(Visit<N>) -> bool,
    done: bool,
}

impl<'a, N: Node> Walk<'a, N> {
    fn new(whole: bool, on: &'a mut dyn FnMut(Visit<N>) -> bool) -> Self {
        Self {
            whole,
            seen: HashSet::new(),
            out_of_view: 0,
            cut_short: false,
            on,
            done: false,
        }
    }

    fn visit(&mut self, node: &N, depth: usize, clip: Option<Rect>, parent: (&str, &str)) {
        if self.done {
            return;
        }
        let most = if self.whole { MAX_SEARCHED } else { MAX_READ };
        if self.seen.len() >= most {
            self.cut_short = true;
            return;
        }
        if !self.seen.insert(node.key()) {
            return;
        }
        let Some((mut attrs, children)) = node.read() else {
            return;
        };
        if matches!(attrs.role.as_str(), "AXRow" | "AXCell") {
            attrs.focused = false; // Finder says this of every cell in a list
        }
        let clip = match attrs.clip_children(clip) {
            Some(clip) => clip,
            None if self.whole => clip,
            None => {
                if attrs.is_worth_listing() {
                    self.out_of_view += 1;
                }
                return;
            }
        };
        let has_area = attrs
            .frame
            .is_some_and(|frame| frame.width > 0.0 && frame.height > 0.0);
        let (parent_name, parent_label) = parent;
        let repeats_parent = attrs.is_text()
            && !parent_label.is_empty()
            && (attrs.value.trim() == parent_label || attrs.label() == parent_label);
        if !has_area || !attrs.is_worth_listing() || repeats_parent {
            // A closed pop-up button keeps its menu as a child without a size.
            for child in &children {
                self.visit(child, depth, clip, parent);
            }
            return;
        }
        name_by_title_element(node, &mut attrs);
        if !(self.on)(Visit {
            node,
            attrs: &attrs,
            depth,
            inside: parent_name,
        }) {
            self.done = true;
            return;
        }
        let (name, label) = (name(&attrs), attrs.label().to_owned());
        for child in &children {
            self.visit(child, depth + 1, clip, (&name, &label));
        }
    }
}

fn name_by_title_element<N: Node>(node: &N, attrs: &mut Attrs) {
    if attrs.is_control() && attrs.label().is_empty() {
        attrs.title = node.title_element().unwrap_or_default();
    }
}

fn item<N: Node>(visit: &Visit<N>, pid: i32, registry: &mut Registry<N::Key, N>) -> Item {
    let attrs = visit.attrs;
    let id = registry.add(
        visit.node.key(),
        Entry {
            pid,
            node: visit.node.clone(),
            name: name(attrs),
            secure: attrs.is_secure(),
        },
    );
    let value = match (attrs.role.as_str(), attrs.value.trim()) {
        _ if attrs.is_secure() || attrs.is_text() => None,
        (_, "") => None,
        ("AXCheckBox" | "AXRadioButton" | "AXSwitch", "0") => Some("off"),
        ("AXCheckBox" | "AXRadioButton" | "AXSwitch", "1") => Some("on"),
        ("AXCheckBox" | "AXRadioButton" | "AXSwitch", "2") => Some("mixed"),
        (_, value) => Some(value),
    };
    Item {
        id,
        depth: visit.depth,
        kind: kind(attrs),
        label: label(attrs).to_owned(),
        value: value.map(str::to_owned),
        secure: attrs.is_secure(),
        focused: attrs.focused,
        selected: attrs.selected,
        disabled: attrs.disabled,
    }
}

/// Lists the elements in view under `root` and gives each an id in `registry`.
pub fn compact<N: Node>(root: &N, pid: i32, registry: &mut Registry<N::Key, N>) -> Snapshot {
    let mut items = Vec::new();
    let mut left_out = 0;
    let mut on = |visit: Visit<N>| {
        if items.len() < MAX_ELEMENTS {
            items.push(item(&visit, pid, registry));
        } else {
            left_out += 1;
        }
        true
    };
    let mut walk = Walk::new(false, &mut on);
    walk.visit(root, 0, None, ("", ""));
    let (out_of_view, cut_short) = (walk.out_of_view, walk.cut_short);
    Snapshot {
        items,
        left_out,
        out_of_view,
        cut_short,
    }
}

/// Finds the elements under `root` for which `wanted` holds, with `whole` also those out of view. It
/// gets the kind and the label, or for text its content.
pub fn search<N: Node>(
    root: &N,
    pid: i32,
    registry: &mut Registry<N::Key, N>,
    whole: bool,
    limit: usize,
    wanted: impl Fn(&str, &str) -> bool,
) -> Vec<Found<N>> {
    let mut found = Vec::new();
    let mut on = |visit: Visit<N>| {
        if wanted(&kind(visit.attrs), label(visit.attrs)) {
            found.push(Found {
                node: visit.node.clone(),
                item: item(&visit, pid, registry),
                is_control: visit.attrs.is_control(),
                inside: visit.inside.to_owned(),
            });
        }
        found.len() < limit
    };
    Walk::new(whole, &mut on).visit(root, 0, None, ("", ""));
    found
}

/// Whether an element in view under `root` has `needle` in its label or value, in any case.
pub fn contains_text<N: Node>(root: &N, needle: &str) -> bool {
    let needle = plain(needle);
    let mut found = false;
    let mut on = |visit: Visit<N>| {
        let value = if visit.attrs.is_secure() {
            ""
        } else {
            &visit.attrs.value
        };
        found = plain(label(visit.attrs)).contains(&needle) || plain(value).contains(&needle);
        !found
    };
    Walk::new(false, &mut on).visit(root, 0, None, ("", ""));
    found
}

/// The element's name now, as a listing would show it, or `None` if it no longer exists.
pub fn name_of<N: Node>(node: &N) -> Option<String> {
    let mut attrs = node.read()?.0;
    if attrs.role.is_empty() {
        return None;
    }
    name_by_title_element(node, &mut attrs);
    Some(name(&attrs))
}

/// Text for comparing: small letters, single spaces, plain quotes, and no dots at the end, which
/// menus and buttons use to say that a dialog follows.
pub fn plain(text: &str) -> String {
    let text = text
        .to_lowercase()
        .replace(['\u{2018}', '\u{2019}'], "'")
        .replace(['\u{201c}', '\u{201d}'], "\"");
    let words: Vec<_> = text.split_whitespace().collect();
    words
        .join(" ")
        .trim_end_matches(['\u{2026}', '.'])
        .trim_end()
        .to_owned()
}

/// How people and agents see the element, such as `button "Save"`.
fn name(attrs: &Attrs) -> String {
    join(&kind(attrs), label(attrs))
}

/// `button` and `Save` make `button "Save"`.
pub fn join(kind: &str, label: &str) -> String {
    match label.trim() {
        "" => kind.to_owned(),
        label => format!("{kind} {}", quote(label, MAX_TEXT)),
    }
}

fn kind(attrs: &Attrs) -> String {
    if attrs.is_secure() {
        return "password field".into();
    }
    match attrs.role.as_str() {
        "AXStaticText" => "text".into(),
        role => spaced(role.strip_prefix("AX").unwrap_or(role)),
    }
}

fn label(attrs: &Attrs) -> &str {
    match (attrs.label(), attrs.subrole.as_str()) {
        ("", _) if attrs.is_text() => attrs.value.trim(),
        ("", "AXCloseButton") => "close window",
        ("", "AXMinimizeButton") => "minimize window",
        ("", "AXFullScreenButton" | "AXZoomButton") => "zoom window",
        (label, _) => label,
    }
}

/// `PopUpButton` becomes `pop up button`.
fn spaced(role: &str) -> String {
    let mut out = String::with_capacity(role.len() + 4);
    for (index, letter) in role.char_indices() {
        if letter.is_uppercase() && index > 0 {
            out.push(' ');
        }
        out.extend(letter.to_lowercase());
    }
    out
}

fn quote(text: &str, limit: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(limit) {
        None => format!("{text:?}"),
        Some((end, _)) => format!(
            "{:?} (+{} characters)",
            &text[..end],
            text[end..].chars().count()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[derive(Clone)]
    struct Fake(Rc<(usize, Attrs, Vec<Fake>)>);

    impl Node for Fake {
        type Key = usize;
        fn key(&self) -> usize {
            Rc::as_ptr(&self.0) as usize
        }
        fn read(&self) -> Option<(Attrs, Vec<Self>)> {
            Some((self.0.1.clone(), self.0.2.clone()))
        }
        fn title_element(&self) -> Option<String> {
            (self.0.0 == 1).then(|| "Email".into())
        }
    }

    const WINDOW: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 500.0,
        height: 500.0,
    };

    fn attrs(role: &str, title: &str) -> Attrs {
        Attrs {
            role: role.into(),
            title: title.into(),
            frame: Some(Rect {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 30.0,
            }),
            ..Attrs::default()
        }
    }

    fn node(attrs: Attrs, children: Vec<Fake>) -> Fake {
        Fake(Rc::new((0, attrs, children)))
    }

    fn window(children: Vec<Fake>) -> Fake {
        let mut attrs = attrs("AXWindow", "Untitled");
        attrs.frame = Some(WINDOW);
        node(attrs, children)
    }

    fn snapshot(root: &Fake) -> (Snapshot, Registry<usize, Fake>) {
        let mut registry = Registry::default();
        let snapshot = compact(root, 7, &mut registry);
        (snapshot, registry)
    }

    // spec: pilotos.R-006
    #[test]
    fn leaves_out_invisible_empty_and_decorative_elements() {
        let mut empty = attrs("AXButton", "No size");
        empty.frame = Some(Rect::default());
        let mut away = attrs("AXButton", "Below the window");
        away.frame.as_mut().unwrap().y = 900.0;
        let root = window(vec![
            node(
                attrs("AXGroup", ""),
                vec![node(attrs("AXButton", "Save"), vec![])],
            ),
            node(attrs("AXSplitter", ""), vec![]),
            node(attrs("AXImage", ""), vec![]),
            node(empty, vec![]),
            node(away, vec![]),
        ]);
        let (snapshot, registry) = snapshot(&root);
        assert_eq!(
            snapshot.text(),
            "e1 window \"Untitled\"\n \
             e2 button \"Save\"\n\
             (1 elements are out of view: press and find reach them, or scroll)\n"
        );
        assert_eq!(registry.get("e2").unwrap().name, "button \"Save\"");
    }

    // spec: pilotos.R-006
    #[test]
    fn stops_at_the_cap_and_says_how_many_were_left_out() {
        let buttons = (0..450).map(|n| node(attrs("AXButton", &format!("b{n}")), vec![]));
        let (snapshot, _) = snapshot(&window(buttons.collect()));
        assert_eq!(snapshot.items.len(), MAX_ELEMENTS);
        assert_eq!(snapshot.left_out, 51); // the window takes one of the 400
        assert!(
            snapshot
                .text()
                .contains("(51 more elements were left out: use find)")
        );
    }

    // spec: pilotos.R-007
    #[test]
    fn a_secure_field_never_shows_its_value() {
        let mut password = attrs("AXTextField", "Password");
        password.subrole = "AXSecureTextField".into();
        password.value = "hunter2".into();
        let (snapshot, registry) = snapshot(&window(vec![node(password, vec![])]));
        assert!(!snapshot.text().contains("hunter2"));
        assert!(
            snapshot
                .text()
                .contains("password field \"Password\" (secure, value hidden)")
        );
        assert!(registry.get("e2").unwrap().secure);
    }

    #[test]
    fn a_scroll_area_hides_what_is_scrolled_away() {
        let mut area = attrs("AXScrollArea", "");
        area.frame = Some(Rect {
            height: 100.0,
            ..WINDOW
        });
        let mut below = attrs("AXButton", "Below");
        below.frame.as_mut().unwrap().y = 200.0;
        let root = window(vec![node(
            area,
            vec![
                node(attrs("AXButton", "Shown"), vec![]),
                node(below, vec![]),
            ],
        )]);
        let (snapshot, _) = snapshot(&root);
        assert!(snapshot.text().contains("Shown"));
        assert!(!snapshot.text().contains("Below"));
        assert_eq!(snapshot.out_of_view, 1);
    }

    #[test]
    fn a_label_inside_its_button_is_not_repeated() {
        let mut text = attrs("AXStaticText", "");
        text.value = "Save".into();
        let root = window(vec![node(
            attrs("AXButton", "Save"),
            vec![node(text, vec![])],
        )]);
        assert_eq!(snapshot(&root).0.items.len(), 2);
    }

    #[test]
    fn a_control_without_a_title_takes_the_one_of_its_label() {
        let field = Fake(Rc::new((1, attrs("AXTextField", ""), vec![])));
        let (snapshot, _) = snapshot(&window(vec![field]));
        assert!(snapshot.text().contains("text field \"Email\""));
    }

    #[test]
    fn finds_text_but_not_in_a_password() {
        let mut password = attrs("AXTextField", "Password");
        password.subrole = "AXSecureTextField".into();
        password.value = "hunter2".into();
        let root = window(vec![node(
            attrs("AXGroup", ""),
            vec![
                node(attrs("AXButton", "Save As"), vec![]),
                node(password, vec![]),
            ],
        )]);
        assert!(contains_text(&root, "save as"));
        assert!(!contains_text(&root, "hunter2"));

        let mut away = attrs("AXButton", "Below the window");
        away.frame.as_mut().unwrap().y = 900.0;
        assert!(!contains_text(&window(vec![node(away, vec![])]), "below"));
    }

    #[test]
    fn a_check_box_is_on_or_off() {
        let mut bold = attrs("AXCheckBox", "bold");
        bold.value = "1".into();
        let (snapshot, _) = snapshot(&window(vec![node(bold, vec![])]));
        assert!(snapshot.text().contains("check box \"bold\" value=\"on\""));
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        assert_eq!(quote("héllo", 2), "\"hé\" (+3 characters)");
        assert_eq!(quote("天地", 2), "\"天地\"");
        assert_eq!(spaced("PopUpButton"), "pop up button");
    }

    // spec: pilotos.R-015
    #[test]
    fn finds_by_label_out_of_view_too_and_says_what_holds_it() {
        let mut away = attrs("AXButton", "Below the window");
        away.frame.as_mut().unwrap().y = 900.0;
        let root = window(vec![
            node(attrs("AXToolbar", "Tools"), vec![node(away, vec![])]),
            node(attrs("AXButton", "Save"), vec![]),
        ]);
        let mut registry = Registry::default();
        let found = search(&root, 7, &mut registry, true, 9, |_, label| {
            label.contains("Below")
        });
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].inside, "toolbar \"Tools\"");
        assert!(found[0].is_control);
        assert!(registry.get(&found[0].item.id).is_ok());
    }

    #[test]
    fn compares_labels_as_people_read_them() {
        assert_eq!(plain("  Save  As\u{2026}"), "save as");
        assert_eq!(plain("Don\u{2019}t Allow"), "don't allow");
    }
}
