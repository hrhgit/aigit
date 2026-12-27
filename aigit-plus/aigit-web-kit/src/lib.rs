//! 工作记录页、HTTP 和整理工作记录所需的计算。

pub mod http;
pub mod sse;
pub mod work;

pub const WORK_HTML: &str = include_str!("page/work.html");
pub const WORK_JS: &str = include_str!("page/work.js");
pub const BASE_CSS: &str = include_str!("page/base.css");
pub const WORK_CSS: &str = concat!(include_str!("page/base.css"), include_str!("page/work.css"));
