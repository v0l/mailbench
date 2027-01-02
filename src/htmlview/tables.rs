use blitz_dom::{
    BaseDocument, DocumentMutator, LocalName, NodeData, NodeId, QualName, local_name, ns,
};

mod columns;

#[derive(Clone, Copy, PartialEq)]
enum Context {
    Flow,
    Table,
    Row,
}

enum Fix {
    Restore(NodeId, &'static str),
    Wrap(Vec<NodeId>, Context),
}

const MAX_SPAN: u32 = 1000;

fn parse_span(doc: &BaseDocument, id: NodeId, name: LocalName) -> Option<u32> {
    doc.get_node(id)
        .and_then(|n| n.attr(name))
        .and_then(|v| v.parse().ok())
}

pub(super) fn clamp_spans(doc: &mut BaseDocument) {
    let tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(_, n)| n.data.is_element_with_tag_name(&local_name!("table")))
        .map(|(id, _)| id)
        .collect();
    let mut changes: Vec<(NodeId, LocalName, u32)> = Vec::new();
    let mut drops: Vec<NodeId> = Vec::new();
    for table in tables {
        let mut col_budget = MAX_SPAN;
        let mut rowspans: Vec<u32> = Vec::new();
        let mut stack: Vec<NodeId> = doc
            .get_node(table)
            .map(|n| n.children.iter().rev().copied().collect())
            .unwrap_or_default();
        while let Some(id) = stack.pop() {
            let Some(node) = doc.get_node(id) else {
                continue;
            };
            if node.data.is_element_with_tag_name(&local_name!("tr")) {
                for remaining in rowspans.iter_mut() {
                    *remaining = remaining.saturating_sub(1);
                }
                let mut col = 0u32;
                for &cell in &node.children {
                    let Some(cell_node) = doc.get_node(cell) else {
                        continue;
                    };
                    if !(cell_node.data.is_element_with_tag_name(&local_name!("td"))
                        || cell_node.data.is_element_with_tag_name(&local_name!("th")))
                    {
                        continue;
                    }
                    while rowspans.get(col as usize).is_some_and(|r| *r > 0) {
                        col += 1;
                    }
                    let raw = parse_span(doc, cell, local_name!("colspan"));
                    let value = raw.unwrap_or(1).clamp(1, MAX_SPAN);
                    let take = value.min(MAX_SPAN.saturating_sub(col));
                    if take == 0 {
                        drops.push(cell);
                        continue;
                    }
                    if take != raw.unwrap_or(1) {
                        changes.push((cell, local_name!("colspan"), take));
                    }
                    let rowspan = parse_span(doc, cell, local_name!("rowspan"))
                        .unwrap_or(1)
                        .clamp(1, 65534);
                    if rowspans.len() < col as usize + take as usize {
                        rowspans.resize(col as usize + take as usize, 0);
                    }
                    for remaining in &mut rowspans[col as usize..col as usize + take as usize] {
                        *remaining = rowspan - 1;
                    }
                    col += take;
                }
            }
            if node.data.is_element_with_tag_name(&local_name!("col")) {
                let raw = parse_span(doc, id, local_name!("span"));
                let value = raw.unwrap_or(1).clamp(1, MAX_SPAN);
                let take = value.min(col_budget);
                if take == 0 {
                    continue;
                }
                if take != raw.unwrap_or(1) {
                    changes.push((id, local_name!("span"), take));
                }
                col_budget = col_budget.saturating_sub(take);
            }
            stack.extend(node.children.iter().rev().copied());
        }
    }
    if changes.is_empty() && drops.is_empty() {
        return;
    }
    let mut mutator = doc.mutate();
    for (id, name, value) in changes {
        mutator.set_attribute(id, QualName::new(None, ns!(), name), &value.to_string());
    }
    for id in drops {
        mutator.remove_node(id);
    }
    drop(mutator);
}

pub(super) fn resolve(doc: &mut BaseDocument) {
    clamp_spans(doc);
    doc.resolve_stylist(0.0);
    let Some(root) = doc.try_root_element().map(|r| r.id) else {
        return;
    };
    let mut fixes = Vec::new();
    plan(doc, root, Context::Flow, &mut fixes);
    let mut mutator = doc.mutate();
    for fix in fixes {
        apply(&mut mutator, fix);
    }
    drop(mutator);
    columns::squeeze_empty(doc);
}

fn context_of(display: &str) -> Context {
    match display {
        "table" | "inline-table" | "table-row-group" | "table-header-group"
        | "table-footer-group" => Context::Table,
        "table-row" => Context::Row,
        _ => Context::Flow,
    }
}

fn belongs(context: Context, display: &str) -> bool {
    match context {
        Context::Flow => true,
        Context::Table => matches!(
            display,
            "table-row-group"
                | "table-header-group"
                | "table-footer-group"
                | "table-row"
                | "table-cell"
                | "table-caption"
                | "table-column"
                | "table-column-group"
        ),
        Context::Row => display == "table-cell",
    }
}

fn row_display(context: Context, tag: &str) -> Option<&'static str> {
    match (context, tag) {
        (Context::Table, "tr") => Some("table-row"),
        (Context::Table, "thead") => Some("table-header-group"),
        (Context::Table, "tbody") => Some("table-row-group"),
        (Context::Table, "tfoot") => Some("table-footer-group"),
        _ => None,
    }
}

fn plan(doc: &BaseDocument, parent: NodeId, context: Context, fixes: &mut Vec<Fix>) {
    let mut run: Vec<NodeId> = Vec::new();
    let Some(node) = doc.get_node(parent) else {
        return;
    };
    for &child in &node.children {
        let Some(node) = doc.get_node(child) else {
            continue;
        };
        let tag = match &node.data {
            NodeData::Element(element) => &*element.name.local,
            NodeData::Text(text) if context != Context::Flow => {
                if !text.content.trim().is_empty() {
                    run.push(child);
                }
                continue;
            }
            _ => continue,
        };
        let display = doc.resolved_style_value(child, "display");
        match display.as_str() {
            "none" => {}
            "contents" => plan(doc, child, context, fixes),
            d if belongs(context, d) => {
                flush(&mut run, context, fixes);
                plan(doc, child, context_of(d), fixes);
            }
            d => match row_display(context, tag) {
                Some(natural) => {
                    flush(&mut run, context, fixes);
                    fixes.push(Fix::Restore(child, natural));
                    plan(doc, child, context_of(natural), fixes);
                }
                None => {
                    run.push(child);
                    plan(doc, child, context_of(d), fixes);
                }
            },
        }
    }
    flush(&mut run, context, fixes);
}

fn flush(run: &mut Vec<NodeId>, context: Context, fixes: &mut Vec<Fix>) {
    if !run.is_empty() {
        fixes.push(Fix::Wrap(std::mem::take(run), context));
    }
}

fn anonymous(mutator: &mut DocumentMutator, css: &str) -> NodeId {
    let name = QualName::new(None, ns!(html), LocalName::from("mailbench-box"));
    let id = mutator.create_element(name, Vec::new());
    mutator.set_attribute(id, QualName::new(None, ns!(), local_name!("style")), css);
    id
}

fn apply(mutator: &mut DocumentMutator, fix: Fix) {
    let style = || QualName::new(None, ns!(), local_name!("style"));
    match fix {
        Fix::Restore(id, display) => {
            let own = mutator
                .doc
                .get_node(id)
                .and_then(|n| n.attr(local_name!("style")))
                .unwrap_or_default();
            let forced = format!("{own};display:{display} !important");
            mutator.set_attribute(id, style(), &forced);
        }
        Fix::Wrap(children, context) => {
            let cell = anonymous(mutator, "display:table-cell !important");
            let outer = if context == Context::Table {
                let row = anonymous(mutator, "display:table-row !important");
                mutator.append_children(row, &[cell]);
                row
            } else {
                cell
            };
            mutator.insert_nodes_before(children[0], &[outer]);
            for child in children {
                mutator.remove_node(child);
                mutator.append_children(cell, &[child]);
            }
        }
    }
}
