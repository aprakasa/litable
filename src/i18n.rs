//! Interface languages. Texts live in `locales/*.yml`, one file per language.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "en")]
    English,
    #[serde(rename = "id")]
    Indonesian,
}

impl Language {
    pub const ALL: [Language; 2] = [Language::English, Language::Indonesian];

    /// The name of the file in `locales`.
    pub fn code(self) -> &'static str {
        match self {
            Language::English => "en",
            Language::Indonesian => "id",
        }
    }

    /// Each language is listed in its own words, so people can always find theirs.
    pub fn name(self) -> &'static str {
        match self {
            Language::English => "English",
            Language::Indonesian => "Bahasa Indonesia",
        }
    }

    pub fn thousands_separator(self) -> char {
        match self {
            Language::English => ',',
            Language::Indonesian => '.',
        }
    }

    pub fn decimal_separator(self) -> char {
        match self {
            Language::English => '.',
            Language::Indonesian => ',',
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
        if count == 1 {
            $crate::i18n::tr!(concat!($key, ".one"), count = formatted $(, $name = $value)*)
        } else {
            $crate::i18n::tr!(concat!($key, ".other"), count = formatted $(, $name = $value)*)
        }
    }};
}

pub(crate) use {tr, tr_count};
