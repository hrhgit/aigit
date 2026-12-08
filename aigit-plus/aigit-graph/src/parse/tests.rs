//! 单元级解析测试：覆盖 Rust、Python、TypeScript/TSX 与“不知道”判定。

use super::*;
use crate::model::{DefKind, FileStatus, Lang, RefKind, UnknownReason};

fn def_names(a: &FileAnalysis) -> Vec<(&str, DefKind)> {
    a.defs.iter().map(|d| (d.name.as_str(), d.kind)).collect()
}

fn has_ref(a: &FileAnalysis, name: &str, kind: RefKind) -> bool {
    a.refs.iter().any(|r| r.name == name && r.kind == kind)
}

fn has_any_ref(a: &FileAnalysis, name: &str) -> bool {
    a.refs.iter().any(|r| r.name == name)
}

#[test]
fn lang_detection_only_supports_rust_python_ts() {
    assert_eq!(Lang::from_path("src/lib.rs"), Some(Lang::Rust));
    assert_eq!(Lang::from_path("a/b/mod.py"), Some(Lang::Python));
    assert_eq!(Lang::from_path("types.pyi"), Some(Lang::Python));
    assert_eq!(Lang::from_path("web/app.ts"), Some(Lang::TypeScript));
    assert_eq!(Lang::from_path("web/app.mts"), Some(Lang::TypeScript));
    assert_eq!(Lang::from_path("web/App.tsx"), Some(Lang::Tsx));

    assert_eq!(Lang::from_path("README.md"), None);
    assert_eq!(Lang::from_path("main.go"), None);
    assert_eq!(Lang::from_path("Cargo.toml"), None);
    assert_eq!(Lang::from_path("index.js"), None);
    assert_eq!(Lang::from_path("no_extension"), None);
}

#[test]
fn rust_extracts_defs_signatures_and_refs_without_comments_or_strings() {
    let code = r#"
use crate::cfg::{Config, load_cfg as read_cfg};

pub const MAX_TRIES: usize = 3;
pub type Score = i64;

pub struct Runner<T: Display> {
    cfg: Config,
    item: T,
}

impl<T: Display> Runner<T> {
    pub fn run(
        &self,
        input: &str,
    ) -> Score {
        // ghost_in_comment() should never appear
        let msg = "ghost_in_string";
        let local_val = MAX_TRIES;
        let _ = read_cfg(input);
        helper_fn(local_val, msg)
    }
}

pub trait Executor {
    fn exec(&self, n: Score);
}

macro_rules! my_mac {
    () => {};
}
"#;
    let a = parse_bytes(Lang::Rust, code.as_bytes());
    assert_eq!(a.status, FileStatus::Ok);
    assert_eq!(a.reason, None);

    let defs = def_names(&a);
    assert!(defs.contains(&("MAX_TRIES", DefKind::Const)));
    assert!(defs.contains(&("Score", DefKind::Type)));
    assert!(defs.contains(&("Runner", DefKind::Struct)));
    assert!(defs.contains(&("run", DefKind::Method)));
    assert!(defs.contains(&("Executor", DefKind::Trait)));
    assert!(defs.contains(&("exec", DefKind::Method)));
    assert!(defs.contains(&("my_mac", DefKind::Macro)));

    let run_def = a.defs.iter().find(|d| d.name == "run").unwrap();
    assert_eq!(
        run_def.signature,
        "pub fn run( &self, input: &str, ) -> Score"
    );

    let runner_def = a.defs.iter().find(|d| d.name == "Runner").unwrap();
    assert_eq!(runner_def.signature, "pub struct Runner<T: Display>");

    assert!(has_ref(&a, "cfg", RefKind::Import));
    assert!(has_ref(&a, "Config", RefKind::Import));
    assert!(has_ref(&a, "load_cfg", RefKind::Import));
    assert!(!has_ref(&a, "read_cfg", RefKind::Import)); // alias is not imported symbol
    assert!(has_ref(&a, "Config", RefKind::Type));
    assert!(has_ref(&a, "Display", RefKind::Type));
    assert!(has_ref(&a, "Score", RefKind::Type));
    assert!(has_ref(&a, "helper_fn", RefKind::Call));
    assert!(has_ref(&a, "MAX_TRIES", RefKind::Value));

    // Comments, strings, local variables, parameters, and generic params are excluded.
    assert!(!has_any_ref(&a, "ghost_in_comment"));
    assert!(!has_any_ref(&a, "ghost_in_string"));
    assert!(!has_any_ref(&a, "local_val"));
    assert!(!has_any_ref(&a, "input"));
    assert!(!has_any_ref(&a, "T"));
}

#[test]
fn rust_body_or_whitespace_edit_preserves_signature() {
    let v1 = "pub   fn   greet( name:  &str ) -> String {\n    format!(\"hi {}\", name)\n}\n";
    let v2 = "pub fn greet( name: &str ) -> String {\n    format!(\"hello {}\", name)\n}\n";
    let a1 = parse_bytes(Lang::Rust, v1.as_bytes());
    let a2 = parse_bytes(Lang::Rust, v2.as_bytes());
    assert_eq!(a1.defs[0].signature, a2.defs[0].signature);
    assert_eq!(a1.defs[0].signature, "pub fn greet( name: &str ) -> String");
}

#[test]
fn python_extracts_defs_and_refs() {
    let code = r#"
from pkg.core import Engine, make_plan as mk
import utils.fmt

DEFAULT_LIMIT = 10

class Worker(Engine):
    def run(self, task: TaskItem) -> PlanResult:
        # ghost_py_comment()
        s = "ghost_py_string"
        tmp = mk(task, limit=DEFAULT_LIMIT)
        return self.finish(tmp)

def top_helper(x: int) -> int:
    return sum([scale(i) for i in range(x)])
"#;
    let a = parse_bytes(Lang::Python, code.as_bytes());
    assert_eq!(a.status, FileStatus::Ok);

    let defs = def_names(&a);
    assert!(defs.contains(&("DEFAULT_LIMIT", DefKind::Const)));
    assert!(defs.contains(&("Worker", DefKind::Class)));
    assert!(defs.contains(&("run", DefKind::Method)));
    assert!(defs.contains(&("top_helper", DefKind::Fn)));

    let run_def = a.defs.iter().find(|d| d.name == "run").unwrap();
    assert_eq!(
        run_def.signature,
        "def run(self, task: TaskItem) -> PlanResult:"
    );

    assert!(has_ref(&a, "Engine", RefKind::Import));
    assert!(has_ref(&a, "make_plan", RefKind::Import));
    assert!(has_ref(&a, "utils", RefKind::Import));
    assert!(has_ref(&a, "fmt", RefKind::Import));
    assert!(has_ref(&a, "Engine", RefKind::Type));
    assert!(has_ref(&a, "TaskItem", RefKind::Type));
    assert!(has_ref(&a, "PlanResult", RefKind::Type));
    assert!(has_ref(&a, "mk", RefKind::Call));
    assert!(has_ref(&a, "finish", RefKind::Call));
    assert!(has_ref(&a, "scale", RefKind::Call));
    assert!(has_ref(&a, "DEFAULT_LIMIT", RefKind::Value));

    assert!(!has_any_ref(&a, "ghost_py_comment"));
    assert!(!has_any_ref(&a, "ghost_py_string"));
    assert!(!has_any_ref(&a, "task"));
    assert!(!has_any_ref(&a, "tmp"));
    assert!(!has_any_ref(&a, "limit")); // keyword arg name
    assert!(!has_any_ref(&a, "i")); // comprehension var
    assert!(!has_any_ref(&a, "int")); // builtin type
}

#[test]
fn typescript_and_tsx_extract_defs_and_refs() {
    let code = r#"
import { fetchUser, UserId as Uid } from "./api";
import DefaultClient from "./client";

export interface Profile extends BaseEntity {
    name: string;
}

export type ProfileMap = Record<Uid, Profile>;

export const MAX_ITEMS = 50;

export const renderCard = (user: Profile): JSX.Element => {
    // ghost_ts_comment()
    const label = `hello ${formatName(user)}`;
    const ignored = "ghost_ts_string";
    const client = new DefaultClient(MAX_ITEMS);
    fetchUser(client);
    return <UserBadge title={label}><span>{ignored}</span></UserBadge>;
};

export class Service {
    async load(id: Uid): Promise<Profile> {
        return fetchUser(id);
    }
}
"#;
    let a = parse_bytes(Lang::Tsx, code.as_bytes());
    assert_eq!(a.status, FileStatus::Ok);

    let defs = def_names(&a);
    assert!(defs.contains(&("Profile", DefKind::Interface)));
    assert!(defs.contains(&("ProfileMap", DefKind::Type)));
    assert!(defs.contains(&("MAX_ITEMS", DefKind::Const)));
    assert!(defs.contains(&("renderCard", DefKind::Fn)));
    assert!(defs.contains(&("Service", DefKind::Class)));
    assert!(defs.contains(&("load", DefKind::Method)));

    let card_def = a.defs.iter().find(|d| d.name == "renderCard").unwrap();
    assert_eq!(
        card_def.signature,
        "export const renderCard = (user: Profile): JSX.Element =>"
    );

    assert!(has_ref(&a, "fetchUser", RefKind::Import));
    assert!(has_ref(&a, "UserId", RefKind::Import));
    assert!(has_ref(&a, "DefaultClient", RefKind::Import));
    assert!(has_ref(&a, "BaseEntity", RefKind::Type));
    assert!(has_ref(&a, "Profile", RefKind::Type));
    assert!(has_ref(&a, "Uid", RefKind::Type));
    assert!(has_ref(&a, "formatName", RefKind::Call));
    assert!(has_ref(&a, "DefaultClient", RefKind::Call));
    assert!(has_ref(&a, "fetchUser", RefKind::Call));
    assert!(has_ref(&a, "UserBadge", RefKind::Call));

    assert!(!has_any_ref(&a, "span")); // HTML tag, not component
    assert!(!has_any_ref(&a, "ghost_ts_comment"));
    assert!(!has_any_ref(&a, "ghost_ts_string"));
    assert!(!has_any_ref(&a, "label"));
    assert!(!has_any_ref(&a, "client"));
    assert!(!has_any_ref(&a, "user"));
}

#[test]
fn binary_and_heavily_broken_files_are_unknown() {
    let bin = parse_bytes(Lang::Rust, b"fn a() {}\0\xff\xfe");
    assert_eq!(bin.status, FileStatus::Unknown);
    assert_eq!(bin.reason, Some(UnknownReason::Binary));

    let bad_utf8 = parse_bytes(Lang::Python, &[0xff, 0xfe, 0x80]);
    assert_eq!(bad_utf8.status, FileStatus::Unknown);
    assert_eq!(bad_utf8.reason, Some(UnknownReason::Binary));

    let broken_rs = parse_bytes(Lang::Rust, b"fn broken( {{{ <<< >>> ??? ;;; ))))");
    assert_eq!(broken_rs.status, FileStatus::Unknown);
    assert_eq!(broken_rs.reason, Some(UnknownReason::ParseError));
    assert!(broken_rs.defs.is_empty());
    assert!(broken_rs.refs.is_empty());

    let broken_py = parse_bytes(Lang::Python, b"def (:\nclass :::\nfor in in :\n@@#$\n))))");
    assert_eq!(broken_py.status, FileStatus::Unknown);
    assert_eq!(broken_py.reason, Some(UnknownReason::ParseError));

    let broken_ts = parse_bytes(Lang::TypeScript, b"function ((( { => => const let === }}}}");
    assert_eq!(broken_ts.status, FileStatus::Unknown);
    assert_eq!(broken_ts.reason, Some(UnknownReason::ParseError));

    let empty = parse_bytes(Lang::Rust, b"");
    assert_eq!(empty.status, FileStatus::Ok);
    assert_eq!(empty.reason, None);
}
