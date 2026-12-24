//! The data grid shared by table tabs, query results and table structure.

use std::rc::Rc;

use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, IntoElement,
    ParentElement as _, Pixels, SharedString, Styled as _, Window,
    component::{
        ActiveTheme as _,
        menu::PopupMenu,
        table::{Column, ColumnSort, TableDelegate, TableSelection, TableState},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use super::{CopyCell, CopyRow, DeleteRow, EditCell, ToggleRowPanel};
use crate::db::{query::Direction, value::Cell};
use crate::i18n::tr;

/// How many rows are measured to guess the column widths.
const MEASURED_ROWS: usize = 100;
const CHAR_WIDTH: f32 = 7.6;

type SortHandler = Rc<dyn Fn(usize, Option<Direction>, &mut Window, &mut App)>;

#[derive(Default)]
pub struct Grid {
    columns: Vec<SharedString>,
    widths: Vec<Pixels>,
    numeric: Vec<bool>,
    rows: Vec<Vec<Cell>>,
    sort: Option<(usize, Direction)>,
    on_sort: Option<SortHandler>,
    /// The owner of the grid, which handles the commands of the context menu.
    menu_target: Option<FocusHandle>,
    editable: bool,
    loading: bool,
    /// A function, so the text follows a change of language.
    empty_message: Option<fn() -> String>,
}

impl Grid {
    pub fn new(empty_message: fn() -> String) -> Self {
        Self {
            empty_message: Some(empty_message),
            ..Default::default()
        }
    }

    pub fn on_sort(
        mut self,
        handler: impl Fn(usize, Option<Direction>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_sort = Some(Rc::new(handler));
        self
    }

    pub fn menu_target(mut self, target: FocusHandle) -> Self {
        self.menu_target = Some(target);
        self
    }

    pub fn set_editable(&mut self, editable: bool) {
        self.editable = editable;
    }

    pub fn set_loading(&mut self, loading: bool) {
        self.loading = loading;
    }

    pub fn set_empty_message(&mut self, message: fn() -> String) {
        self.empty_message = Some(message);
    }

    pub fn set_sort(&mut self, sort: Option<(usize, Direction)>) {
        self.sort = sort;
    }

    /// Replaces the contents. Column widths are kept while the columns stay the same.
    pub fn set_data(&mut self, columns: Vec<SharedString>, rows: Vec<Vec<Cell>>) {
        self.numeric = (0..columns.len())
            .map(|ix| {
                let mut values = rows
                    .iter()
                    .map(|row| &row[ix])
                    .filter(|cell| !cell.is_null());
                let first = values.next();
                first.is_some_and(Cell::is_number) && values.all(Cell::is_number)
            })
            .collect();
        if self.columns != columns {
            self.widths = columns
                .iter()
                .enumerate()
                .map(|(ix, name)| {
                    let longest = rows
                        .iter()
                        .take(MEASURED_ROWS)
                        .map(|row| row[ix].preview().chars().count())
                        .chain([name.chars().count() + 4])
                        .max()
                        .unwrap_or_default();
                    px((longest as f32 * CHAR_WIDTH + 20.).clamp(72., 360.))
                })
                .collect();
        }
        self.columns = columns;
        self.rows = rows;
    }

    pub fn set_widths(&mut self, widths: &[Pixels]) {
        if widths.len() == self.widths.len() {
            self.widths = widths.to_vec();
        }
    }

    pub fn columns(&self) -> &[SharedString] {
        &self.columns
    }

    pub fn rows(&self) -> &[Vec<Cell>] {
        &self.rows
    }

    pub fn cell(&self, row: usize, column: usize) -> Option<&Cell> {
        self.rows.get(row)?.get(column)
    }
}

impl TableDelegate for Grid {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        // Query results can repeat a column name, so the position is part of the key.
        let name = self.columns[col_ix].clone();
        let column = Column::new(format!("{col_ix}:{name}"), name)
            .width(self.widths[col_ix])
            .min_width(px(48.))
            .max_width(px(1200.))
            .movable(false);
        let column = if self.numeric[col_ix] {
            column.text_right()
        } else {
            column
        };
        if self.on_sort.is_none() {
            return column;
        }
        column.sort(match self.sort {
            Some((ix, Direction::Ascending)) if ix == col_ix => ColumnSort::Ascending,
            Some((ix, Direction::Descending)) if ix == col_ix => ColumnSort::Descending,
            _ => ColumnSort::Default,
        })
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let direction = match sort {
            ColumnSort::Default => None,
            ColumnSort::Ascending => Some(Direction::Ascending),
            ColumnSort::Descending => Some(Direction::Descending),
        };
        self.sort = direction.map(|direction| (col_ix, direction));
        if let Some(on_sort) = self.on_sort.clone() {
            // The table is being updated, so its owner can only read it later.
            window.defer(cx, move |window, cx| on_sort(col_ix, direction, window, cx));
        }
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let cell = self.cell(row_ix, col_ix);
        let muted = matches!(cell, None | Some(Cell::Null | Cell::Blob { .. }));
        div()
            .w_full()
            .truncate()
            .when(self.numeric[col_ix], gpui_kit::Styled::text_right)
            .when(muted, |this| {
                this.italic().text_color(cx.theme().muted_foreground)
            })
            .child(cell.map(Cell::preview).unwrap_or_default())
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        self.cell(row_ix, col_ix).map(|cell| cell.preview().into())
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize, _: &App) -> String {
        self.cell(row_ix, col_ix)
            .map(Cell::full)
            .unwrap_or_default()
    }

    fn context_menu(
        &mut self,
        _: usize,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(target) = self.menu_target.clone() else {
            return menu;
        };
        let menu = menu
            .action_context(target)
            .menu(tr!("grid.copy_cell"), Box::new(CopyCell))
            .menu(tr!("grid.copy_row"), Box::new(CopyRow))
            .separator()
            .menu(tr!("grid.show_row_panel"), Box::new(ToggleRowPanel));
        if !self.editable {
            return menu;
        }
        menu.separator()
            .menu(tr!("grid.edit_cell"), Box::new(EditCell))
            .menu(tr!("grid.delete_row"), Box::new(DeleteRow))
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(cx.theme().muted_foreground)
            .children(self.empty_message.map(|message| message()))
    }

    fn loading(&self, _: &App) -> bool {
        self.loading
    }
}

/// A grid with cell selection, configured the same way in every tab.
pub fn new_table<T: 'static>(
    grid: Grid,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Entity<TableState<Grid>> {
    let table = cx.new(|cx| {
        TableState::new(grid, window, cx)
            .cell_selectable(true)
            .row_selectable(true)
            .col_selectable(false)
            .col_movable(false)
    });
    // A right click also selects the cell, so the menu commands have a clear target.
    // Column widths are remembered because `refresh` rebuilds every column.
    cx.subscribe(&table, |_, table, event: &TableEvent, cx| match event {
        TableEvent::RightClickedCell(row, column) => {
            table.update(cx, |table, cx| table.set_selected_cell(*row, *column, cx));
        }
        TableEvent::ColumnWidthsChanged(widths) => {
            table.update(cx, |table, _| table.delegate_mut().set_widths(widths));
        }
        _ => {}
    })
    .detach();
    table
}

use gpui_kit::component::table::TableEvent;

/// The selected row, whether through a cell or a row header.
pub fn selected_row(table: &TableState<Grid>) -> Option<usize> {
    let row = match table.selection() {
        TableSelection::Row(row) | TableSelection::Cell(row, _) => row,
        _ => return None,
    };
    (row < table.delegate().rows().len()).then_some(row)
}

pub fn copy_cell(table: &Entity<TableState<Grid>>, cx: &mut App) {
    let table = table.read(cx);
    let text = match table.selection() {
        TableSelection::Cell(row, column) => table.delegate().cell(row, column).map(Cell::full),
        TableSelection::Row(row) => row_text(table.delegate(), row),
        _ => None,
    };
    if let Some(text) = text {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
}

/// Copies one row separated by tabs, ready to paste into a spreadsheet.
pub fn copy_row(table: &Entity<TableState<Grid>>, cx: &mut App) {
    let table = table.read(cx);
    if let Some(text) = selected_row(table).and_then(|row| row_text(table.delegate(), row)) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
}

fn row_text(grid: &Grid, row: usize) -> Option<String> {
    let cells: Vec<_> = grid
        .rows()
        .get(row)?
        .iter()
        .map(|cell| match cell {
            Cell::Null => String::new(),
            cell => cell.full().replace(['\t', '\n', '\r'], " "),
        })
        .collect();
    Some(cells.join("\t"))
}
