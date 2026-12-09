//! `aigit-graph`：代码里谁引用谁的共用依赖图。
//!
//! 用 tree-sitter 从 Rust、Python、TypeScript 源码里抽取定义（带种类和签名）与引用，
//! 按 git blob 号加解析器版本缓存在 `<AIGIT_DIR>/graph/`，同时提供库接口和 `aigit graph` 命令。
//! 设计见 `docs/plus/graph.md`。

mod analyze;
pub mod cache;
pub mod git;
pub mod graph;
mod index;
pub mod model;
pub mod parse;
pub mod query;
pub mod scoped;
pub mod sig;

pub use aigit_plugin_kit::{Error, Result, err};
pub use git::Repo;
pub use graph::{BuildOptions, Graph};
pub use model::{
    BuildStats, Def, DefKind, DefSite, FileGraph, FileStatus, Lang, NameQuery, NamedDefSite,
    NamedRefSite, PathQuery, QueryResult, Ref, RefForm, RefKind, RefSite, SignatureChange,
    UnknownFile, UnknownReason,
};
pub use query::diff_signatures;
pub use sig::{caller_signature, same_caller_signature};

/// 解析器版本号：语法或抽取规则变更时递增，旧缓存自动作废重算。
pub const PARSER_VERSION: u32 = 6;
