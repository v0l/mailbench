use blitz_dom::{BaseDocument, NodeData, NodeId, local_name};

const BLITZ_READS_ZERO_AS_AUTO: f32 = 0.001;
const MAX_COLSPAN: u16 = 1000;
const MAX_TABLE_COLUMNS: usize = 1000;

#[derive(Clone, Default)]
struct Column {
    content: bool,
    width: bool,
    padding: f32,
}

pub(super) fn squeeze_empty(doc: &mut BaseDocument) {
    doc.resolve_stylist(0.0);
    let Ok(tables) = doc.query_selector_all("table") else {
        return;
    };
    let squeezed: Vec<(NodeId, Vec<Option<f32>>)> = tables
        .iter()
        .filter_map(|&table| Some((table, narrow(doc, table)?)))
        .collect();
    let mut mutator = doc.mutate();
    for (table, widths) in squeezed {
        let columns: Vec<NodeId> = widths
            .into_iter()
            .map(|width| {
                let width = width.map_or(String::new(), |px| format!(";width:{px}px"));
                let css = format!("display:table-column !important{width}");
                super::anonymous(&mut mutator, &css)
            })
            .collect();
        mutator.append_children(table, &columns);
    }
}

fn narrow(doc: &BaseDocument, table: NodeId) -> Option<Vec<Option<f32>>> {
    let style = |name| doc.resolved_style_value(table, name);
    if !matches!(style("display").as_str(), "table" | "inline-table")
        || style("table-layout") == "fixed"
    {
        return None;
    }
    let columns = columns(doc, table)?;
    if !columns.iter().any(|c| c.content && !c.width) {
        return None;
    }
    let widths: Vec<Option<f32>> = columns
        .iter()
        .map(|c| (!c.content && !c.width).then(|| c.padding.max(BLITZ_READS_ZERO_AS_AUTO)))
        .collect();
    widths.iter().any(Option::is_some).then_some(widths)
}

fn children_displayed<'a>(
    doc: &'a BaseDocument,
    parent: NodeId,
) -> impl Iterator<Item = (NodeId, String)> + 'a {
    let children = doc.get_node(parent).map(|n| n.children.as_slice());
    children.unwrap_or_default().iter().filter_map(|&child| {
        doc.get_node(child)?.element_data()?;
        Some((child, doc.resolved_style_value(child, "display")))
    })
}

fn rows(doc: &BaseDocument, table: NodeId) -> Option<Vec<NodeId>> {
    let mut groups: [Vec<NodeId>; 3] = Default::default();
    for (child, display) in children_displayed(doc, table) {
        let order = match display.as_str() {
            "table-column" | "table-column-group" => return None,
            "table-header-group" => 0,
            "table-footer-group" => 2,
            _ => 1,
        };
        if display == "table-row" {
            groups[order].push(child);
        } else if display.ends_with("-group") {
            let rows = children_displayed(doc, child).filter(|(_, d)| d == "table-row");
            groups[order].extend(rows.map(|(row, _)| row));
        }
    }
    Some(groups.concat())
}

fn columns(doc: &BaseDocument, table: NodeId) -> Option<Vec<Column>> {
    let mut columns: Vec<Column> = Vec::new();
    let mut spanned: Vec<u16> = Vec::new();
    let mut spanning = Vec::new();
    for row in rows(doc, table)? {
        spanned.iter_mut().for_each(|n| *n = n.saturating_sub(1));
        let mut at = 0;
        for (cell, _) in children_displayed(doc, row).filter(|(_, d)| d == "table-cell") {
            while spanned.get(at).is_some_and(|n| *n > 0) {
                at += 1;
            }
            let span = |name| {
                let value = doc.get_node(cell).and_then(|n| n.attr(name));
                value
                    .and_then(|v| v.parse::<u16>().ok())
                    .unwrap_or(1)
                    .max(1)
            };
            let across = usize::from(span(local_name!("colspan")).min(MAX_COLSPAN));
            let end = (at + across).min(MAX_TABLE_COLUMNS);
            if end <= at {
                continue;
            }
            if columns.len() < end {
                columns.resize(end, Column::default());
                spanned.resize(end, 0);
            }
            spanned[at..end].fill(span(local_name!("rowspan")) - 1);
            if across == 1 {
                let column = &mut columns[at];
                column.content |= has_content(doc, cell);
                column.width |= has_width(doc, cell);
                column.padding = column.padding.max(padding(doc, cell));
            } else {
                spanning.push((at..end, cell));
            }
            at = end;
        }
    }
    for (range, cell) in spanning {
        let covered = &mut columns[range];
        if !covered.iter().any(|c| c.content || c.width) {
            covered[0].content = has_content(doc, cell);
            covered[0].width = has_width(doc, cell);
        }
    }
    Some(columns)
}

fn has_width(doc: &BaseDocument, node: NodeId) -> bool {
    let Some(styles) = doc.get_node(node).and_then(|n| n.primary_styles()) else {
        return false;
    };
    !styles.clone_width().is_auto() || !styles.clone_min_width().is_auto()
}

fn padding(doc: &BaseDocument, node: NodeId) -> f32 {
    let Some(styles) = doc.get_node(node).and_then(|n| n.primary_styles()) else {
        return 0.0;
    };
    [styles.clone_padding_left(), styles.clone_padding_right()]
        .iter()
        .filter_map(|side| Some(side.0.to_length()?.px()))
        .sum()
}

fn has_content(doc: &BaseDocument, cell: NodeId) -> bool {
    let children = doc.get_node(cell).map(|n| n.children.as_slice());
    children.unwrap_or_default().iter().any(|&child| {
        let Some(node) = doc.get_node(child) else {
            return false;
        };
        match &node.data {
            NodeData::Text(text) => !text.content.chars().all(|c| c.is_ascii_whitespace()),
            NodeData::Element(element) => {
                doc.resolved_style_value(child, "display") != "none"
                    && (matches!(
                        &*element.name.local,
                        "img" | "svg" | "input" | "button" | "select" | "textarea" | "hr"
                    ) || has_width(doc, child)
                        || padding(doc, child) > 0.0
                        || has_content(doc, child))
            }
            _ => false,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitz_dom::DocumentConfig;
    use blitz_html::HtmlDocument;

    fn document(html: &str) -> BaseDocument {
        HtmlDocument::from_html(html, DocumentConfig::default()).into_inner()
    }

    #[test]
    fn huge_colspan_does_not_expand_table_columns() {
        let html = "<table><tr><td colspan=\"65535\">x</td><td>y</td></tr></table>";
        let mut doc = document(html);
        squeeze_empty(&mut doc);
        let Ok(Some(table)) = doc.query_selector("table") else {
            panic!("table missing");
        };
        let count = doc
            .get_node(table)
            .map(|n| n.children.len())
            .unwrap_or_default();
        assert!(count <= MAX_TABLE_COLUMNS + 1, "created {count} children");
    }

    #[test]
    fn many_wide_cells_stay_within_total_column_cap() {
        let mut html = String::from("<table><tr>");
        for _ in 0..2000 {
            html.push_str("<td colspan=\"1000\">x</td>");
        }
        html.push_str("</tr></table>");
        let mut doc = document(&html);
        squeeze_empty(&mut doc);
        let Ok(Some(table)) = doc.query_selector("table") else {
            panic!("table missing");
        };
        let count = doc
            .get_node(table)
            .map(|n| n.children.len())
            .unwrap_or_default();
        assert!(count <= MAX_TABLE_COLUMNS + 1, "created {count} children");
    }
}
