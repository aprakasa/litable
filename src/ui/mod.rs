pub mod completion;
pub mod d1_dialog;
pub mod edit_dialog;
pub mod grid;
pub mod insert_dialog;
pub mod query_tab;
pub mod row_panel;
pub mod sidebar;
pub mod table_tab;
pub mod workspace;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use anyhow::Result;
use gpui_kit::{
    App, AppContext as _, KeyBinding, Task, Window,
    assets::IconName as Lucide,
    component::{WindowExt as _, notification::Notification},
};

use crate::db::{
    CancelToken, Database, Session,
    export::{self, Format, Source},
};
use crate::i18n::tr_count;

gpui_kit::actions!(
    litable,
    [
        OpenDatabase,
        NewDatabase,
        ConnectD1,
        NewQuery,
        CloseTab,
        NextTab,
        PreviousTab,
        Refresh,
        RunStatement,
        RunAll,
        CopyCell,
        CopyRow,
        EditCell,
        DeleteRow,
        ToggleRowPanel,
    ]
);

pub const TABLE_CONTEXT: &str = "TableTab";
pub const QUERY_CONTEXT: &str = "QueryTab";

/// How the shortcut for running a query or saving a cell is written.
pub const SECONDARY_ENTER: &str = if cfg!(target_os = "macos") {
    "Cmd+Enter"
} else {
    "Ctrl+Enter"
};

/// A shortcut with Cmd on macOS and Ctrl elsewhere.
#[cfg(target_os = "macos")]
macro_rules! secondary {
    ($key:literal) => {
        concat!("cmd-", $key)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! secondary {
    ($key:literal) => {
        concat!("ctrl-", $key)
    };
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(secondary!("o"), OpenDatabase, None),
        KeyBinding::new(secondary!("shift-n"), NewDatabase, None),
        KeyBinding::new(secondary!("t"), NewQuery, None),
        KeyBinding::new(secondary!("w"), CloseTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new("f5", Refresh, None),
        KeyBinding::new(secondary!("enter"), RunStatement, Some(QUERY_CONTEXT)),
        KeyBinding::new(secondary!("shift-enter"), RunAll, Some(QUERY_CONTEXT)),
        // The editor has its own meaning for Enter; a context as deep as the
        // editor lets the run commands win.
        KeyBinding::new(secondary!("enter"), RunStatement, Some("QueryTab > Input")),
        KeyBinding::new(secondary!("shift-enter"), RunAll, Some("QueryTab > Input")),
        KeyBinding::new(secondary!("c"), CopyCell, Some("DataTable")),
        KeyBinding::new(secondary!("shift-c"), CopyRow, Some("DataTable")),
        KeyBinding::new("enter", EditCell, Some("TableTab > DataTable")),
        KeyBinding::new("f2", EditCell, Some("TableTab > DataTable")),
        KeyBinding::new("delete", DeleteRow, Some("TableTab > DataTable")),
        KeyBinding::new(secondary!("i"), ToggleRowPanel, Some(TABLE_CONTEXT)),
        KeyBinding::new(secondary!("i"), ToggleRowPanel, Some(QUERY_CONTEXT)),
    ]);
}

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Cloud,
        Database,
        DatabasePlus,
        Download,
        Funnel,
        Key,
        Languages,
        Lock,
        LockOpen,
        RotateCcwClock,
        Table2,
        Timer,
        Trash,
        Zap,
    ]
);

/// The component library's icons plus the ones only this app uses.
pub struct Assets;

impl gpui_kit::AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<gpui_kit::SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

pub fn object_icon(kind: crate::db::schema::ObjectKind) -> Lucide {
    use crate::db::schema::ObjectKind;
    match kind {
        ObjectKind::Table => Lucide::Table2,
        ObjectKind::View => Lucide::Eye,
        ObjectKind::Index => Lucide::Key,
        ObjectKind::Trigger => Lucide::Zap,
    }
}

pub fn notify_error(error: &anyhow::Error, window: &mut Window, cx: &mut App) {
    window.push_notification(
        Notification::error(crate::db::message(error)).autohide(false),
        cx,
    );
}

/// Asks for a file location, then exports on a background thread.
///
/// `run` is called on the background thread and provides the session.
pub fn export_with_prompt(
    database: &Database,
    source: Source,
    format: Format,
    run: impl FnOnce(&dyn Fn(&Session) -> Result<u64>) -> Result<u64> + Send + 'static,
    window: &mut Window,
    cx: &mut App,
) -> Task<()> {
    let directory = database
        .path()
        .and_then(Path::parent)
        .map(PathBuf::from)
        .or_else(dirs::document_dir)
        .unwrap_or_default();
    let name = format!("{}.{}", file_name(&source.table), format.extension());
    let prompt = cx.prompt_for_new_path(&directory, Some(&name));
    window.spawn(cx, async move |cx| {
        let path = match prompt.await {
            Ok(Ok(Some(path))) => path,
            Ok(Err(error)) => {
                _ = cx.update(|window, cx| notify_error(&error, window, cx));
                return;
            }
            _ => return,
        };
        let result = cx
            .background_spawn({
                let path = path.clone();
                async move { run(&|session| export::export(session, &source, format, &path)) }
            })
            .await;
        _ = cx.update(|window, cx| match result {
            Ok(count) => {
                let message = tr_count!("export.done", count, path = path.display());
                window.push_notification(Notification::success(message), cx);
            }
            Err(error) => notify_error(&error, window, cx),
        });
    })
}

/// Runs `work` with a read session that can be cancelled.
pub fn with_reader<R>(
    database: &Database,
    cancel: &CancelToken,
    work: impl FnOnce(&Session) -> Result<R>,
) -> Result<R> {
    let mut session = database.reader()?;
    cancel.attach(&mut session)?;
    work(&session)
}

/// Replaces characters that are not allowed in file names.
fn file_name(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_control() || "<>:\"/\\|?*".contains(ch) {
                '_'
            } else {
                ch
            }
        })
        .collect()
}
