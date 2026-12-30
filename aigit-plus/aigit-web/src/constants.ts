// aigit-web 插件常量：插件名、登记点与依赖插件。

import type { Point } from "@aigit/web-kit/kit/aigit.ts";

/** 插件名。 */
export const NAME = "web";

/** `install` / `uninstall` 登记的钩子点清单（安装、卸载、`status` 与 `--help` 共用）。 */
export const REGISTER_POINTS: readonly Point[] = ["status"];

/** 运行 `aigit-web` 之前必须已安装并启用的插件。 */
export const REQUIRED_PLUGINS: readonly string[] = ["card"];
