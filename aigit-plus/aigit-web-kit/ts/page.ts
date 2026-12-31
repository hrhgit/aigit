// 工作记录页与基础样式的静态页面资源，编译时直接嵌入单文件程序。

import baseCss from "../page/base.css" with { type: "text" };
import workCssPart from "../page/work.css" with { type: "text" };
import workHtml from "../page/work.html" with { type: "text" };
import workJs from "../page/work.js" with { type: "text" };

export const BASE_CSS: string = baseCss;
export const WORK_HTML: string = workHtml;
export const WORK_JS: string = workJs;
export const WORK_CSS: string = baseCss + workCssPart;
