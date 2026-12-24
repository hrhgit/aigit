//! Rust spelling, functions, local bindings, and mutation conventions.
use super::{Definition, Grammar, Logic, tree::*};
use crate::facts::Types;
use tree_sitter::Node;

pub struct Rust;

pub fn test_only(n: Node, src: &str) -> bool {
    let mut prev = n.prev_named_sibling();
    while let Some(attr) = prev {
        if attr.kind() == "attribute_item" {
            let compact = text(attr, src).split_whitespace().collect::<String>();
            if matches!(
                compact.as_str(),
                "#[test]" | "#[cfg(test)]" | "#[tokio::test]" | "#[async_std::test]"
            ) || compact.starts_with("#[tokio::test(")
            {
                return true;
            }
        } else if !comment(attr) {
            break;
        }
        prev = attr.prev_named_sibling();
    }
    false
}

fn functions<'a>(n: Node<'a>, src: &str, owner: &str, items: &mut Vec<Definition<'a>>) {
    if test_only(n, src) {
        return;
    }
    let prefix = match n.kind() {
        "function_item" => {
            if let (Some(name), Some(body), Some(params)) =
                (field(n, "name"), field(n, "body"), field(n, "parameters"))
            {
                let mut def = Definition::new(n, body, name, owner, src);
                def.method = children(params)
                    .iter()
                    .any(|c| c.kind() == "self_parameter");
                def.predicate = field(n, "return_type").is_some_and(|ret| text(ret, src) == "bool");
                def.types = parameters(params, owner, src);
                items.push(def);
            }
            return;
        }
        "mod_item" | "trait_item" => field(n, "name").map(|k| text(k, src).to_owned()),
        "impl_item" => field(n, "type").map(|ty| {
            let t = text(ty, src);
            match field(n, "trait") {
                Some(tr) => format!("<{t} as {}>", text(tr, src)),
                None => t.to_owned(),
            }
        }),
        "source_file" | "declaration_list" => None,
        _ => return,
    };
    let nested = prefix.map(|p| format!("{owner}{p}::"));
    let prefix = nested.as_deref().unwrap_or(owner);
    for child in children(n) {
        functions(child, src, prefix, items);
    }
}

fn member<'a>(n: Node, s: &'a str) -> Option<&'a str> {
    field(ungroup(n), "field").map(|f| text(f, s))
}

fn closure_field<'a>(receiver: Node, args: Node, s: &'a str) -> Option<(&'a str, &'a str)> {
    let receiver = if receiver.kind() == "call_expression" {
        let f = field(receiver, "function")?;
        if member(f, s)? != "as_ref" {
            return None;
        }
        field(f, "value")?
    } else {
        receiver
    };
    let arguments = children(args);
    let [arg] = arguments.as_slice() else {
        return None;
    };
    let body = field(*arg, "body")?;
    let params = children(field(*arg, "parameters")?);
    if params.len() != 1 || text(field(body, "value")?, s) != text(params[0], s) {
        return None;
    }
    Some((member(receiver, s)?, member(body, s)?))
}

fn call(n: Node, s: &str, negative: &mut bool) -> Option<String> {
    let f = field(n, "function")?;
    if matches!(f.kind(), "identifier" | "scoped_identifier") {
        return Some(format!("{}()", text(f, s)));
    }
    let method = member(f, s)?;
    let receiver = field(f, "value")?;
    let args = field(n, "arguments")?;
    let base = member(receiver, s);
    match method {
        "is_none" | "is_some" => {
            *negative ^= method == "is_none";
            Some(format!(".{}.is_some()", base?))
        }
        "is_some_and" => {
            let (receiver, attr) = closure_field(receiver, args, s)?;
            Some(format!(".{receiver}.is_some_and(.{attr})"))
        }
        "is_empty" | "is_ok" | "is_err" => Some(format!(".{}.{method}()", base?)),
        "is_none_or" | "any" | "all" => None,
        "contains" | "contains_key" | "starts_with" | "ends_with" => {
            let args = children(args);
            if args.len() != 1 || !constant(args[0], s) {
                return None;
            }
            Some(format!(".{}.{method}({})", base?, text(args[0], s)))
        }
        _ => Some(format!(
            "{}.{method}()",
            base.map(|v| format!(".{v}")).unwrap_or_default()
        )),
    }
}

fn constant(n: Node, s: &str) -> bool {
    n.kind().ends_with("_literal")
        || n.kind() == "scoped_identifier"
        || (n.kind() == "identifier" && upper_constant(text(n, s)))
}

fn variable(n: Node, s: &str) -> bool {
    if n.kind() == "self" {
        return true;
    }
    if n.kind() != "identifier" || text(n, s).starts_with(char::is_uppercase) {
        return false;
    }
    let Some(p) = n.parent() else { return false };
    !matches!(
        p.kind(),
        "scoped_identifier"
            | "scoped_type_identifier"
            | "macro_invocation"
            | "token_tree"
            | "generic_function"
    ) && field(p, "function") != Some(n)
}

fn mutation(n: Node, s: &str) -> Option<(String, String)> {
    let expr = expression(n);
    let target = match expr.kind() {
        "assignment_expression" | "compound_assignment_expr" => field(expr, "left")?,
        "call_expression" => {
            let callee = field(expr, "function")?;
            if !matches!(
                text(field(callee, "field")?, s),
                "clear"
                    | "take"
                    | "remove"
                    | "insert"
                    | "retain"
                    | "retain_mut"
                    | "append"
                    | "push"
                    | "extend"
                    | "clone_from"
            ) {
                return None;
            }
            field(callee, "value")?
        }
        _ => return None,
    };
    if target.kind() != "field_expression" {
        return None;
    }
    let receiver = field(target, "value")?;
    if !matches!(receiver.kind(), "self" | "identifier" | "field_expression") {
        return None;
    }
    Some((
        text(receiver, s).to_owned(),
        text(field(target, "field")?, s).to_owned(),
    ))
}

fn parameters(params: Node, owner: &str, s: &str) -> Types {
    let mut types = Types::new();
    for p in children(params) {
        if p.kind() == "self_parameter" {
            types.insert("self".into(), owner.trim_end_matches("::").to_owned());
        } else if let (Some(pat), Some(mut ty)) = (field(p, "pattern"), field(p, "type"))
            && pat.kind() == "identifier"
        {
            while ty.kind() == "reference_type"
                && let Some(t) = field(ty, "type")
            {
                ty = t;
            }
            types.insert(text(pat, s).into(), text(ty, s).into());
        }
    }
    types
}

impl Grammar for Rust {
    fn skip_file(&self, _path: &str, name: &str) -> bool {
        name == "tests.rs" || name.ends_with("_tests.rs") || name.starts_with("test_")
    }

    fn definitions<'t>(&self, root: Node<'t>, s: &str, out: &mut Vec<Definition<'t>>) {
        functions(root, s, "", out)
    }

    fn skip(&self, n: Node, s: &str) -> bool {
        matches!(n.kind(), "function_item" | "mod_item" | "attribute_item") || test_only(n, s)
    }

    fn opaque(&self, n: Node) -> bool {
        n.kind() == "macro_invocation"
    }

    fn statement(&self, n: Node) -> bool {
        !n.prev_named_sibling()
            .is_some_and(|a| a.kind() == "attribute_item")
    }

    fn block(&self, n: Node) -> bool {
        n.kind() == "block"
    }
    fn conditional(&self, n: Node) -> bool {
        matches!(n.kind(), "if_expression" | "while_expression")
    }

    fn guard<'t>(&self, n: Node<'t>, s: &str) -> Option<(Node<'t>, bool)> {
        let n = expression(n);
        if n.kind() != "if_expression" || field(n, "alternative").is_some() {
            return None;
        }
        let exit = expression(last_child(field(n, "consequence")?)?);
        if !matches!(
            exit.kind(),
            "return_expression" | "continue_expression" | "break_expression"
        ) {
            return None;
        }
        Some((
            field(n, "condition")?,
            exit.kind() == "return_expression"
                && first_child(exit).is_some_and(|v| text(v, s) == "false"),
        ))
    }

    fn tail<'t>(&self, n: Node<'t>) -> Option<Node<'t>> {
        (n.kind() != "expression_statement").then_some(n)
    }
    fn closure(&self, n: Node) -> bool {
        n.kind() == "closure_expression"
    }

    fn binding<'t>(&self, n: Node<'t>) -> Option<(Node<'t>, Option<Node<'t>>)> {
        if n.kind() != "let_declaration" {
            return None;
        }
        let name = field(n, "pattern")?;
        if name.kind() != "identifier" {
            return None;
        }
        let mutable = children(n).iter().any(|c| c.kind() == "mutable_specifier");
        Some((name, field(n, "value").filter(|_| !mutable)))
    }

    fn logic(&self, n: Node, s: &str) -> Option<Logic> {
        match operator(n, s) {
            Some("&&") => Some(Logic::And),
            Some("||") => Some(Logic::Or),
            _ => None,
        }
    }

    fn negated<'t>(&self, n: Node<'t>, s: &str) -> Option<Node<'t>> {
        (n.kind() == "unary_expression" && text(n, s).starts_with('!'))
            .then(|| n.named_child(0))
            .flatten()
    }

    fn atom(&self, n: Node, s: &str, negative: &mut bool) -> Option<String> {
        match n.kind() {
            "field_expression" => Some(format!(".{}", member(n, s)?)),
            "call_expression" => call(n, s, negative),
            "binary_expression" => {
                super::comparison(n, s, operator(n, s)?, member, constant, negative)
            }
            _ => None,
        }
    }

    fn variable(&self, n: Node, s: &str) -> bool {
        variable(n, s)
    }
    fn literal(&self, n: Node) -> bool {
        n.kind().ends_with("_literal")
    }
    fn mutation(&self, n: Node, s: &str) -> Option<(String, String)> {
        mutation(n, s)
    }

    fn generic(&self, name: &str) -> bool {
        matches!(
            name,
            "new"
                | "default"
                | "from"
                | "into"
                | "clone"
                | "to_owned"
                | "to_string"
                | "as_ref"
                | "as_mut"
                | "as_str"
                | "as_deref"
                | "is_some"
                | "is_none"
                | "is_some_and"
                | "is_none_or"
                | "is_empty"
                | "is_dir"
                | "is_file"
                | "exists"
                | "len"
                | "iter"
                | "iter_mut"
                | "into_iter"
                | "map"
                | "any"
                | "all"
                | "next"
                | "get"
                | "get_mut"
                | "insert"
                | "take"
                | "remove"
                | "clear"
                | "push"
                | "retain"
                | "append"
                | "contains"
                | "contains_key"
                | "extend"
                | "unwrap"
                | "trim"
        )
    }
}
