//! Texts in the system language: German, otherwise English. Log messages are
//! always English.

use std::sync::OnceLock;

/// The language gettext would choose, given the two there are.
fn is_german(var: impl Fn(&str) -> Option<String>) -> bool {
    let set = |name| var(name).filter(|v| !v.is_empty());
    let locale = set("LC_ALL").or_else(|| set("LC_MESSAGES")).or_else(|| set("LANG")).unwrap_or_default();
    if matches!(locale.split('.').next(), Some("" | "C" | "POSIX")) {
        return false;
    }
    // Ordered list, e.g. "fr:de:en"
    set("LANGUAGE")
        .unwrap_or(locale)
        .split(':')
        .map(|l| l.split(['_', '.', '@']).next().unwrap_or_default())
        .find(|l| matches!(*l, "de" | "en"))
        == Some("de")
}

pub fn german() -> bool {
    static GERMAN: OnceLock<bool> = OnceLock::new();
    *GERMAN.get_or_init(|| is_german(|name| std::env::var(name).ok()))
}

pub fn tr(de: &'static str, en: &'static str) -> &'static str {
    if german() { de } else { en }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language() {
        let german = |vars: &[(&str, &str)]| {
            is_german(|name| vars.iter().find(|v| v.0 == name).map(|v| v.1.to_string()))
        };
        assert!(german(&[("LANG", "de_DE.UTF-8")]));
        assert!(german(&[("LANG", "de_AT.UTF-8"), ("LANGUAGE", "")]));
        assert!(german(&[("LANG", "en_US.UTF-8"), ("LANGUAGE", "fr:de:en")]));
        assert!(german(&[("LANG", "en_US.UTF-8"), ("LC_MESSAGES", "de_DE.UTF-8")]));
        assert!(!german(&[("LANG", "de_DE.UTF-8"), ("LC_ALL", "C.UTF-8"), ("LANGUAGE", "de")]));
        assert!(!german(&[("LANG", "de_DE.UTF-8"), ("LANGUAGE", "en_US:de")]));
        assert!(!german(&[("LANG", "fr_FR.UTF-8")]));
        assert!(!german(&[]));
    }
}
