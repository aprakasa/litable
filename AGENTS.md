# Working on Litable

Litable is a native desktop app to view and edit SQLite files and Cloudflare D1
databases. It is one Rust crate, drawn with [CPUI](https://cpui.io). `README.md`
describes what it does for its users; this file is for whoever changes the code,
people and coding agents alike.

## Check every change

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo deny check   # after changing dependencies; needs cargo-deny
```

All of them have to pass before a commit. GitHub does not check pushes or pull
requests, only version tags, so a mistake would not show up until a release.

`cargo test some_name` runs a single test. The whole suite takes a few seconds.

## Where things are

| Path | Contents |
| --- | --- |
| `src/db` | SQLite and D1. No interface code. |
| `src/db/mod.rs` | `Database` (where it is) and `Session` (an open connection to a file or D1). |
| `src/db/edit.rs`, `alter.rs`, `import.rs` | Changes to rows, to tables, and from CSV files. |
| `src/db/sql.rs` | Finds statements, tells whether they only read, and which ones are risky. |
| `src/ui/workspace.rs` | The window: open database, tabs, menus, and what tabs and dialogs ask for. |
| `src/ui/mod.rs` | `Shared`, `Job`, `Request`, and the shortcuts. |
| `src/ui/dialog.rs` | Every dialog, its `Outcome`, and the parts they share. |
| `src/ui/tests.rs` | Operates the real window with clicks and keys. |
| `locales` | The texts, one file per language. |
| `site` | The website, plain HTML, CSS and WebGL. `scripts/site.py` puts it together. |

## Rules that keep data safe

- Show the SQL before anything the user did not type themselves is run.
- An edit has to affect exactly the rows it was made for, or fail.
- Work with both files and D1. They differ:
  - D1 has no transactions over several requests, so nothing can be undone there.
  - D1 takes every parameter as text. Write numbers and NULL into the SQL as literals.
  - A statement can be 100 KB long and have 100 parameters.
  - Never send a change twice. After a lost connection, nobody knows whether it was
    made; `d1::Uncertain` says so.
  - Cloudflare bills the rows that are read. Do not count or scan a table unasked.
- Quote names with `quote_identifier` and values with the functions in
  `src/db/value.rs`.
- A read-only database must stay unchanged. Reading uses `Database::reader`.
- API tokens belong in the password store (`src/secrets.rs`), never in the
  settings, messages or logs.
- Litable only connects to Cloudflare, and to GitHub when the user asks for new
  versions. Do not add other connections.

## Interface

- CPUI builds the whole window again in every frame. Never read a file, a database
  or the network there: use `Shared::run`, then take the result with `Job::poll`.
- Tabs and dialogs do not change the workspace. They push a `Request` or return an
  `Outcome`.
- Only one dialog is open at a time.
- Look up CPUI's functions in its documentation or source. It is young and changes
  between versions.
- A menu item with `.checked()` keeps the menu open; plain items close it.
- Add a new shortcut to `keymap`, to the list in `help_dialog.rs` and to `README.md`.

## Texts

Every text the user sees goes through `tr!`, or `tr_count!` when it contains a
number that needs a plural (`.one` and `.other`). Write the key literally, so the
tests find it. Add each text to **all seven files** in `locales`; the tests fail if
a text is missing, unused, or has other placeholders.

English texts are short and plain: what happened, and what the user can do about it.

## Tests

- New behaviour needs a test: next to the code for `src/db`, in `src/ui/tests.rs`
  for the interface.
- `TempDatabase` makes a file that is deleted afterwards. `FakeCloudflare` answers
  like D1. Cover both when both are affected.
- Tests never use the network, the password store or the user's settings. Under
  `cfg!(test)`, `Shared::run` works on the calling thread.
- `harness.window.assert_snapshot("name")` with `CPUI_UPDATE_SNAPSHOTS=1` draws the
  window into `tests/snapshots`. That is useful to look at a change. Do not commit
  these pictures, because they differ between systems.
- `cargo run --features driver` starts the app with empty settings kept in memory.
  It never connects to Cloudflare, only to the address in `LITABLE_D1_API`.

## Website

- `python scripts/site.py` builds `dist/site`. Serve that folder as `/litable/` to look
  at it.
- It is written for phones first, in English, without libraries, trackers or files from
  other servers. Keep Lighthouse at 95 or more for phones, and the layout shift at 0.
- The script writes the version, the download links and the JSON-LD. The questions and
  features in the JSON-LD come from the page, so they only have to be changed there.
- Claims have to be true for the released version. Do not invent ratings or reviews.
- Every animation needs a still version for `prefers-reduced-motion`.

## Style

- `unsafe` is forbidden. The lints are in `Cargo.toml`; fix them instead of allowing
  them.
- Comments say why, in short sentences, and only where the code does not.
- Prefer what is already there over a new dependency. Size and memory use matter:
  the program is about 12 MB.
- A new dependency needs a license that `deny.toml` allows.

## Commits and releases

- [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/), in
  English, one topic per commit: `feat: …`, `fix: …`, `docs: …`.
- Update `README.md` in the same commit when something changes for users.
- Release only when the maintainer asks for it. Pushing a tag such as `v0.4.0` runs
  every check, builds all packages and publishes them. The tag has to match
  `version` in `Cargo.toml`.
- A release also publishes the website. For changes to the website alone, the maintainer
  starts the Website workflow by hand.
- Do not make the workflows run on pushes or pull requests.
