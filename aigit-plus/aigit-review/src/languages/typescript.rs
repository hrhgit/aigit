//! One adapter covers JavaScript, TypeScript and their JSX variants.
//! The graph selects the actual grammar from the file suffix.
use super::{Definition, Grammar, Logic, comparison, tree::*};
use tree_sitter::Node;

pub struct TypeScript;

fn annotation<'a>(n: Node, s: &'a str) -> &'a str {
    text(n, s).trim_start_matches(':').trim()
}

fn definitions<'t>(n: Node<'t>, s: &str, owner: &str, out: &mut Vec<Definition<'t>>) {
    let (name, func) = match n.kind() {
        "function_declaration" | "generator_function_declaration" | "method_definition" => {
            let Some(name) = field(n, "name") else { return };
            (name, n)
        }
        "variable_declarator" | "public_field_definition" | "pair" => {
            let Some(name) = field(n, "name").or_else(|| field(n, "key")) else {
                return;
            };
            let Some(value) = field(n, "value") else {
                return;
            };
            match value.kind() {
                "arrow_function" | "function_expression" => (name, value),
                "object" | "class" => {
                    definitions(value, s, &format!("{owner}{}.", text(name, s)), out);
                    return;
                }
                _ => return,
            }
        }
        "class_declaration" | "abstract_class_declaration" | "internal_module" => {
            if let (Some(name), Some(body)) = (field(n, "name"), field(n, "body")) {
                definitions(body, s, &format!("{owner}{}.", text(name, s)), out);
            }
            return;
        }
        "program"
        | "export_statement"
        | "lexical_declaration"
        | "variable_declaration"
        | "class_body"
        | "object"
        | "class"
        | "statement_block" => {
            for child in children(n) {
                definitions(child, s, owner, out);
            }
            return;
        }
        _ => return,
    };
    let Some(body) = field(func, "body") else {
        return;
    };
    let mut def = Definition::new(n, body, name, owner, s);
    def.method = !owner.is_empty();
    def.predicate = field(func, "return_type").is_some_and(|v| annotation(v, s) == "boolean");
    if def.method {
        def.types
            .insert("this".into(), owner.trim_end_matches('.').to_owned());
    }
    if let Some(params) = field(func, "parameters") {
        for p in children(params) {
            if let (Some(key), Some(ty)) = (field(p, "pattern"), field(p, "type"))
                && key.kind() == "identifier"
            {
                def.types
                    .insert(text(key, s).to_owned(), annotation(ty, s).to_owned());
            }
        }
    }
    out.push(def);
}

fn member<'a>(n: Node, s: &'a str) -> Option<&'a str> {
    let n = ungroup(n);
    if n.kind() != "member_expression" {
        return None;
    }
    field(n, "property").map(|name| text(name, s))
}

fn constant(n: Node, s: &str) -> bool {
    matches!(
        n.kind(),
        "number" | "string" | "true" | "false" | "null" | "undefined"
    ) || n.kind() == "identifier" && upper_constant(text(n, s))
}

impl Grammar for TypeScript {
    fn skip_file(&self, path: &str, name: &str) -> bool {
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        path.split('/')
            .any(|d| matches!(d, "test" | "__tests__" | "node_modules"))
            || stem.ends_with(".test")
            || stem.ends_with(".spec")
            || stem.ends_with(".d")
    }
    fn definitions<'t>(&self, root: Node<'t>, s: &str, out: &mut Vec<Definition<'t>>) {
        definitions(root, s, "", out)
    }
    fn skip(&self, n: Node, _s: &str) -> bool {
        matches!(
            n.kind(),
            "function_declaration"
                | "generator_function_declaration"
                | "class_declaration"
                | "method_definition"
        )
    }
    fn block(&self, n: Node) -> bool {
        n.kind() == "statement_block"
    }
    fn closure(&self, n: Node) -> bool {
        matches!(n.kind(), "arrow_function" | "function_expression")
    }

    fn binding<'t>(&self, n: Node<'t>) -> Option<(Node<'t>, Option<Node<'t>>)> {
        if matches!(n.kind(), "lexical_declaration" | "variable_declaration") {
            let declarations = children(n);
            let [decl] = declarations.as_slice() else {
                return None;
            };
            let name = field(*decl, "name")?;
            if name.kind() != "identifier" {
                return None;
            }
            let value = field(*decl, "value")
                .filter(|_| field(n, "kind").is_some_and(|k| k.kind() == "const"));
            return Some((name, value));
        }
        let stmt = expression(n);
        let key = match stmt.kind() {
            "assignment_expression" | "augmented_assignment_expression" => field(stmt, "left")?,
            "update_expression" => field(stmt, "argument")?,
            _ => return None,
        };
        (key.kind() == "identifier").then_some((key, None))
    }
    fn logic(&self, n: Node, s: &str) -> Option<Logic> {
        match operator(n, s) {
            Some("&&") => Some(Logic::And),
            Some("||") => Some(Logic::Or),
            _ => None,
        }
    }
    fn negated<'t>(&self, n: Node<'t>, s: &str) -> Option<Node<'t>> {
        if n.kind() == "unary_expression" && operator(n, s) == Some("!") {
            field(n, "argument")
        } else {
            None
        }
    }
    fn atom(&self, n: Node, s: &str, negative: &mut bool) -> Option<String> {
        match n.kind() {
            "member_expression" => Some(format!(".{}", member(n, s)?)),
            "call_expression" => call_name(n, s, member),
            "binary_expression" => comparison(n, s, operator(n, s)?, member, constant, negative),
            _ => None,
        }
    }
    fn variable(&self, n: Node, s: &str) -> bool {
        if n.kind() == "this" {
            return true;
        }
        if n.kind() != "identifier" || text(n, s).starts_with(char::is_uppercase) {
            return false;
        }
        let Some(p) = n.parent() else { return false };
        !matches!(
            p.kind(),
            "jsx_opening_element" | "jsx_self_closing_element" | "jsx_closing_element"
        ) && field(p, "function") != Some(n)
            && field(p, "constructor") != Some(n)
    }
    fn literal(&self, n: Node) -> bool {
        matches!(n.kind(), "string" | "template_string" | "regex")
    }
    fn mutation(&self, n: Node, s: &str) -> Option<(String, String)> {
        let n = expression(n);
        let target = match n.kind() {
            "assignment_expression" | "augmented_assignment_expression" => field(n, "left")?,
            "update_expression" => field(n, "argument")?,
            "call_expression" => {
                let callee = field(n, "function")?;
                if !matches!(
                    member(callee, s)?,
                    "clear"
                        | "push"
                        | "pop"
                        | "splice"
                        | "delete"
                        | "set"
                        | "add"
                        | "shift"
                        | "unshift"
                ) {
                    return None;
                }
                field(callee, "object")?
            }
            _ => return None,
        };
        let object = field(target, "object")?;
        if !matches!(object.kind(), "identifier" | "this" | "member_expression") {
            return None;
        }
        Some((text(object, s).into(), member(target, s)?.into()))
    }
    fn generic(&self, name: &str) -> bool {
        matches!(
            name,
            "log"
                | "push"
                | "pop"
                | "some"
                | "every"
                | "map"
                | "filter"
                | "reduce"
                | "has"
                | "get"
                | "set"
                | "add"
                | "delete"
                | "clear"
                | "trim"
                | "includes"
                | "toString"
                | "forEach"
        )
    }
}
