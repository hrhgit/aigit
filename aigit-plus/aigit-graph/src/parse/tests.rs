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
fn lang_detection_supports_rust_python_ts_and_js() {
    assert_eq!(Lang::from_path("src/lib.rs"), Some(Lang::Rust));
    assert_eq!(Lang::from_path("a/b/mod.py"), Some(Lang::Python));
    assert_eq!(Lang::from_path("types.pyi"), Some(Lang::Python));
    assert_eq!(Lang::from_path("web/app.ts"), Some(Lang::TypeScript));
    assert_eq!(Lang::from_path("web/app.mts"), Some(Lang::TypeScript));
    assert_eq!(Lang::from_path("web/app.cts"), Some(Lang::TypeScript));
    assert_eq!(Lang::from_path("web/App.tsx"), Some(Lang::Tsx));
    assert_eq!(Lang::from_path("web/index.js"), Some(Lang::TypeScript));
    assert_eq!(Lang::from_path("web/mod.mjs"), Some(Lang::TypeScript));
    assert_eq!(Lang::from_path("web/mod.cjs"), Some(Lang::TypeScript));
    assert_eq!(Lang::from_path("web/Widget.jsx"), Some(Lang::Tsx));

    assert_eq!(Lang::from_path("README.md"), None);
    assert_eq!(Lang::from_path("main.go"), None);
    assert_eq!(Lang::from_path("Cargo.toml"), None);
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

#[test]
fn rust_match_guard_turbofish_and_macro_body_extract_refs() {
    let code = r#"
macro_rules! make_thing {
    ($arg:expr) => {
        macro_helper($arg, MACRO_CONST)
    };
}

pub fn check_val(x: Option<i32>) -> i32 {
    let _ = Foo::<BarType>::baz();
    match x {
        Some(v) if guard_fn(v) && GUARD_LIMIT > 0 => use_val(v),
        _ => 0,
    }
}
"#;
    let a = parse_bytes(Lang::Rust, code.as_bytes());
    assert_eq!(a.status, FileStatus::Ok);
    assert!(has_ref(&a, "guard_fn", RefKind::Call), "{:?}", a.refs);
    assert!(has_ref(&a, "GUARD_LIMIT", RefKind::Value), "{:?}", a.refs);
    assert!(has_ref(&a, "use_val", RefKind::Call), "{:?}", a.refs);
    assert!(
        !has_any_ref(&a, "v"),
        "pattern var must stay local: {:?}",
        a.refs
    );

    assert!(has_ref(&a, "Foo", RefKind::Type), "{:?}", a.refs);
    assert!(has_ref(&a, "BarType", RefKind::Type), "{:?}", a.refs);
    assert!(has_ref(&a, "baz", RefKind::Call), "{:?}", a.refs);

    assert!(has_any_ref(&a, "macro_helper"), "{:?}", a.refs);
    assert!(has_any_ref(&a, "MACRO_CONST"), "{:?}", a.refs);
    assert!(
        !has_any_ref(&a, "expr"),
        "macro fragment specifier must not leak: {:?}",
        a.refs
    );
}

#[test]
fn python_fstring_class_attrs_and_type_checking_extract_correctly() {
    let code = r#"
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from pkg.models import UserModel
    TYPE_ONLY_CONST = 42
    class TypeHelper:
        def describe(self) -> UserModel: ...

class Service:
    MAX_RETRIES: int = 3
    client: UserModel

    def greet(self, user: UserModel) -> str:
        return f"hello {format_user(user)}:{DEFAULT_TAG}"
"#;
    let a = parse_bytes(Lang::Python, code.as_bytes());
    assert_eq!(a.status, FileStatus::Ok);
    let defs = def_names(&a);
    assert!(
        defs.contains(&("TYPE_ONLY_CONST", DefKind::Const)),
        "{defs:?}"
    );
    assert!(defs.contains(&("TypeHelper", DefKind::Class)), "{defs:?}");
    assert!(defs.contains(&("MAX_RETRIES", DefKind::Const)), "{defs:?}");
    assert!(defs.contains(&("client", DefKind::Var)), "{defs:?}");
    let max_def = a.defs.iter().find(|d| d.name == "MAX_RETRIES").unwrap();
    assert_eq!(max_def.container.as_deref(), Some("class Service"));
    let greet_def = a.defs.iter().find(|d| d.name == "greet").unwrap();
    assert_eq!(greet_def.container.as_deref(), Some("class Service"));

    assert!(has_ref(&a, "UserModel", RefKind::Import), "{:?}", a.refs);
    assert!(has_ref(&a, "format_user", RefKind::Call), "{:?}", a.refs);
    assert!(has_ref(&a, "DEFAULT_TAG", RefKind::Value), "{:?}", a.refs);
    assert!(!has_any_ref(&a, "user"), "{:?}", a.refs);
}

#[test]
fn typescript_and_js_wildcards_destructuring_and_class_fields() {
    let code = r#"
import * as utils from "./helpers.js";
export * from "./reexported";
export * as nsOut from "./barrel/index.ts";

export const { alpha, beta: renamedBeta = defaultBeta() } = sourceObj;
export const [firstItem] = sourceArr;

export class Widget {
    readonly count: number = 1;
    label = "hi";
    onClick = (ev: ClickEvent): void => handleClick(ev, utils);
}
"#;
    let a = parse_bytes(Lang::TypeScript, code.as_bytes());
    assert_eq!(a.status, FileStatus::Ok);
    let defs = def_names(&a);
    assert!(defs.contains(&("alpha", DefKind::Const)), "{defs:?}");
    assert!(defs.contains(&("renamedBeta", DefKind::Const)), "{defs:?}");
    assert!(!defs.iter().any(|(n, _)| *n == "beta"), "{defs:?}");
    assert!(defs.contains(&("firstItem", DefKind::Const)), "{defs:?}");
    assert!(defs.contains(&("count", DefKind::Const)), "{defs:?}");
    assert!(defs.contains(&("label", DefKind::Var)), "{defs:?}");
    assert!(defs.contains(&("onClick", DefKind::Method)), "{defs:?}");
    let onclick = a.defs.iter().find(|d| d.name == "onClick").unwrap();
    assert_eq!(onclick.container.as_deref(), Some("class Widget"));

    assert!(has_ref(&a, "utils", RefKind::Import), "{:?}", a.refs);
    assert!(has_ref(&a, "helpers", RefKind::Import), "{:?}", a.refs);
    assert!(has_ref(&a, "reexported", RefKind::Import), "{:?}", a.refs);
    assert!(has_ref(&a, "nsOut", RefKind::Import), "{:?}", a.refs);
    assert!(has_ref(&a, "barrel", RefKind::Import), "{:?}", a.refs);
    assert!(has_ref(&a, "defaultBeta", RefKind::Call), "{:?}", a.refs);
    assert!(has_ref(&a, "handleClick", RefKind::Call), "{:?}", a.refs);
    assert!(has_ref(&a, "ClickEvent", RefKind::Type), "{:?}", a.refs);
}

#[test]
fn large_file_with_few_isolated_errors_stays_ok() {
    let mut src = String::new();
    for i in 0..250 {
        src.push_str(&format!(
            "pub fn valid_fn_{i}(x: i32) -> i32 {{ x + {i} }}\n"
        ));
    }
    // 插入 5 个局部孤立错误（占比远小于 20%，且非空白字节 > 8000）：大文件不应被固定 >=5 误判为 ParseError。
    for i in 0..5 {
        src.push_str(&format!("const BROKEN_{i}: i32 = @;\n"));
    }
    let a = parse_bytes(Lang::Rust, src.as_bytes());
    assert_eq!(a.status, FileStatus::Ok, "{:?}", a.reason);
    assert!(a.defs.iter().any(|d| d.name == "valid_fn_0"));
}

#[test]
fn rust_macro_repetition_extracts_body_refs() {
    let code = r#"
macro_rules! dispatch {
    ($($x:expr),*) => {
        $( handle_item($x, REP_CONST); )*
        outside_call();
    };
}
"#;
    let a = parse_bytes(Lang::Rust, code.as_bytes());
    assert_eq!(a.status, FileStatus::Ok);
    assert!(has_any_ref(&a, "handle_item"), "{:?}", a.refs);
    assert!(has_any_ref(&a, "REP_CONST"), "{:?}", a.refs);
    assert!(has_any_ref(&a, "outside_call"), "{:?}", a.refs);
    assert!(!has_any_ref(&a, "expr"), "{:?}", a.refs);
}

#[test]
fn python_fstring_dynamic_format_specifier_extracts_refs() {
    let code = r#"
def fmt(val):
    return f"{val:>{WIDTH}.{PREC}f} {debug_fn(val)=}"
"#;
    let a = parse_bytes(Lang::Python, code.as_bytes());
    assert_eq!(a.status, FileStatus::Ok);
    assert!(has_ref(&a, "WIDTH", RefKind::Value), "{:?}", a.refs);
    assert!(has_ref(&a, "PREC", RefKind::Value), "{:?}", a.refs);
    assert!(has_ref(&a, "debug_fn", RefKind::Call), "{:?}", a.refs);
    assert!(!has_any_ref(&a, "val"), "{:?}", a.refs);
}

#[test]
fn typescript_class_fields_decorators_readonly_arrow_and_computed_destructuring() {
    let code = r#"
export const { [COMP_KEY]: destVal = defaultFn() } = srcObj;
export const doubleVal = (n: number): number => n * 2;
export const objLit = { [OBJ_KEY]: objVal };

export class Service {
    @Inject(TokenArg)
    readonly logger: Logger;

    [SYM_KEY] = makeVal();
    items: readonly string[] = [];
    label: string = "a readonly mode";
    readonly readonly: number = 1;
    onClick = (ev: ClickEvent): void => handleClick(ev, utils);
}
"#;
    let a = parse_bytes(Lang::TypeScript, code.as_bytes());
    assert_eq!(a.status, FileStatus::Ok);

    let find_def = |name: &str| {
        a.defs
            .iter()
            .find(|d| d.name == name)
            .unwrap_or_else(|| panic!("missing def {name}: {:?}", a.defs))
    };

    // #51: computed property name in destructuring & object literal
    assert_eq!(find_def("destVal").kind, DefKind::Const);
    assert!(has_ref(&a, "COMP_KEY", RefKind::Value), "{:?}", a.refs);
    assert!(has_ref(&a, "defaultFn", RefKind::Call), "{:?}", a.refs);
    assert!(has_ref(&a, "OBJ_KEY", RefKind::Value), "{:?}", a.refs);
    assert!(has_ref(&a, "objVal", RefKind::Value), "{:?}", a.refs);

    // #32(a): decorator refs, decorator signature skip, computed class field key
    assert!(has_ref(&a, "Inject", RefKind::Call), "{:?}", a.refs);
    assert!(has_ref(&a, "TokenArg", RefKind::Value), "{:?}", a.refs);
    assert!(has_ref(&a, "SYM_KEY", RefKind::Value), "{:?}", a.refs);
    assert!(has_ref(&a, "makeVal", RefKind::Call), "{:?}", a.refs);
    let logger = find_def("logger");
    assert_eq!(logger.kind, DefKind::Const);
    assert_eq!(logger.signature, "readonly logger: Logger");

    // #32(b): AST-based readonly detection
    assert_eq!(find_def("items").kind, DefKind::Var);
    assert_eq!(find_def("label").kind, DefKind::Var);
    assert_eq!(find_def("readonly").kind, DefKind::Const);

    // #32(c): expression-body arrow signatures exclude body
    assert_eq!(
        find_def("onClick").signature,
        "onClick = (ev: ClickEvent): void =>"
    );
    assert_eq!(
        find_def("doubleVal").signature,
        "export const doubleVal = (n: number): number =>"
    );
}

#[test]
fn refs_distinguish_method_free_assoc_and_qualifiers() {
    use crate::model::RefForm;

    let rs = r#"
use std::fs::File;
use crate::slots::{try_lock};

fn demo(f: &File) {
    let _ = f.try_lock();
    let _ = try_lock();
    let _ = crate::slots::try_lock();
    let _ = std::fs::File::try_lock(f);
    let _ = Foo::<i32>::bar();
}
"#;
    let a = parse_bytes(Lang::Rust, rs.as_bytes());
    let find_ref = |name: &str, kind: RefKind, form: Option<RefForm>, qual: Option<&str>| {
        a.refs.iter().any(|r| {
            r.name == name && r.kind == kind && r.form == form && r.qualifier.as_deref() == qual
        })
    };
    assert!(
        find_ref("try_lock", RefKind::Call, Some(RefForm::Method), None),
        "{:?}",
        a.refs
    );
    assert!(
        find_ref("try_lock", RefKind::Call, Some(RefForm::Free), None),
        "{:?}",
        a.refs
    );
    assert!(
        find_ref(
            "try_lock",
            RefKind::Call,
            Some(RefForm::Free),
            Some("crate::slots")
        ),
        "{:?}",
        a.refs
    );
    assert!(
        find_ref(
            "try_lock",
            RefKind::Call,
            Some(RefForm::Assoc),
            Some("std::fs::File")
        ),
        "{:?}",
        a.refs
    );
    assert!(
        find_ref("bar", RefKind::Call, Some(RefForm::Assoc), Some("Foo")),
        "{:?}",
        a.refs
    );
    assert!(
        find_ref("try_lock", RefKind::Import, None, Some("crate::slots")),
        "{:?}",
        a.refs
    );
    assert!(
        find_ref("File", RefKind::Import, None, Some("std::fs")),
        "{:?}",
        a.refs
    );

    let py = "class A:\n    def m(self):\n        self.run()\n        mod.run()\n        run()\n";
    let ap = parse_bytes(Lang::Python, py.as_bytes());
    assert!(ap.refs.iter().any(|r| {
        r.name == "run" && r.form == Some(RefForm::Method) && r.qualifier.as_deref() == Some("self")
    }));
    assert!(ap.refs.iter().any(|r| {
        r.name == "run" && r.form == Some(RefForm::Member) && r.qualifier.as_deref() == Some("mod")
    }));
    assert!(
        ap.refs
            .iter()
            .any(|r| r.name == "run" && r.form == Some(RefForm::Free) && r.qualifier.is_none())
    );

    let ts = "class C { m() { this.run(); other.run(); run(); } }\n";
    let at = parse_bytes(Lang::TypeScript, ts.as_bytes());
    assert!(
        at.refs
            .iter()
            .any(|r| r.name == "run" && r.form == Some(RefForm::Method))
    );
    assert!(
        at.refs
            .iter()
            .any(|r| r.name == "run" && r.form == Some(RefForm::Member))
    );
    assert!(
        at.refs
            .iter()
            .any(|r| r.name == "run" && r.form == Some(RefForm::Free))
    );
}
