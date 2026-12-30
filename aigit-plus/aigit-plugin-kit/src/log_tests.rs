use super::*;

fn row(text: &str, time_ms: u64) -> Row {
    Row {
        time_ms,
        level: Level::Warn,
        program: "aigit-demo".into(),
        code: Some("io".into()),
        text: text.into(),
        at: None,
        cmd: None,
        dir: None,
        agent: None,
        pid: 1,
        ran_ms: 0,
        count: None,
        last_ms: None,
    }
}

fn data(name: &str) -> tempfile::TempDir {
    tempfile::Builder::new().prefix(name).tempdir().unwrap()
}

#[test]
fn a_repeated_line_is_written_once_and_counted() {
    let dir = data("log-repeat");
    for i in 0..656 {
        append(dir.path(), row("连不上", 1000 + i)).unwrap();
    }
    let (path, ..) = paths(dir.path(), "aigit-demo");
    assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 1);
    let rows = read_from(dir.path(), Some(dir.path()));
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].count, rows[0].time_ms), (Some(656), 1000));
    assert_eq!(rows[0].last(), 1655);
}

#[test]
fn a_burst_that_went_quiet_leaves_its_total_and_a_new_one_starts() {
    let dir = data("log-quiet");
    let later = 1002 + QUIET_MS;
    for at in [1000, 1001, 1002, later] {
        append(dir.path(), row("连不上", at)).unwrap();
    }
    let (path, ..) = paths(dir.path(), "aigit-demo");
    // 第一次、那一阵的总数、新的一次。
    assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 3);
    let seen: Vec<_> = read_from(dir.path(), Some(dir.path()))
        .iter()
        .map(|r| (r.time_ms, r.count, r.last()))
        .collect();
    assert_eq!(seen, [(1000, Some(3), 1002), (later, None, later)]);
}

#[test]
fn many_different_lines_do_not_grow_the_repeat_list() {
    let mut repeats = Vec::new();
    for i in 0..200 {
        assert_eq!(
            fold(&mut repeats, row(&format!("第 {i} 句"), 1000 + i)).len(),
            1
        );
    }
    assert_eq!(repeats.len(), MAX_REPEATS);
}

#[test]
fn a_long_log_keeps_the_previous_generation() {
    let dir = data("log-rotate");
    let (path, ..) = paths(dir.path(), "aigit-demo");
    write_rows(&path, &[row("旧的", 1)]).unwrap();
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(&vec![b'x'; MAX_BYTES as usize]).unwrap();
    append(dir.path(), row("新的", 2)).unwrap();
    assert!(fs::metadata(&path).unwrap().len() < 1000);
    let texts: Vec<_> = read_from(dir.path(), Some(dir.path()))
        .into_iter()
        .map(|r| r.text)
        .collect();
    assert_eq!(texts, ["旧的", "新的"]);
}

#[test]
fn reading_picks_the_center_or_the_bare_repository_and_creates_nothing() {
    let dir = data("log-place");
    assert!(read(dir.path()).is_empty());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    append(&dir.path().join(BARE_DIR), row("裸仓库的", 1)).unwrap();
    assert_eq!(read(dir.path())[0].text, "裸仓库的");
    append(&dir.path().join("aigit").join(DIR), row("中心的", 2)).unwrap();
    let texts: Vec<_> = read(dir.path()).into_iter().map(|r| r.text).collect();
    assert_eq!(texts, ["中心的"]);
}

#[test]
fn a_broken_repeat_file_or_line_does_not_stop_the_log() {
    let dir = data("log-broken");
    let (path, repeats, _) = paths(dir.path(), "aigit-demo");
    fs::write(&repeats, "{").unwrap();
    fs::write(&path, "半行\n").unwrap();
    append(dir.path(), row("还能记", 5)).unwrap();
    assert_eq!(read_from(dir.path(), Some(dir.path())).len(), 1);
}

#[test]
fn relayed_stderr_is_dropped_only_for_programs_with_their_own_log() {
    let dir = data("log-relay");
    append(dir.path(), row("自己记的", 5)).unwrap();
    let relayed = |program: &str| Row {
        program: program.into(),
        code: Some(SAID.into()),
        ..row("转记的", 6)
    };
    let timeout = Row {
        code: Some("subscriber_failed".into()),
        ..row("超过 60 秒没有结束", 7)
    };
    let lines = [relayed("aigit-demo"), relayed("aigit-other"), timeout];
    write_rows(&dir.path().join("plugin.log"), &lines).unwrap();
    let seen: Vec<_> = read_from(dir.path(), Some(dir.path()))
        .into_iter()
        .map(|r| (r.program, r.text))
        .collect();
    let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
    assert_eq!(
        seen,
        [
            pair("aigit-demo", "自己记的"),
            pair("aigit-other", "转记的"),
            pair("aigit-demo", "超过 60 秒没有结束"),
        ]
    );
}

#[test]
fn arguments_keep_the_subcommand_and_leave_out_what_people_wrote() {
    let check = |args: &[&str]| parse(args);
    let cmd = |words: &str| Some(words.to_owned());
    assert_eq!(check(&["hook", "Stop"]), (cmd("hook Stop"), None));
    assert_eq!(
        check(&["-C", "/r", "--json", "new", "--goal", "私事"]),
        (cmd("new"), Some("/r".into()))
    );
    assert_eq!(check(&["say", "一句 话"]), (cmd("say"), None));
    assert_eq!(check(&["--json"]), (None, None));
}

#[test]
fn text_drops_the_program_name_and_is_bounded() {
    assert_eq!(tidy("aigit-agent: 出错了：x"), "出错了：x");
    assert_eq!(tidy("aigit-web：出错了"), "出错了");
    assert_eq!(tidy("ssh: connect"), "ssh: connect");
    let long = tidy(&"长".repeat(MAX_TEXT));
    assert!(long.len() <= MAX_TEXT + 3 && long.ends_with('…'));
}
