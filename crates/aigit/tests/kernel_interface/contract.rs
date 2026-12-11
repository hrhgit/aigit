//! Compare the detailed protocol pages with the dispatch table, emitters and real replies.
use super::*;
use serde_json::{Value, json};

fn read(path: &str) -> String {
    fs::read_to_string(repo_root().join(path)).unwrap()
}
fn page(name: &str) -> String {
    read(&format!("docs/plugins/kernel-interface/{name}.md"))
}
fn section<'a>(doc: &'a str, op: &str) -> &'a str {
    doc.split_once(&format!("\n## `{op}`\n"))
        .unwrap()
        .1
        .split("\n## ")
        .next()
        .unwrap()
}
fn ticks(text: &str) -> impl Iterator<Item = &str> {
    text.split('`').skip(1).step_by(2)
}
fn keys(text: &str) -> BTreeSet<String> {
    ticks(text).map(str::to_owned).collect()
}
fn cell(line: &str, index: usize) -> &str {
    line.split('|').nth(index).unwrap_or("").trim()
}

#[test]
fn params_conditions_expansions_and_request_errors_match_their_pages() {
    let requests = format!("{}\n{}", page("reads"), page("writes"));
    let specs = extract_request_specs(&read("crates/aigit-core/src/request/spec.rs"));
    let condition_table = requests.split_once("## `expect` 条件写细则").unwrap().1;
    let errors = page("errors");
    let request_errors = errors.split_once("## 中心生命周期").unwrap().0;
    let documented: BTreeSet<_> = request_errors
        .lines()
        .filter_map(|l| ticks(cell(l, 1)).next())
        .collect();
    for (op, spec) in specs {
        let body = section(&requests, &op);
        let params = spec
            .params
            .into_iter()
            .filter(|s| s != "protocol" && s != "op")
            .collect::<BTreeSet<_>>();
        if op == "enqueue" {
            for param in params {
                assert!(body.contains(&format!("`{param}`")), "enqueue.{param}");
            }
        } else {
            let table = body
                .split_once("| 参数 |")
                .unwrap()
                .1
                .split("\n\n")
                .next()
                .unwrap();
            let fields: BTreeSet<_> = table
                .lines()
                .filter_map(|l| ticks(cell(l, 1)).next())
                .map(str::to_owned)
                .collect();
            assert_eq!(params, fields, "{op} parameters");
        }
        let expect: BTreeSet<_> = condition_table
            .lines()
            .filter(|l| ticks(cell(l, 1)).next() == Some(op.as_str()))
            .flat_map(|l| ticks(cell(l, 2)))
            .map(str::to_owned)
            .collect();
        assert_eq!(spec.expect, expect, "{op}.expect");
        let with = body.lines().find(|l| l.starts_with("| `with` |"));
        let expansions = with.map_or_else(BTreeSet::new, |l| keys(l.rsplit('|').nth(1).unwrap()));
        assert_eq!(spec.with, expansions, "{op}.with");
        let codes = body
            .split_once("会报的错码：")
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap();
        assert!(keys(codes).contains("reconcile"), "{op} can enter pass");
        // Explanations in parentheses may mention request fields such as `ids`.
        let listed: String = codes
            .chars()
            .scan(0usize, |depth, c| {
                match c {
                    '（' => *depth += 1,
                    '）' => *depth -= 1,
                    _ => {}
                }
                Some(if *depth == 0 { c } else { ' ' })
            })
            .collect();
        for code in ticks(&listed) {
            assert!(
                documented.contains(code),
                "{op}: {code} missing from request errors"
            );
        }
    }
    assert!(read("crates/aigit-core/src/queue/pass.rs").contains("\"reconcile\""));
}

#[test]
fn errors_returned_by_requests_are_listed_under_that_operation() {
    let lab = common::Lab::new("interface-errors");
    let main = lab.main();
    let change = "11223344556677889900aabbccddeeff";
    let version = common::helper_version(&lab, change, &main, &main, "f.txt", "new content\n");
    let requests = format!("{}\n{}", page("reads"), page("writes"));
    let check = |body: Value, expected: &str| {
        let op = body["op"].as_str().unwrap();
        let reply = lab.raw_request(body.clone());
        assert_eq!(reply.json["error"], expected, "{body}: {}", reply.out);
        let codes = section(&requests, op)
            .split_once("会报的错码：")
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap();
        assert!(
            ticks(codes).any(|c| c == expected),
            "{op} returned undocumented error {expected}"
        );
    };
    for key in extract_request_specs(&read("crates/aigit-core/src/request/spec.rs")).keys() {
        check(json!({"protocol": 1, "op":key}), "protocol");
        check(json!({"protocol": 2, "op":key,"unknown_key":true}), "usage");
    }
    // A field the kind of enqueue does not use is refused, not dropped.
    check(
        json!({"protocol":2,"op":"enqueue","change":change,"version":version,"who":{"name":"a"}}),
        "usage",
    );
    check(
        json!({"protocol":2,"op":"enqueue","revert":main,"files":1}),
        "usage",
    );
    for body in [
        json!({"op":"advance", "commit":"missing-ref"}),
        json!({"op":"cancel", "entry":99199}),
        json!({"op":"queue", "entry":99199}),
        json!({"op":"enqueue", "revert":main}),
    ] {
        let mut request = body;
        request["protocol"] = json!(2);
        check(request, "not_found");
    }
    let publish = json!({"protocol":2,"op":"publish","change":change,"commit":version});
    let mut stale = publish.clone();
    stale["expect"] = json!({"latest":main});
    check(stale, "changed");
    assert_eq!(lab.request(publish.clone()).code, 0);
    assert_eq!(
        lab.request(json!({"op":"enqueue","change":change,"version":version}))
            .json["state"],
        "landed"
    );
    assert_eq!(lab.request(json!({"op":"close","change":change})).code, 0);
    check(publish, "closed");
}

#[test]
fn documented_events_match_emitted_kinds() {
    let mut files = Vec::new();
    collect_rs_files(&repo_root().join("crates/aigit-core/src"), &mut files);
    let mut kinds = BTreeSet::new();
    for path in files {
        let tokens = tokenize_prod(&fs::read_to_string(path).unwrap());
        for w in tokens.windows(5) {
            if let [
                Tok::Ident(f),
                Tok::Punct('('),
                Tok::Ident(_),
                Tok::Punct(','),
                Tok::Str(kind),
            ] = w
                && (f == "event" || f == "announce")
            {
                kinds.insert(kind.clone());
            }
        }
        for w in tokens.windows(3) {
            if let [Tok::Ident(f), Tok::Punct(':'), Tok::Str(kind)] = w
                && f == "outcome"
            {
                kinds.insert(kind.clone());
            }
        }
    }
    let doc = page("events");
    let table = doc
        .split("| `kind` |")
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap();
    let documented: BTreeSet<_> = table
        .lines()
        .filter_map(|l| ticks(cell(l, 1)).next())
        .map(str::to_owned)
        .collect();
    assert_eq!(kinds, documented);
}

#[test]
fn config_reader_column_matches_kernel_and_cli() {
    let root = repo_root();
    let mut core = extract_aigit_configs(&[root.join("crates/aigit-core/src")]);
    let mut cli = extract_aigit_configs(&[root.join("crates/aigit/src")]);
    // Shared constant defined in the library, read by mainhook on the CLI side.
    assert!(
        read("crates/aigit/src/mainhook/install.rs").contains("config(git::MAIN_HOOK_CHAINED)")
    );
    assert!(core.remove("aigit.mainHookChained"));
    cli.insert("aigit.mainHookChained".into());
    // Git::ident() reads the two author settings on behalf of both callers.
    assert!(read("crates/aigit/src/workdir/mod.rs").contains("self.git.ident()"));
    cli.extend(["aigit.name".into(), "aigit.email".into()]);
    for l in page("README")
        .lines()
        .filter(|l| l.starts_with("| `aigit."))
    {
        let k = ticks(cell(l, 1)).next().unwrap();
        assert_eq!(cell(l, 2).contains("内核"), core.contains(k), "{k}");
        assert_eq!(cell(l, 2).contains("命令行"), cli.contains(k), "{k}");
    }
}

fn response_keys(value: &Value) -> BTreeSet<String> {
    value.as_object().unwrap().keys().cloned().collect()
}

#[test]
fn main_and_expanded_change_reply_fields_match_the_read_tables() {
    let lab = crate::common::Lab::new("interface-response");
    let doc = page("reads");
    let fields = |table: &str| {
        table
            .lines()
            .flat_map(|l| ticks(cell(l, 1)))
            .map(str::to_owned)
            .collect::<BTreeSet<_>>()
    };
    let main = lab.request(json!({"op":"main"})).json;
    let mut actual = response_keys(&main);
    for wrapper in ["mirror", "protocol", "ok"] {
        assert!(actual.remove(wrapper));
    }
    let table = section(&doc, "main")
        .split_once("| 字段 |")
        .unwrap()
        .1
        .split("\n\n")
        .next()
        .unwrap();
    assert_eq!(actual, fields(table));
    let w = lab.connect("w");
    lab.write(&w, "one", "one\n");
    lab.quiet(&w, &["land"]);
    let changes = lab.request(json!({"op":"changes","all":true,"with":["versions","landings","queue","dir","conflicts"]})).json;
    let item = &changes["changes"][0];
    let table = section(&doc, "changes")
        .split_once("| 字段 |")
        .unwrap()
        .1
        .split("\n\n")
        .next()
        .unwrap();
    assert_eq!(response_keys(item), fields(table));
    let row = &item["landings"][0];
    let landings = table
        .lines()
        .find(|l| l.starts_with("| `landings` |"))
        .unwrap();
    for key in response_keys(row) {
        assert!(landings.contains(&format!("`{key}`")), "landings.{key}");
    }
}
