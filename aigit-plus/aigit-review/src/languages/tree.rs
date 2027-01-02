//! Common tree-sitter accessors used only while reading a source file.
use tree_sitter::Node;

pub fn text<'a>(n: Node, src: &'a str) -> &'a str {
    &src[n.byte_range()]
}
pub fn line(n: Node) -> usize {
    n.start_position().row + 1
}
pub fn end(n: Node) -> usize {
    n.end_position().row + 1
}
pub fn comment(n: Node) -> bool {
    matches!(n.kind(), "line_comment" | "block_comment" | "comment")
}
pub fn children(n: Node) -> Vec<Node> {
    let mut cursor = n.walk();
    n.named_children(&mut cursor)
        .filter(|c| !comment(*c))
        .collect()
}
pub fn field<'a>(n: Node<'a>, name: &str) -> Option<Node<'a>> {
    n.child_by_field_name(name)
}
pub fn expression(n: Node) -> Node {
    if n.kind() == "expression_statement" {
        n.named_child(0).unwrap_or(n)
    } else {
        n
    }
}

pub fn ungroup(mut n: Node) -> Node {
    while n.kind() == "parenthesized_expression" {
        let Some(child) = children(n).into_iter().next() else {
            break;
        };
        n = child;
    }
    n
}

pub fn operator<'a>(n: Node, s: &'a str) -> Option<&'a str> {
    field(n, "operator").map(|op| text(op, s))
}

pub fn first_child(n: Node) -> Option<Node> {
    children(n).first().copied()
}

pub fn last_child(n: Node) -> Option<Node> {
    children(n).last().copied()
}

pub fn upper_constant(name: &str) -> bool {
    name.chars().any(char::is_uppercase) && !name.chars().any(char::is_lowercase)
}

/// Dotted calls keep the final attribute on the receiver. Free calls are
/// qualified later using the graph's references in this language family.
pub fn call_name(
    n: Node,
    s: &str,
    member: for<'a> fn(Node, &'a str) -> Option<&'a str>,
) -> Option<String> {
    let callee = field(n, "function")?;
    if callee.kind() == "identifier" {
        return Some(format!("{}()", text(callee, s)));
    }
    let name = member(callee, s)?;
    let receiver = field(callee, "object").or_else(|| field(callee, "operand"))?;
    match member(receiver, s) {
        Some(slot) => Some(format!(".{slot}.{name}()")),
        None => Some(format!(".{name}()")),
    }
}
