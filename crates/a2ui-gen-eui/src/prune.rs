//! Edits [`Catalog::validate_pruned`](crate::Catalog::validate_pruned) makes to a reply the compiler
//! rejects: dropping a statement nothing reaches, or a child id nothing defines.
//!
//! Both read the reply through the compiler's own parser, so a statement is found by its target and
//! a reference by its place in the syntax tree, never by scanning the text.

use a2ui_express::compile::Compiler;
use a2ui_express::syntax::{Expr, ExprKind, Statement, StatementKind, Target};

/// The id of the component the compiler calls unreachable from `root`, in either of its wordings:
/// `Component 'x' is not reachable from 'root' …` or `Orphaned component 'x' is not reachable …`.
pub(crate) fn unreachable_id(message: &str) -> Option<&str> {
    quoted_before(message, "Component '", "' is not reachable from 'root'")
        .or_else(|| quoted_before(message, "Orphaned component '", "' is not reachable"))
}

/// `(parent, child)` of `Component 'parent' references child 'child', which surface … does not hold`.
pub(crate) fn dangling_ref(message: &str) -> Option<(&str, &str)> {
    if !message.contains("does not hold") {
        return None;
    }
    let (head, rest) = message.split_once("' references child '")?;
    let child = rest.split('\'').next()?;
    let parent = &head[head.rfind("Component '")? + "Component '".len()..];
    Some((parent, child))
}

fn quoted_before<'a>(message: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let at = message.find(close)?;
    let start = message[..at].rfind(open)? + open.len();
    let id = &message[start..at];
    (!id.is_empty() && !id.contains('\'')).then_some(id)
}

/// The text between the tags, its statements and their source.
struct Block<'a> {
    body: &'a str,
    statements: Vec<Statement>,
}

impl<'a> Block<'a> {
    fn parse(compiler: &Compiler, reply: &'a str) -> Option<Self> {
        let body = reply.trim().strip_prefix("<a2ui>")?.strip_suffix("</a2ui>")?;
        let parsed = compiler.parse_block(body);
        if !parsed.errors.is_empty() {
            return None;
        }
        Some(Block {
            body,
            statements: parsed.program.statements,
        })
    }

    fn source(&self, s: &Statement) -> &'a str {
        &self.body[s.span.start.offset..s.span.end.offset]
    }

    /// The block with statement `i` replaced by `with` (`None` drops it), one statement per line.
    fn rebuilt(&self, edits: &[(usize, Option<String>)]) -> String {
        let mut lines = Vec::with_capacity(self.statements.len());
        for (i, s) in self.statements.iter().enumerate() {
            match edits.iter().find(|(at, _)| *at == i) {
                Some((_, Some(text))) => lines.push(text.clone()),
                Some((_, None)) => {}
                None => lines.push(self.source(s).to_owned()),
            }
        }
        format!("<a2ui>\n{}\n</a2ui>", lines.join("\n"))
    }
}

fn variable(s: &Statement) -> Option<(&str, &Expr)> {
    match &s.kind {
        StatementKind::Assign {
            target: Target::Variable { name, .. },
            value,
        } => Some((name, value)),
        _ => None,
    }
}

/// `reply` without the statements that assign component `id`, or `None` when none does.
pub(crate) fn without_statement(compiler: &Compiler, reply: &str, id: &str) -> Option<String> {
    let block = Block::parse(compiler, reply)?;
    let edits: Vec<_> = block
        .statements
        .iter()
        .enumerate()
        .filter(|(_, s)| variable(s).is_some_and(|(name, _)| name == id))
        .map(|(i, _)| (i, None))
        .collect();
    (!edits.is_empty()).then(|| block.rebuilt(&edits))
}

/// Where a statement names a component id.
#[derive(Default)]
struct Uses {
    /// `children=[…]` lists naming it: the list's span, its items' spans, and which items name it.
    lists: Vec<ListUse>,
    /// Anywhere else: a slot, a `_template`, a single-child property, a positional argument.
    elsewhere: usize,
}

struct ListUse {
    span: (usize, usize),
    items: Vec<(usize, usize)>,
    drop: Vec<usize>,
}

fn find_uses(expr: &Expr, id: &str, uses: &mut Uses) {
    let is_id = |e: &Expr| matches!(&e.kind, ExprKind::Variable(v) if v == id);
    match &expr.kind {
        ExprKind::Variable(_) if is_id(expr) => uses.elsewhere += 1,
        ExprKind::Call(call) => {
            for arg in &call.args {
                let children = arg.name.as_ref().is_some_and(|(n, _)| n == "children");
                match &arg.value.kind {
                    ExprKind::List(items) if children => {
                        let drop: Vec<usize> = (0..items.len()).filter(|&i| is_id(&items[i])).collect();
                        if !drop.is_empty() {
                            let span = |e: &Expr| (e.span.start.offset, e.span.end.offset);
                            uses.lists.push(ListUse {
                                span: span(&arg.value),
                                items: items.iter().map(span).collect(),
                                drop,
                            });
                        }
                        items
                            .iter()
                            .filter(|e| !is_id(e))
                            .for_each(|e| find_uses(e, id, uses));
                    }
                    _ => find_uses(&arg.value, id, uses),
                }
            }
        }
        ExprKind::List(items) => items.iter().for_each(|e| find_uses(e, id, uses)),
        ExprKind::Map(entries) => entries.iter().for_each(|e| find_uses(&e.value, id, uses)),
        ExprKind::Check { args, .. } => args.iter().for_each(|e| find_uses(e, id, uses)),
        _ => {}
    }
}

/// `reply` with `child`, which no statement defines, dropped from the `children=[…]` lists of the
/// statement that holds component `parent`.
///
/// `None`, so the reply fails as it is, when:
/// - no statement holds `parent`, or none of its `children=[…]` lists names `child`;
/// - `child` is also named outside a `children=[…]` list (a slot, a `_template`, a single-child
///   property): an empty slot or template is no screen the model meant;
/// - it would leave `root`'s own `children` empty.
pub(crate) fn without_child(compiler: &Compiler, reply: &str, parent: &str, child: &str) -> Option<String> {
    let block = Block::parse(compiler, reply)?;
    if block
        .statements
        .iter()
        .any(|s| variable(s).is_some_and(|(name, _)| name == child))
    {
        return None;
    }
    // The statement that holds `parent`: the one assigning it, else the one whose inline component it
    // is (the compiler names an inline component `<statement>_<property>_<index>`).
    let holder = |exact: bool| {
        block
            .statements
            .iter()
            .enumerate()
            .filter_map(|(i, s)| variable(s).map(|(name, value)| (i, name, value)))
            .filter(|(_, name, _)| {
                if exact {
                    *name == parent
                } else {
                    parent
                        .strip_prefix(*name)
                        .is_some_and(|rest| rest.starts_with('_'))
                }
            })
            .max_by_key(|(_, name, _)| name.len())
    };
    let (index, name, value) = holder(true).or_else(|| holder(false))?;
    let mut uses = Uses::default();
    find_uses(value, child, &mut uses);
    if uses.lists.is_empty() || uses.elsewhere > 0 {
        return None;
    }
    // `root`'s own list: the `children` argument of the call `root` is assigned.
    let root_list = match &value.kind {
        ExprKind::Call(call) if name == "root" => call
            .args
            .iter()
            .find(|a| a.name.as_ref().is_some_and(|(n, _)| n == "children"))
            .map(|a| (a.value.span.start.offset, a.value.span.end.offset)),
        _ => None,
    };
    // One list per call: the caller validates again and comes back for the next.
    let list = &uses.lists[0];
    if list.drop.len() == list.items.len() && Some(list.span) == root_list {
        return None;
    }
    let kept: Vec<&str> = (0..list.items.len())
        .filter(|i| !list.drop.contains(i))
        .map(|i| &block.body[list.items[i].0..list.items[i].1])
        .collect();
    let statement = &block.statements[index];
    let base = statement.span.start.offset;
    let mut text = block.source(statement).to_owned();
    text.replace_range(
        list.span.0 - base..list.span.1 - base,
        &format!("[{}]", kept.join(", ")),
    );
    Some(block.rebuilt(&[(index, Some(text))]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_wordings_of_an_orphan() {
        let both = "Component 'a_children_1' is not reachable from 'root' (Orphaned component 'a_children_1' is not reachable from root)";
        assert_eq!(unreachable_id(both), Some("a_children_1"));
        let orphaned = "validation error: Orphaned component 'b' is not reachable from root";
        assert_eq!(unreachable_id(orphaned), Some("b"));
        assert_eq!(
            unreachable_id("Component 'root' references child 'c', which surface 'main' does not hold."),
            None
        );
    }

    #[test]
    fn a_dangling_ref() {
        let m = "Component 'root' references child 'actionBar', which surface 'main' does not hold.";
        assert_eq!(dangling_ref(m), Some(("root", "actionBar")));
        assert_eq!(dangling_ref("Component 'b' is not reachable from 'root'"), None);
    }
}
