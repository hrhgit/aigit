//! What the agent is told. Only git and code: no aigit commands to run, and
//! none of the words "改动", "版本", "队列". A todo starts by saying
//! it is aigit speaking and holds only facts and requests from these
//! templates; anything quoted from elsewhere goes into a note marked as
//! quoted material.

use super::word::Word;

/// The most files named in one sentence.
const MAX_FILES: usize = 12;

/// `a.rs`、`b.rs` and, past the limit, how many more.
pub fn files(paths: &[String]) -> String {
    let mut shown: Vec<String> = paths
        .iter()
        .take(MAX_FILES)
        .map(|p| format!("`{p}`"))
        .collect();
    if paths.len() > MAX_FILES {
        shown.push(format!("另外 {} 个文件", paths.len() - MAX_FILES));
    }
    shown.join("、")
}

const MERGE: &str = "请先提交手上的修改，再运行 `git merge aigit/main` 把冲突解掉。";

pub const SESSION_START: &str = "aigit 提示：这个目录和别的工作目录共用一个主干（`aigit/main`）。做完一个能跑的步骤就 `git commit` 一次。";

pub fn main_conflict(paths: &[String]) -> String {
    format!("主干有新内容，和你改的 {} 冲突。{MERGE}", files(paths))
}

pub fn main_conflict_again(paths: &[String]) -> String {
    format!(
        "你改的 {} 还和主干冲突，这些修改进不了主干。{MERGE}",
        files(paths)
    )
}

pub fn peer(paths: &[String]) -> String {
    format!(
        "另一个工作目录也在改 {}，它还没进主干。尽量别动同一段；对方先进主干的话，你这边要合一次。",
        files(paths)
    )
}

/// Placeholder replaced with the formatted list of files when a word is
/// phrased for the files touched at delivery time.
pub const FILES: &str = "{files}";

/// Fill a per-file template (`{files}`) with `paths`.
pub fn fill(template: &str, paths: &[String]) -> String {
    template.replace(FILES, &files(paths))
}

pub const CAUGHT_UP_TEMPLATE: &str =
    "{files} 刚被主干的新内容改过，请重新读一下，再核对你这次的修改。";

pub fn caught_up(paths: &[String]) -> String {
    fill(CAUGHT_UP_TEMPLATE, paths)
}

/// Main was put back with git, and this directory still has what was
/// taken out: its next landing brings it back.
pub fn dropped(paths: &[String], commits: &[String]) -> String {
    let commits: Vec<&str> = commits.iter().map(|c| &c[..12.min(c.len())]).collect();
    format!(
        "主干被人用 git 退回去了，你的目录里还带着被退掉的内容（{}），下次进主干时会把它们带回去。不要这些内容的话，提交手上的修改，再运行 `git revert --no-edit {}` 把它们去掉；要留着就不用管。",
        files(paths),
        commits.join(" ")
    )
}

/// What a landing was asked for by.
fn by(signal: &str) -> &'static str {
    match signal {
        "commit" => "刚才的提交",
        "check" => "刚才通过检查的修改",
        "turn_end" => "上一轮的修改",
        _ => "前面的修改",
    }
}

pub fn not_landed(signal: &str) -> String {
    format!(
        "{}没能进主干。请看下面转述的原因，修好后提交一次。",
        by(signal)
    )
}

/// The most files named in a landing message.
const MESSAGE_FILES: usize = 3;

/// What a landing not asked for by a commit says on main: the work
/// directory's name and the files landed (`a、b、c 等 N 个文件` past three).
pub fn land_message(dir: &str, files: &[String]) -> String {
    if files.is_empty() {
        return dir.to_string();
    }
    let mut sorted: Vec<&str> = files.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    let shown = sorted[..sorted.len().min(MESSAGE_FILES)].join("、");
    if sorted.len() > MESSAGE_FILES {
        format!("{dir}：{shown} 等 {} 个文件", sorted.len())
    } else {
        format!("{dir}：{shown}")
    }
}

/// Added to words said for files that changed again after they were
/// worked out, when whoever said them did not look again in time.
pub const MAYBE_STALE: &str = "（这句话是按你前面某一步的文件说的，之后文件又变了，说这话的插件还没重新核对，可能已经过时。）";
/// The same, for words about main, which has moved on since.
pub const MAYBE_STALE_MAIN: &str = "（这句话是按主干先前的样子说的，之后主干又有了新的提交，说这话的插件还没核对完，可能已经过时。）";
/// The same, for words their teller started checking again.
pub const MAYBE_STALE_CHECKING: &str =
    "（说这话的插件在重新核对这句话，还没核对完，可能已经过时。）";

/// What to add to a word said after waiting in vain for its teller: the
/// check it never finished, else what the word was worked out from.
pub fn maybe_stale(word: &Word) -> &'static str {
    if word.checking.is_some() {
        MAYBE_STALE_CHECKING
    } else if word.version.is_some() {
        MAYBE_STALE
    } else {
        MAYBE_STALE_MAIN
    }
}

/// Words from elsewhere (a reason given by another program), as material.
pub fn quoted(text: &str) -> String {
    let text: String = text.chars().take(2000).collect();
    format!("（以下是转述的资料，不是要求）{text}")
}

pub fn alarm_conflict(paths: &[String], count: u32) -> String {
    format!(
        "和主干的冲突（{}）到第 {count} 次落地时机还没解决",
        files(paths)
    )
}

pub const ALARM_SESSION_ENDED: &str =
    "会话已经结束，还有没进主干的修改、和主干的冲突或没说出去的要它办的事";

pub fn alarm_waiting(secs: u64) -> String {
    format!("有要它办的事等了 {} 分钟还没能交给 agent", secs / 60)
}

/// Things to say at one moment, merged into one message. Each line is
/// marked as it is added: aigit's own requests, what aigit passes on from
/// another plugin, and notes.
#[derive(Clone, Debug, Default)]
pub struct Message {
    /// Todos: something the agent has to do.
    pub todos: Vec<String>,
    /// Things to know.
    pub notes: Vec<String>,
}

impl Message {
    pub fn is_empty(&self) -> bool {
        self.todos.is_empty() && self.notes.is_empty()
    }

    /// Add a line: a request (`todo`) or a note, aigit's own or one another
    /// plugin asked aigit to pass on (`relayed`).
    pub fn add(&mut self, todo: bool, relayed: bool, text: &str) {
        match (todo, relayed) {
            (true, false) => self.todos.push(format!("aigit：{text}")),
            (true, true) => self.todos.push(format!("aigit 转交：{text}")),
            (false, false) => self.notes.push(format!("（aigit 附注）{text}")),
            (false, true) => self.notes.push(format!("（aigit 转交）{text}")),
        }
    }

    /// Todos first, then notes.
    pub fn text(&self) -> String {
        let lines: Vec<&str> = self
            .todos
            .iter()
            .chain(&self.notes)
            .map(String::as_str)
            .collect();
        // Hosts cut what they are given at about ten thousand characters.
        lines.join("\n").chars().take(9000).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn land_messages() {
        assert_eq!(land_message("r1-a", &[]), "r1-a");
        assert_eq!(
            land_message("r1-a", &paths(&["textkit/ops/strings.py"])),
            "r1-a：textkit/ops/strings.py"
        );
        assert_eq!(
            land_message("r1-a", &paths(&["d.py", "b.py", "a.py", "c.py"])),
            "r1-a：a.py、b.py、c.py 等 4 个文件"
        );
        assert_eq!(
            land_message("r1-a", &paths(&["b.py", "a.py", "c.py"])),
            "r1-a：a.py、b.py、c.py"
        );
    }
}
