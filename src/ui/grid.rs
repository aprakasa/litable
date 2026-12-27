//! The data grid shared by table tabs, query results and table structure.

use std::collections::BTreeSet;

use cpui::{Align, IconName, Key, Response, Shortcut, Sort, SortDirection, TableColumn, Ui};

use crate::db::{query::Direction, value::Cell};
use crate::i18n::{tr, tr_count};

/// How many rows are measured to guess the column widths.
const MEASURED_ROWS: usize = 100;
const CHAR_WIDTH: f32 = 7.6;

/// What the user did in a grid that its owner has to handle.
pub enum GridEvent {
    Sort(Option<(usize, Direction)>),
    /// Double click or Enter on the selected cell.
    Activate,
    Delete,
    ToggleRowPanel,
    /// Go to the row that the selected cell refers to.
    OpenReference,
}

/// The commands a right click offers.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Menu {
    None,
    Read,
    Edit,
}

#[derive(Default)]
pub struct Grid {
    columns: Vec<String>,
    /// The width of each column that fits its contents.
    fitting: Vec<f32>,
    /// The widths set by the user, or -1 for the fitting width.
    widths: Vec<f32>,
    numeric: Vec<bool>,
    rows: Vec<Vec<Cell>>,
    sort: Option<(usize, Direction)>,
    /// The row chosen last, and all rows that are selected.
    row: Option<usize>,
    marked: BTreeSet<usize>,
    column: usize,
    /// The table that the selected cell refers to.
    reference: Option<String>,
    scroll_to_top: bool,
    /// The table as it was in the last frame.
    response: Option<Response>,
    take_focus: bool,
    /// How far it was scrolled in the last frame. CPUI forgets it while another tab is shown.
    offset: f32,
    restore: bool,
}

impl Grid {
    pub fn set_sort(&mut self, sort: Option<(usize, Direction)>) {
        self.sort = sort;
    }

    /// Replaces the contents. Column widths are kept while the columns stay the same.
    pub fn set_data(&mut self, columns: Vec<String>, rows: Vec<Vec<Cell>>) {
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
            self.fitting = columns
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
                    (longest as f32 * CHAR_WIDTH + 20.).clamp(72., 360.)
                })
                .collect();
            self.widths = vec![];
        }
        self.columns = columns;
        self.rows = rows;
    }

    pub fn clear_selection(&mut self) {
        self.row = None;
        self.marked.clear();
        self.column = 0;
    }

    /// Only the row chosen last stays selected.
    pub fn select_one(&mut self) {
        self.marked = self.row.into_iter().collect();
    }

    pub fn set_reference(&mut self, table: Option<String>) {
        self.reference = table;
    }

    pub fn scroll_to_top(&mut self) {
        self.scroll_to_top = true;
    }

    /// Moves the keyboard to the grid in the next frame.
    pub fn focus(&mut self) {
        self.take_focus = true;
        self.restore = true;
    }

    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    pub fn rows(&self) -> &[Vec<Cell>] {
        &self.rows
    }

    pub fn selected_row(&self) -> Option<usize> {
        self.row.filter(|row| *row < self.rows.len())
    }

    pub fn selected_rows(&self) -> Vec<usize> {
        self.marked.range(..self.rows.len()).copied().collect()
    }

    pub fn selected_cell(&self) -> Option<(usize, usize)> {
        let row = self.selected_row()?;
        (self.column < self.columns.len()).then_some((row, self.column))
    }

    fn width(&self, column: usize) -> f32 {
        match self.widths.get(column) {
            Some(width) if *width >= 0. => *width,
            _ => self.fitting[column],
        }
    }

    /// The column at a distance from the left edge of the first one.
    fn column_at(&self, x: f32) -> Option<usize> {
        let mut end = 0.;
        (0..self.columns.len()).find(|column| {
            end += self.width(*column);
            x < end
        })
    }

    pub fn show(
        &mut self,
        ui: &mut Ui<'_>,
        sortable: bool,
        menu: Menu,
        empty: &str,
    ) -> Option<GridEvent> {
        if self.columns.is_empty() {
            return None;
        }
        let mut event = None;
        let focused = self.response.is_some_and(|table| table.focused());
        if focused && self.row.is_some() {
            // The table itself only knows rows, and would scroll instead.
            if ui.take_key(Key::Left) {
                self.column = self.column.saturating_sub(1);
            }
            if ui.take_key(Key::Right) {
                self.column = (self.column + 1).min(self.columns.len() - 1);
            }
        }

        let columns: Vec<_> = self
            .columns
            .iter()
            .enumerate()
            .map(|(ix, name)| {
                let column = TableColumn::new(name).w(self.fitting[ix]).resizable();
                let column = match self.numeric[ix] {
                    true => column.align(Align::End),
                    false => column,
                };
                if sortable { column.sortable() } else { column }
            })
            .collect();
        let mut sort = self.sort.map(|(column, direction)| match direction {
            Direction::Ascending => Sort::ascending(column),
            Direction::Descending => Sort::descending(column),
        });
        let theme = ui.theme();
        let selected = self.selected_cell();
        let rows = &self.rows;
        let numeric = &self.numeric;
        let table = ui
            .table(&columns, rows.len())
            .row_height(28)
            .h_fill()
            .selected(&mut self.row)
            .selection(&mut self.marked)
            .column_widths(&mut self.widths)
            .sort(&mut sort)
            .show(|row, ix| {
                for (column, cell) in rows[ix].iter().enumerate() {
                    let muted = matches!(cell, Cell::Null | Cell::Blob { .. });
                    let current = selected == Some((ix, column));
                    if !current {
                        row.text(cell.preview())
                            .when(muted, |text| text.muted().italic());
                        continue;
                    }
                    row.cell(|ui| {
                        ui.row()
                            .w_fill()
                            .py(2)
                            .rounded(2)
                            .ring(2, theme.accent)
                            .when(numeric[column], cpui::Container::justify_end)
                            .children(|ui| {
                                ui.text(cell.preview())
                                    .truncate()
                                    .when(muted, |text| text.muted().italic());
                            });
                    });
                }
            });
        let response = table.response();
        self.response = Some(response);
        let restore = std::mem::take(&mut self.restore);
        if std::mem::take(&mut self.scroll_to_top) {
            ui.set_scroll_offset(&response, 0);
        } else if restore {
            ui.set_scroll_offset(&response, self.offset);
        } else {
            self.offset = ui.scroll_offset(&response);
        }
        if std::mem::take(&mut self.take_focus) {
            ui.focus(&response);
        }
        if table.sort_changed() {
            self.sort = sort.map(|sort| match sort.direction {
                SortDirection::Ascending => (sort.column, Direction::Ascending),
                SortDirection::Descending => (sort.column, Direction::Descending),
            });
            event = Some(GridEvent::Sort(self.sort));
        }
        let pointed = response.pressed()
            || response.clicked()
            || response.double_clicked()
            || response.secondary_clicked();
        if pointed && let Some((x, _)) = ui.pointer() {
            let x = x - response.rect().x + ui.scroll_offset_x(&response);
            if let Some(column) = self.column_at(x)
                && column != self.column
            {
                self.column = column;
                ui.request_repaint();
            }
        }
        if table.activated().is_some() {
            event = Some(GridEvent::Activate);
        }
        if response.focused() {
            if ui.shortcut_pressed(Shortcut::command('c')) || ui.key_pressed(Key::Copy) {
                self.copy_cell(ui);
            }
            if ui.shortcut_pressed(Shortcut::command('c').shift()) {
                self.copy_rows(ui);
            }
            if self.reference.is_some() && ui.shortcut_pressed(Shortcut::command('g')) {
                event = Some(GridEvent::OpenReference);
            }
            if ui.key_pressed(Key::F2) {
                event = Some(GridEvent::Activate);
            }
            if ui.key_pressed(Key::Delete) {
                event = Some(GridEvent::Delete);
            }
        }
        if menu != Menu::None && self.selected_row().is_some() {
            ui.context_menu(&response).children(|ui| {
                if ui
                    .menu_item(tr!("grid.copy_cell"))
                    .icon(IconName::Copy)
                    .clicked()
                {
                    self.copy_cell(ui);
                }
                let count = self.marked.len() as u64;
                if ui.menu_item(tr_count!("grid.copy_rows", count)).clicked() {
                    self.copy_rows(ui);
                }
                if let Some(table) = &self.reference {
                    let item = ui.menu_item(tr!("grid.open_reference", table = table));
                    let item = item
                        .icon(IconName::ArrowRight)
                        .shortcut(Shortcut::command('g'));
                    if item.clicked() {
                        event = Some(GridEvent::OpenReference);
                    }
                }
                ui.menu_separator();
                if ui.menu_item(tr!("grid.show_row_panel")).clicked() {
                    event = Some(GridEvent::ToggleRowPanel);
                }
                if menu == Menu::Edit {
                    ui.menu_separator();
                    if ui.menu_item(tr!("grid.edit_cell")).clicked() {
                        event = Some(GridEvent::Activate);
                    }
                    let delete = ui.menu_item(tr_count!("grid.delete_rows", count));
                    if delete.danger().clicked() {
                        event = Some(GridEvent::Delete);
                    }
                }
            });
        }
        if self.rows.is_empty() {
            let area = response.rect();
            ui.overlay(cpui::Place::At(
                area.x + 16.,
                area.y + (area.h / 2.).max(40.),
            ))
            .w((area.w - 32.).max(0.))
            .justify_center()
            .children(|ui| {
                ui.text(empty).muted();
            });
        }
        event
    }

    fn copy_cell(&self, ui: &mut Ui<'_>) {
        if let Some((row, column)) = self.selected_cell() {
            ui.copy_text(self.rows[row][column].full());
        }
    }

    /// Copies the rows separated by tabs, ready to paste into a spreadsheet.
    fn copy_rows(&self, ui: &mut Ui<'_>) {
        let rows = self.selected_rows();
        if !rows.is_empty() {
            let rows: Vec<_> = rows.iter().map(|row| row_text(&self.rows[*row])).collect();
            ui.copy_text(rows.join("\n"));
        }
    }
}

fn row_text(row: &[Cell]) -> String {
    let cells: Vec<_> = row
        .iter()
        .map(|cell| match cell {
            Cell::Null => String::new(),
            cell => cell.full().replace(['\t', '\n', '\r'], " "),
        })
        .collect();
    cells.join("\t")
}

#[cfg(test)]
impl Grid {
    pub fn select(&mut self, row: usize, column: usize) {
        self.row = Some(row);
        self.select_one();
        self.column = column;
    }

    pub fn offset(&self) -> f32 {
        self.offset
    }

    pub fn column_texts(&self, column: usize) -> Vec<String> {
        self.rows.iter().map(|row| row[column].preview()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_column_under_the_pointer() {
        let mut grid = Grid::default();
        let row = vec![Cell::Integer(1), Cell::Text("a\tb".into()), Cell::Null];
        grid.set_data(vec!["id".into(), "name".into(), "x".into()], vec![row]);
        let first = grid.width(0);
        assert_eq!(grid.column_at(first - 1.), Some(0));
        assert_eq!(grid.column_at(first + 1.), Some(1));
        assert_eq!(grid.column_at(10_000.), None);
        grid.widths = vec![200., -1., -1.];
        assert_eq!(grid.column_at(first + 1.), Some(0));
        assert_eq!(row_text(&grid.rows[0]), "1\ta b\t");
    }
}
