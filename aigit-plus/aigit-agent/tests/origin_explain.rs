//! What a landed commit was for, asked of registered plugins and said once.
use crate::common::{Scene, Sub, wait_caught_up, write_exec};

/// Answers for commits titled `<work> <point>`; anything else is unknown.
const KNOWS: &str = r#"
sep=
printf '{"ok":true,"protocol":1,"commits":{'
for commit in $(printf '%s' "$input" | grep -oE '"[0-9a-f]{40}"' | tr -d '"'); do
  title=$(git log -1 --format=%s "$commit")
  case "$title" in job-*) ;; *) continue ;; esac
  printf '%s"%s":{"name":"%s","text":"why it changed","points":["%s"]}' \
    "$sep" "$commit" "${title%% *}" "${title#* }"
  sep=,
done
printf '}}\n'
"#;

fn plugin(scene: &Scene, name: &str, body: &str) {
    let program = scene.root.join(format!("aigit-{name}"));
    write_exec(
        &program,
        &format!(
            "#!/bin/sh\nset -eu\ntest \"$1 $2\" = 'agent-origin --json'\ninput=$(cat)\necho \"$input\" >> '{}'\n{body}\n",
            scene.root.join(format!("{name}.log")).display()
        ),
    );
    scene.config(&format!("aigit.{name}.program"), program.to_str().unwrap());
    scene.config(&format!("aigit-agent.origin.{name}"), "v1");
}

fn land(scene: &Scene, file: &str, title: &str) {
    scene.write("a", file, title);
    scene.aigit(&scene.dir("a"), &["land", "-m", title]);
    wait_caught_up(scene, "b", file, title);
}

fn asked(scene: &Scene, name: &str) -> usize {
    std::fs::read_to_string(scene.root.join(format!("{name}.log")))
        .map_or(0, |log| log.lines().count())
}

#[test]
fn work_is_introduced_once_per_reader_and_later_commits_add_new_points() {
    let scene = Scene::new("origin-work", &["a", "b"]);
    plugin(&scene, "probe", KNOWS);
    scene.session_start("b", "reader");
    land(&scene, "one.txt", "job-1 first-rule");
    land(&scene, "two.txt", "job-1 first-rule");
    land(&scene, "three.txt", "job-1 second-rule");
    land(&scene, "four.txt", "job-2 first-rule");
    land(&scene, "five.txt", "plain title");
    assert_eq!(asked(&scene, "probe"), 0, "没读到相关文件就不问");

    let read = |file| Scene::said(&scene.read_file("b", "reader", file));
    let first = read("one.txt");
    assert!(
        first.contains("one.txt")
            && first.contains("不是要求）job-1：why it changed；first-rule")
            && !first.contains("提交标题"),
        "{first}"
    );
    assert_eq!(asked(&scene, "probe"), 1);
    assert!(read("one.txt").is_empty());
    assert_eq!(asked(&scene, "probe"), 1, "没有新来源就不再问");

    let again = read("two.txt");
    assert!(
        again.contains("two.txt")
            && again.contains("job-1（前面介绍过）")
            && !again.contains("why it changed")
            && !again.contains("first-rule"),
        "{again}"
    );
    let point = read("three.txt");
    assert!(
        point.contains("job-1（前面介绍过）；second-rule"),
        "{point}"
    );
    let other = read("four.txt");
    assert!(
        other.contains("job-2：why it changed；first-rule"),
        "{other}"
    );
    let plain = read("five.txt");
    assert!(plain.contains("提交标题“plain title”"), "{plain}");

    // 子 agent 和下一个会话都没听过，各自从头介绍。
    let child = Sub {
        id: "child",
        parent: None,
    };
    let note = Scene::said(&scene.sub_read("b", "reader", child, "two.txt"));
    assert!(note.contains("job-1：why it changed"), "{note}");
    scene.session_start("b", "next");
    land(&scene, "six.txt", "job-1 first-rule");
    let note = Scene::said(&scene.read_file("b", "next", "six.txt"));
    assert!(note.contains("job-1：why it changed；first-rule"), "{note}");
}

#[test]
fn one_reply_with_several_commits_introduces_the_work_once() {
    let scene = Scene::new("origin-work-batch", &["a", "b"]);
    plugin(&scene, "probe", KNOWS);
    scene.session_start("b", "reader");
    land(&scene, "docs/one.txt", "job-1 first-rule");
    land(&scene, "docs/two.txt", "job-1 second-rule");
    let note = Scene::said(&scene.bash("b", "reader", "ls docs"));
    assert!(
        note.contains("one.txt") && note.contains("two.txt"),
        "{note}"
    );
    assert_eq!(note.matches("why it changed").count(), 1, "{note}");
    assert_eq!(note.matches("前面介绍过").count(), 1, "{note}");
    assert_eq!(asked(&scene, "probe"), 1, "一次回复只问一次");
}

#[test]
fn failing_plugins_leave_the_commit_title() {
    let scene = Scene::new("origin-work-failure", &["a", "b"]);
    plugin(&scene, "slow", "while :; do :; done");
    plugin(&scene, "error", "exit 7");
    plugin(
        &scene,
        "wrong",
        r#"echo '{"ok":true,"protocol":2,"commits":{}}'"#,
    );
    scene.session_start("b", "reader");
    land(&scene, "one.txt", "job-1 first-rule");
    let note = Scene::said(&scene.read_file("b", "reader", "one.txt"));
    assert!(note.contains("提交标题“job-1 first-rule”"), "{note}");
    for name in ["slow", "error", "wrong"] {
        assert_eq!(asked(&scene, name), 1, "{name}");
    }
}
