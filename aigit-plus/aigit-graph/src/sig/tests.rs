//! `sig` 单元测试：验证 Rust / Python / TypeScript 三种语言的调用方可见签名规范化。

use super::*;

#[test]
fn rust_ignores_param_names_mut_patterns_and_wrapping() {
    let cases = [
        (
            "fn send_hello(&self, link: &mut dyn Link, req: Value, record_alarms: bool) -> Result<Value>",
            "fn send_hello( &self, link: &mut dyn Link, mut req: Value, record_alarms: bool, ) -> Result<Value>",
        ),
        (
            "pub fn actor_role(&self, event: &HookEvent, at: u64) -> ActorRole",
            "pub fn actor_role(&self, event: &HookEvent, _at: u64) -> ActorRole",
        ),
        (
            "pub fn consume(self, p: Point, pair: (i32, i32)) -> ()",
            "pub fn consume(mut self, Point { x, y }: Point, (a, b): (i32, i32))",
        ),
        (
            "pub fn boxed(self: Box<Self>, ref s: String)",
            "pub fn boxed(mut self: Box<Self>, s: String)",
        ),
        (
            "pub fn generic<T: Clone,>(x: Option<T,>) where T: Send,",
            "pub fn generic<T: Clone>(y: Option<T>) where T: Send",
        ),
    ];
    for (a, b) in cases {
        assert!(
            same_caller_signature(Lang::Rust, DefKind::Fn, a, b),
            "expected same:\n  a={}\n  b={}",
            caller_signature(Lang::Rust, DefKind::Fn, a),
            caller_signature(Lang::Rust, DefKind::Fn, b),
        );
    }
}

#[test]
fn rust_detects_all_caller_visible_changes() {
    let cases = [
        ("fn f(&self)", "fn f(&mut self)"),
        ("fn f(&self)", "fn f(self)"),
        ("fn f(&'a self)", "fn f(&self)"),
        ("fn f(a: i32)", "fn f(a: u32)"),
        ("fn f(a: i32)", "fn f(a: i32, b: bool)"),
        ("fn f(a: &Foo)", "fn f(a: &mut Foo)"),
        ("fn f() -> i32", "fn f() -> u32"),
        ("fn f()", "async fn f()"),
        ("fn f()", "unsafe fn f()"),
        ("fn f()", "const fn f()"),
        ("pub fn f()", "fn f()"),
        ("fn f<T: Clone>(x: T)", "fn f<T: Clone + Send>(x: T)"),
        (
            "fn f<T>(x: T) where T: Clone",
            "fn f<T>(x: T) where T: Copy",
        ),
    ];
    for (a, b) in cases {
        assert!(
            !same_caller_signature(Lang::Rust, DefKind::Fn, a, b),
            "expected different:\n  a={}\n  b={}",
            caller_signature(Lang::Rust, DefKind::Fn, a),
            caller_signature(Lang::Rust, DefKind::Fn, b),
        );
    }
}

#[test]
fn python_keeps_param_names_except_positional_only_and_splats() {
    assert!(!same_caller_signature(
        Lang::Python,
        DefKind::Fn,
        "def calc(x: int) -> int:",
        "def calc(y: int) -> int:",
    ));
    assert!(!same_caller_signature(
        Lang::Python,
        DefKind::Fn,
        "def calc(x: int = 1):",
        "def calc(x: int):",
    ));
    assert!(!same_caller_signature(
        Lang::Python,
        DefKind::Fn,
        "def calc(x: int):",
        "async def calc(x: int):",
    ));
    assert!(!same_caller_signature(
        Lang::Python,
        DefKind::Fn,
        "def calc(x: int, y: str):",
        "def calc(x: int, *, y: str):",
    ));

    // `/` 前仅位置参数名、`*args`/`**kwargs` 内部名、默认值字面量与多行折行不算变化。
    assert!(same_caller_signature(
        Lang::Python,
        DefKind::Fn,
        "def f(a: int, /, b: str = 'x', *args: int, **kwargs: str) -> bool:",
        "def f( renamed: int, /, b: str = 'y', *items: int, **opts: str, ) -> bool:",
    ));
}

#[test]
fn typescript_ignores_param_names_and_destructuring_but_keeps_types_and_modifiers() {
    let same = [
        (
            "export function fmt(a: string, opts: Opts): string",
            "export function fmt( label: string, { width }: Opts, ): string",
        ),
        (
            "export function opt(a?: number): void",
            "export function opt(count: number = 1): void",
        ),
        (
            "public async run(x: number): Promise<void>",
            "async run(val: number): Promise<void>",
        ),
        (
            "export const add = (a: number, b: number): number =>",
            "export const add = (x: number, y: number): number =>",
        ),
        (
            "export function apply(cb: (a: string) => void): void",
            "export function apply(handler: (msg: string) => void): void",
        ),
    ];
    for (a, b) in same {
        assert!(
            same_caller_signature(Lang::TypeScript, DefKind::Method, a, b),
            "expected same:\n  a={}\n  b={}",
            caller_signature(Lang::TypeScript, DefKind::Method, a),
            caller_signature(Lang::TypeScript, DefKind::Method, b),
        );
    }

    let diff = [
        (
            "export function f(a: string): void",
            "export function f(a: number): void",
        ),
        (
            "export function f(a?: number): void",
            "export function f(a: number): void",
        ),
        (
            "export function f(a: number): void",
            "export function f(...a: number[]): void",
        ),
        (
            "export function f(): void",
            "export async function f(): void",
        ),
        ("run(x: number): void", "static run(x: number): void"),
        ("run(x: number): void", "private run(x: number): void"),
        (
            "run(this: Foo, x: number): void",
            "run(this: Bar, x: number): void",
        ),
        (
            "constructor(public id: string)",
            "constructor(public key: string)",
        ),
    ];
    for (a, b) in diff {
        assert!(
            !same_caller_signature(Lang::TypeScript, DefKind::Method, a, b),
            "expected different:\n  a={}\n  b={}",
            caller_signature(Lang::TypeScript, DefKind::Method, a),
            caller_signature(Lang::TypeScript, DefKind::Method, b),
        );
    }
}
