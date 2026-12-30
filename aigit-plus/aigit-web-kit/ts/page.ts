// 与 Rust 版 aigit-site 共用 `../src/page/` 中的静态页面资源，编译时直接嵌入单文件程序。

import baseCss from "../src/page/base.css" with { type: "text" };
import workCssPart from "../src/page/work.css" with { type: "text" };
import workHtml from "../src/page/work.html" with { type: "text" };
import workJs from "../src/page/work.js" with { type: "text" };

export const BASE_CSS: string = baseCss;
export const WORK_HTML: string = workHtml;
export const WORK_JS: string = workJs;
export const WORK_CSS: string = baseCss + workCssPart;
