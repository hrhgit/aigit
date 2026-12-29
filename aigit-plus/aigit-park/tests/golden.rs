//! Replay Park.golden. Inspect Git and the compiler log at every boundary,
//! including the interval after judging a commit but before sending it to Git.
use crate::common::{BAD, FIXED, Lab};
use crate::{cross_machine, races, scenarios};
use aigit_plugin_kit::fsutil::lock_exclusive;
use serde::Deserialize;
use serde_json::Value;
use std::fs;
use std::path::Path;

#[derive(Deserialize)]
struct Golden {
    local: Vec<Scenario>,
    receiver: Vec<Round>,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    steps: Vec<Observation>,
}

#[derive(Deserialize, Debug)]
struct Observation {
    op: String,
    height: usize,
    checked: Option<bool>,
    revised: Option<bool>,
    stops: Vec<usize>,
    restores: Vec<usize>,
}

#[derive(Deserialize, Debug)]
struct Round {
    hook: String,
    advance: bool,
    held: bool,
}

fn golden() -> Golden {
    serde_json::from_str(include_str!("../../../formal/park-golden.json")).unwrap()
}

fn check_history(lab: &Lab, origin: &str, expected: &Observation) {
    let range = format!("{origin}..refs/aigit/main");
    let history = lab.git(
        &lab.repo,
        &["rev-list", "--first-parent", "--reverse", &range],
    );
    let commits: Vec<_> = history.lines().collect();
    assert_eq!(commits.len(), expected.height, "{expected:?}");
    for (trailer, parents) in [
        ("Aigit-Park", &expected.stops),
        ("Aigit-Unpark", &expected.restores),
    ] {
        let matching = lab.git(
            &lab.repo,
            &[
                "rev-list",
                "--first-parent",
                &format!("--grep=^{trailer}:"),
                &range,
            ],
        );
        assert_eq!(matching.lines().count(), parents.len(), "{expected:?}");
        for (commit, &parent) in matching.lines().zip(parents) {
            assert_eq!(commit, commits[parent], "{expected:?}");
            let base = if parent == 0 {
                origin
            } else {
                commits[parent - 1]
            };
            assert_eq!(
                lab.git(&lab.repo, &["show", "-s", "--format=%P", commit]),
                base
            );
            assert!(lab.compiled(commit), "unchecked {commit} at {expected:?}");
        }
    }
    if !expected.restores.is_empty() {
        let repair = if expected.revised.unwrap() {
            revised()
        } else {
            FIXED.to_owned()
        };
        assert_eq!(lab.on_main("api.txt"), repair.trim_end(), "{expected:?}");
        assert_ne!(
            lab.git_try(
                &lab.repo,
                &["cat-file", "-e", "refs/aigit/main:unfinished.txt"]
            )
            .code,
            0
        );
    }
}

fn revised() -> String {
    FIXED.replace("value=fixed", "value=revised")
}

// Save the actual serialized advance so the test can deliver it on either
// side of a worker restart, including after another publication by the author.
fn interrupt(lab: &Lab) {
    let wrapper = lab.wrapper(
        r#"
case " $* " in
    *" request "*)
        request=$(cat)
        case "$request" in
            *'"op":"advance"'*)
                printf '%s' "$request" > "$root/delayed"
                kill -KILL "$PPID"
                exit 0
                ;;
        esac
        printf '%s' "$request" | "$real" "$@"
        ;;
    *) exec "$real" "$@" ;;
esac
"#,
    );
    let out = lab.through(&wrapper);
    assert_eq!(out.code, -1, "{out:?}");
    let candidate = read_commit(&lab.root.join("delayed"));
    assert!(lab.compiled(&candidate));
}

fn read_commit(path: &Path) -> String {
    let request: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    request["commit"].as_str().unwrap().to_owned()
}

fn race(lab: &Lab, other: &Path, independent: bool) {
    let base = lab.main_commit();
    let (path, text) = if independent {
        ("progress.txt", "unrelated\n")
    } else if lab.count("Aigit-Park") == 0 {
        ("caller.txt", "call=new\n")
    } else {
        ("late.txt", "call=old\n")
    };
    races::race(lab, || {
        lab.write(other, path, text);
        assert_eq!(lab.aigit(other, &["land"])["entry"]["state"], "landed");
        lab.main_commit()
    });
    let first = read_commit(&lab.root.join("gate/candidate"));
    assert!(lab.compiled(&first));
    assert_eq!(
        lab.git(&lab.repo, &["rev-parse", &format!("{first}^")]),
        base
    );
    assert_eq!(lab.on_main(path), text.trim_end());
}

#[test]
fn judged_commit_survives_interruption_but_not_a_new_parent() {
    for scenario in golden().local {
        let lab = Lab::new(&scenario.name);
        let author = lab.connect("author");
        let other = lab.connect("other");
        let bad = lab.land(&author, &[("api.txt", BAD)]);
        lab.fast();
        lab.enable();
        let delayed = lab.root.join("delayed");
        let draft = author.join("unfinished.txt");
        let mut republished = false;
        for expected in scenario.steps {
            match expected.op.as_str() {
                "check" => {
                    let before = lab.read(&lab.root, "compiles");
                    lab.reconcile();
                    let checked = lab.read(&lab.root, "compiles") != before;
                    assert_eq!(Some(checked), expected.checked, "{expected:?}");
                    if draft.exists() {
                        assert_eq!(
                            lab.status()["parks"][0]["attempt"]["problem"]["reason"],
                            "backfill"
                        );
                    }
                }
                "interrupt" => interrupt(&lab),
                "resume" => {
                    lab.reconcile();
                    assert_eq!(lab.main_commit(), read_commit(&delayed));
                }
                "late" | "finish" => {
                    let request = fs::read(&delayed).unwrap();
                    let out = lab.aigit_raw(&lab.repo, &["request"], &[], Some(&request));
                    assert_eq!(out.json["advanced"], expected.op == "finish", "{out:?}");
                    assert_eq!(lab.main_commit(), read_commit(&delayed));
                }
                "backfill" => scenarios::save_backfill(&lab, &author),
                "publish" if draft.exists() => {
                    fs::remove_file(&draft).unwrap();
                    lab.aigit(&author, &["publish"]);
                }
                "publish" => lab.repair(&author),
                "republish" => {
                    lab.write(&author, "api.txt", &revised());
                    lab.aigit(&author, &["publish"]);
                    republished = true;
                }
                "incompatible_caller" => race(&lab, &other, false),
                "update_caller" => {
                    lab.land(&other, &[("late.txt", "call=none\n")]);
                }
                "independent_landing" => race(&lab, &other, true),
                unknown => panic!("unknown park action {unknown}"),
            }
            lab.settle();
            check_history(&lab, &bad, &expected);
            if republished {
                assert_eq!(lab.read(&author, "api.txt"), revised(), "{expected:?}");
            }
        }
    }
}

#[test]
fn incoming_park_needs_confirmation_even_after_retries() {
    let (_runner, author_center, author, bad) = cross_machine::remote_stop("lean-receiver", true);
    let lab = &author_center;
    let mut installed = false;
    for expected in golden().receiver {
        if !installed && expected.hook != "missing" {
            lab.park(&["install"]);
            lab.settle();
            cross_machine::observe_before_advance(lab, &author);
            installed = true;
        }
        let lock = match expected.hook.as_str() {
            "missing" | "installed" => None,
            "busy" => Some(lock_exclusive(&lab.data_dir().join("park/worker.lock")).unwrap()),
            unknown => panic!("unknown park hook {unknown}"),
        };
        let outcome = lab.aigit(&lab.repo, &["multi", "run", "--once"]);
        drop(lock);
        lab.settle();
        assert_eq!(outcome["advanced_main"], expected.advance, "{expected:?}");
        assert_eq!(lab.main_commit() != bad, expected.advance, "{expected:?}");
        assert_eq!(lab.hold(&author), expected.held, "{expected:?}");
        assert_eq!(lab.read(&author, "api.txt"), BAD);
        if expected.held {
            // The observer runs after park returns and before multi advances.
            let hook = lab.bin_dir.join("aigit-zz-observe");
            assert_eq!(
                fs::read_to_string(hook.with_extension("main"))
                    .unwrap()
                    .trim(),
                bad
            );
            let held: Value =
                serde_json::from_slice(&fs::read(hook.with_extension("hold")).unwrap()).unwrap();
            assert_eq!(held["holds"][0]["key"], format!("park-{}", &bad[..12]));
        }
    }
}
