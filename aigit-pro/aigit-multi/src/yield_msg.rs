//! 抢输让路退回的提交说明构造与 `Aigit-Multi-Yield` 唯一识别入口。

use std::collections::BTreeSet;

/// 同步程序让路退回的识别行键名。
pub const YIELD_TRAILER_KEY: &str = "Aigit-Multi-Yield";
const YIELD_PREFIX: &str = "Aigit-Multi-Yield: ";

fn unique_sorted_files(files: &[String]) -> Vec<&str> {
    files
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn format_unique_file_list(unique: &[&str], max: usize) -> String {
    if unique.is_empty() {
        return "相关文件".to_string();
    }
    let shown = unique[..unique.len().min(max)].join("、");
    if unique.len() > max {
        format!("{shown} 等 {} 个", unique.len())
    } else {
        shown
    }
}

/// 格式化文件名列表（去重排序，最多列 `max` 个，超出写 `等 N 个`）。
pub fn format_file_list(files: &[String], max: usize) -> String {
    let unique = unique_sorted_files(files);
    format_unique_file_list(&unique, max)
}

/// 构造抢输让路退回的提交说明：只写冲突原因与文件（找回指引交由 `aigit status` / `aigit-agent` 统一展示，
/// 不重复写“内容没丢 / git show”），再空一行放 `Aigit-Multi-Yield` 尾注。
pub fn format_yield_message(conflicts: &[String], self_machine: &str, affected: &[&str]) -> String {
    let unique = unique_sorted_files(conflicts);
    let files = format_unique_file_list(&unique, 5);
    let mut subject =
        format!("让路：和共有主干上先到的落地改了同一处（{files}），本机这几次落地先撤下");
    if affected.len() > 1 {
        let first = &affected[0];
        let last = affected.last().unwrap();
        subject.push_str(&format!(
            "。从 {first} 到 {last} 共撤下 {} 次落地，包括这段中后来落下的修改",
            affected.len()
        ));
    }
    if unique.len() > 5 {
        let all = unique.join("、");
        format!("{subject}\n\n冲突文件：{all}\n\n{YIELD_TRAILER_KEY}: {self_machine}")
    } else {
        format!("{subject}\n\n{YIELD_TRAILER_KEY}: {self_machine}")
    }
}

/// 从排队说明或提交说明里识别 `Aigit-Multi-Yield: <机器号>`（全包唯一一处）。
///
/// 由内核追加的退回尾注和让路标记同在最后一段。
pub fn yield_machine(message: &str) -> Option<&str> {
    message
        .trim_end()
        .lines()
        .rev()
        .take_while(|line| !line.trim().is_empty())
        .find_map(|line| {
            line.strip_prefix(YIELD_PREFIX)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
}

/// 判断一段说明文字是否带有本机的让路退回标记。
pub fn is_own_yield_message(message: &str, self_machine: &str) -> bool {
    yield_machine(message) == Some(self_machine)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trunk_segment::{is_own_yield_commit, is_rollback_commit};

    #[test]
    fn yield_message_recognizes_only_the_final_trailer_paragraph() {
        let conflicts = vec!["b.txt".into(), "a.txt".into(), "a.txt".into()];
        let msg = format_yield_message(&conflicts, "m-123", &[]);
        assert_eq!(
            msg,
            "让路：和共有主干上先到的落地改了同一处（a.txt、b.txt），本机这几次落地先撤下\n\n\
             Aigit-Multi-Yield: m-123"
        );
        assert!(!msg.contains("内容没丢"));
        assert!(!msg.contains("git show"));
        assert!(is_own_yield_message(&msg, "m-123"));
        assert!(!is_own_yield_message(&msg, "m-other"));

        assert!(!is_rollback_commit(&msg));
        assert!(!is_own_yield_commit(&msg, "m-123"));
        let separated = format!("{msg}\n\nAigit-Rollback: 11111111");
        assert_eq!(yield_machine(&separated), None);
        let merged_trailer_commit = format!(
            "{msg}\nAigit-Rollback: 11111111\nAigit-Rollback-Upto: 22222222\nAigit-Revert: 1122334455667788\n"
        );
        assert!(is_rollback_commit(&merged_trailer_commit));
        assert!(is_own_yield_message(&merged_trailer_commit, "m-123"));
        assert!(is_own_yield_commit(&merged_trailer_commit, "m-123"));
        assert!(!is_own_yield_commit(&merged_trailer_commit, "m-other"));

        let quoted_in_body = "普通提交\n\n这里引用了 Aigit-Multi-Yield: m-fake\n\nAigit-Multi-Yield: m-fake\n\n后面的正文段\n";
        assert_eq!(yield_machine(quoted_in_body), None);
    }

    #[test]
    fn yield_message_lists_all_conflict_files_in_body_only_when_over_five() {
        let many_files: Vec<String> = (1..=7).map(|i| format!("f{i}.txt")).collect();
        let msg = format_yield_message(&many_files, "m1", &[]);
        assert!(
            msg.contains("（f1.txt、f2.txt、f3.txt、f4.txt、f5.txt 等 7 个）"),
            "{msg}"
        );
        assert!(
            msg.contains("\n\n冲突文件：f1.txt、f2.txt、f3.txt、f4.txt、f5.txt、f6.txt、f7.txt\n\nAigit-Multi-Yield: m1"),
            "{msg}"
        );
        assert!(!msg.contains("git show"), "{msg}");
        assert!(is_own_yield_message(&msg, "m1"));
    }

    #[test]
    fn file_list_truncates_past_five() {
        let many: Vec<String> = (1..=7).map(|i| format!("f{i}.txt")).collect();
        assert_eq!(
            format_file_list(&many, 5),
            "f1.txt、f2.txt、f3.txt、f4.txt、f5.txt 等 7 个"
        );
    }
}
