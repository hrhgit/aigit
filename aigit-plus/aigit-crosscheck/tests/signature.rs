//! 签名版交叉检查和先扩后收的发现（`docs/plus/graph.md` 要测的第 4 条）：一个改动改了签名，另一个
//! 在途改动按旧签名新写了调用，两边各收到话、挂在对的文件上；改签名的一方先落地、后落地各一遍。

use crate::common::Lab;
use aigit_plugin_kit::aigit::MERGE_MAIN;
use std::path::{Path, PathBuf};

const OLD_SIG: &str = "pub fn keep_me()";
const NEW_SIG: &str = "pub fn keep_me(times: u32)";

/// a 给 `keep_me` 加了参数（连同主干上已有的调用一起改）；b 在新文件里按旧签名新写了调用。
fn setup(lab: &Lab) -> (String, String, PathBuf, PathBuf) {
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(
        &a,
        "src/lib.rs",
        "pub fn old_helper() {}\npub fn keep_me(times: u32) {\n    let _ = times;\n}\n",
    );
    lab.write(&a, "src/main.rs", "fn main() {\n    keep_me(1);\n}\n");
    let ca = lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    keep_me();\n}\n");
    let cb = lab.publish(&b);
    (ca, cb, a, b)
}

fn sig_hits(lab: &Lab) -> Vec<serde_json::Value> {
    lab.active()
        .into_iter()
        .filter(|h| h["kind"] == "signature")
        .collect()
}

/// 对目录 `dir` 说过的全部记录（mock agent 日志里的每一条，可能跨多行）。
fn told_entries(lab: &Lab, dir: &Path) -> Vec<String> {
    // macOS exposes temporary paths through both `/var` and `/private/var`.
    // The child process reports the canonical spelling in `$PWD`.
    let dir = dir.canonicalize().unwrap();
    let cwd = format!("cwd={} ", dir.display());
    let log = format!("\n{}", lab.agent_log());
    log.split("\ncwd=")
        .map(|e| format!("cwd={e}"))
        .filter(|e| e.starts_with(&cwd))
        .collect()
}

/// 对目录 `dir` 说的最后一句话（mock agent 日志里的最后一条）。
fn last_told(lab: &Lab, dir: &Path) -> String {
    told_entries(lab, dir)
        .into_iter()
        .last()
        .unwrap_or_default()
}

/// 对目录 `dir` 最后一次带 `--text` 的提醒（排除 `--clear`）。
fn last_told_text(lab: &Lab, dir: &Path) -> String {
    told_entries(lab, dir)
        .into_iter()
        .rfind(|e| e.contains("args=say"))
        .unwrap_or_default()
}

#[test]
fn both_in_flight_user_gets_note_changer_gets_warning() {
    let lab = Lab::new("sig-open");
    lab.install_mock_agent();
    let (ca, cb, a, b) = setup(&lab);
    lab.check();
    let hits = sig_hits(&lab);
    assert_eq!(hits.len(), 1, "{}", lab.status());
    let h = &hits[0];
    assert_eq!(h["key"], "keep_me");
    assert_eq!(h["change"], cb.as_str());
    assert_eq!(h["other"], ca.as_str());
    assert_eq!(h["other_landed"], false);
    assert_eq!(h["deletes"], false);
    assert_eq!(h["at"]["file"], "src/extra.rs");
    assert_eq!(h["at"]["line"], 2);
    assert_eq!(h["other_at"]["file"], "src/lib.rs");
    assert_eq!(h["old_signature"], OLD_SIG);
    assert_eq!(h["new_signature"], NEW_SIG);
    // 名字还在，不算“整个删掉”。
    assert!(
        lab.active().iter().all(|h| h["kind"] != "name"),
        "{}",
        lab.status()
    );

    // 用旧签名的一方：附注，挂在用的文件上。
    let told_b = last_told(&lab, &b);
    assert!(
        crate::common::notice(
            &told_b,
            None,
            "aigit-crosscheck:note:src/extra.rs",
            "read",
            "src/extra.rs"
        ),
        "{told_b}"
    );
    assert!(told_b.contains("src/extra.rs:2"), "{told_b}");
    // 改签名的一方：警告，指明按旧签名在用的并行目录名、改动短号与位置，先把旧的留着；挂在改签名的文件上。
    let told_a = last_told(&lab, &a);
    assert!(
        crate::common::notice(
            &told_a,
            None,
            "aigit-crosscheck:note:src/lib.rs",
            "read",
            "src/lib.rs"
        ),
        "{told_a}"
    );
    assert!(told_a.contains("还有 1 个并行工作目录"), "{told_a}");
    assert!(
        told_a.contains(&format!("目录 b（{}）", &cb[..8])),
        "应写明对方目录名与改动短号：{told_a}"
    );
    assert!(!told_a.contains("改动"), "话术不应出现内部术语：{told_a}");
    assert!(told_a.contains("先把旧的留着"), "{told_a}");

    // a 照做：新签名换个名字、旧的留着。签名没变了，两边的话都撤掉。
    lab.write(
        &a,
        "src/lib.rs",
        "pub fn old_helper() {}\npub fn keep_me() {}\npub fn keep_me_times(times: u32) {\n    let _ = times;\n}\n",
    );
    lab.write(&a, "src/main.rs", "fn main() {\n    keep_me_times(1);\n}\n");
    lab.publish(&a);
    lab.check();
    assert!(sig_hits(&lab).is_empty(), "{}", lab.status());
    assert!(
        last_told(&lab, &a).contains("args=recall"),
        "{}",
        lab.agent_log()
    );
    assert!(
        last_told(&lab, &b).contains("args=recall"),
        "{}",
        lab.agent_log()
    );
}

#[test]
fn changer_lands_first_user_gets_todo() {
    let lab = Lab::new("sig-changer-first");
    lab.install_mock_agent();
    let (ca, cb, a, b) = setup(&lab);
    lab.check();
    lab.land(&a);
    lab.check();
    let hits = sig_hits(&lab);
    assert_eq!(hits.len(), 1, "{}", lab.status());
    let h = &hits[0];
    assert_eq!(h["change"], cb.as_str());
    assert_eq!(h["other"], ca.as_str(), "同一条记录，另一方认得出是 a：{h}");
    assert_eq!(h["other_landed"], true);
    let told_b = last_told_text(&lab, &b);
    assert!(
        crate::common::notice(
            &told_b,
            None,
            "aigit-crosscheck:todo:src/extra.rs",
            "act",
            "src/extra.rs"
        ),
        "{told_b}"
    );
    assert!(told_b.contains(MERGE_MAIN), "{told_b}");
    assert!(
        crate::common::notice(
            &last_told(&lab, &b),
            None,
            "aigit-crosscheck:note:src/extra.rs",
            "recall",
            ""
        ),
        "升级成 todo 后应撤掉旧 note 键：{}",
        lab.agent_log()
    );

    // b 跟上主干、按新签名改了：不再命中。
    lab.aigit(&b, &["sync"]);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    keep_me(2);\n}\n");
    lab.publish(&b);
    lab.check();
    assert!(sig_hits(&lab).is_empty(), "{}", lab.status());
}

#[test]
fn user_lands_first_changer_gets_todo() {
    let lab = Lab::new("sig-user-first");
    lab.install_mock_agent();
    let (ca, cb, a, b) = setup(&lab);
    lab.check();
    lab.land(&b);
    lab.check();
    let hits = sig_hits(&lab);
    assert_eq!(hits.len(), 1, "{}", lab.status());
    let h = &hits[0];
    assert_eq!(h["change"], ca.as_str(), "改为记在改签名的一方：{h}");
    assert_eq!(h["other"], cb.as_str());
    assert_eq!(h["deletes"], true);
    assert_eq!(h["other_landed"], true);
    assert_eq!(h["at"]["file"], "src/lib.rs");
    assert_eq!(h["other_at"]["file"], "src/extra.rs");
    assert_eq!(h["other_at"]["line"], 2);
    let told_a = last_told_text(&lab, &a);
    assert!(
        crate::common::notice(
            &told_a,
            None,
            "aigit-crosscheck:todo:src/lib.rs",
            "act",
            "src/lib.rs"
        ),
        "{told_a}"
    );
    assert!(told_a.contains("src/extra.rs:2"), "{told_a}");
    assert!(told_a.contains(MERGE_MAIN), "{told_a}");
    assert!(
        crate::common::notice(
            &last_told(&lab, &a),
            None,
            "aigit-crosscheck:note:src/lib.rs",
            "recall",
            ""
        ),
        "升级成 todo 后应撤掉旧 note 键：{}",
        lab.agent_log()
    );

    // a 跟上主干，把主干上新写的调用一起改掉：不再命中。
    lab.aigit(&a, &["sync"]);
    lab.write(&a, "src/extra.rs", "fn extra() {\n    keep_me(3);\n}\n");
    lab.publish(&a);
    lab.check();
    assert!(sig_hits(&lab).is_empty(), "{}", lab.status());
}

#[test]
fn ambiguous_names_are_not_reported() {
    let lab = Lab::new("sig-ambiguous");
    let (_, _, _, b) = setup(&lab);
    // b 自己又定义了一个同名的：分不出调用的是哪个，不报。
    lab.write(&b, "src/other.rs", "pub fn keep_me() {}\n");
    lab.publish(&b);
    lab.check();
    assert!(sig_hits(&lab).is_empty(), "{}", lab.status());
}

fn seed_uprole_mut_repo(lab: &Lab) {
    let r = lab.repo();
    lab.write(
        &r,
        "src/machine.rs",
        "pub struct Machine;\npub struct Value;\nimpl Machine {\n    fn send_hello(&self, req: Value, record_alarms: bool) -> Value {\n        let _ = record_alarms;\n        req\n    }\n    pub fn ping(&self) -> Value { self.send_hello(Value, true) }\n}\n",
    );
    lab.write(&r, "py/calc.py", "def calc(x: int) -> int:\n    return x\n");
    lab.write(
        &r,
        "web/fmt.ts",
        "export function fmt(v: string): string { return v; }\n",
    );
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "uprole seed"]);
    lab.aigit(&r, &["status"]);
}

/// 复现 uprole 真实情形：`fn send_hello(&self, req: Value, ...)` 改成多行 `mut req: Value`，
/// 另一边新写 `self.send_hello(...)` 调用（无论在途还是先落地），都不应误报签名变化。
#[test]
fn uprole_mut_param_and_non_visible_bindings_do_not_report_signature_change() {
    let lab = Lab::new("sig-uprole-mut");
    seed_uprole_mut_repo(&lab);

    let uprole = lab.connect("uprole");
    let upreq = lab.connect("upreq");

    // uprole 给 Rust 参数加 `mut` 并折行，给 TS 参数改名，给 Python 参数改名（Python 参数名算签名）。
    lab.write(
        &uprole,
        "src/machine.rs",
        "pub struct Machine;\npub struct Value;\nimpl Machine {\n    fn send_hello(\n        &self,\n        mut req: Value,\n        _record_alarms: bool,\n    ) -> Value {\n        let _ = &mut req;\n        req\n    }\n    pub fn ping(&self) -> Value { self.send_hello(Value, true) }\n}\n",
    );
    lab.write(
        &uprole,
        "web/fmt.ts",
        "export function fmt(label: string): string { return label; }\n",
    );
    lab.write(
        &uprole,
        "py/calc.py",
        "def calc(val: int) -> int:\n    return val\n",
    );
    let c_uprole = lab.publish(&uprole);

    // upreq 新写对 send_hello、fmt、calc 的调用。
    lab.write(
        &upreq,
        "src/machine.rs",
        "pub struct Machine;\npub struct Value;\nimpl Machine {\n    fn send_hello(&self, req: Value, record_alarms: bool) -> Value {\n        let _ = record_alarms;\n        req\n    }\n    pub fn ping(&self) -> Value { self.send_hello(Value, true) }\n    pub fn handshake_for_cancel(&self) -> Value { self.send_hello(Value, false) }\n}\n",
    );
    lab.write(
        &upreq,
        "web/caller.ts",
        "import { fmt } from './fmt';\nexport const out = fmt('ok');\n",
    );
    lab.write(
        &upreq,
        "py/caller.py",
        "from calc import calc\nres = calc(x=1)\n",
    );
    let c_upreq = lab.publish(&upreq);

    // 1. 两方都在途：只应命中 Python 的 `calc`（参数名算签名），不命中 Rust `send_hello` 和 TS `fmt`。
    lab.check();
    let hits = sig_hits(&lab);
    assert_eq!(
        hits.len(),
        1,
        "只应命中 Python 参数改名 calc，不应命中 Rust mut/TS 改名：{hits:?}"
    );
    assert_eq!(hits[0]["key"], "calc");
    assert_eq!(hits[0]["change"], c_upreq.as_str());
    assert_eq!(hits[0]["other"], c_uprole.as_str());

    // 2. upreq 先落地（main_user_hits 方向，复现 uprole 真实命中 #69）：仍只命中 Python `calc`，不命中 `send_hello`。
    lab.land(&upreq);
    lab.check();
    let hits2 = sig_hits(&lab);
    assert_eq!(
        hits2.len(),
        1,
        "upreq 落地后仍只应命中 calc，不应误报 send_hello：{hits2:?}"
    );
    assert_eq!(hits2[0]["key"], "calc");
    assert_eq!(hits2[0]["change"], c_uprole.as_str());
    assert_eq!(hits2[0]["deletes"], true);
}

fn seed_private_fn_repo(lab: &Lab) {
    let r = lab.repo();
    lab.write(
        &r,
        "src/status.rs",
        "pub struct State;\nfn collect_merge_rules(st: &State, run: u32) -> u32 {\n    let _ = st;\n    run\n}\npub fn collect_client(st: &State) -> u32 {\n    let v = collect_merge_rules(st, 1);\n    v\n}\npub fn tail_note() -> &'static str {\n    \"ok\"\n}\n",
    );
    lab.write(&r, "src/other.rs", "pub fn other() -> u32 { 0 }\n");
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "private fn seed"]);
    lab.aigit(&r, &["status"]);
}

/// 核实规则二：一边改私有函数签名并更新原调用处，另一边（并行目录或主干）若未改动调用行
/// （只改别的文件或同文件不相关行，或停留在更早基线），不报签名命中；
/// 仅当对方新写或改过调用行（含同文件不挨着处新加调用、或改了原调用行）时才报。
#[test]
fn untouched_old_call_sites_are_ignored_while_new_or_edited_calls_still_hit() {
    let lab = Lab::new("sig-untouched-calls");
    seed_private_fn_repo(&lab);

    let uprole = lab.connect("uprole");
    let peer_other_file = lab.connect("peer-other");
    let peer_same_file = lab.connect("peer-same");
    let main_unrelated = lab.connect("main-unrelated");

    // uprole 改私有函数 `collect_merge_rules` 签名并同步更新原调用处。
    lab.write(
        &uprole,
        "src/status.rs",
        "pub struct State;\nfn collect_merge_rules(st: &State, live: Option<&str>) -> u32 {\n    let _ = (st, live);\n    0\n}\npub fn collect_client(st: &State) -> u32 {\n    let v = collect_merge_rules(st, None);\n    v\n}\npub fn tail_note() -> &'static str {\n    \"ok\"\n}\n",
    );
    let c_uprole = lab.publish(&uprole);

    // 两个并行目录都没动调用行：一个只改别的文件，一个只改同文件末尾无关函数。
    lab.write(
        &peer_other_file,
        "src/other.rs",
        "pub fn other() -> u32 { 1 }\n",
    );
    lab.publish(&peer_other_file);
    lab.write(
        &peer_same_file,
        "src/status.rs",
        "pub struct State;\nfn collect_merge_rules(st: &State, run: u32) -> u32 {\n    let _ = st;\n    run\n}\npub fn collect_client(st: &State) -> u32 {\n    let v = collect_merge_rules(st, 1);\n    v\n}\npub fn tail_note() -> &'static str {\n    \"edited-tail\"\n}\n",
    );
    lab.publish(&peer_same_file);

    // 另一改动只改同文件无关行并先落地主干：主干在基线后也没有新调用，不报。
    lab.write(
        &main_unrelated,
        "src/status.rs",
        "pub struct State;\nfn collect_merge_rules(st: &State, run: u32) -> u32 {\n    let _ = st;\n    run\n}\npub fn collect_client(st: &State) -> u32 {\n    let v = collect_merge_rules(st, 1);\n    v\n}\npub fn tail_note() -> &'static str {\n    \"main-tail\"\n}\n",
    );
    lab.publish(&main_unrelated);
    lab.land(&main_unrelated);

    lab.check();
    assert!(
        sig_hits(&lab).is_empty(),
        "未改动调用处的并行目录和主干不应报签名命中：{}",
        lab.status()
    );

    // 对照 1：并行目录在同文件不挨着处新写按旧签名的调用 -> 照报。
    let peer_new_call = lab.connect("peer-new-call");
    lab.write(
        &peer_new_call,
        "src/status.rs",
        "pub struct State;\nfn collect_merge_rules(st: &State, run: u32) -> u32 {\n    let _ = st;\n    run\n}\npub fn collect_client(st: &State) -> u32 {\n    let v = collect_merge_rules(st, 1);\n    v\n}\npub fn tail_note() -> &'static str {\n    let _ = collect_merge_rules(&State, 2);\n    \"ok\"\n}\n",
    );
    let c_new = lab.publish(&peer_new_call);

    // 对照 2：并行目录改了原调用行（复现 upreq `&st`→`st` 改到调用行） -> 照报。
    let peer_edit_call = lab.connect("peer-edit-call");
    lab.write(
        &peer_edit_call,
        "src/status.rs",
        "pub struct State;\nfn collect_merge_rules(st: &State, run: u32) -> u32 {\n    let _ = st;\n    run\n}\npub fn collect_client(st: &State) -> u32 {\n    let v = collect_merge_rules(st, 99);\n    v\n}\npub fn tail_note() -> &'static str {\n    \"ok\"\n}\n",
    );
    let c_edit = lab.publish(&peer_edit_call);

    lab.check();
    let hits = sig_hits(&lab);
    let mut got: Vec<&str> = hits.iter().map(|h| h["change"].as_str().unwrap()).collect();
    got.sort_unstable();
    let mut want = vec![c_new.as_str(), c_edit.as_str()];
    want.sort_unstable();
    assert_eq!(
        got, want,
        "只应命中新写或改过调用行的目录，排除未动调用处的目录：{hits:?}"
    );
    assert!(hits.iter().all(|h| h["other"] == c_uprole.as_str()));

    // uprole 落地后，仍停在旧基线且未动调用行的 peer_other_file / peer_same_file 依然不报。
    lab.aigit(&uprole, &["sync"]);
    lab.land(&uprole);
    lab.check();
    let after_hits = sig_hits(&lab);
    let after_land: Vec<&str> = after_hits
        .iter()
        .map(|h| h["change"].as_str().unwrap())
        .collect();
    assert_eq!(after_land.len(), 2, "{}", lab.status());
    assert!(after_land.contains(&c_new.as_str()) && after_land.contains(&c_edit.as_str()));
}
