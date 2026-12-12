//! 抢输让路退回的提交说明构造与 `Aigit-Multi-Yield` 唯一识别入口（含旧格式兼容）。

use crate::short_id;
use std::collections::BTreeSet;

/// 同步程序让路退回的识别行键名。
pub const YIELD_TRAILER_KEY: &str = "Aigit-Multi-Yield";
const YIELD_PREFIX: &str = "Aigit-Multi-Yield: ";

/// 格式化文件名列表（去重排序，最多列 `max` 个，超出写 `等 N 个`）。
pub fn format_file_list(files: &[String], max: usize) -> String {
    let unique: Vec<&str> = files
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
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

/// 构造抢输让路退回的提交说明：标题一行、空一行写正文（带原落地提交号与 `git show` 命令）、
/// 再空一行放 `Aigit-Multi-Yield` 尾注，照 git 规矩分段。
pub fn format_yield_message(
    conflicts: &[String],
    landings: &[String],
    self_machine: &str,
) -> String {
    let files = format_file_list(conflicts, 5);
    let subject =
        format!("让路：和共有主干上先到的落地改了同一处（{files}），本机这几次落地先撤下");
    let body = format_yield_body(landings);
    format!("{subject}\n\n{body}\n\n{YIELD_TRAILER_KEY}: {self_machine}")
}

fn format_yield_body(landings: &[String]) -> String {
    let mut shorts: Vec<&str> = Vec::new();
    for sha in landings {
        let s = short_id(sha);
        if !s.is_empty() && !shorts.contains(&s) {
            shorts.push(s);
        }
    }
    match shorts.len() {
        0 => "内容没丢，在原来的落地提交里，`git show <提交号>` 可看，要的话在新主干上重做"
            .to_string(),
        1 => {
            let id = shorts[0];
            format!(
                "内容没丢，在原来的落地提交 {id} 里，`git show {id}` 可看，要的话在新主干上重做"
            )
        }
        2..=5 => {
            let list = shorts.join("、");
            let args = shorts.join(" ");
            format!(
                "内容没丢，在原来的落地提交 {list} 里，`git show {args}` 可看，要的话在新主干上重做"
            )
        }
        n => {
            let list = format!("{} 等 {n} 个", shorts[..5].join("、"));
            format!(
                "内容没丢，在原来的落地提交 {list}里，`git show <提交号>` 可看，要的话在新主干上重做"
            )
        }
    }
}

/// 从排队说明或提交说明里识别 `Aigit-Multi-Yield: <机器号>`（全包唯一一处）。
///
/// 先按标准 git 尾注规则读取最后一个非空段落；未命中时走下方集中的兼容路径。
pub fn yield_machine(message: &str) -> Option<&str> {
    let trimmed = message.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    let (before_last, last) = split_last_paragraph(trimmed);
    if let Some(id) = find_yield_line(last) {
        return Some(id);
    }
    compat_yield_before_kernel_trailers(before_last, last)
}

/// 判断一段说明文字是否带有本机的让路退回标记。
pub fn is_own_yield_message(message: &str, self_machine: &str) -> bool {
    yield_machine(message) == Some(self_machine)
}

/// 兼容过渡（集中一处）：
/// 1. 当前内核 `crates/aigit-core/src/message.rs::rollback` 在调用方 `message` 后无条件追加
///    `\n\nAigit-Rollback: ...`，导致三段新格式的 `Aigit-Multi-Yield` 尾注段被隔在倒数第二段；
/// 2. 旧格式老提交把 `Aigit-Multi-Yield` 无空行贴在正文末行，内核同样在其后追加 `\n\nAigit-Rollback: ...`。
///
/// 删除条件：内核支持把调用方自定义尾注并入最后一段，且不再需要识别历史仓库里旧格式让路提交时整体删除。
fn compat_yield_before_kernel_trailers<'a>(before_last: &'a str, last: &'a str) -> Option<&'a str> {
    if before_last.is_empty() {
        return None;
    }
    let last_is_kernel_rollback = last
        .lines()
        .map(str::trim_end)
        .any(|l| l.starts_with("Aigit-Rollback: "));
    if !last_is_kernel_rollback {
        return None;
    }
    let (_, prev_para) = split_last_paragraph(before_last);
    find_yield_line(prev_para)
}

fn split_last_paragraph(text: &str) -> (&str, &str) {
    let trimmed = text.trim_end();
    let mut end_of_prev: Option<usize> = None;
    let mut start_of_last = 0usize;
    let mut pos = 0usize;
    for raw_line in trimmed.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\n', '\r']);
        if line.trim().is_empty() {
            if end_of_prev.is_none() || start_of_last <= pos {
                end_of_prev = Some(pos);
            }
            start_of_last = pos + raw_line.len();
        }
        pos += raw_line.len();
    }
    match end_of_prev {
        Some(cut) if start_of_last > 0 => (trimmed[..cut].trim_end(), &trimmed[start_of_last..]),
        _ => ("", trimmed),
    }
}

fn find_yield_line(paragraph: &str) -> Option<&str> {
    paragraph.lines().map(str::trim_end).find_map(|line| {
        let val = line.strip_prefix(YIELD_PREFIX)?.trim();
        (!val.is_empty()).then_some(val)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trunk_segment::is_rollback_commit;

    #[test]
    fn yield_message_uses_git_paragraphs_and_recognizes_new_and_legacy_formats() {
        let conflicts = vec!["b.txt".into(), "a.txt".into(), "a.txt".into()];
        let landings = vec!["1122334455667788".into()];
        let msg = format_yield_message(&conflicts, &landings, "m-123");
        assert_eq!(
            msg,
            "让路：和共有主干上先到的落地改了同一处（a.txt、b.txt），本机这几次落地先撤下\n\n\
             内容没丢，在原来的落地提交 11223344 里，`git show 11223344` 可看，要的话在新主干上重做\n\n\
             Aigit-Multi-Yield: m-123"
        );
        assert!(is_own_yield_message(&msg, "m-123"));
        assert!(!is_own_yield_message(&msg, "m-other"));

        // 1. 当前内核拼上 `\n\nAigit-Rollback:` 末段后仍能认出。
        let current_kernel_commit = format!(
            "{msg}\n\nAigit-Rollback: 11111111\nAigit-Rollback-Upto: 22222222\nAigit-Revert: 1122334455667788\n"
        );
        assert!(is_rollback_commit(&current_kernel_commit));
        assert!(is_own_yield_message(&current_kernel_commit, "m-123"));
        assert!(!is_rollback_commit(&msg));

        // 2. 未来内核把 Aigit-Multi-Yield 合进最后一段尾注后，主路径直接认出。
        let merged_trailer_commit = format!(
            "{msg}\nAigit-Rollback: 11111111\nAigit-Rollback-Upto: 22222222\nAigit-Revert: 1122334455667788\n"
        );
        assert!(is_rollback_commit(&merged_trailer_commit));
        assert!(is_own_yield_message(&merged_trailer_commit, "m-123"));

        // 3. 旧格式无空行老提交（含内核尾注段）仍能经兼容路径认出。
        let legacy_commit = "让路：和共有主干上先到的落地改了同一处（a.txt），本机这几次落地先撤下\n\
             内容没丢，在原来的落地提交里，要的话在新主干上重做。\n\
             Aigit-Multi-Yield: m-old\n\n\
             Aigit-Rollback: 11111111\nAigit-Rollback-Upto: 22222222\nAigit-Revert: 33333333\n";
        assert!(is_rollback_commit(legacy_commit));
        assert!(is_own_yield_message(legacy_commit, "m-old"));

        // 4. 正文中段随意引用（非尾注也非内核 rollback 紧前段）不误判。
        let quoted_in_body = "普通提交\n\n这里引用了 Aigit-Multi-Yield: m-fake\n\nAigit-Multi-Yield: m-fake\n\n后面的正文段\n";
        assert_eq!(yield_machine(quoted_in_body), None);
    }

    #[test]
    fn yield_body_formats_multiple_landings_and_overflow() {
        let two = format_yield_message(
            &["a.txt".into()],
            &["aaaaaaaa1111".into(), "bbbbbbbb2222".into()],
            "m1",
        );
        assert!(
            two.contains("原来的落地提交 aaaaaaaa、bbbbbbbb 里，`git show aaaaaaaa bbbbbbbb` 可看"),
            "{two}"
        );

        let six: Vec<String> = (1..=6).map(|i| format!("0000000{i}deadbeef")).collect();
        let many = format_yield_message(&["a.txt".into()], &six, "m1");
        assert!(
            many.contains("等 6 个里，`git show <提交号>` 可看"),
            "{many}"
        );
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
