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

pub(super) fn resolve(doc: &mut BaseDocument) {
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
