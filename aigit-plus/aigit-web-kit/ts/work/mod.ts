// 整理工作记录：git 共享距离计算、未共享提交列表，以及 re-export。

import type { JsonValue } from "../kit/error.ts";
import { isJsonObject } from "../kit/decode.ts";
import { type Git, gitOutText, MAIN_REF } from "../kit/git.ts";
import { distanceKey } from "./build.ts";

export { buildWork, distanceKey, type WorkInput } from "./build.ts";
export {
  type Change,
  Changes,
  Commits,
  type Landing,
  makeChange,
} from "./log.ts";

export async function unsharedAsync(
  git: Git,
  shared: string,
): Promise<string[] | null> {
  try {
    const out = await git.runAsync(["rev-list", `${shared}..${MAIN_REF}`]);
    if (out.code !== 0) return null;
    const text = gitOutText(out);
    return text.length === 0 ? [] : text.split(/\r?\n/);
  } catch {
    return null;
  }
}

async function distanceAsync(
  git: Git,
  main: string,
  shared: string,
): Promise<JsonValue> {
  try {
    const out = await git.runAsync([
      "rev-list",
      "--left-right",
      "--count",
      `${main}...${shared}`,
    ]);
    if (out.code !== 0) return null;
    const parts = gitOutText(out).split(/\s+/);
    const ahead = Number(parts[0]);
    const behind = Number(parts[1]);
    if (
      parts.length >= 2 &&
      Number.isInteger(ahead) && ahead >= 0 &&
      Number.isInteger(behind) && behind >= 0
    ) {
      return { ahead, behind };
    }
    return null;
  } catch {
    return null;
  }
}

/** 每台机器的主干和共有主干差几次。提交不在本机的算不出来，记成 null。 */
export async function measureAsync(
  git: Git,
  machines: readonly JsonValue[],
  shared: string | null,
  known: Map<string, JsonValue>,
): Promise<void> {
  const next = new Map<string, JsonValue>();
  for (const m of machines) {
    if (!isJsonObject(m)) continue;
    const main = m["main"];
    if (typeof main !== "string" || shared === null) continue;
    const key = distanceKey(main, shared);
    if (next.has(key)) continue;
    const cached = known.get(key);
    if (cached !== undefined && cached !== null) {
      next.set(key, cached);
    } else {
      next.set(key, await distanceAsync(git, main, shared));
    }
  }
  known.clear();
  for (const [k, v] of next) known.set(k, v);
}
