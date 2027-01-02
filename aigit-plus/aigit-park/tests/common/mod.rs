use aigit_test_kit::{RunOut, TestRepo, WAIT_LIMIT, build_bin, wait_until};
use serde_json::{Value, json};
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub fn park_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-park")
}
pub const OLD: &str = "value=old\n\napi=old\n\nbeta=initial\n";
pub const BAD: &str = "value=broken\n\napi=new\n\nbeta=initial\n";
pub const FIXED: &str = "value=fixed\n\napi=new\n\nbeta=initial\n";
pub const AFTER_B: &str = "value=broken\n\napi=new\n\nbeta=landed\n";

pub fn plugin(name: &str) -> &'static Path {
    static TEST: OnceLock<PathBuf> = OnceLock::new();
    static FIX: OnceLock<PathBuf> = OnceLock::new();
    static RUN: OnceLock<PathBuf> = OnceLock::new();
    static DAEMON: OnceLock<PathBuf> = OnceLock::new();
    static MULTI: OnceLock<PathBuf> = OnceLock::new();
    static VERSIONS: OnceLock<PathBuf> = OnceLock::new();
    static CARD: OnceLock<PathBuf> = OnceLock::new();
    static DISPATCH: OnceLock<PathBuf> = OnceLock::new();
    let bin = match name {
        "aigit-test" => &TEST,
        "aigit-fix" => &FIX,
        "aigit-run" => &RUN,
        "aigit-daemon" => &DAEMON,
        "aigit-multi" => &MULTI,
        "aigit-versions" => &VERSIONS,
        "aigit-card" => &CARD,
        "aigit-dispatch" => &DISPATCH,
        _ => panic!("unknown plugin {name}"),
    };
    bin.get_or_init(|| build_bin(Path::new(park_bin()), name, name))
}

pub struct Lab(TestRepo);

impl Deref for Lab {
    type Target = TestRepo;
    fn deref(&self) -> &TestRepo {
        &self.0
    }
}

impl Lab {
    pub fn new(name: &str) -> Self {
        let lab = TestRepo::new("aigit-park-it", name, park_bin());
        let repo = &lab.repo;
        lab.write(repo, "api.txt", OLD);
        lab.write(repo, "caller.txt", "call=none\n");
        lab.write(repo, "progress.txt", "initial\n");
        lab.git(repo, &["add", "-A"]);
        lab.git(repo, &["commit", "-qm", "initial"]);
        let lab = Self::setup(lab);
        lab.fast();
        lab
    }

    pub fn setup(mut lab: TestRepo) -> Self {
        lab.link_bin(park_bin(), "aigit-park");
        lab.link_bin(plugin("aigit-test"), "aigit-test");
        lab.link_bin(plugin("aigit-run"), "aigit-run");
        lab.add_extra_lock(lab.data_dir().join("park/worker.lock"));
        lab.add_extra_lock(lab.data_dir().join("test/worker.lock"));
        lab.add_extra_lock(lab.data_dir().join("test/fast/worker.lock"));
        lab.add_extra_lock(lab.data_dir().join("test/repair/worker.lock"));
        lab.link_bin(plugin("aigit-fix"), "aigit-fix");
        lab.init_aigit();
        lab.config("aigit-fix.recheck.test", "v1");
        lab.config("aigit-fix.recheck.park", "v1");
        lab.config("aigit-dispatch.guard.fix", "v1");
        let compile = lab.root.join("compile");
        let script = r#"#!/bin/sh
set -eu
printf '%s\n' "$AIGIT_TEST_COMMIT" >> '@COMPILES@'
fail() {
    printf '{"reason":"compiler-message","target":{"name":"app"},"message":{"level":"error","message":"%s","code":{"code":"E0308"},"spans":[{"is_primary":true,"file_name":"%s","line_start":1,"column_start":1}]}}\n' "$2" "$1"
    echo '{"reason":"build-finished","success":false}'
    exit 1
}
if grep -q value=broken api.txt; then fail api.txt 'broken API'; fi
if grep -q call=new caller.txt && ! grep -q api=new api.txt; then fail caller.txt 'new API missing'; fi
if test -f late.txt && grep -q call=old late.txt && grep -q api=new api.txt; then fail late.txt 'old API missing'; fi
if test -f pending.txt && grep -q call=new pending.txt && ! grep -q api=new api.txt; then fail pending.txt 'draft needs new API'; fi
"#;
        let script = script.replace("@COMPILES@", lab.root.join("compiles").to_str().unwrap());
        lab.write_exec(&compile, &script);
        lab.config("aigit-test.fastCmd", compile.to_str().unwrap());
        lab.config("aigit-test.cmd", "true");
        lab.write_exec(
            lab.bin_dir.join("aigit-agent"),
            r#"#!/bin/sh
case "$1" in
  files) echo '{"ok":true,"files":[]}' ;;
  sessions) printf '{"ok":true,"sessions":[{"session":"demo/author","dir":"%s","phase":"idle","last":1}]}' "$PWD" ;;
  say|recall)
    if [ "$2" = --input ]; then
        input=$(cat)
        printf '%s %s %s\n' "$PWD" "$1" "$input" >> "$HOME/tells"
        printf '{"ok":true,"protocol":1,"results":%s}' "$(printf %s "$input" | sed 's/^{"items"://; s/}$//; s/"key":/"ok":true,"key":/g')"
        exit 0
    fi
    printf '%s %s\n' "$PWD" "$*" >> "$HOME/tells"
    printf '{"ok":true,"messages":[{"from":"fix","key":null,"state":"waiting","origin":{"dir":"%s"}}]}' "$PWD" ;;
  messages) echo '{"ok":true,"messages":[]}' ;;
  *) echo '{"ok":true}' ;;
esac
"#,
        );
        Self(lab)
    }

    pub fn park(&self, args: &[&str]) -> Value {
        let mut full = vec!["park"];
        full.extend_from_slice(args);
        self.aigit(&self.repo, &full)
    }

    pub fn fast(&self) {
        self.aigit(&self.repo, &["test", "_fast"]);
    }

    pub fn enable(&self) {
        // Drive the real worker synchronously in cases that interleave steps.
        self.config("aigit.daemon.park", "v1");
    }

    pub fn install(&self) {
        self.link_bin(plugin("aigit-daemon"), "aigit-daemon");
        let rejected = self.aigit_raw(&self.repo, &["park", "install"], &[], None);
        assert_eq!(rejected.json["error"], "daemon_required", "{rejected:?}");
        // The daemon stores its enrolled repos in the isolated global config.
        // Tests drive its real run --once entrypoint without starting a login service.
        self.git(
            &self.repo,
            &[
                "config",
                "--global",
                "--add",
                "aigit-daemon.repo",
                self.repo.join(".git").to_str().unwrap(),
            ],
        );
        assert_eq!(self.park(&["install"])["installed"], true);
    }

    pub fn land(&self, dir: &Path, paths: &[(&str, &str)]) -> String {
        for (path, text) in paths {
            self.write(dir, path, text);
        }
        let done = self.aigit(dir, &["land"]);
        assert_eq!(done["entry"]["state"], "landed", "{done}");
        self.settle();
        done["entry"]["landed"]
            .as_str()
            .map_or_else(|| self.main_commit(), str::to_owned)
    }

    pub fn repair(&self, author: &Path) {
        let before = self.read(author, "api.txt");
        assert!(before.contains("value=broken"), "{before}");
        self.write(
            author,
            "api.txt",
            &before.replace("value=broken", "value=fixed"),
        );
        self.git(author, &["add", "api.txt"]);
        self.git(author, &["commit", "-qm", "repair"]);
        self.aigit(author, &["publish"]);
    }

    pub fn hold(&self, dir: &Path) -> bool {
        self.aigit(dir, &["hold"])["holds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hold| {
                hold["key"]
                    .as_str()
                    .is_some_and(|key| key.starts_with("park-"))
            })
    }

    pub fn status(&self) -> Value {
        self.park(&["status"])
    }

    pub fn reconcile(&self) -> Value {
        self.park(&["_reconcile"])
    }

    pub fn id(&self) -> String {
        self.status()["parks"][0]["id"].as_str().unwrap().to_owned()
    }

    pub fn count(&self, trailer: &str) -> usize {
        self.git(
            &self.repo,
            &[
                "log",
                "--first-parent",
                "--format=%H",
                &format!("--grep=^{trailer}:"),
                "refs/aigit/main",
            ],
        )
        .lines()
        .count()
    }

    pub fn wait(&self, description: &str, condition: impl FnMut() -> bool) {
        wait_until(description, WAIT_LIMIT, condition);
    }

    pub fn tells(&self) -> String {
        fs::read_to_string(self.root.join("tells")).unwrap_or_default()
    }

    pub fn compiled(&self, commit: &str) -> bool {
        self.read(&self.root, "compiles")
            .lines()
            .any(|line| line == commit)
    }

    pub fn external(&self, dir: &Path, message: &str, paths: &[(&str, &str)]) -> String {
        for (path, text) in paths {
            self.write(dir, path, text);
        }
        self.git(dir, &["add", "-A"]);
        self.git(dir, &["commit", "-qm", message]);
        let head = self.git(dir, &["rev-parse", "HEAD"]);
        let request = json!({"protocol":2,"op":"advance","commit":head});
        let out = self.aigit_raw(
            &self.repo,
            &["request"],
            &[],
            Some(request.to_string().as_bytes()),
        );
        assert_eq!(out.json["ok"], true, "{out:?}");
        self.settle();
        head
    }

    pub fn wrapper(&self, content: &str) -> PathBuf {
        let path = self.root.join("wrap-aigit");
        let root = self.root.display();
        let exe = self.aigit.display();
        self.write_exec(
            &path,
            &format!("#!/bin/sh\nset -eu\nroot='{root}'\nreal='{exe}'\n{content}\n"),
        );
        path
    }

    pub fn through(&self, wrapper: &Path) -> RunOut {
        self.exec(
            park_bin(),
            &self.repo,
            &["_reconcile", "--json"],
            &[("AIGIT_EXE", wrapper.to_str().unwrap())],
            None,
        )
    }
}
