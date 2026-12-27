//! What is remembered between sessions: databases, queries, theme and language.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{db::d1::Address, i18n::Language};

const MAX_RECENT: usize = 10;
const MAX_HISTORY: usize = 200;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub recent: Vec<PathBuf>,
    /// The names of recent files that have a better one than their file name.
    labels: BTreeMap<PathBuf, String>,
    /// Recent Cloudflare D1 databases. Their tokens are kept elsewhere.
    pub d1: Vec<Address>,
    /// The account of the newest D1 database before the list was cleared.
    d1_account: Option<String>,
    /// Queries saved by the user, by name.
    pub favorites: BTreeMap<String, String>,
    /// Newest query first.
    pub history: Vec<String>,
    /// `None` follows the system theme.
    pub dark: Option<bool>,
    pub language: Language,
    /// Whether to ask GitHub for a new version when Litable starts.
    pub check_updates: bool,
    /// Where to save. `None` keeps everything in memory, which tests rely on.
    #[serde(skip)]
    file: Option<PathBuf>,
}

impl Settings {
    pub fn load() -> Self {
        dirs::config_dir()
            .map(|dir| Self::load_from(dir.join("litable").join("settings.json")))
            .unwrap_or_default()
    }

    fn load_from(file: PathBuf) -> Self {
        let mut settings = match std::fs::read(&file) {
            Ok(json) => serde_json::from_slice(&json).unwrap_or_else(|error| {
                // Keep the unreadable file, because the next save would replace it.
                eprintln!("Could not read {}: {error}", file.display());
                _ = std::fs::rename(&file, file.with_extension("json.invalid"));
                Settings::default()
            }),
            Err(_) => Settings::default(),
        };
        settings.file = Some(file);
        settings
    }

    /// Changes the settings and saves them right away.
    pub fn update(&mut self, change: impl FnOnce(&mut Settings)) {
        change(self);
        if let Err(error) = self.save() {
            eprintln!("Could not save the settings: {error:#}");
        }
    }

    fn save(&self) -> anyhow::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        if let Some(directory) = file.parent() {
            std::fs::create_dir_all(directory)?;
        }
        // Write to another file first, so a failure leaves the old settings intact.
        let temporary = file.with_extension("json.tmp");
        std::fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(temporary, file)?;
        Ok(())
    }

    pub fn remember_database(&mut self, path: &Path, label: Option<&str>) {
        self.recent.retain(|other| other != path);
        self.recent.insert(0, path.to_path_buf());
        self.recent.truncate(MAX_RECENT);
        self.labels.retain(|other, _| self.recent.contains(other));
        if let Some(label) = label {
            self.labels.insert(path.to_path_buf(), label.to_owned());
        }
    }

    pub fn label(&self, path: &Path) -> Option<&String> {
        self.labels.get(path)
    }

    pub fn forget_database(&mut self, path: &Path) {
        self.recent.retain(|other| other != path);
        self.labels.remove(path);
    }

    pub fn remember_d1(&mut self, address: &Address) {
        self.d1.retain(|other| other.id != address.id);
        self.d1.insert(0, address.clone());
        self.d1.truncate(MAX_RECENT);
    }

    /// The last account used. Its token stays saved until the user forgets it.
    pub fn d1_account(&self) -> Option<&String> {
        let newest = self.d1.first().map(|address| &address.account);
        newest.or(self.d1_account.as_ref())
    }

    pub fn forget_d1_account(&mut self, account: &str) {
        self.d1.retain(|other| other.account != account);
        self.d1_account.take_if(|other| other == account);
    }

    /// Empties the list of databases, but neither the files nor the saved token.
    pub fn clear_recent(&mut self) {
        self.d1_account = self.d1_account().cloned();
        self.recent.clear();
        self.labels.clear();
        self.d1.clear();
    }

    pub fn remember_query(&mut self, sql: &str) {
        let sql = sql.trim();
        if sql.is_empty() {
            return;
        }
        self.history.retain(|other| other != sql);
        self.history.insert(0, sql.to_string());
        self.history.truncate(MAX_HISTORY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testing::TempDatabase;

    #[test]
    fn settings_survive_a_restart() {
        let temp = TempDatabase::new("");
        let file = temp.file("config/settings.json");
        let mut settings = Settings::load_from(file.clone());
        settings.language = Language::Indonesian;
        settings.dark = Some(true);
        settings.remember_query("SELECT 1");
        settings.save().unwrap();

        let loaded = Settings::load_from(file);
        assert_eq!(loaded.language, Language::Indonesian);
        assert_eq!(loaded.dark, Some(true));
        assert_eq!(loaded.history, ["SELECT 1"]);
    }

    #[test]
    fn old_settings_without_a_language_still_load() {
        let temp = TempDatabase::new("");
        let file = temp.file("settings.json");
        std::fs::write(&file, r#"{"recent": ["a.db"], "dark": null}"#).unwrap();
        let settings = Settings::load_from(file);
        assert_eq!(settings.recent, [Path::new("a.db")]);
        assert_eq!(settings.language, Language::English);
    }

    #[test]
    fn remembers_d1_databases_until_the_account_is_forgotten() {
        let address = |account: &str, id: &str| Address {
            account: account.into(),
            id: id.into(),
            name: "shop".into(),
        };
        let mut settings = Settings::default();
        for address in [address("a", "1"), address("b", "2"), address("a", "1")] {
            settings.remember_d1(&address);
        }
        assert_eq!(settings.d1, [address("a", "1"), address("b", "2")]);
        settings.forget_d1_account("a");
        assert_eq!(settings.d1, [address("b", "2")]);
    }

    #[test]
    fn clearing_the_list_keeps_the_d1_account() {
        let mut settings = Settings::default();
        settings.remember_database(Path::new("a.db"), Some("shop"));
        settings.remember_d1(&Address {
            account: "a".into(),
            id: "1".into(),
            name: "shop".into(),
        });
        settings.remember_query("SELECT 1");
        for _ in 0..2 {
            settings.clear_recent();
            assert!(settings.recent.is_empty() && settings.d1.is_empty());
            assert_eq!(settings.label(Path::new("a.db")), None);
            assert_eq!(settings.d1_account().unwrap(), "a");
        }
        assert_eq!(settings.history, ["SELECT 1"]);
        settings.forget_d1_account("a");
        assert_eq!(settings.d1_account(), None);
    }

    #[test]
    fn unreadable_settings_are_kept_aside() {
        let temp = TempDatabase::new("");
        let file = temp.file("settings.json");
        std::fs::write(&file, "{ broken").unwrap();
        let settings = Settings::load_from(file.clone());
        assert!(settings.history.is_empty());
        let kept = std::fs::read_to_string(temp.file("settings.json.invalid")).unwrap();
        assert_eq!(kept, "{ broken");
        settings.save().unwrap();
        assert!(file.exists());
    }

    #[test]
    fn newest_entries_come_first_without_duplicates() {
        let mut settings = Settings::default();
        for sql in ["SELECT 1", "SELECT 2", " SELECT 1 ", "  "] {
            settings.remember_query(sql);
        }
        assert_eq!(settings.history, ["SELECT 1", "SELECT 2"]);

        for ix in 0..MAX_RECENT + 5 {
            settings.remember_database(Path::new(&format!("{ix}.db")), None);
        }
        assert_eq!(settings.recent.len(), MAX_RECENT);
        assert_eq!(settings.recent[0], Path::new("14.db"));
        settings.forget_database(Path::new("14.db"));
        assert_eq!(settings.recent[0], Path::new("13.db"));
    }
}
