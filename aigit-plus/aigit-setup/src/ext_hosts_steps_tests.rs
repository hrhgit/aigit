use super::*;
use crate::ext_hosts::HostItem;

#[test]
fn failure_hints_respect_scope_and_skip_impossible_host_command() {
    let valid = HostResult::failed("sixth", "missing binary");
    for (op, scope, rm, expect) in [
        (
            Op::Install,
            Scope::Project,
            false,
            "aigit setup --host sixth",
        ),
        (
            Op::Remove,
            Scope::Project,
            true,
            "aigit setup --remove --host sixth",
        ),
        (
            Op::Install,
            Scope::Global,
            false,
            "aigit setup --global --host sixth",
        ),
        (
            Op::Remove,
            Scope::Global,
            true,
            "aigit setup --remove --global --host sixth",
        ),
    ] {
        let hint = failure_hint(&[&valid], op, scope, rm);
        assert!(hint.contains(expect), "{hint}");
    }
    let (bad, empty, builtin) = (
        HostResult::failed("Demo", "invalid"),
        HostResult::failed("", "empty"),
        HostResult::failed("claude", "builtin"),
    );
    for (hosts, op, scope, rm, expect) in [
        (vec![&bad], Op::Plan, Scope::Project, false, "aigit setup"),
        (
            vec![&empty],
            Op::Install,
            Scope::Project,
            false,
            "aigit setup",
        ),
        (
            vec![&builtin],
            Op::RemovePlan,
            Scope::Project,
            true,
            "aigit setup --remove",
        ),
        (
            vec![&bad, &builtin],
            Op::Install,
            Scope::Global,
            false,
            "aigit setup --global",
        ),
        (
            vec![&valid, &bad],
            Op::Install,
            Scope::Project,
            false,
            "aigit setup",
        ),
        (
            vec![&valid, &builtin],
            Op::Remove,
            Scope::Global,
            true,
            "aigit setup --remove --global",
        ),
    ] {
        let hint = failure_hint(&hosts, op, scope, rm);
        assert!(!hint.contains("--host") && hint.contains(expect), "{hint}");
    }
}

#[test]
fn check_hints_respect_scope_and_skip_impossible_host_command() {
    assert_eq!(
        check_hint_for_id("sixth", Scope::Project, false),
        "按说明修好后运行 aigit setup --host sixth"
    );
    assert_eq!(
        check_hint_for_id("sixth", Scope::Project, true),
        "运行 aigit setup --host sixth 补齐"
    );
    assert_eq!(
        check_hint_for_id("sixth", Scope::Global, true),
        "运行 aigit setup --global --host sixth 补齐"
    );
    for id in ["Demo", "", "-bad", "a b", "claude", "codex", "agy", "dsh"] {
        for missing_only in [false, true] {
            let hint = check_hint_for_id(id, Scope::Project, missing_only);
            assert!(
                !hint.contains("--host") && hint.contains("aigit setup"),
                "{id:?}: {hint}"
            );
        }
    }
    assert!(
        check_hint_for_id("claude", Scope::Project, false).contains("aigit-agent.host.claude.path")
    );
}

#[test]
fn step_affects_uses_declared_paths_and_honest_global_fallback() {
    let item = |changed: bool| HostItem {
        dir: "/w".into(),
        installed: !changed,
        changed,
        message: String::new(),
    };
    let ok_host = |id: &str, changed: bool, affects: &[&str]| HostResult {
        id: id.into(),
        ok: true,
        message: String::new(),
        items: vec![item(changed)],
        scopes: Some(vec!["global".into()]),
        affects: affects.iter().map(|s| s.to_string()).collect(),
    };
    let multi = Batch {
        hosts: vec![ok_host("g1", true, &["/cfg/g1"]), ok_host("old", true, &[])],
    };
    assert_eq!(
        step_affects(&multi, Scope::Global),
        vec!["g1：/cfg/g1", "old：用户全局配置（未声明具体路径）"]
    );
    let only_old_changed = Batch {
        hosts: vec![
            ok_host("g1", false, &["/cfg/g1"]),
            ok_host("old", true, &[]),
        ],
    };
    assert_eq!(
        step_affects(&only_old_changed, Scope::Global),
        vec!["old：用户全局配置（未声明具体路径）"]
    );
    let proj_old = Batch {
        hosts: vec![ok_host("p", true, &[])],
    };
    assert!(step_affects(&proj_old, Scope::Project).is_empty());
}
