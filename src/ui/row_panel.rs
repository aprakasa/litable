//! The side panel that shows one row in full.

use cpui::{IconName, Ui};

use super::grid::Grid;
use crate::db::value::{Cell, hex};
use crate::i18n::tr;

/// Longer text is cut off on screen; the copy button still copies all of it.
const MAX_CHARS: usize = 20_000;

pub fn row_panel(ui: &mut Ui<'_>, grid: &Grid) {
    let Some(row_ix) = grid.selected_row() else {
        ui.column().fill().p(16).center().children(|ui| {
            ui.text(tr!("row_panel.empty")).text_sm().muted();
        });
        return;
    };
    // Another row starts at the top again.
    ui.key(row_ix, |ui| {
        ui.scroll().fill().p(12).gap(12).children(|ui| {
            for (ix, (name, cell)) in grid.columns().iter().zip(&grid.rows()[row_ix]).enumerate() {
                ui.key(ix, |ui| {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            ui.text(name).text_size(12).muted().truncate();
                            ui.spacer();
                            ui.text(cell.type_name()).text_size(12).muted();
                            let copy = ui
                                .button(tr!("row_panel.copy"))
                                .icon(IconName::Copy)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip(tr!("row_panel.copy"));
                            if copy.clicked() {
                                ui.copy_text(cell.full());
                            }
                        });
                        ui.text(display(cell))
                            .w_fill()
                            .text_sm()
                            .mono()
                            .selectable()
                            .when(cell.is_null(), |text| text.muted().italic());
                    });
                });
            }
        });
    });
}

fn display(cell: &Cell) -> String {
    let text = match cell {
        Cell::Text(text) => pretty_json(text).unwrap_or_else(|| text.clone()),
        Cell::Blob { head, len } => {
            let shown = head.len().min(256);
            let bytes = hex(&head[..shown]);
            let more = if *len > shown { " …" } else { "" };
            format!("{}\n{bytes}{more}", cell.full())
        }
        _ => cell.full(),
    };
    match text.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

fn pretty_json(text: &str) -> Option<String> {
    if text.len() > MAX_CHARS || !text.trim_start().starts_with(['{', '[']) {
        return None;
    }
    let json: serde_json::Value = serde_json::from_str(text).ok()?;
    serde_json::to_string_pretty(&json).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_json_but_leaves_other_text_alone() {
        assert_eq!(
            display(&Cell::Text("{\"b\":1,\"a\":[]}".into())),
            "{\n  \"b\": 1,\n  \"a\": []\n}"
        );
        assert_eq!(display(&Cell::Text("[not json".into())), "[not json");
        assert_eq!(
            display(&Cell::Text("é".repeat(MAX_CHARS + 1)))
                .chars()
                .count(),
            MAX_CHARS + 1
        );
    }
}
