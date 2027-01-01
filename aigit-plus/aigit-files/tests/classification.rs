use crate::common::{files_bin, find, list, repo};
use aigit_plugin_kit::fileclass::{CACHE, PRIVATE};
use aigit_plugin_kit::owned::{self, OwnedFile};
use serde_json::{Value, json};
use std::fs;

#[test]
fn evidence_without_declarations_and_no_changes() {
    let r = repo("evidence");
    let dir = &r.repo;
    r.write(
        dir,
        ".gitignore",
        "/tag/\n/config/\n/gen/\n/owned/\n/mystery/\n",
    );
    r.write(
        dir,
        "tag/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    for path in [
        "tag/object",
        "config/file",
        "gen/file",
        "owned/file",
        "mystery/file",
    ] {
        r.write(dir, path, path);
    }
    r.write(dir, "mystery/CACHEDIR.TAG", "invalid tag");
    r.config("aigit-disk.cache", "/config/");
    r.config("aigit.generated", "/gen/");
    owned::save(
        dir,
        "test",
        vec![OwnedFile {
            path: "owned/file".into(),
            kind: "file".into(),
            digest: owned::bytes_digest(b"owned/file"),
            root: "owned/".into(),
            owner: "test".into(),
        }],
    )
    .unwrap();

    let out = list(&r, dir);
    assert_eq!(out["dir"], dir.display().to_string());
    assert_eq!(out["exposed"], json!([]));
    for (path, class, by) in [
        ("tag", "cache", json!("tag")),
        ("config", "cache", json!("config")),
        ("gen", "generated", json!("config")),
        ("owned", "generated", json!("manifest")),
        ("mystery", "unclassified", Value::Null),
    ] {
        assert_eq!(
            find(&out["items"], path),
            &json!({"path":path,"kind":"dir","class":class,"by":by})
        );
    }
}

#[test]
fn git_patterns_and_mixed_directories() {
    let r = repo("patterns");
    let dir = &r.repo;
    r.write(
        dir,
        ".gitignore",
        "mixed/\nlocked/\nlogs/\ntarget/\n*.secret\n",
    );
    r.write(
        dir,
        PRIVATE,
        "# comment\n\n*.secret\n!public.secret\n/locked/\nlogs/**/token\n",
    );
    r.write(dir, CACHE, "/mixed/\n*.secret\n/target/\n");
    r.config("aigit.generated", "/target/");
    for path in [
        "mixed/key.secret",
        "mixed/public.secret",
        "mixed/scratch",
        "target/file",
        "locked/key",
        "logs/token",
        "logs/deep/nested/token",
        "logs/note",
    ] {
        r.write(dir, path, path);
    }
    let out = list(&r, dir);
    let items = &out["items"];
    for path in [
        "mixed/key.secret",
        "locked/key",
        "logs/token",
        "logs/deep/nested/token",
    ] {
        assert_eq!(
            find(items, path),
            &json!({"path":path,"kind":"file","class":"private","by":"declared"})
        );
    }
    for path in ["mixed", "target"] {
        assert_eq!(
            find(items, path),
            &json!({"path":path,"kind":"dir","class":"cache","by":"declared"})
        );
    }
    assert_eq!(find(items, "logs")["class"], "unclassified");
    assert_eq!(items.as_array().unwrap().len(), 7, "{out}");

    let plain = r.aigit_plain(dir, &["files"], &[], None);
    assert_eq!(plain.code, 0, "{}", plain.err);
    let private = plain.out.find("私密").unwrap();
    let unclassified = plain.out.find("未分类").unwrap();
    let cache = plain.out.find("缓存").unwrap();
    assert!(
        private < unclassified && unclassified < cache,
        "{}",
        plain.out
    );
    assert!(
        plain.out.trim_end().ends_with(".aigit/files/cache。"),
        "{}",
        plain.out
    );
}

#[test]
fn git_ignore_sources_do_not_leak_into_declarations() {
    let r = repo("isolation");
    let dir = &r.repo;
    r.write(dir, ".gitignore", "project-key\n");
    r.write(dir, ".git/info/exclude", "local-key\n");
    let excludes = r.root.join("global-excludes");
    fs::write(&excludes, "global-key\n").unwrap();
    r.append_gitconfig(&format!(
        "[core]\n\texcludesFile = {}\n",
        excludes.display()
    ));
    r.write(dir, PRIVATE, "/explicit-key\n");
    for path in ["project-key", "global-key", "local-key", "explicit-key"] {
        r.write(dir, path, path);
    }
    // The plugin's git commands must ignore inherited repository and index pointers.
    let out = r.exec(
        files_bin(),
        dir,
        &["--json"],
        &[
            ("GIT_DIR", "missing-repo"),
            ("GIT_INDEX_FILE", "missing-index"),
            ("GIT_WORK_TREE", "missing-tree"),
        ],
        None,
    );
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    for path in ["project-key", "global-key", "local-key"] {
        assert_eq!(find(&out.json["items"], path)["class"], "unclassified");
    }
    assert_eq!(find(&out.json["exposed"], "explicit-key")["tracked"], false);
}

#[test]
fn invalid_declaration_is_config_error() {
    let r = repo("invalid-rules");
    let dir = &r.repo;
    fs::create_dir_all(dir.join(CACHE)).unwrap();
    let out = r.aigit_raw(dir, &["files"], &[], None);
    assert_ne!(out.code, 0);
    assert_eq!(out.json["error"], "config", "{}", out.out);
    assert!(out.json["message"].as_str().unwrap().contains("cache"));
}

#[test]
fn spaces_and_chinese_in_paths() {
    let r = repo("names");
    let dir = &r.repo;
    r.write(dir, ".gitignore", "*.key\n");
    r.write(dir, PRIVATE, "*.key\n");
    r.write(dir, "有 空格.key", "secret");
    let out = list(&r, dir);
    assert_eq!(find(&out["items"], "有 空格.key")["class"], "private");
}

#[cfg(target_os = "linux")]
#[test]
fn newline_and_non_utf8_paths_keep_byte_identity() {
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    let r = repo("raw-names");
    let dir = &r.repo;
    r.write(dir, ".gitignore", "*.key\n");
    r.write_bytes(dir, PRIVATE, b"\xff.key\n:new*.key\n");
    for name in [b"\xff.key".as_slice(), b"\xfe.key", b":new\nline.key"] {
        fs::write(
            dir.join(Path::new(std::ffi::OsStr::from_bytes(name))),
            "secret",
        )
        .unwrap();
    }
    let out = list(&r, dir);
    let items = out["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{out}");
    assert_eq!(find(&out["items"], ":new\nline.key")["class"], "private");
    for (raw, class) in [("ff2e6b6579", "private"), ("fe2e6b6579", "unclassified")] {
        let item = items.iter().find(|item| item["path_raw"] == raw).unwrap();
        assert_eq!(item["class"], class);
    }
}

#[test]
fn config_negations_and_priority_use_git_rules() {
    let r = repo("config-rules");
    let dir = &r.repo;
    r.write(dir, ".gitignore", "tag/\n*.scratch\n");
    r.write(
        dir,
        "tag/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    r.write(dir, "tag/one.scratch", "cache");
    r.write(dir, "one.scratch", "cache");
    r.write(dir, "keep.scratch", "unknown");
    r.write(dir, "gen.scratch", "generated");
    for rule in ["*.scratch", "!keep.scratch", "!gen.scratch", "/tag/"] {
        r.git(dir, &["config", "--add", "aigit-disk.cache", rule]);
    }
    r.config("aigit.generated", "gen.scratch");
    let out = list(&r, dir);
    assert_eq!(find(&out["items"], "tag")["by"], "tag");
    assert_eq!(find(&out["items"], "one.scratch")["class"], "cache");
    assert_eq!(find(&out["items"], "keep.scratch")["class"], "unclassified");
    assert_eq!(find(&out["items"], "gen.scratch")["class"], "generated");
}

#[test]
fn empty_listing_has_a_clear_message() {
    let r = repo("empty");
    let out = list(&r, &r.repo);
    assert_eq!(out["items"], json!([]));
    let plain = r.aigit_plain(&r.repo, &["files"], &[], None);
    assert_eq!(plain.code, 0, "{}", plain.err);
    assert!(plain.out.contains("没有被忽略的文件"), "{}", plain.out);
}

#[test]
fn local_keep_wins_over_cache_but_not_private() {
    let r = repo("keep-class");
    let dir = &r.repo;
    r.config("aigit-keep.dir", "/notes/");
    r.write(
        dir,
        ".gitignore",
        "/notes/
",
    );
    r.write(
        dir, CACHE, "/notes/
",
    );
    r.write(
        dir, PRIVATE, "*.key
",
    );
    r.write(dir, "notes/item", "sample");
    r.write(dir, "notes/hidden.key", "sample");
    let out = list(&r, dir);
    assert_eq!(find(&out["items"], "notes")["class"], "keep");
    assert_eq!(find(&out["items"], "notes/hidden.key")["class"], "private");
}
