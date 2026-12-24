//! The dialog that adds one row.

use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window,
    component::{
        ActiveTheme as _, WindowExt as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        dialog::DialogFooter,
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use rusqlite::types::Value;

use super::edit_dialog::{Saved, sql_preview};
use crate::db::{
    Database,
    edit::{Edit, InputKind},
    schema::{ColumnInfo, TableInfo},
};
use crate::i18n::tr;

pub struct InsertDialog {
    database: Database,
    table: String,
    fields: Vec<(ColumnInfo, Entity<InputState>)>,
    error: Option<SharedString>,
    saving: bool,
    saved: Saved,
    _subscriptions: Vec<Subscription>,
}

impl InsertDialog {
    pub fn open(
        database: Database,
        table: &TableInfo,
        saved: Saved,
        window: &mut Window,
        cx: &mut App,
    ) {
        let title = tr!("insert.title", table = table.name);
        let view = cx.new(|cx| {
            let fields: Vec<_> = table
                .columns
                .iter()
                .filter(|column| !column.generated)
                .map(|column| {
                    let input = cx.new(|cx| {
                        InputState::new(window, cx).placeholder(placeholder(column, table))
                    });
                    (column.clone(), input)
                })
                .collect();
            let subscriptions = fields
                .iter()
                .map(|(_, input)| {
                    cx.subscribe(input, |this: &mut Self, _, event, cx| {
                        if matches!(event, InputEvent::Change) {
                            this.error = None;
                            cx.notify();
                        }
                    })
                })
                .collect();
            Self {
                database,
                table: table.name.clone(),
                fields,
                error: None,
                saving: false,
                saved,
                _subscriptions: subscriptions,
            }
        });
        let first = view.read(cx).fields.first().map(|(_, input)| input.clone());
        window.open_dialog(cx, move |dialog, _, cx| {
            let saving = view.read(cx).saving;
            dialog
                .title(title.clone())
                .w(px(560.))
                .child(view.clone())
                // Enter saves; the dialog only closes once that has succeeded.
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
                            Button::new("cancel-insert")
                                .outline()
                                .label(tr!("common.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("save-insert")
                                .primary()
                                .label(tr!("insert.save"))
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
        if let Some(input) = first {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    fn edit(&self, cx: &App) -> Edit {
        let values = self
            .fields
            .iter()
            .filter_map(|(column, input)| {
                let text = input.read(cx).value();
                if text.is_empty() {
                    return None;
                }
                // Numbers are written as numbers; for anything else, SQLite decides
                // whether it fits the column.
                let value = InputKind::for_column(column)
                    .parse(&text)
                    .unwrap_or_else(|_| Value::Text(text.to_string()));
                Some((column.name.clone(), value))
            })
            .collect();
        Edit::Insert {
            table: self.table.clone(),
            values,
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.saving = true;
        cx.notify();
        let edit = self.edit(cx);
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

fn placeholder(column: &ColumnInfo, table: &TableInfo) -> String {
    let single_key = table
        .columns
        .iter()
        .filter(|column| column.primary_key > 0)
        .count()
        == 1;
    if let Some(default) = &column.default {
        tr!("insert.default", value = default)
    } else if single_key
        && column.primary_key == 1
        && column.declared_type.eq_ignore_ascii_case("integer")
    {
        tr!("insert.automatic")
    } else if column.not_null {
        tr!("insert.required")
    } else {
        "NULL".into()
    }
}

impl Render for InsertDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .id("insert-fields")
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .gap_2()
                    .children(self.fields.iter().map(|(column, input)| {
                        h_flex()
                            .gap_3()
                            .child(
                                v_flex()
                                    .w(px(160.))
                                    .flex_shrink_0()
                                    .text_sm()
                                    .child(div().truncate().child(column.name.clone()))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(column.declared_type.clone()),
                                    ),
                            )
                            .child(
                                Input::new(input)
                                    .id(SharedString::from(format!("insert-{}", column.name)))
                                    .aria_label(column.name.clone()),
                            )
                    })),
            )
            .child(sql_preview(self.edit(cx).preview(), cx))
            .when_some(self.error.clone(), |this, error| {
                this.child(Alert::error("insert-error", error))
            })
    }
}
