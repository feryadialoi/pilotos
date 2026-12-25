//! Knows a button with consequences by its label.

/// Whole words, in English and Bahasa Indonesia.
const WORDS: [&str; 26] = [
    "send",
    "delete",
    "erase",
    "trash",
    "uninstall",
    "buy",
    "pay",
    "purchase",
    "checkout",
    "transfer",
    "post",
    "publish",
    "tweet",
    "submit",
    "unsubscribe",
    "kirim",
    "kirimkan",
    "hapus",
    "beli",
    "bayar",
    "pesan sekarang",
    "posting",
    "terbitkan",
    "place order",
    "check out",
    "order now",
];
/// Chinese has no spaces between words.
const CHINESE: [&str; 16] = [
    "发送", "發送", "删除", "刪除", "购买", "購買", "支付", "付款", "发布", "發布", "转账", "轉帳",
    "提交", "下单", "下單", "卸载",
];
/// Elements that hold text or other elements, where such a word is only content.
const NOT_BUTTONS: [&str; 10] = [
    "text field",
    "text area",
    "search field",
    "combo box",
    "password field",
    "window",
    "web area",
    "sheet",
    "dialog",
    "heading",
];
/// A longer label is a sentence or a message in a list, not a button.
const MAX_LETTERS: usize = 40;

/// Whether pressing this element, named as in a snapshot, may have consequences.
pub fn has_consequences(name: &str) -> bool {
    let Some((role, label)) = name.split_once(" \"") else {
        return false;
    };
    if NOT_BUTTONS.contains(&role) || label.chars().count() > MAX_LETTERS {
        return false;
    }
    let label = label.to_lowercase();
    if CHINESE.iter().any(|word| label.contains(word)) {
        return true;
    }
    let words: Vec<_> = label
        .split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let padded = format!(" {} ", words.join(" "));
    WORDS
        .iter()
        .any(|word| padded.contains(&format!(" {word} ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: accessos.R-009
    #[test]
    fn knows_consequential_buttons_in_three_languages() {
        for name in [
            "button \"Send\"",
            "button \"Send Message…\"",
            "menu item \"Move to Trash\"",
            "text \"Post\"",
            "link \"Check out\"",
            "button \"Kirim\"",
            "button \"Hapus akun\"",
            "button \"删除\"",
        ] {
            assert!(has_consequences(name), "{name}");
        }
    }

    // spec: accessos.R-009
    #[test]
    fn leaves_ordinary_elements_alone() {
        for name in [
            "button",
            "button \"Save\"",
            "link \"Posts\"",
            "button \"Payment methods\"",
            "text field \"Send to\"",
            "window \"Delete old files\"",
            "text \"He asked me to send the report before Friday noon\"",
        ] {
            assert!(!has_consequences(name), "{name}");
        }
    }
}
