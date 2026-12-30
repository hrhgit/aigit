// 页面连接时核对插件快照。依据变化或到了常规刷新时间，快照用不上才运行插件命令。

import fs from "node:fs";
import path from "node:path";
import { PluginLocator } from "@aigit/web-kit/kit/aigit.ts";
import { isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import { cmpStr, type JsonValue } from "@aigit/web-kit/kit/error.ts";
import {
  inspectSnapshot,
  SNAPSHOT_FILE,
  type SnapshotInspection,
} from "@aigit/web-kit/kit/snapshot.ts";
import { type Fetched, type Ran, ranIntoJson, runAigitAsync } from "../cmd.ts";
import { NAME } from "../constants.ts";
import type { Source } from "../fetch.ts";

/** 不登记在 `aigit.status` 里也要问一问的插件（比如合并驱动只登记在 git 的配置里）。 */
export const KNOWN_PLUGINS: readonly string[] = [
  "agent",
  "test",
  "crosscheck",
  "bigfile",
  "mergedriver",
];

/** 一个插件问到的情况。 */
export type PluginState =
  | { kind: "missing" }
  | { kind: "failed"; error: string }
  | { kind: "ok"; value: JsonValue };

interface CachedPlugin {
  executable: string | null;
  inspection: SnapshotInspection | null;
  state: PluginState;
}

function statesEqual(a: PluginState, b: PluginState): boolean {
  if (a.kind !== b.kind) return false;
  if (a.kind === "missing") return true;
  if (a.kind === "failed" && b.kind === "failed") return a.error === b.error;
  if (a.kind === "ok" && b.kind === "ok") {
    return JSON.stringify(a.value) === JSON.stringify(b.value);
  }
  return false;
}

function inspectionsEqual(
  a: SnapshotInspection | null,
  b: SnapshotInspection | null,
): boolean {
  if (a === null || b === null) return a === b;
  if (a.signature !== b.signature) return false;
  if (a.answer === null || b.answer === null) return a.answer === b.answer;
  return JSON.stringify(a.answer) === JSON.stringify(b.answer);
}

export class PluginCache {
  private readonly items: Map<string, CachedPlugin> = new Map();

  states(): Map<string, PluginState> {
    const out = new Map<string, PluginState>();
    for (const name of [...this.items.keys()].sort(cmpStr)) {
      const p = this.items.get(name)!;
      out.set(name, p.state);
    }
    return out;
  }

  get(name: string): CachedPlugin | undefined {
    return this.items.get(name);
  }

  keys(): string[] {
    return [...this.items.keys()].sort(cmpStr);
  }

  retain(keep: ReadonlySet<string>): boolean {
    let changed = false;
    for (const name of [...this.items.keys()]) {
      if (!keep.has(name)) {
        this.items.delete(name);
        changed = true;
      }
    }
    return changed;
  }

  store(name: string, plugin: CachedPlugin): boolean {
    const old = this.items.get(name);
    const changed = !old || !statesEqual(old.state, plugin.state);
    this.items.set(name, plugin);
    return changed;
  }
}

/** 这两条命令有额外字段，普通 status 的回答不适用。 */
function acceptsSnapshot(name: string): boolean {
  return name !== "agent" && name !== "card";
}

/** 插件虽然回报 installed: false，只要它有活跃警报或留存话，就不按 Missing 丢弃。 */
export function pluginHasLiveState(v: JsonValue): boolean {
  if (!isJsonObject(v)) return false;
  const nonEmpty = (k: string): boolean => {
    const arr = v[k];
    return Array.isArray(arr) && arr.length > 0;
  };
  return nonEmpty("alarms") || nonEmpty("held");
}

function toPluginState(status: Fetched): PluginState {
  if (!status.ok) return { kind: "failed", error: status.error };
  if (
    isJsonObject(status.value) &&
    status.value["installed"] === false &&
    !pluginHasLiveState(status.value)
  ) {
    return { kind: "missing" };
  }
  return { kind: "ok", value: status.value };
}

function isFile(p: string): boolean {
  try {
    return fs.statSync(p).isFile();
  } catch {
    return false;
  }
}

/** 只问登记了 status 的插件和已知支持 status 的程序。 */
async function pluginNamesAsync(source: Source): Promise<Set<string>> {
  const names = new Set<string>(KNOWN_PLUGINS);
  const listed = await source.jsonAsync(["plugin", "ls"]);
  if (listed.ok && isJsonObject(listed.value)) {
    const plugins = listed.value["plugins"];
    if (Array.isArray(plugins)) {
      for (const p of plugins) {
        if (
          isJsonObject(p) &&
          p["point"] === "status" &&
          typeof p["name"] === "string" &&
          p["name"].length > 0
        ) {
          names.add(p["name"]);
        }
      }
    }
  }
  names.delete(NAME);
  return names;
}

const encoder = new TextEncoder();

async function pluginCommandAsync(
  source: Source,
  name: string,
  getCards: (() => Promise<Fetched>) | null,
): Promise<PluginState> {
  const queryCards = () =>
    source.jsonAsync(["card", "status", "--all-machines"]);
  let status: Fetched;
  if (name === "agent" || name === "bigfile") {
    status = await source.jsonAsync([name, "status", "--summary"]);
  } else if (name === "card") {
    status = await (getCards ? getCards() : queryCards());
  } else if (name === "dispatch") {
    const cardAnswer = getCards ? await getCards() : null;
    if (
      cardAnswer &&
      cardAnswer.ok &&
      isJsonObject(cardAnswer.value) &&
      cardAnswer.value["installed"] !== false &&
      Array.isArray(cardAnswer.value["sent"])
    ) {
      const input = encoder.encode(JSON.stringify(cardAnswer.value));
      const ran = await runAigitAsync(
        source.cwd,
        ["dispatch", "status", "--from-card"],
        input,
        source.timeoutMs,
      );
      status = ran.ok ? ranIntoJson(ran.ran) : { ok: false, error: ran.error };
    } else {
      status = await source.jsonAsync(["dispatch", "status"]);
    }
  } else {
    status = await source.jsonAsync([name, "status"]);
  }
  return toPluginState(status);
}

export async function refreshPluginsAsync(
  source: Source,
  cache: PluginCache,
  full: boolean,
): Promise<boolean> {
  let changed = false;
  let names: string[];
  if (full) {
    const set = await pluginNamesAsync(source);
    if (cache.retain(set)) changed = true;
    names = [...set].sort(cmpStr);
  } else {
    // 定时核对只看已知插件。插件登记和无快照插件的状态走常规刷新。
    names = cache.keys().filter((name) => {
      if (!acceptsSnapshot(name)) return false;
      const plugin = cache.get(name)!;
      return (
        plugin.inspection !== null ||
        isFile(path.join(source.git.dataDir, name, SNAPSHOT_FILE))
      );
    });
  }
  if (names.length === 0) return changed;

  const locator = PluginLocator.load(source.git);
  // 两个并行查询只取一次任务卡。派工只需等这份回答，无需等其他插件。
  const share = full && names.includes("card") && locator.find("card") !== null;
  let cardsPromise: Promise<Fetched> | null = null;
  const getCards = share
    ? () => {
      if (!cardsPromise) {
        cardsPromise = source.jsonAsync(["card", "status", "--all-machines"]);
      }
      return cardsPromise;
    }
    : null;

  const pending: Array<Promise<[string, CachedPlugin]>> = [];
  for (const name of names) {
    const executable = locator.find(name);
    const inspection = executable !== null && acceptsSnapshot(name)
      ? inspectSnapshot(
        source.git,
        path.join(source.git.dataDir, name),
        executable,
      )
      : null;
    if (!full) {
      const old = cache.get(name);
      if (
        old &&
        old.executable === executable &&
        inspectionsEqual(old.inspection, inspection)
      ) {
        continue;
      }
    }

    let immediate: PluginState | null = null;
    if (executable === null) {
      immediate = { kind: "missing" };
    } else if (inspection?.answer) {
      const ran: Ran = {
        what: `aigit ${name} status`,
        ok: true,
        value: inspection.answer,
        stderr: "",
      };
      immediate = toPluginState(ranIntoJson(ran));
    }

    if (immediate !== null) {
      if (cache.store(name, { executable, inspection, state: immediate })) {
        changed = true;
      }
    } else {
      pending.push(
        pluginCommandAsync(source, name, getCards).then((state) => [
          name,
          { executable, inspection, state },
        ]),
      );
    }
  }

  const results = await Promise.all(pending);
  for (const [name, plugin] of results) {
    if (cache.store(name, plugin)) changed = true;
  }
  return changed;
}
