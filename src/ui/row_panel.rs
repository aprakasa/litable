//! The side panel that shows one row in full.

use gpui_kit::{
    AnyElement, App, ClipboardItem, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _,
    component::{
        ActiveTheme as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    div,
    prelude::FluentBuilder as _,
};

use super::grid::Grid;
use crate::db::value::{Cell, hex};
use crate::i18n::tr;

/// Longer text is cut off on screen; the copy button still copies all of it.
const MAX_CHARS: usize = 20_000;

pub fn row_panel(grid: &Grid, row: Option<usize>, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let Some((row_ix, row)) = row.and_then(|ix| Some((ix, grid.rows().get(ix)?))) else {
        return div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .text_sm()
            .text_color(muted)
            .child(tr!("row_panel.empty"))
            .into_any_element();
    };
    v_flex()
        .id("row-panel")
        .size_full()
        .overflow_y_scroll()
        .p_3()
        .gap_3()
        .children(
            grid.columns()
                .iter()
                .zip(row)
                .enumerate()
                .map(|(ix, (name, cell))| {
                    let copy = cell.full();
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .gap_2()
                                .text_xs()
                                .text_color(muted)
                                .child(div().flex_1().truncate().child(name.clone()))
                                .child(cell.type_name())
                                .child(
                                    Button::new(("copy-field", row_ix * grid.columns().len() + ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Copy)
                                        .tooltip(tr!("row_panel.copy"))
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy.clone(),
                                            ));
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .text_sm()
                                .font_family(cx.theme().mono_font_family.clone())
                                .when(cell.is_null(), |this| this.italic().text_color(muted))
                                .child(display(cell)),
                        )
                }),
        )
        .into_any_element()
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
