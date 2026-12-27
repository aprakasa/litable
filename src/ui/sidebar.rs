//! The searchable list of database objects.

use cpui::{IconName, Ui};

use super::{object_icon, table_tab::icon_button};
use crate::db::schema::{ObjectKind, Schema, SchemaObject};
use crate::i18n::tr;

enum Row {
    Header(ObjectKind, usize),
    Object(SchemaObject),
}

pub enum SidebarEvent {
    Open(SchemaObject),
    NewTable,
    ImportCsv,
}

#[derive(Default)]
pub struct Sidebar {
    query: String,
    /// The groups that still have items after searching.
    rows: Vec<Row>,
    selected: Option<String>,
}

impl Sidebar {
    pub fn set_schema(&mut self, schema: &Schema) {
        let query = self.query.trim().to_lowercase();
        self.rows.clear();
        for kind in ObjectKind::ALL {
            let objects: Vec<_> = schema
                .of_kind(kind)
                .filter(|object| object.name.to_lowercase().contains(&query))
                .cloned()
                .collect();
            if !objects.is_empty() {
                self.rows.push(Row::Header(kind, objects.len()));
                self.rows.extend(objects.into_iter().map(Row::Object));
            }
        }
    }

    pub fn select(&mut self, name: &str) {
        self.selected = Some(name.to_owned());
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    /// `writable` allows adding tables.
    pub fn show(
        &mut self,
        ui: &mut Ui<'_>,
        schema: &Schema,
        writable: bool,
    ) -> Option<SidebarEvent> {
        let mut event = None;
        let search = ui.row().w_fill().p(8).gap(4).items_center().children(|ui| {
            let changed = ui
                .text_input(&mut self.query)
                .placeholder(tr!("sidebar.search"))
                .small()
                .icon(IconName::Search)
                .clearable()
                .changed();
            let add = icon_button(ui, IconName::Plus, tr!("sidebar.add"));
            let add = add.disabled(!writable).response();
            ui.dropdown_menu(&add).children(|ui| {
                let table = ui.menu_item(tr!("schema.new_table"));
                if table.icon(IconName::Table).clicked() {
                    event = Some(SidebarEvent::NewTable);
                }
                let import = ui.menu_item(tr!("import.open"));
                if import.icon(IconName::Upload).clicked() {
                    event = Some(SidebarEvent::ImportCsv);
                }
            });
            changed
        });
        if search {
            self.set_schema(schema);
        }
        if self.rows.is_empty() {
            let message = if self.query.trim().is_empty() {
                tr!("sidebar.empty")
            } else {
                tr!("sidebar.no_match")
            };
            ui.column().w_fill().p(16).items_center().children(|ui| {
                ui.text(message).text_sm().muted();
            });
            return event;
        }
        let mut opened = None;
        let Self { rows, selected, .. } = self;
        ui.list(rows.len())
            .row_height(28)
            .fill()
            .show(|ui, ix| match &rows[ix] {
                Row::Header(kind, count) => {
                    ui.row().fill().px(12).gap(4).items_end().children(|ui| {
                        ui.text(kind.label()).text_size(12).muted();
                        ui.text(count).text_size(12).muted();
                    });
                }
                Row::Object(object) => {
                    ui.row().fill().px(6).children(|ui| {
                        let mut current = selected.clone().unwrap_or_default();
                        // Object names are unique within a database.
                        let clicked = ui
                            .sidebar_item(&mut current, object.name.clone(), &object.name)
                            .icon(object_icon(object.kind))
                            .clicked();
                        if clicked {
                            opened = Some(object.clone());
                        }
                    });
                }
            });
        if let Some(object) = &opened {
            *selected = Some(object.name.clone());
        }
        opened.map(SidebarEvent::Open).or(event)
    }
}

#[cfg(test)]
impl Sidebar {
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }
}
