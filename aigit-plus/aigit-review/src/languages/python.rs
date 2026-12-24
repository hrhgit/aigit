//! Python functions, methods, boolean operators and assignments.
use super::{Definition, Grammar, Logic, comparison, tree::*};
use tree_sitter::Node;

pub struct Python;

fn definitions<'t>(n: Node<'t>, s: &str, owner: &str, out: &mut Vec<Definition<'t>>) {
    match n.kind() {
        "class_definition" => {
            if let (Some(name), Some(body)) = (field(n, "name"), field(n, "body")) {
                let name = text(name, s);
                if !name.starts_with("Test") {
                    definitions(body, s, &format!("{owner}{name}."), out)
                }
            }
        }
        "function_definition" => {
            let (Some(name), Some(body)) = (field(n, "name"), field(n, "body")) else {
                return;
            };
            if text(name, s).starts_with("test_") {
                return;
            }
            let mut def = Definition::new(n, body, name, owner, s);
            def.method = !owner.is_empty();
            def.predicate = field(n, "return_type").is_some_and(|v| text(v, s) == "bool");
            if let Some(params) = field(n, "parameters") {
                for p in children(params) {
                    let name = field(p, "name").or_else(|| first_child(p)).unwrap_or(p);
                    if name.kind() != "identifier" {
                        continue;
                    }
                    let key = text(name, s);
                    if let Some(ty) = field(p, "type") {
                        def.types.insert(key.to_owned(), text(ty, s).to_owned());
                    } else if def.method && matches!(key, "self" | "cls") {
                        def.types
                            .insert(key.to_owned(), owner.trim_end_matches('.').to_owned());
                    }
                }
            }
            out.push(def);
        }
        "module"
        | "block"
        | "decorated_definition"
        | "if_statement"
        | "elif_clause"
        | "else_clause" => {
            for child in children(n) {
                definitions(child, s, owner, out);
            }
        }
        _ => {}
    }
}

fn member<'a>(n: Node, s: &'a str) -> Option<&'a str> {
    field(ungroup(n), "attribute").map(|name| text(name, s))
}

fn constant(n: Node, s: &str) -> bool {
    matches!(
        n.kind(),
        "string" | "integer" | "float" | "true" | "false" | "none"
    ) || n.kind() == "identifier" && upper_constant(text(n, s))
}

impl Grammar for Python {
    fn skip_file(&self, _path: &str, name: &str) -> bool {
        matches!(name, "tests.py" | "conftest.py")
            || name.starts_with("test_")
            || name.ends_with("_test.py")
            || name.ends_with(".pyi")
    }
    fn definitions<'t>(&self, root: Node<'t>, s: &str, out: &mut Vec<Definition<'t>>) {
        definitions(root, s, "", out)
    }
    fn skip(&self, n: Node, _s: &str) -> bool {
        matches!(
            n.kind(),
            "class_definition" | "function_definition" | "decorated_definition"
        )
    }
    fn statement(&self, n: Node) -> bool {
        // A leading string is a docstring, not a business action.
        !(n.prev_named_sibling().is_none() && expression(n).kind() == "string")
    }
    fn block(&self, n: Node) -> bool {
        n.kind() == "block"
    }
    fn closure(&self, n: Node) -> bool {
        n.kind() == "lambda"
    }

    fn binding<'t>(&self, n: Node<'t>) -> Option<(Node<'t>, Option<Node<'t>>)> {
        let assign = expression(n);
        if !matches!(assign.kind(), "assignment" | "augmented_assignment") {
            return None;
        }
        let name = field(assign, "left")?;
        if name.kind() != "identifier" {
            return None;
        }
        Some((
            name,
            field(assign, "right").filter(|_| assign.kind() == "assignment"),
        ))
    }
    fn logic(&self, n: Node, s: &str) -> Option<Logic> {
        match operator(n, s) {
            Some("and") => Some(Logic::And),
            Some("or") => Some(Logic::Or),
            _ => None,
        }
    }
    fn negated<'t>(&self, n: Node<'t>, _s: &str) -> Option<Node<'t>> {
        if n.kind() == "not_operator" {
            field(n, "argument")
        } else {
            None
        }
    }

    fn atom(&self, n: Node, s: &str, negative: &mut bool) -> Option<String> {
        match n.kind() {
            "attribute" => Some(format!(".{}", member(n, s)?)),
            "call" => call_name(n, s, member),
            "comparison_operator" => comparison(
                n,
                s,
                text(field(n, "operators")?, s),
                member,
                constant,
                negative,
            ),
            _ => None,
        }
    }
    fn variable(&self, n: Node, s: &str) -> bool {
        if n.kind() != "identifier" || text(n, s).starts_with(char::is_uppercase) {
            return false;
        }
        let Some(p) = n.parent() else { return false };
        !matches!(p.kind(), "dotted_name" | "type")
            && field(p, "attribute") != Some(n)
            && field(p, "function") != Some(n)
            && field(p, "name") != Some(n)
    }
    fn literal(&self, n: Node) -> bool {
        n.kind() == "string"
    }
    fn mutation(&self, n: Node, s: &str) -> Option<(String, String)> {
        let n = expression(n);
        let target = match n.kind() {
            "assignment" | "augmented_assignment" => field(n, "left")?,
            "call" => {
                let callee = field(n, "function")?;
                if !matches!(
                    member(callee, s)?,
                    "clear"
                        | "pop"
                        | "remove"
                        | "append"
                        | "extend"
                        | "update"
                        | "add"
                        | "discard"
                        | "insert"
                        | "setdefault"
                ) {
                    return None;
                }
                field(callee, "object")?
            }
            _ => return None,
        };
        let object = field(target, "object")?;
        if !matches!(object.kind(), "identifier" | "attribute") {
            return None;
        }
        Some((text(object, s).into(), member(target, s)?.into()))
    }
    fn generic(&self, name: &str) -> bool {
        matches!(
            name,
            "len"
                | "str"
                | "int"
                | "list"
                | "set"
                | "dict"
                | "bool"
                | "isinstance"
                | "all"
                | "any"
                | "get"
                | "append"
                | "items"
                | "clear"
                | "pop"
                | "update"
                | "print"
                | "range"
                | "enumerate"
        )
    }
}
