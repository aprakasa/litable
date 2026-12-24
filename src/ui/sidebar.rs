//! The searchable list of database objects.

use gpui_kit::{
    App, Context, IntoElement, ParentElement as _, SharedString, Styled as _, Task, Window,
    component::{
        ActiveTheme as _, Icon, IndexPath, Sizable as _, h_flex,
        list::{ListDelegate, ListItem, ListState},
    },
    div,
};

use super::object_icon;
use crate::db::schema::{ObjectKind, Schema, SchemaObject};
use crate::i18n::tr;

#[derive(Default)]
pub struct Sidebar {
    schema: Schema,
    query: String,
    /// The groups that still have items after searching.
    sections: Vec<(ObjectKind, Vec<SchemaObject>)>,
    selected: Option<IndexPath>,
}

impl Sidebar {
    pub fn set_schema(&mut self, schema: Schema) {
        self.schema = schema;
        self.selected = None;
        self.filter();
    }

    pub fn object(&self, ix: IndexPath) -> Option<&SchemaObject> {
        self.sections.get(ix.section)?.1.get(ix.row)
    }

    pub fn find(&self, name: &str) -> Option<IndexPath> {
        let mut sections = self.sections.iter().enumerate();
        sections.find_map(|(section, (_, objects))| {
            let row = objects.iter().position(|object| object.name == name)?;
            Some(IndexPath::new(row).section(section))
        })
    }

    fn filter(&mut self) {
        let query = self.query.trim().to_lowercase();
        self.sections = ObjectKind::ALL
            .into_iter()
            .map(|kind| {
                let objects: Vec<_> = self
                    .schema
                    .of_kind(kind)
                    .filter(|object| object.name.to_lowercase().contains(&query))
                    .cloned()
                    .collect();
                (kind, objects)
            })
            .filter(|(_, objects)| !objects.is_empty())
            .collect();
    }
}

impl ListDelegate for Sidebar {
    type Item = ListItem;

    fn perform_search(
        &mut self,
        query: &str,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        self.query = query.to_string();
        self.filter();
        cx.notify();
        Task::ready(())
    }

    fn sections_count(&self, _: &App) -> usize {
        self.sections.len()
    }

    fn items_count(&self, section: usize, _: &App) -> usize {
        self.sections
            .get(section)
            .map_or(0, |(_, items)| items.len())
    }

    fn render_section_header(
        &mut self,
        section: usize,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<impl IntoElement> {
        let (kind, objects) = self.sections.get(section)?;
        Some(
            h_flex()
                .px_2()
                .pt_2()
                .pb_1()
                .gap_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(kind.label())
                .child(objects.len().to_string()),
        )
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<ListItem> {
        let object = self.object(ix)?;
        Some(
            // Object names are unique within a database.
            ListItem::new(SharedString::from(format!("object-{}", object.name)))
                .selected(self.selected == Some(ix))
                .px_2()
                .py_1()
                .child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .child(
                            Icon::new(object_icon(object.kind))
                                .small()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(div().flex_1().truncate().child(object.name.clone())),
                ),
        )
    }

    fn item_accessibility_label(&self, ix: IndexPath, _: &App) -> Option<SharedString> {
        self.object(ix).map(|object| object.name.clone().into())
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        let message = if self.query.trim().is_empty() {
            tr!("sidebar.empty")
        } else {
            tr!("sidebar.no_match")
        };
        div()
            .size_full()
            .p_4()
            .text_center()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(message)
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        self.selected = ix;
        cx.notify();
    }
}
