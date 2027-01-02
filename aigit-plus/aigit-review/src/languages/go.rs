//! Go syntax for review. Read each file once, including its call sites.
use super::{Call, Definition, Grammar, Logic, comparison, tree::*};
use aigit_graph::UnknownReason;
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::{Node, Parser, Tree};

pub struct Go;

pub(super) fn parse(parser: &mut Parser, bytes: &[u8]) -> Result<Tree, UnknownReason> {
    if bytes.contains(&0) {
        return Err(UnknownReason::Binary);
    }
    parser
        .set_language(&tree_sitter_go::LANGUAGE.into())
        .map_err(|_| UnknownReason::ParseError)?;
    let tree = parser.parse(bytes, None).ok_or(UnknownReason::ParseError)?;
    if !tree.root_node().has_error() || !bytes.windows(3).any(|w| w == b"new") {
        return Ok(tree);
    }
    // tree-sitter-go 0.25 reads the first argument of new as a type. Go 1.26
    // also accepts expressions. Parse those calls as ordinary calls, keeping
    // byte offsets intact. All names, literals and excerpts use the original.
    let mut source = bytes.to_vec();
    let mut pending = vec![tree.root_node()];
    while let Some(node) = pending.pop() {
        if node.kind() == "call_expression" && !node.has_error() {
            continue;
        }
        if node.kind() == "identifier" && &bytes[node.byte_range()] == b"new" {
            source[node.start_byte()] = b'N';
        } else {
            pending.extend(children(node));
        }
    }
    parser.parse(&source, None).ok_or(UnknownReason::ParseError)
}

fn single(n: Node) -> Option<Node> {
    match children(n).as_slice() {
        [only] => Some(*only),
        _ => None,
    }
}

fn member<'a>(n: Node, s: &'a str) -> Option<&'a str> {
    let n = ungroup(n);
    if n.kind() != "selector_expression" {
        return None;
    }
    Some(text(field(n, "field")?, s))
}

fn constant(n: Node, s: &str) -> bool {
    matches!(
        n.kind(),
        "nil"
            | "true"
            | "false"
            | "int_literal"
            | "float_literal"
            | "rune_literal"
            | "interpreted_string_literal"
            | "raw_string_literal"
    ) || n.kind() == "identifier" && text(n, s).starts_with(char::is_uppercase)
}

fn definition<'t>(n: Node<'t>, s: &str) -> Option<Definition<'t>> {
    if !matches!(n.kind(), "function_declaration" | "method_declaration") {
        return None;
    }
    let mut def = Definition::new(n, field(n, "body")?, field(n, "name")?, "", s);
    if let Some(receiver) = field(n, "receiver") {
        let ty = field(single(receiver)?, "type")?;
        let owner = text(ty, s).trim_start_matches('*').split('[').next()?;
        def.name = format!("{owner}.{}", def.symbol);
        def.method = true;
    }
    for list in ["receiver", "parameters", "result"]
        .into_iter()
        .filter_map(|key| field(n, key))
    {
        for param in children(list) {
            if let Some(ty) = field(param, "type") {
                let mut cursor = param.walk();
                for name in param.children_by_field_name("name", &mut cursor) {
                    def.types.insert(text(name, s).into(), text(ty, s).into());
                }
            }
        }
    }
    def.predicate = field(n, "result").is_some_and(|result| {
        let ty = single(result)
            .and_then(|p| field(p, "type"))
            .unwrap_or(result);
        text(ty, s) == "bool"
    });
    Some(def)
}

pub(super) fn calls(def: &Definition, s: &str, sites: &mut BTreeMap<Call, BTreeSet<usize>>) {
    let mut locals: BTreeSet<_> = def.types.keys().map(String::as_str).collect();
    let mut pending = vec![def.body];
    while let Some(n) = pending.pop() {
        if n.kind() == "func_literal" {
            continue;
        }
        pending.extend(children(n).into_iter().rev());
        match n.kind() {
            "short_var_declaration" | "range_clause" => {
                if let Some(left) = field(n, "left") {
                    locals.extend(children(left).into_iter().map(|name| text(name, s)));
                }
            }
            "var_spec" => {
                let mut cursor = n.walk();
                locals.extend(
                    n.children_by_field_name("name", &mut cursor)
                        .map(|name| text(name, s)),
                );
            }
            "call_expression" => {
                let Some(callee) = field(n, "function") else {
                    continue;
                };
                let (name, method) = if let Some(name) = member(callee, s) {
                    (name, true)
                } else if callee.kind() == "identifier" && !locals.contains(text(callee, s)) {
                    (text(callee, s), false)
                } else {
                    continue;
                };
                sites
                    .entry(Call {
                        name: name.into(),
                        method,
                    })
                    .or_default()
                    .insert(line(n));
            }
            _ => {}
        }
    }
}

impl Grammar for Go {
    fn skip_file(&self, path: &str, name: &str) -> bool {
        name.ends_with("_test.go")
            || path
                .split('/')
                .any(|dir| matches!(dir, "testdata" | "vendor"))
    }
    fn definitions<'t>(&self, root: Node<'t>, s: &str, out: &mut Vec<Definition<'t>>) {
        out.extend(children(root).into_iter().filter_map(|n| definition(n, s)));
    }
    fn skip(&self, n: Node, _s: &str) -> bool {
        n.kind() == "func_literal"
    }
    fn closure(&self, n: Node) -> bool {
        n.kind() == "func_literal"
    }
    fn block(&self, n: Node) -> bool {
        n.kind() == "statement_list"
    }
    fn guard<'t>(&self, n: Node<'t>, _s: &str) -> Option<(Node<'t>, bool)> {
        if n.kind() != "if_statement" || field(n, "alternative").is_some() {
            return None;
        }
        let exit = last_child(single(field(n, "consequence")?)?)?;
        if !matches!(
            exit.kind(),
            "return_statement" | "continue_statement" | "break_statement"
        ) {
            return None;
        }
        Some((
            field(n, "condition")?,
            self.tail(exit).is_some_and(|v| v.kind() == "false"),
        ))
    }
    fn tail<'t>(&self, n: Node<'t>) -> Option<Node<'t>> {
        if n.kind() != "return_statement" {
            return None;
        }
        single(first_child(n)?)
    }
    fn binding<'t>(&self, n: Node<'t>) -> Option<(Node<'t>, Option<Node<'t>>)> {
        let (key, value) = match n.kind() {
            "short_var_declaration" | "assignment_statement" => (
                single(field(n, "left")?)?,
                field(n, "right").and_then(single),
            ),
            "var_declaration" => {
                let spec = single(n)?;
                (field(spec, "name")?, field(spec, "value").and_then(single))
            }
            _ => return None,
        };
        (key.kind() == "identifier").then_some((key, value))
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
            field(n, "operand")
        } else {
            None
        }
    }
    fn atom(&self, n: Node, s: &str, negative: &mut bool) -> Option<String> {
        match n.kind() {
            "selector_expression" => Some(format!(".{}", member(n, s)?)),
            "call_expression" => call_name(n, s, member),
            "binary_expression" => comparison(n, s, operator(n, s)?, member, constant, negative),
            _ => None,
        }
    }
    fn variable(&self, n: Node, s: &str) -> bool {
        n.kind() == "identifier"
            && !text(n, s).starts_with(char::is_uppercase)
            && n.parent().is_some_and(|p| field(p, "function") != Some(n))
    }
    fn literal(&self, n: Node) -> bool {
        matches!(
            n.kind(),
            "raw_string_literal" | "interpreted_string_literal" | "rune_literal"
        )
    }
    fn mutation(&self, n: Node, s: &str) -> Option<(String, String)> {
        let target = match n.kind() {
            "assignment_statement" => single(field(n, "left")?)?,
            "inc_statement" | "dec_statement" => first_child(n)?,
            _ => return None,
        };
        let object = field(target, "operand")?;
        if !matches!(object.kind(), "identifier" | "selector_expression") {
            return None;
        }
        Some((text(object, s).into(), member(target, s)?.into()))
    }
    fn generic(&self, name: &str) -> bool {
        matches!(
            name,
            "append"
                | "len"
                | "cap"
                | "new"
                | "make"
                | "copy"
                | "clear"
                | "delete"
                | "close"
                | "panic"
                | "Error"
                | "String"
                | "Println"
                | "Printf"
                | "Sprintf"
                | "Errorf"
        )
    }
}
