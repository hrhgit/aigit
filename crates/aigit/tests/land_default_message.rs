//! Default landing message rules for `aigit land` when `-m` and `--title` are omitted.
mod common;

use common::{Lab, MAIN, landed};

fn main_subject(lab: &Lab) -> String {
    lab.git(&lab.repo(), &["log", "-1", "--format=%s", MAIN])
}

fn main_body(lab: &Lab) -> String {
    lab.git(&lab.repo(), &["log", "-1", "--format=%B", MAIN])
}

#[test]
fn land_defaults_to_own_commit_message_and_respects_overrides() {
    let lab = Lab::new("land-default-msg");
    let w1 = lab.connect("w1");

    // 1. Clean own commit with subject, body, and git comment lines -> uses full message stripped.
    lab.write(&w1, ".gitignore", "ignored.tmp\n");
    lab.write(&w1, "sum.txt", "1 + 2 = 3\n");
    lab.git(&w1, &["add", ".gitignore", "sum.txt"]);
    let raw_msg = "加上求和函数\n\n详细说明第一行\n# git 注释行\n\n详细说明第二行\n";
    lab.git(&w1, &["commit", "-q", "--cleanup=verbatim", "-m", raw_msg]);
    // Ignored untracked file must not prevent using the commit message.
    lab.write(&w1, "ignored.tmp", "scratch\n");

    let r = lab.ok(&w1, &["land"]);
    assert!(landed(&r), "{r}");
    lab.settle();
    let msg = main_body(&lab);
    assert_eq!(main_subject(&lab), "加上求和函数", "{msg:?}");
    assert!(msg.contains("详细说明第一行\n\n详细说明第二行"), "{msg:?}");
    assert!(!msg.contains("# git 注释行"), "{msg:?}");

    // 2. Uncommitted modification on top of own commit -> falls back to change title ("w1").
    lab.write(&w1, "a.txt", "committed\n");
    lab.git(&w1, &["add", "a.txt"]);
    lab.git(&w1, &["commit", "-qm", "不应作为标题的提交"]);
    lab.write(&w1, "a.txt", "dirty\n");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(main_subject(&lab), "w1");

    // 3. Untracked non-ignored file on top of own commit -> falls back to change title.
    lab.write(&w1, "b.txt", "committed\n");
    lab.git(&w1, &["add", "b.txt"]);
    lab.git(&w1, &["commit", "-qm", "有未跟踪文件时不用"]);
    lab.write(&w1, "untracked.txt", "extra\n");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(main_subject(&lab), "w1");

    // 4. Explicit `-m` overrides commit message.
    lab.write(&w1, "c.txt", "one\n");
    lab.git(&w1, &["add", "c.txt"]);
    lab.git(&w1, &["commit", "-qm", "提交里的标题"]);
    assert!(landed(&lab.ok(&w1, &["land", "-m", "显式说明"])));
    lab.settle();
    assert_eq!(main_subject(&lab), "显式说明");

    // 5. Explicit `--title` on `land` overrides commit message.
    lab.write(&w1, "d.txt", "one\n");
    lab.git(&w1, &["add", "d.txt"]);
    lab.git(&w1, &["commit", "-qm", "提交里的另一个标题"]);
    assert!(landed(&lab.ok(&w1, &["land", "--title", "指定改动标题"])));
    lab.settle();
    assert_eq!(main_subject(&lab), "指定改动标题");
}

#[test]
fn land_uses_head_when_multiple_commits_and_same_for_no_wait() {
    let lab = Lab::new("land-multi-and-nowait");
    let w1 = lab.connect("w1");

    // Multiple own commits after baseline: use newest (HEAD) message, not concatenated.
    lab.write(&w1, "m1.txt", "1\n");
    lab.git(&w1, &["add", "m1.txt"]);
    lab.git(&w1, &["commit", "-qm", "第一步\n\n第一步正文"]);
    lab.write(&w1, "m2.txt", "2\n");
    lab.git(&w1, &["add", "m2.txt"]);
    lab.git(&w1, &["commit", "-qm", "第二步\n\n第二步正文"]);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let msg = main_body(&lab);
    assert_eq!(main_subject(&lab), "第二步", "{msg:?}");
    assert!(msg.contains("第二步正文"), "{msg:?}");
    assert!(!msg.contains("第一步正文"), "{msg:?}");

    // `--no-wait` uses the same default commit message.
    lab.write(&w1, "nw.txt", "async\n");
    lab.git(&w1, &["add", "nw.txt"]);
    lab.git(&w1, &["commit", "-qm", "不等待路径的提交说明"]);
    let queued = lab.ok(&w1, &["land", "--no-wait"]);
    assert!(queued.get("entry").is_some(), "{queued}");
    lab.ok(&lab.repo(), &["queue", "run"]);
    lab.settle();
    assert_eq!(main_subject(&lab), "不等待路径的提交说明");
}

#[test]
fn land_skips_merge_commits_and_uses_prior_own_commit() {
    let lab = Lab::new("land-merge-commits");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // 1. After `aigit sync` creates an `Aigit-Catch-Up` merge at HEAD, `land`
    //    skips the merge commit and uses the prior own non-merge commit message.
    lab.write(&w1, "w1.txt", "from w1\n");
    lab.git(&w1, &["add", "w1.txt"]);
    lab.git(
        &w1,
        &[
            "commit",
            "-q",
            "--cleanup=verbatim",
            "-m",
            "w1 自己的提交\n\n# 应去掉的注释\n保留的正文\n",
        ],
    );
    lab.write(&w2, "w2.txt", "from w2\n");
    assert!(landed(&lab.ok(&w2, &["land", "-m", "w2 落地"])));
    lab.settle();

    lab.ok(&w1, &["sync"]);
    let head_subject = lab.git(&w1, &["log", "-1", "--format=%s"]);
    assert!(
        head_subject.starts_with("aigit: 并入主干"),
        "{head_subject}"
    );
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let catch_up_body = main_body(&lab);
    assert_eq!(
        main_subject(&lab),
        "w1 自己的提交",
        "must skip catch-up merge and use prior own commit: {catch_up_body:?}"
    );
    assert!(catch_up_body.contains("保留的正文"), "{catch_up_body:?}");
    assert!(
        !catch_up_body.contains("# 应去掉的注释"),
        "{catch_up_body:?}"
    );

    // 2. After a user-committed conflict-resolution merge commit at HEAD, `land`
    //    likewise skips the 2-parent merge commit and uses the prior own commit.
    lab.set_line(&w1, "f.txt", 1, "from-w1");
    lab.git(&w1, &["add", "f.txt"]);
    lab.git(
        &w1,
        &[
            "commit",
            "-q",
            "--cleanup=verbatim",
            "-m",
            "w1 改第一行\n\n第一行正文\n# 注释行\n",
        ],
    );

    lab.set_line(&w2, "f.txt", 1, "from-w2");
    assert!(landed(&lab.ok(&w2, &["land", "-m", "w2 改第一行"])));
    lab.settle();

    let (code, _) = lab.git_code(&w1, &["merge", "--no-commit", "main"]);
    assert_ne!(code, 0, "expected merge conflict on f.txt");
    lab.set_line(&w1, "f.txt", 1, "resolved-both");
    lab.git(&w1, &["add", "f.txt"]);
    let merge_msg = "解完冲突合并主干\n\n# Conflicts:\n#\tf.txt\n";
    lab.git(
        &w1,
        &["commit", "-q", "--cleanup=verbatim", "-m", merge_msg],
    );
    assert_eq!(
        lab.git(&w1, &["rev-list", "--parents", "-n", "1", "HEAD"])
            .split_whitespace()
            .count(),
        3,
        "HEAD must be a 2-parent merge commit"
    );

    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let body = main_body(&lab);
    assert_eq!(
        main_subject(&lab),
        "w1 改第一行",
        "must skip user merge commit and use prior own commit: {body:?}"
    );
    assert!(
        body.starts_with("w1 改第一行\n\n第一行正文\n"),
        "expected prior own commit message before trailers/summary: {body:?}"
    );
    assert!(!body.contains("# 注释行"), "{body:?}");

    // 3. When HEAD is a merge commit with NO prior own non-merge commit outside
    //    baseline/main, `land` falls back to the change title ("w1").
    lab.no_follow();
    lab.write(&w2, "w2-extra.txt", "from w2 extra\n");
    assert!(landed(&lab.ok(&w2, &["land", "-m", "w2 额外提交"])));
    lab.settle();
    let (code, out) = lab.git_code(&w1, &["merge", "--no-ff", "--no-commit", MAIN]);
    assert_eq!(code, 0, "expected clean --no-ff merge: {out}");
    lab.write(&w1, "merge-only.txt", "only in merge commit\n");
    lab.git(&w1, &["add", "merge-only.txt"]);
    lab.git(&w1, &["commit", "-qm", "仅合并提交里的修改"]);
    assert_eq!(
        lab.git(&w1, &["rev-list", "--parents", "-n", "1", "HEAD"])
            .split_whitespace()
            .count(),
        3,
        "HEAD must be a 2-parent merge commit"
    );
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(
        main_subject(&lab),
        "w1",
        "merge commit with no prior own non-merge commit must fall back to change title"
    );
}

#[test]
fn land_help_mentions_commit_message_default() {
    let lab = Lab::empty("land-help");
    let out = lab.text(&lab.root, &["land", "--help"]);
    assert!(
        out.contains("提交") && out.contains("--title"),
        "expected default message rule in `aigit land --help`:\n{out}"
    );
}
