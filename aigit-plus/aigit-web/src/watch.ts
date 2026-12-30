// 后台事件监听：直接跑内核的 `aigit events --since N --wait 30 --json`，
// 有新事件就叫醒 `Hub`，停服时立即终止在等的子进程，不登记 `aigit.onEvent`。

import fs from "node:fs";
import { aigitExe, cleanAigitEnv } from "@aigit/web-kit/kit/aigit.ts";
import { isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import type { JsonValue } from "@aigit/web-kit/kit/error.ts";
import type { Source } from "./fetch.ts";
import type { Hub } from "./hub.ts";

/** 每次 `aigit events --wait` 等多久（秒）。 */
const WAIT_SECS = "30";
/** `aigit events` 出错后退避多久再试（毫秒）。 */
const ERROR_BACKOFF_MS = 1000;
const decoder = new TextDecoder();

function isDir(p: string): boolean {
  try {
    return fs.statSync(p).isDirectory();
  } catch {
    return false;
  }
}

export class Watcher {
  private stopped = false;
  private activeChild: Deno.ChildProcess | null = null;
  private backoffWake: (() => void) | null = null;

  /** 叫停监听任务，并立即杀掉正在等待的 `aigit events --wait` 子进程。 */
  stop(): void {
    this.stopped = true;
    if (this.activeChild) {
      const child = this.activeChild;
      this.activeChild = null;
      try {
        child.kill("SIGKILL");
      } catch {
        // 进程可能已经退出
      }
    }
    if (this.backoffWake) {
      const w = this.backoffWake;
      this.backoffWake = null;
      w();
    }
  }

  /** 有页面连着时监听本机中心的新事件，直到 `stop()` 被调用。 */
  async runAsync(hub: Hub): Promise<void> {
    let at = hub.health().seq;
    while (await hub.waitForViewerAsync()) {
      if (this.stopped) break;
      const since = Math.max(at, hub.health().seq);
      const reply = await this.waitOnceAsync(hub.source, since);
      if (reply && isJsonObject(reply) && reply["ok"] !== false) {
        const next = reply["next"];
        if (typeof next === "number" && Number.isInteger(next) && next > at) {
          at = next;
          if (next > hub.health().seq) {
            hub.poke();
          }
        }
      } else {
        if (this.stopped || !isDir(hub.source.git.dataDir)) break;
        await this.sleepBackoff();
      }
    }
  }

  private sleepBackoff(): Promise<void> {
    if (this.stopped) return Promise.resolve();
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (this.backoffWake === wake) this.backoffWake = null;
        resolve();
      }, ERROR_BACKOFF_MS);
      const wake = () => {
        clearTimeout(timer);
        resolve();
      };
      this.backoffWake = wake;
    });
  }

  private async waitOnceAsync(
    source: Source,
    since: number,
  ): Promise<JsonValue | null> {
    if (this.stopped) return null;
    const cmd = new Deno.Command(aigitExe(), {
      args: [
        "events",
        "--since",
        String(since),
        "--wait",
        WAIT_SECS,
        "--json",
      ],
      cwd: source.cwd,
      env: cleanAigitEnv(),
      stdin: "null",
      stdout: "piped",
      stderr: "null",
    });
    let child: Deno.ChildProcess;
    try {
      child = cmd.spawn();
    } catch {
      return null;
    }
    this.activeChild = child;
    try {
      const out = await child.output();
      if (this.activeChild === child) this.activeChild = null;
      try {
        return JSON.parse(decoder.decode(out.stdout)) as JsonValue;
      } catch {
        return null;
      }
    } catch {
      if (this.activeChild === child) this.activeChild = null;
      return null;
    }
  }
}
