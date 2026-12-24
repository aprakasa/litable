//! The dialog that edits one cell. The SQL is always visible before it runs.

use std::rc::Rc;

use anyhow::Result;
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Window,
    component::{
        ActiveTheme as _, WindowExt as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        dialog::DialogFooter,
        h_flex,
        input::{self, InputEvent, Textarea, TextareaState},
        radio::RadioGroup,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use rusqlite::types::Value;

use super::SECONDARY_ENTER;
use crate::db::{
    Database,
    edit::{Edit, InputKind},
    schema::{ColumnInfo, TableInfo},
    value::Cell,
};
use crate::i18n::tr;

pub type Saved = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct EditDialog {
    database: Database,
    table: TableInfo,
    key_values: Vec<Value>,
    column: ColumnInfo,
    kind: InputKind,
    replaces_blob: bool,
    input: Entity<TextareaState>,
    error: Option<SharedString>,
    saving: bool,
    saved: Saved,
    _subscription: Subscription,
}

impl EditDialog {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        database: Database,
        table: TableInfo,
        key_values: Vec<Value>,
        column: ColumnInfo,
        cell: &Cell,
        saved: Saved,
        window: &mut Window,
        cx: &mut App,
    ) {
        let title = tr!("edit.title", table = table.name, column = column.name);
        let kind = match cell {
            Cell::Integer(_) => InputKind::Integer,
            Cell::Real(_) => InputKind::Real,
            Cell::Text(_) => InputKind::Text,
            Cell::Null | Cell::Blob { .. } => InputKind::for_column(&column),
        };
        let text = match cell {
            Cell::Null | Cell::Blob { .. } => String::new(),
            cell => cell.full(),
        };
        let view = cx.new(|cx| {
            let input = cx.new(|cx| TextareaState::new(window, cx).rows(6).default_value(text));
            let subscription = cx.subscribe(&input, |this: &mut Self, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    // Typing means the user wants a value, not NULL.
                    if this.kind == InputKind::Null {
                        this.kind = InputKind::for_column(&this.column);
                    }
                    this.error = None;
                    cx.notify();
                }
            });
            Self {
                database,
                table,
                key_values,
                column,
                kind,
                replaces_blob: matches!(cell, Cell::Blob { .. }),
                input,
                error: None,
                saving: false,
                saved,
                _subscription: subscription,
            }
        });
        let input = view.read(cx).input.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let saving = view.read(cx).saving;
            dialog
                .title(title.clone())
                .w(px(560.))
                .child(view.clone())
                // The dialog only closes once saving has succeeded.
                .on_ok({
                    let view = view.clone();
                    move |_, window, cx| {
                        view.update(cx, |view, cx| view.save(window, cx));
                        false
                    }
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cancel-edit")
                                .outline()
                                .label(tr!("common.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("save-edit")
                                .primary()
                                .label(tr!("edit.save"))
                                .tooltip(SECONDARY_ENTER)
                                .loading(saving)
                                .on_click({
                                    let view = view.clone();
                                    move |_, window, cx| {
                                        view.update(cx, |view, cx| view.save(window, cx));
                                    }
                                }),
                        ),
                )
        });
        input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn edit(&self, cx: &App) -> Result<Edit> {
        let value = self.kind.parse(&self.input.read(cx).value())?;
        Edit::update(
            &self.table,
            self.key_values.clone(),
            &self.column.name,
            value,
        )
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let edit = match self.edit(cx) {
            Ok(edit) => edit,
            Err(error) => {
                self.error = Some(crate::db::message(&error).into());
                cx.notify();
                return;
            }
        };
        self.saving = true;
        cx.notify();
        let database = self.database.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { edit.apply(&mut database.connect()?) })
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match result {
                    Ok(()) => {
                        window.close_dialog(cx);
                        let saved = this.saved.clone();
                        window.defer(cx, move |window, cx| saved(window, cx));
                    }
                    Err(error) => this.error = Some(crate::db::message(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for EditDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = self.edit(cx);
        let declared = &self.column.declared_type;
        v_flex()
            .gap_3()
            // Enter adds a line to the text, so saving uses Ctrl+Enter.
            .capture_action(cx.listener(|this, action: &input::Enter, window, cx| {
                if action.secondary {
                    cx.stop_propagation();
                    this.save(window, cx);
                }
            }))
            .child(
                h_flex()
                    .gap_4()
                    .child(
                        RadioGroup::horizontal("edit-kind")
                            .children(InputKind::ALL.map(InputKind::label))
                            .selected_index(
                                InputKind::ALL.iter().position(|kind| *kind == self.kind),
                            )
                            .on_change(cx.listener(|this, ix: &usize, _, cx| {
                                this.kind = InputKind::ALL[*ix];
                                this.error = None;
                                cx.notify();
                            })),
                    )
                    .when(!declared.is_empty(), |this| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr!("edit.column_type", declared = declared)),
                        )
                    }),
            )
            .child(
                Textarea::new(&self.input)
                    .aria_label(tr!("edit.new_value"))
                    .disabled(self.kind == InputKind::Null),
            )
            .when(self.replaces_blob, |this| {
                this.child(Alert::warning("edit-blob", tr!("edit.replaces_blob")))
            })
            .child(sql_preview(
                match &preview {
                    Ok(edit) => edit.preview(),
                    Err(error) => format!("-- {}", crate::db::message(error)),
                },
                cx,
            ))
            .when_some(self.error.clone(), |this, error| {
                this.child(Alert::error("edit-error", error))
            })
    }
}

/// A box with the SQL that is about to run.
pub fn sql_preview(sql: String, cx: &App) -> impl IntoElement {
    const MAX_CHARS: usize = 1500;
    let sql = match sql.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => format!("{}…", &sql[..end]),
        None => sql,
    };
    div()
        .w_full()
        .max_h(px(160.))
        .overflow_hidden()
        .p_2()
        .rounded(cx.theme().radius)
        .bg(cx.theme().muted)
        .text_sm()
        .font_family(cx.theme().mono_font_family.clone())
        .child(sql)
}
