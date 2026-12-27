//! Finds the D1 databases that Cloudflare's tools keep on this computer during
//! development. They are ordinary SQLite files with a hash as their name.

use std::path::{Path, PathBuf};

use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::{Digest as _, Sha256};

/// The folder with the databases. `wrangler dev` keeps it in `.wrangler/state/v3/d1`
/// and `cf dev` in `.cloudflare/state`, unless told otherwise.
const FOLDER: &str = "miniflare-D1DatabaseObject";
const CONFIGS: [&str; 4] = [
    "wrangler.toml",
    "wrangler.json",
    "wrangler.jsonc",
    "cloudflare.config.ts",
];
/// Large folders that never hold a project's configuration.
const SKIPPED: [&str; 5] = ["node_modules", ".git", "target", "dist", ".next"];
/// Deep enough for `apps/name/.wrangler/state/v3/d1` inside a large project.
const MAX_DEPTH: usize = 8;
/// Keeps a search of a whole disk from taking forever.
const MAX_FOLDERS: usize = 20_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalD1 {
    /// `None` when no configuration mentions the database.
    pub name: Option<String>,
    pub path: PathBuf,
}

/// Every local D1 database in a project folder.
pub fn find(folder: &Path) -> Vec<LocalD1> {
    let mut configs = Vec::new();
    let mut files = Vec::new();
    let mut waiting = vec![(project(folder).to_path_buf(), 0)];
    let mut visited = 0;
    while let Some((folder, depth)) = waiting.pop() {
        visited += 1;
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        let holds_databases = folder.file_name().is_some_and(|name| name == FOLDER);
        for entry in entries.flatten() {
            // Links are not followed, so this cannot go in circles.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if kind.is_dir() {
                let wanted = !SKIPPED.contains(&&name[..]) && depth < MAX_DEPTH;
                if wanted && visited + waiting.len() < MAX_FOLDERS {
                    waiting.push((entry.path(), depth + 1));
                }
            } else if CONFIGS.contains(&&name[..]) {
                configs.extend(std::fs::read_to_string(entry.path()));
            } else if holds_databases && name.ends_with(".sqlite") && name != "metadata.sqlite" {
                files.push(entry.path());
            }
        }
    }
    let mut databases: Vec<_> = files
        .into_iter()
        .map(|path| LocalD1 {
            name: name_in(&configs, &path),
            path,
        })
        .collect();
    databases.sort_by(|a, b| (a.name.is_none(), a).cmp(&(b.name.is_none(), b)));
    databases
}

/// The name of a file that was opened directly, if it is a local D1 database.
pub fn name_of(path: &Path) -> Option<String> {
    if path.parent()?.file_name()? != FOLDER {
        return None;
    }
    let project = project(path);
    let configs = CONFIGS.iter().map(|name| project.join(name));
    let configs: Vec<_> = configs
        .filter_map(|config| std::fs::read_to_string(config).ok())
        .collect();
    name_in(&configs, path)
}

/// The folder around a tool's own hidden folder, or the path itself.
pub fn project(path: &Path) -> &Path {
    path.ancestors()
        .find(|folder| {
            let name = folder.file_name();
            name.is_some_and(|name| name == ".wrangler" || name == ".cloudflare")
        })
        .and_then(Path::parent)
        .unwrap_or(path)
}

/// The file name is a hash of the ID in the configuration, so the text whose hash
/// it is must be the ID. The name stands next to it.
fn name_in(configs: &[String], path: &Path) -> Option<String> {
    let hash = path.file_stem()?.to_str()?;
    configs.iter().find_map(|config| {
        let (start, id) = strings(config).find(|(_, text)| file_name(text) == hash)?;
        let block = block_around(config, start);
        ["database_name", "databaseName", "name", "binding"]
            .iter()
            .find_map(|key| value_of(block, key))
            .or(Some(id))
            .map(str::to_owned)
    })
}

/// How Miniflare, which runs the local databases, names the file for an ID.
fn file_name(id: &str) -> String {
    let key = Sha256::digest(FOLDER.as_bytes());
    let half = |text: &[u8]| {
        let mut mac = Hmac::<Sha256>::new_from_slice(&key).expect("any length is a valid key");
        mac.update(text);
        mac.finalize().into_bytes()[..16].to_vec()
    };
    let first = half(id.as_bytes());
    let second = half(&first);
    super::value::hex(&[first, second].concat()).to_lowercase()
}

/// The quoted texts of a TOML, JSON or TypeScript file, and where they start.
fn strings(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut position = 0;
    std::iter::from_fn(move || {
        let rest = &text[position..];
        let open = rest.find(['"', '\''])?;
        let quote = rest[open..].chars().next()?;
        let start = position + open + 1;
        // Neither names nor IDs contain quotes or go over several lines.
        let length = text[start..].find([quote, '\n']);
        let end = length.map_or(text.len(), |length| start + length);
        position = (end + 1).min(text.len());
        Some((start, &text[start..end]))
    })
}

/// The `{…}` or `[[…]]` section around a position.
fn block_around(text: &str, position: usize) -> &str {
    let (before, after) = text.split_at(position);
    let start = [before.rfind('{'), before.rfind("\n[")];
    let start = start.into_iter().flatten().max().unwrap_or(0);
    let end = [after.find('}'), after.find("\n[")];
    let end = end.into_iter().flatten().min().unwrap_or(after.len());
    &text[start..position + end]
}

/// The quoted value after `key =` or `"key":`.
fn value_of<'a>(block: &'a str, key: &str) -> Option<&'a str> {
    block.match_indices(key).find_map(|(at, _)| {
        let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
        if block[..at].ends_with(is_word) {
            return None;
        }
        let rest = block[at + key.len()..].trim_start_matches(['"', '\'']);
        let rest = rest.trim_start().strip_prefix(['=', ':'])?.trim_start();
        if !rest.starts_with(['"', '\'']) {
            return None;
        }
        strings(rest).next().map(|(_, value)| value)
    })
}

impl PartialOrd for LocalD1 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for LocalD1 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (&self.name, &self.path).cmp(&(&other.name, &other.path))
    }
}

#[cfg(test)]
mod tests {
    use super::{super::testing::TempDatabase, *};

    const ID: &str = "11111111-2222-3333-4444-555555555555";
    /// The file that Miniflare 4.20260730 made for this ID.
    const FILE: &str = "f023adf8de81e80d62670e09f086149af129cccda34c51f26517069258c53e8c";
    const LOGS_FILE: &str = "08b805a94583aa5444e5ebe901e68c5dd4433c5c10b551830616dfda6a691f45";

    #[test]
    fn names_files_like_miniflare() {
        assert_eq!(file_name(ID), FILE);
        assert_eq!(file_name("logs-local"), LOGS_FILE);
    }

    #[test]
    fn finds_databases_and_their_names() {
        let temp = TempDatabase::new("");
        let project = temp.file("shop");
        let write = |path: &str, text: &str| {
            let path = project.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        write(
            "apps/api/wrangler.toml",
            &format!(
                "name = \"api\"\n# it's a comment\n\n[[d1_databases]]\nbinding = \"DB\"\n\
                 database_name = \"shop-production\"\ndatabase_id = \"{ID}\"\n\n\
                 [[r2_buckets]]\nbucket_name = \"files\"\n"
            ),
        );
        let state = "apps/api/.wrangler/state/v3/d1/miniflare-D1DatabaseObject";
        let shop = write(&format!("{state}/{FILE}.sqlite"), "");
        write(&format!("{state}/metadata.sqlite"), "");
        write(&format!("{state}/{FILE}.sqlite-wal"), "");
        write("node_modules/x/miniflare-D1DatabaseObject/a.sqlite", "");
        let logs = write(
            &format!("apps/logs/.cloudflare/state/v3/d1/{FOLDER}/{LOGS_FILE}.sqlite"),
            "",
        );

        let named = |name: Option<&str>, path: &Path| LocalD1 {
            name: name.map(Into::into),
            path: path.into(),
        };
        let shop = named(Some("shop-production"), &shop);
        assert_eq!(find(&project), [shop.clone(), named(None, &logs)]);
        assert_eq!(name_of(&shop.path), shop.name);
        // Choosing the hidden folder itself works too.
        assert_eq!(find(&project.join("apps/api/.wrangler")), [shop]);

        write(
            "apps/logs/wrangler.jsonc",
            r#"{ // Local only
                "name": "logs",
                "d1_databases": [
                    { "binding": "OTHER", "database_id": "x", "database_name": "other" },
                    { "database_id": "logs-local", "binding": "LOGS" },
                ] }"#,
        );
        assert_eq!(name_of(&logs).as_deref(), Some("LOGS"));
        assert_eq!(name_of(&temp.path()), None);
        assert!(find(&temp.file("nothing")).is_empty());
    }
}
