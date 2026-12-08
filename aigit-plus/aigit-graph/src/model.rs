//! 依赖图的数据结构：语言、定义、引用、文件结果和查询输出。

use serde::{Deserialize, Serialize};

/// 支持用 tree-sitter 解析的语言。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Rust,
    Python,
    TypeScript,
    Tsx,
}

impl Lang {
    /// 按路径扩展名认出语言；不认识的返回 `None`。
    pub fn from_path(path: &str) -> Option<Self> {
        let name = path.rsplit('/').next().unwrap_or(path);
        let (_, ext) = name.rsplit_once('.')?;
        match ext.to_ascii_lowercase().as_str() {
            "rs" => Some(Self::Rust),
            "py" | "pyi" => Some(Self::Python),
            "ts" | "mts" | "cts" | "js" | "mjs" | "cjs" => Some(Self::TypeScript),
            "tsx" | "jsx" => Some(Self::Tsx),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
        }
    }
}

/// 定义的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DefKind {
    Fn,
    Method,
    Struct,
    Enum,
    Union,
    Trait,
    Class,
    Interface,
    Type,
    Const,
    Static,
    Var,
    Mod,
    Macro,
}

/// 文件里的一个定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Def {
    pub name: String,
    pub kind: DefKind,
    /// 1-based 行号。
    pub line: u32,
    /// 定义那一行（空白规整成单空格，不含函数体）。
    pub signature: String,
    /// 所属容器（如 `impl Foo`、`impl Trait for Foo`、`trait Bar`、`class Baz`）；顶层定义为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
}

/// 引用的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RefKind {
    Call,
    Type,
    Import,
    Value,
}

/// 文件里对一个名字的引用，按 `(name, kind)` 合并并记下行号。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ref {
    pub name: String,
    pub kind: RefKind,
    /// 1-based、升序去重后的行号。
    pub lines: Vec<u32>,
}

/// 文件标成“不知道”的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnknownReason {
    UnsupportedLanguage,
    Binary,
    ParseError,
}

impl UnknownReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedLanguage => "unsupported_language",
            Self::Binary => "binary",
            Self::ParseError => "parse_error",
        }
    }
}

/// 单个文件的解析状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    Ok,
    Unknown,
}

/// 单个文件在图里的记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileGraph {
    pub path: String,
    pub blob: String,
    pub lang: Option<Lang>,
    pub status: FileStatus,
    pub reason: Option<UnknownReason>,
    pub defs: Vec<Def>,
    pub refs: Vec<Ref>,
}

impl FileGraph {
    pub fn is_ok(&self) -> bool {
        self.status == FileStatus::Ok
    }

    pub fn is_unknown(&self) -> bool {
        self.status == FileStatus::Unknown
    }

    pub fn unsupported(path: String, blob: String) -> Self {
        Self {
            path,
            blob,
            lang: None,
            status: FileStatus::Unknown,
            reason: Some(UnknownReason::UnsupportedLanguage),
            defs: Vec::new(),
            refs: Vec::new(),
        }
    }
}

/// 建图过程的统计数字。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildStats {
    pub total_files: usize,
    pub parsed_files: usize,
    pub unknown_files: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub parsed_blobs: usize,
}

/// 某个名字的一处定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefSite {
    pub path: String,
    pub kind: DefKind,
    pub line: u32,
    pub signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
}

/// 带名字的一处定义（用于路径查询的 `defined_in`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedDefSite {
    pub name: String,
    pub path: String,
    pub kind: DefKind,
    pub line: u32,
    pub signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
}

/// 某个名字的一处引用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefSite {
    pub path: String,
    pub kind: RefKind,
    pub lines: Vec<u32>,
}

/// 带名字的一处引用（用于路径查询的 `referenced_by`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedRefSite {
    pub name: String,
    pub path: String,
    pub kind: RefKind,
    pub lines: Vec<u32>,
}

/// 按名字查询的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameQuery {
    pub name: String,
    pub defs: Vec<DefSite>,
    pub refs: Vec<RefSite>,
}

/// 按路径查询的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathQuery {
    pub path: String,
    pub exists: bool,
    pub blob: Option<String>,
    pub lang: Option<Lang>,
    /// `ok`、`unknown` 或 `missing`。
    pub status: String,
    pub reason: Option<String>,
    pub defs: Vec<Def>,
    pub refs: Vec<Ref>,
    /// 这个文件引用到的名字在其他文件里的定义。
    pub defined_in: Vec<NamedDefSite>,
    /// 其他文件里对这个文件所定义名字的引用。
    pub referenced_by: Vec<NamedRefSite>,
}

/// 标成“不知道”的文件摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnknownFile {
    pub path: String,
    pub blob: String,
    pub lang: Option<Lang>,
    pub reason: UnknownReason,
}

/// `aigit graph` 命令和 `Graph::query` 的完整 JSON 返回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryResult {
    pub ok: bool,
    pub commit: String,
    pub parser_version: u32,
    pub stats: BuildStats,
    pub names: Vec<NameQuery>,
    pub paths: Vec<PathQuery>,
    pub unknown: Vec<UnknownFile>,
}

/// 两个提交之间同名但签名变了的定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureChange {
    pub name: String,
    pub path: String,
    pub kind: DefKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    pub old_signature: String,
    pub new_signature: String,
    pub old_line: u32,
    pub new_line: u32,
}

/// 把用户传入的路径规整成 git 树的样子（`/` 分隔，去掉开头的 `./`）。
pub fn normalize_path(path: &str) -> String {
    let mut s = path.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s.trim_start_matches('/').to_string()
}
