# Litable

[![Release](https://github.com/aprakasa/litable/actions/workflows/release.yml/badge.svg?event=push)](https://github.com/aprakasa/litable/actions/workflows/release.yml)

A fast, native viewer and editor for **SQLite** files and **Cloudflare D1**
databases, on Windows, macOS and Linux. See it on
[aprakasa.github.io/litable](https://aprakasa.github.io/litable/).

Litable is written in Rust with [CPUI](https://cpui.io), so there is no browser
engine inside and no graphics card is needed. It is a single program of about 12 MB
with SQLite built in, and nothing else needs to be installed.

![Litable showing a table of products, half in the light and half in the dark theme](docs/screenshot.webp)

## Features

- **Open SQLite files and D1 databases** with the same table browser, editor and
  queries, including the [local D1 databases](#local-d1) of `wrangler dev`.
  [What is different for D1](#cloudflare-d1)
- **Browse** tables and views page by page, sort by any column, search every
  column at once, or write your own `WHERE` filter.
- **Edit** cells, add rows, and delete one row or several. The exact SQL is shown
  before anything is changed, and nothing but the chosen rows changes.
- **Follow foreign keys** from a cell to the row it points at.
- **Create and change tables** with a form: add, rename and delete columns, and
  rename or delete the table.
- **Import CSV** files into a new table or one that exists. The separator, the
  header and the types of the columns are detected.
- **Query** with completion for tables, columns and aliases. Run one statement
  or the whole script, stop slow queries, go back through the history, and save
  queries by name.
- **Stay safe**: statements such as a `DELETE` without `WHERE` ask first, an open
  transaction is never lost silently, and read-only mode blocks every change.
- **Export** tables and full query results to CSV, JSON or SQL.
- **Follow changes** made by other programs with an automatic refresh, off by
  default.
- **Inspect** columns, indexes, foreign keys and the SQL behind every object.
- Light and dark themes that can follow the system.
- In **English**, **Indonesian**, **Spanish**, **French**, **Brazilian Portuguese**,
  **Simplified Chinese** and **Japanese**.

## Install

Packages for each version are on the
[releases page](https://github.com/aprakasa/litable/releases).

| System | Package |
| --- | --- |
| Windows 10 or later | `litable-*-windows-x64.zip` or `windows-arm64.zip` |
| macOS 13 or later | `litable-*-macos-arm64.zip` (Apple silicon) or `macos-x64.zip` (Intel) |
| Debian 12, Ubuntu 22.04 or later | `litable-*-linux-x64.deb` or `linux-arm64.deb` |
| Other Linux systems | `litable-*-linux-x64.tar.gz` or `linux-arm64.tar.gz` |

The packages are not signed with a paid certificate yet, so Windows SmartScreen
and macOS Gatekeeper show a warning the first time. On macOS, allow the app under
**System Settings → Privacy & Security**. `SHA256SUMS` lists the checksum of
every file.

## Use

### SQLite files

Drop a database on the window, choose one from the menu, or pass it on the
command line:

```sh
litable shop.db
```

### Editing

Double-click a cell to change it. The buttons above the table add a row and delete
the selected ones, and a right-click offers what can be done with a cell. If a
column is a foreign key, that includes going to the row it points at.

To create a table, choose **New table…** from the **+** above the list of tables.
Its columns are changed under **Structure**. Litable offers what SQLite can do in
one statement; the type of a column that exists cannot be changed that way.

Click **Editable** at the top to lock the database, so nothing can change by
accident.

### CSV files

Drop a `.csv` or `.tsv` file on the window while a database is open, or choose
**Import CSV…** from the **+** above the list of tables. The file has to be UTF-8;
Excel calls that “CSV UTF-8”. Numbers with leading zeros, such as `007`, stay text.

A SQLite file gets all rows or none. D1 receives large files in several parts, so
if one of them fails, Litable says how many rows were added before it.

### Local D1

`wrangler dev` keeps its D1 databases in the folder of the project. Choose
**Open local D1…** from the menu and then that folder, or drop the folder on the
window. Litable shows the name from the Wrangler configuration. No account or token
is needed, and nothing is sent to Cloudflare.

### Cloudflare D1

1. In the Cloudflare dashboard, create an API token with the permission
   **Account → D1 → Read**, or **Edit** to change data as well.
2. In Litable, choose **Connect to Cloudflare D1…** from the menu, then enter your
   account ID and the token.
3. Choose a database.

The token is kept in the password store of your system: Credential Manager on
Windows, Keychain on macOS, or a Secret Service such as GNOME Keyring or KWallet
on Linux. The settings file only holds the account ID and the names of recent
databases.

A D1 database opens read-only, even if the token allows more: Litable then only
sends statements that read. Click **Read only** to allow changes. Every edit shows
its SQL first, and nothing is ever sent twice. If the connection breaks during a
change, Litable tells you to check the data, because D1 may have made the change
anyway. D1 has no transactions across queries, so `BEGIN` does not work there.

Cloudflare bills by the number of rows a query reads, so that number is shown
below every result, and large tables are only counted when you ask for it.
Searching every column reads the whole table. D1 does not announce changes, so
press `F5` or turn on the automatic refresh. That one first asks D1 for its count
of changes, which reads no rows, and only reads the open table again when the
count moved, or once a minute to be sure.

In query results, D1 rounds integers above 2<sup>53</sup> and shows `3.0` as `3`.
Tables and their exports show the exact values.

### Shortcuts

| Shortcut | Action |
| --- | --- |
| `Ctrl+O` | Open a database |
| `Ctrl+Shift+N` | Create a database |
| `Ctrl+T` | New query |
| `Ctrl+W` | Close the tab, or the database when no tab is open |
| `Ctrl+Shift+W` | Close the database and all its tabs |
| `Ctrl+Tab`, `Ctrl+Shift+Tab` | Next or previous tab |
| `F5` | Refresh |
| `Ctrl+Enter` | Run the selection or the statement at the cursor |
| `Ctrl+Shift+Enter` | Run the whole script |
| `Enter` or double-click | Edit the selected cell |
| `Shift` or `Ctrl` with a click, `Shift+↓`, `Ctrl+A` | Select several rows |
| `Delete` | Delete the selected rows |
| `Ctrl+C` | Copy the selected cell |
| `Ctrl+Shift+C` | Copy the selected rows |
| `Ctrl+G` | Go to the row a foreign key points at |
| `Ctrl+I` | Show or hide the row panel |
| `F1` | List the shortcuts |

On macOS, use `Cmd` instead of `Ctrl`, except for switching tabs. `Cmd+Q` quits
Litable.

### Settings and privacy

Settings, saved queries and the query history are stored in `litable/settings.json`
inside the configuration directory of your system: `%APPDATA%` on Windows,
`~/Library/Application Support` on macOS and `~/.config` on Linux.

**Clear recent**, in the database menu and on the start screen, empties the list of
recent databases. The databases themselves and a saved API token are kept.

Litable makes no network connections, except to Cloudflare when you open a D1
database, and to GitHub if you ask for new versions under **Help → About Litable**.
Checking whenever Litable starts is off until you turn it on. It sends nothing but
the version of Litable.

## Build from source

Install [Rust](https://rustup.rs); the right version is picked up from
`rust-toolchain.toml`. Then install the tools for your system:

- **Windows**: Visual Studio Build Tools with the C++ workload and a Windows SDK.
- **macOS**: the Xcode command line tools.
- **Debian and Ubuntu**: run `scripts/install-linux-libraries.sh`.

```sh
cargo run --release
```

## Develop

[AGENTS.md](AGENTS.md) has the rules for changing the code, for people and coding
agents.

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo deny check   # licenses and known vulnerabilities, needs cargo-deny
```

| Path | Contents |
| --- | --- |
| `src/db` | Everything that talks to SQLite and D1. No interface code, so it is tested directly. |
| `src/ui` | The window, tabs and dialogs. `src/ui/tests.rs` operates the real window with clicks and keystrokes. |
| `src/secrets.rs` | API tokens in the password store of the system. |
| `src/updates.rs` | Asks GitHub for a new version, when the user wants that. |
| `src/i18n.rs`, `locales` | Languages and their texts. |
| `scripts`, `packaging` | Packages for each system. |
| `site` | The website. `python scripts/site.py` builds it into `dist/site`. |

Every database operation opens its own connection on a background thread, so a
slow query never freezes the window or another tab. The tests replace Cloudflare
with a small local server and never use the network or your passwords.

**Add a language**: copy `locales/en.yml`, translate it, and add the language to
`Language` in `src/i18n.rs`. The tests check that no text or placeholder is
missing.

**Commits** follow [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/).

**Release**: update `version` in `Cargo.toml`, commit, then push a tag such as
`v0.4.0`. GitHub Actions then runs every check on Windows, macOS and Linux, builds
the packages, and publishes the release if all of that succeeds. Nothing runs on
other pushes or on pull requests. To check a branch, run the CI workflow by hand;
the Release workflow, run by hand, builds the packages without publishing them.

**Website**: each release publishes it again with the new downloads. To show other
changes sooner, run the Website workflow by hand.

## Credits

The interface is inspired by [dbdelve](https://github.com/ShayanAbbas1/dbdelve).

## License

[MIT](LICENSE) © 2026 Arya Prakasa

Every package also contains the licenses of the open source software inside
Litable, in a folder named `licenses`. `scripts/licenses.py` collects them.
