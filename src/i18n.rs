//! Interface languages. Texts live in `locales/*.yml`, one file per language.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "en")]
    English,
    #[serde(rename = "id")]
    Indonesian,
    #[serde(rename = "es")]
    Spanish,
    #[serde(rename = "fr")]
    French,
    #[serde(rename = "pt-BR")]
    BrazilianPortuguese,
    #[serde(rename = "zh-CN")]
    SimplifiedChinese,
    #[serde(rename = "ja")]
    Japanese,
}

impl Language {
    /// In the order of the language menu.
    pub const ALL: [Language; 7] = [
        Language::English,
        Language::Indonesian,
        Language::Spanish,
        Language::French,
        Language::BrazilianPortuguese,
        Language::SimplifiedChinese,
        Language::Japanese,
    ];

    /// The name of the file in `locales`.
    pub fn code(self) -> &'static str {
        match self {
            Language::English => "en",
            Language::Indonesian => "id",
            Language::Spanish => "es",
            Language::French => "fr",
            Language::BrazilianPortuguese => "pt-BR",
            Language::SimplifiedChinese => "zh-CN",
            Language::Japanese => "ja",
        }
    }

    /// Each language is listed in its own words, so people can always find theirs.
    pub fn name(self) -> &'static str {
        match self {
            Language::English => "English",
            Language::Indonesian => "Bahasa Indonesia",
            Language::Spanish => "Español",
            Language::French => "Français",
            Language::BrazilianPortuguese => "Português (Brasil)",
            Language::SimplifiedChinese => "简体中文",
            Language::Japanese => "日本語",
        }
    }

    pub fn thousands_separator(self) -> char {
        match self {
            Language::English | Language::SimplifiedChinese | Language::Japanese => ',',
            Language::Indonesian | Language::Spanish | Language::BrazilianPortuguese => '.',
            // A narrow space that never breaks across lines.
            Language::French => '\u{202f}',
        }
    }

    pub fn decimal_separator(self) -> char {
        match self {
            Language::English | Language::SimplifiedChinese | Language::Japanese => '.',
            Language::Indonesian
            | Language::Spanish
            | Language::French
            | Language::BrazilianPortuguese => ',',
        }
    }

    /// Whether a count takes the `one` form of a text.
    pub fn is_singular(self, count: u64) -> bool {
        match self {
            Language::French | Language::BrazilianPortuguese => count <= 1,
            _ => count == 1,
        }
    }
}

#[cfg(not(test))]
mod state {
    use super::Language;
    use std::sync::RwLock;

    static CURRENT: RwLock<Language> = RwLock::new(Language::English);

    pub fn current() -> Language {
        *CURRENT.read().unwrap()
    }

    pub fn set_current(language: Language) {
        *CURRENT.write().unwrap() = language;
        // Menus and other parts that come with the component library. It falls
        // back to English for languages it does not have.
        gpui_kit::component::set_locale(language.code());
    }
}

/// Tests run in parallel, so each one gets its own language.
#[cfg(test)]
mod state {
    use super::Language;
    use std::cell::Cell;

    thread_local! {
        static CURRENT: Cell<Language> = const { Cell::new(Language::English) };
    }

    pub fn current() -> Language {
        CURRENT.get()
    }

    pub fn set_current(language: Language) {
        CURRENT.set(language);
    }
}

pub use state::{current, set_current};

/// Looks up a text in the current language.
macro_rules! tr {
    ($key:expr $(, $name:ident = $value:expr)* $(,)?) => {
        rust_i18n::t!(
            $key,
            locale = $crate::i18n::current().code()
            $(, $name = $value)*
        )
        .into_owned()
    };
}

/// Like [`tr!`] for a counted noun, with `one` and `other` forms.
macro_rules! tr_count {
    ($key:literal, $count:expr $(, $name:ident = $value:expr)* $(,)?) => {{
        let count: u64 = $count;
        let formatted = $crate::db::value::format_count(count);
        if $crate::i18n::current().is_singular(count) {
            $crate::i18n::tr!(concat!($key, ".one"), count = formatted $(, $name = $value)*)
        } else {
            $crate::i18n::tr!(concat!($key, ".other"), count = formatted $(, $name = $value)*)
        }
    }};
}

pub(crate) use {tr, tr_count};

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::{BTreeMap, BTreeSet},
        path::Path,
    };

    /// The files are flat `key: "text"` lines, so no YAML parser is needed.
    fn texts(language: Language) -> BTreeMap<String, String> {
        let file = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("locales")
            .join(format!("{}.yml", language.code()));
        std::fs::read_to_string(file)
            .unwrap()
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with(['#', '_']))
            .map(|line| {
                let (key, text) = line.split_once(": ").unwrap();
                (key.to_string(), text.trim_matches('"').to_string())
            })
            .collect()
    }

    fn placeholders(text: &str) -> BTreeSet<&str> {
        text.split("%{")
            .skip(1)
            .map(|rest| rest.split_once('}').unwrap().0)
            .collect()
    }

    /// Every key passed to `tr!` or `tr_count!` anywhere in the source.
    fn used_keys(directory: &Path, keys: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                used_keys(&path, keys);
                continue;
            }
            if path.file_name().is_some_and(|name| name == "i18n.rs") {
                continue;
            }
            let source = std::fs::read_to_string(path).unwrap();
            for (call, plural) in [("tr!(", false), ("tr_count!(", true)] {
                for rest in source.split(call).skip(1) {
                    let key = rest.trim_start().strip_prefix('"').unwrap();
                    let key = key.split_once('"').unwrap().0;
                    if plural {
                        keys.insert(format!("{key}.one"));
                        keys.insert(format!("{key}.other"));
                    } else {
                        keys.insert(key.to_string());
                    }
                }
            }
        }
    }

    #[test]
    fn every_language_has_the_same_texts() {
        let english = texts(Language::English);
        for language in Language::ALL {
            let translated = texts(language);
            assert!(
                english.keys().eq(translated.keys()),
                "{} has different keys",
                language.code()
            );
            for (key, text) in &translated {
                assert!(!text.is_empty(), "{key} is empty in {}", language.code());
                assert_eq!(placeholders(&english[key]), placeholders(text), "{key}");
            }
        }
    }

    /// Each file is really loaded under the code of its language.
    #[test]
    fn every_language_can_be_selected() {
        for language in Language::ALL {
            set_current(language);
            let expected = &texts(language)["workspace.welcome"];
            assert_eq!(&tr!("workspace.welcome"), expected);
        }
        set_current(Language::English);
    }

    #[test]
    fn every_text_is_used_and_exists() {
        let mut used = BTreeSet::new();
        used_keys(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut used,
        );
        let known: BTreeSet<_> = texts(Language::English).into_keys().collect();
        assert_eq!(used, known);
    }

    #[test]
    fn switches_language_and_picks_the_plural() {
        assert_eq!(tr_count!("count.rows", 1), "1 row");
        assert_eq!(tr_count!("count.rows", 1234), "1,234 rows");
        set_current(Language::Indonesian);
        assert_eq!(tr!("common.cancel"), "Batal");
        assert_eq!(tr_count!("count.rows", 1234), "1.234 baris");
        set_current(Language::French);
        assert_eq!(tr_count!("count.rows", 0), "0 ligne");
        assert_eq!(tr_count!("count.rows", 1234), "1\u{202f}234 lignes");
        set_current(Language::Spanish);
        assert_eq!(tr_count!("count.rows", 0), "0 filas");
        set_current(Language::English);
    }

    #[test]
    fn language_codes_match_the_saved_form() {
        for language in Language::ALL {
            let json = serde_json::to_string(&language).unwrap();
            assert_eq!(json, format!("\"{}\"", language.code()));
        }
    }
}
