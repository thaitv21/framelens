//! Left panel: page picker and a virtualised layer tree.

use std::collections::HashSet;

use egui::{RichText, Ui};

use crate::{
    app::{Action, OpenFile},
    model::{Document, NodeIdx},
    translate::Translator,
};

pub fn show(ui: &mut Ui, file: &mut OpenFile, tr: &Translator, actions: &mut Vec<Action>) {
    let doc = &file.doc;
    let name = |i: NodeIdx| tr.get(&doc.nodes[i].name).unwrap_or(&doc.nodes[i].name);
    ui.add_space(4.0);
    egui::ComboBox::from_id_salt("page")
        .width(ui.available_width())
        .selected_text(name(file.page))
        .show_ui(ui, |ui| {
            for &p in &doc.pages {
                if ui.selectable_label(p == file.page, name(p)).clicked() {
                    actions.push(Action::SetPage(p));
                }
            }
        });
    ui.separator();

    let mut rows = Vec::new();
    flatten(
        doc,
        &file.expanded,
        &doc.nodes[file.page].children,
        0,
        &mut rows,
    );

    let row_h = ui.spacing().interact_size.y;
    let mut area = egui::ScrollArea::both().auto_shrink(false);
    if std::mem::take(&mut file.scroll_to_selected)
        && let Some(i) = file
            .selected
            .and_then(|s| rows.iter().position(|&(r, _)| r == s))
    {
        let stride = row_h + ui.spacing().item_spacing.y;
        area =
            area.vertical_scroll_offset((i as f32 * stride - ui.available_height() / 2.0).max(0.0));
    }

    let mut toggle = None;
    area.show_rows(ui, row_h, rows.len(), |ui, range| {
        for &(idx, depth) in &rows[range] {
            let n = &doc.nodes[idx];
            ui.horizontal(|ui| {
                ui.set_min_height(row_h);
                ui.add_space(depth as f32 * 14.0);
                if n.children.is_empty() {
                    ui.add_space(18.0);
                } else {
                    let open = file.expanded.contains(&idx);
                    let arrow = if open { "⏷" } else { "⏵" };
                    if ui
                        .add(
                            egui::Button::new(arrow)
                                .frame(false)
                                .min_size(egui::vec2(18.0, 0.0)),
                        )
                        .clicked()
                    {
                        toggle = Some(idx);
                    }
                }
                ui.label(RichText::new(icon(&n.kind)).monospace().weak());
                let translated = tr.get(&n.name);
                let mut text = RichText::new(translated.unwrap_or(&n.name));
                if !n.visible {
                    text = text.weak().italics();
                }
                let resp = ui.selectable_label(file.selected == Some(idx), text);
                if resp.hovered() {
                    file.hovered = Some(idx);
                }
                if resp.clicked() {
                    actions.push(Action::Select {
                        node: Some(idx),
                        reveal: false,
                    });
                }
                if resp.double_clicked() {
                    actions.push(Action::ZoomTo(idx));
                }
                resp.on_hover_text(match translated {
                    Some(_) => format!("{}\n{} · {}", n.name, n.kind, n.id),
                    None => format!("{} · {}", n.kind, n.id),
                });
            });
        }
    });
    if let Some(t) = toggle
        && !file.expanded.remove(&t)
    {
        file.expanded.insert(t);
    }
}

/// Visible rows in panel order (topmost layer first, like Figma).
fn flatten(
    doc: &Document,
    expanded: &HashSet<NodeIdx>,
    nodes: &[NodeIdx],
    depth: usize,
    out: &mut Vec<(NodeIdx, usize)>,
) {
    for &i in nodes.iter().rev() {
        out.push((i, depth));
        if expanded.contains(&i) {
            flatten(doc, expanded, &doc.nodes[i].children, depth + 1, out);
        }
    }
}

fn icon(kind: &str) -> &'static str {
    match kind {
        "FRAME" => "#",
        "GROUP" => "G",
        "SECTION" => "§",
        "COMPONENT" => "◆",
        "COMPONENT_SET" => "❖",
        "INSTANCE" => "◇",
        "TEXT" => "T",
        "RECTANGLE" => "▭",
        "ELLIPSE" => "○",
        "LINE" => "╱",
        "VECTOR" | "STAR" | "REGULAR_POLYGON" => "✎",
        "BOOLEAN_OPERATION" => "∪",
        _ => "·",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::sample;

    #[test]
    fn flatten_respects_expansion_and_order() {
        let d = sample();
        let page = d.pages[0];
        let mut rows = Vec::new();
        flatten(&d, &HashSet::new(), &d.nodes[page].children, 0, &mut rows);
        assert_eq!(rows, vec![(d.by_id["1:1"], 0)]);

        let expanded: HashSet<_> = [d.by_id["1:1"]].into();
        rows.clear();
        flatten(&d, &expanded, &d.nodes[page].children, 0, &mut rows);
        let ids: Vec<&str> = rows.iter().map(|&(i, _)| d.nodes[i].id.as_str()).collect();
        assert_eq!(ids, vec!["1:1", "1:4", "1:2"]);
    }
}
