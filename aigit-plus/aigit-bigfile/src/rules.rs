//! `aigit bigfile rules`：一段给 agent 看的规范，数字按配置的上限填。

use crate::config::{Config, Limits};

/// “过了 600 行就想着拆，过了 1000 行必须拆”；关掉的那条不说，两条都关了是 `None`。
fn lines(limits: Limits) -> Option<String> {
    match (limits.warn, limits.max) {
        (0, 0) => None,
        (w, 0) => Some(format!("过了 {w} 行就想着拆")),
        (0, m) => Some(format!("过了 {m} 行必须拆")),
        (w, m) => Some(format!("过了 {w} 行就想着拆，过了 {m} 行必须拆")),
    }
}

pub fn text(cfg: &Config) -> String {
    let mut s = String::from("文件按事情分，一个文件讲一件事。");
    match (lines(cfg.code), cfg.doc) {
        (Some(code), doc) if doc == cfg.code => {
            s.push_str(&format!("手写的源码、测试和文档{code}。"))
        }
        (Some(code), doc) => {
            s.push_str(&format!("手写的源码和测试{code}"));
            match doc {
                Limits { warn: 0, max: 0 } => s.push('。'),
                Limits { warn, max } if warn > 0 && max > 0 => {
                    s.push_str(&format!("；文档是 {warn} 行和 {max} 行。"))
                }
                d => s.push_str(&format!("；文档{}。", lines(d).unwrap_or_default())),
            }
        }
        (None, doc) => {
            if let Some(d) = lines(doc) {
                s.push_str(&format!("文档{d}。"));
            }
        }
    }
    s.push_str(
        "函数过了 100 行也想着拆，命令分发这类一长串分支的例外。\
         新加的东西放进它所属主题的文件，没有就新开一个，不要都往最大的那个文件末尾加。\
         清单（模块列表、命令表、索引）一项一行、按名字排，两边各加一项多半落在不同的地方；\
         能按目录自动收集的，就不手写清单。拆文件单独做一次改动：只挪代码不改行为，测试数不变。",
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_text_matches_design() {
        let t = text(&Config::default());
        assert!(t.contains(
            "手写的源码和测试过了 600 行就想着拆，过了 1000 行必须拆；文档是 200 行和 300 行。"
        ));
    }

    #[test]
    fn zero_turns_a_line_off() {
        let mut cfg = Config::default();
        cfg.code.warn = 0;
        cfg.doc = Limits { warn: 0, max: 0 };
        let t = text(&cfg);
        assert!(t.contains("手写的源码和测试过了 1000 行必须拆。"), "{t}");
        assert!(!t.contains("文档是"), "{t}");
    }
}
