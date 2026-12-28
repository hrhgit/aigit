//! 问题文件在哪、怎么读：工作目录里的，或者主干上的。

use crate::issue::Issue;
use aigit_plugin_kit::{
    Error, Result, err,
    git::{self, Git, MAIN_REF},
    platform, short_id,
};
use serde::Serialize;
use std::path::{Path, PathBuf};

pub struct Repo {
    pub git: Git,
    pub start: PathBuf,
    /// 放问题的目录，相对仓库根。
    pub dir: String,
}

/// 写法不对的文件。
#[derive(Debug, Serialize)]
pub struct Broken {
    pub path: String,
    pub why: String,
}

#[derive(Default)]
pub struct Found {
    pub issues: Vec<Issue>,
    pub broken: Vec<Broken>,
}

impl Repo {
    pub fn open(start: PathBuf) -> Result<Self> {
        let git = Git::discover(&start, false)?;
        let dir = git
            .config("aigit-issue.dir")?
            .unwrap_or_else(|| crate::DEFAULT_DIR.into());
        let Some(dir) = aigit_plugin_kit::util::normalize_rel_path(&dir) else {
            return err("config", format!("aigit-issue.dir 要是仓库里的目录：{dir}"));
        };
        Ok(Self { git, start, dir })
    }

    fn here(&self, args: &[&str]) -> Result<String> {
        Ok(git::output(git::command(&self.start).args(args), None)?
            .checked(|| format!("git {}", args.join(" ")))?
            .text())
    }

    /// 工作目录里放问题的目录。
    pub fn folder(&self) -> Result<PathBuf> {
        Ok(Path::new(&self.here(&["rev-parse", "--show-toplevel"])?).join(&self.dir))
    }

    pub fn in_workdir(&self) -> Result<Found> {
        let folder = self.folder()?;
        let mut files = vec![];
        if folder.is_dir() {
            for entry in std::fs::read_dir(&folder)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if is_issue(&name) && entry.file_type()?.is_file() {
                    files.push((name, std::fs::read(entry.path())?));
                }
            }
        }
        Ok(self.parse(files))
    }

    pub fn on_main(&self) -> Result<Found> {
        let Some(main) = self.git.main_commit()? else {
            return err(
                "no_main",
                format!("没有主干 {MAIN_REF}，先运行 aigit setup"),
            );
        };
        let place = format!("{main}:{}", self.dir);
        let tree = self.git.run(&["ls-tree", "-z", &place])?;
        if tree.code != 0 {
            // 主干上还没有这个目录。
            return Ok(Found::default());
        }
        let mut names = vec![];
        let mut ask = String::new();
        for record in tree.records() {
            let Some((head, name)) = record.split_once('\t') else {
                continue;
            };
            if let [_, "blob", oid] = head.split(' ').collect::<Vec<_>>()[..]
                && is_issue(name)
            {
                names.push(name.to_string());
                ask += &format!("{oid}\n");
            }
        }
        let said = self
            .git
            .run_input(&["cat-file", "--batch"], Some(ask.as_bytes()))?
            .checked(|| "git cat-file --batch".into())?;
        let mut rest = &said.stdout[..];
        let mut files = vec![];
        for name in names {
            let bad = || Error::new("git", "git cat-file 的回答读不懂");
            let end = rest.iter().position(|b| *b == b'\n').ok_or_else(bad)?;
            let size: usize = String::from_utf8_lossy(&rest[..end])
                .rsplit(' ')
                .next()
                .and_then(|n| n.parse().ok())
                .ok_or_else(bad)?;
            let body = rest.get(end + 1..end + 1 + size).ok_or_else(bad)?;
            files.push((name, body.to_vec()));
            rest = rest.get(end + 2 + size..).unwrap_or_default();
        }
        Ok(self.parse(files))
    }

    fn parse(&self, mut files: Vec<(String, Vec<u8>)>) -> Found {
        // 文件名以日期开头，倒着排就是新的在前。
        files.sort_by(|a, b| b.0.cmp(&a.0));
        let mut found = Found::default();
        for (file, bytes) in files {
            let path = format!("{}/{file}", self.dir);
            let name = file.trim_end_matches(".md");
            match Issue::parse(name, &path, &String::from_utf8_lossy(&bytes)) {
                Ok(issue) => found.issues.push(issue),
                Err(why) => found.broken.push(Broken { path, why }),
            }
        }
        found
    }

    /// 按名字找一条：写全的，或者只有一条含有它的那一段。
    pub fn pick<'a>(&self, all: &'a [Issue], name: &str) -> Result<&'a Issue> {
        let name = name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(name)
            .trim_end_matches(".md");
        if let Some(exact) = all.iter().find(|issue| issue.name == name) {
            return Ok(exact);
        }
        let hits: Vec<&Issue> = all
            .iter()
            .filter(|issue| !name.is_empty() && issue.name.contains(name))
            .collect();
        match hits[..] {
            [one] => Ok(one),
            [] => err("not_found", format!("没有叫 {name} 的问题")),
            _ => {
                let names: Vec<&str> = hits.iter().map(|i| i.name.as_str()).collect();
                err(
                    "ambiguous",
                    format!("{name} 对得上几条，写全一点：{}", names.join("、")),
                )
            }
        }
    }

    /// 今天的日期（按本机时区）和 `日期 机器 提交`。
    pub fn seen_now(&self, version: Option<&str>) -> Result<(String, String)> {
        let date = self.today()?;
        let machine = match self.git.config("aigit.machineName")? {
            Some(name) => name,
            None => platform::hostname().unwrap_or_else(|| "未命名机器".into()),
        };
        let at = match version {
            Some(version) => version.to_string(),
            None => match self.here(&["rev-parse", "--verify", "-q", "HEAD"]) {
                Ok(head) => short_id(&head).to_string(),
                Err(_) => "还没有提交".into(),
            },
        };
        let seen = format!("{date} {machine} {at}");
        Ok((date, seen))
    }

    /// 标准库不知道时区，问 git。
    fn today(&self) -> Result<String> {
        let who = git::output(
            git::command(&self.start)
                .args(["var", "GIT_COMMITTER_IDENT"])
                .env_remove("GIT_COMMITTER_DATE")
                .env("GIT_COMMITTER_NAME", "aigit")
                .env("GIT_COMMITTER_EMAIL", "aigit"),
            None,
        )?
        .checked(|| "git var GIT_COMMITTER_IDENT".into())?
        .text();
        let zone: i64 = who
            .rsplit(' ')
            .next()
            .and_then(|z| z.parse().ok())
            .unwrap_or(0);
        let shift = (zone / 100) * 3600 + (zone % 100) * 60;
        Ok(date_of(aigit_plugin_kit::now() + shift))
    }
}

/// 以日期开头的 `.md` 才是问题，`README.md` 这类不算。
fn is_issue(file: &str) -> bool {
    file.ends_with(".md") && file.starts_with(|c: char| c.is_ascii_digit())
}

/// Unix 秒数对应的年月日（公历）。
fn date_of(secs: i64) -> String {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::date_of;

    #[test]
    fn dates_are_calendar_days() {
        for (secs, day) in [
            (0, "1970-01-01"),
            (951_782_400, "2000-02-29"),
            (1_798_475_974, "2026-12-28"),
            (1_798_761_599, "2026-12-31"),
            (1_798_761_600, "2027-01-01"),
        ] {
            assert_eq!(date_of(secs), day);
        }
    }
}
