pub mod completion;
pub mod d1_dialog;
pub mod dialog;
pub mod edit_dialog;
pub mod favorite_dialog;
pub mod grid;
pub mod help_dialog;
pub mod import_dialog;
pub mod insert_dialog;
pub mod pick_dialog;
pub mod query_tab;
pub mod row_panel;
pub mod schema_dialog;
pub mod sidebar;
pub mod table_tab;
pub mod workspace;

#[cfg(test)]
mod tests;

use std::{
    path::{Path, PathBuf},
    sync::mpsc,
};

use anyhow::Result;
use cpui::{IconName, Key, Keymap, Shortcut, Ui, Waker};

use crate::db::{
    CancelToken, Database, Session,
    export::{Format, Source},
    schema::ObjectKind,
};
use crate::settings::Settings;
use dialog::Dialog;

cpui::actions! {
    /// What the shortcuts do that work anywhere in the window.
    pub enum Command {
        /// Opens a file.
        OpenDatabase = "open-database",
        /// Creates a file.
        NewDatabase = "new-database",
        /// Opens a query tab.
        NewQuery = "new-query",
        /// Closes the active tab, or the database when no tab is left.
        CloseTab = "close-tab",
        /// Closes the database and all its tabs.
        CloseDatabase = "close-database",
        /// Goes to the next tab.
        NextTab = "next-tab",
        /// Goes to the previous tab.
        PreviousTab = "previous-tab",
        /// Reads everything again.
        Refresh = "refresh",
        /// Shows or hides the row panel.
        ToggleRowPanel = "toggle-row-panel",
        /// Lists the shortcuts.
        ShowShortcuts = "show-shortcuts",
    }
}

/// How the shortcut for running a query or saving a cell is written.
pub const SECONDARY_ENTER: &str = if cfg!(target_os = "macos") {
    "Cmd+Enter"
} else {
    "Ctrl+Enter"
};

pub fn keymap() -> Keymap {
    Keymap::new()
        .bind("mod-o", Command::OpenDatabase)
        .bind("mod-shift-n", Command::NewDatabase)
        .bind("mod-t", Command::NewQuery)
        .bind("mod-w", Command::CloseTab)
        .bind("mod-shift-w", Command::CloseDatabase)
        .bind("ctrl-tab", Command::NextTab)
        .bind("ctrl-shift-tab", Command::PreviousTab)
        .bind("f5", Command::Refresh)
        .bind("mod-i", Command::ToggleRowPanel)
        .bind("f1", Command::ShowShortcuts)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Submit {
    One,
    /// With Shift, for the whole script.
    All,
}

/// Takes Ctrl+Enter. A text area would add a line and claim the shortcut, so this
/// has to be called before the text area is declared.
pub fn take_submit(ui: &mut Ui<'_>) -> Option<Submit> {
    let one = Shortcut::command(Key::Enter);
    let pressed = |shortcut| ui.input().shortcuts.contains(&shortcut);
    let submit = if pressed(one) {
        Submit::One
    } else if pressed(one.shift()) {
        Submit::All
    } else {
        return None;
    };
    ui.take_key(Key::Enter).then_some(submit)
}

/// Work on a background thread. Its result is picked up by the next frame.
pub struct Job<T>(mpsc::Receiver<T>);

impl<T> Job<T> {
    /// Takes the result out of `slot` once it is there.
    pub fn poll(slot: &mut Option<Self>) -> Option<T> {
        match slot.as_ref()?.0.try_recv() {
            Ok(value) => {
                *slot = None;
                Some(value)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                *slot = None;
                None
            }
        }
    }
}

/// What a tab or dialog asks of the workspace. Handled after the frame is built.
pub enum Request {
    Dialog(Box<Dialog>),
    /// This tab changed the data or the schema.
    DataChanged(u64),
    Export(Box<Export>),
    /// Shows the rows of another table that match a WHERE expression.
    OpenRows {
        table: String,
        filter: String,
    },
}

/// An export that waits for a file location.
pub struct Export {
    pub source: Source,
    pub format: Format,
    /// Runs on the background thread and provides the session.
    pub run: ExportRun,
}

pub type ExportRun =
    Box<dyn FnOnce(&dyn Fn(&Session) -> Result<u64>) -> Result<u64> + Send + 'static>;

/// What every part of the interface can reach.
pub struct Shared {
    pub settings: Settings,
    pub waker: Waker,
    pub requests: Vec<Request>,
    /// While a dialog is open, it gets the keys.
    pub has_dialog: bool,
    notices: Vec<(String, bool)>,
}

impl Shared {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            waker: Waker::new(|| {}),
            requests: vec![],
            has_dialog: false,
            notices: vec![],
        }
    }

    pub fn run<T: Send + 'static>(&self, work: impl FnOnce() -> T + Send + 'static) -> Job<T> {
        let (sender, receiver) = mpsc::channel();
        if cfg!(test) {
            // Tests keep the settings of each test on its own thread.
            _ = sender.send(work());
        } else {
            let waker = self.waker.clone();
            std::thread::spawn(move || {
                _ = sender.send(work());
                waker.wake();
            });
        }
        Job(receiver)
    }

    pub fn error(&mut self, error: &anyhow::Error) {
        self.notices.push((crate::db::message(error), true));
    }

    pub fn success(&mut self, message: String) {
        self.notices.push((message, false));
    }

    pub fn show_notices(&mut self, ui: &mut Ui<'_>) {
        for (message, failed) in self.notices.drain(..) {
            if failed {
                ui.toast(message).danger().persistent();
            } else {
                ui.toast(message).success();
            }
        }
    }
}

/// Shows SQL that cannot be edited.
pub fn sql_view(ui: &mut Ui<'_>, sql: &mut String) {
    ui.column().fill().px(8).py(6).children(|ui| {
        ui.textarea(sql)
            .h_fill()
            .mono()
            .no_wrap()
            .unframed()
            .read_only()
            .aria_label(crate::i18n::tr!("common.object_sql"));
    });
}

pub fn object_icon(kind: ObjectKind) -> IconName {
    match kind {
        ObjectKind::Table => IconName::Table,
        ObjectKind::View => IconName::Eye,
        ObjectKind::Index => IconName::Key,
        ObjectKind::Trigger => IconName::Zap,
    }
}

/// Where a file dialog starts: next to the open database.
pub fn start_directory(database: Option<&Database>) -> PathBuf {
    database
        .and_then(|database| database.path()?.parent())
        .map(Path::to_path_buf)
        .or_else(dirs::document_dir)
        .unwrap_or_default()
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
pub fn file_name(name: &str) -> String {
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
