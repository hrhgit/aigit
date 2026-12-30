// 跑 `aigit` 子进程：统一清掉 git 仓库定位变量、带超时收集 JSON 回答。

import {
  runAigitAsync as kitRunAigitAsync,
  type TellExec,
} from "@aigit/web-kit/kit/aigit.ts";
import { isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import { isCode, type JsonValue } from "@aigit/web-kit/kit/error.ts";

const decoder = new TextDecoder();

/** 一条命令的结果：读成的 JSON，或者出错的那句话。 */
export type Fetched =
  | { ok: true; value: JsonValue }
  | { ok: false; error: string };

/** 一条 aigit 命令跑完的样子：退出码是不是 0、读成的 JSON（不是 JSON 是 null）、标准错误。 */
export interface Ran {
  what: string;
  ok: boolean;
  value: JsonValue;
  stderr: string;
}

/** 没成时的那句话：命令自己的 `message`，没有就是标准错误。 */
export function ranMessage(ran: Ran): string {
  if (isJsonObject(ran.value)) {
    const m = ran.value["message"];
    if (typeof m === "string" && m.trim().length > 0) return m;
  }
  const err = ran.stderr.trim();
  if (err.length === 0) {
    return isJsonObject(ran.value) ? "" : "输出不是 JSON";
  }
  return err;
}

export function ranIntoJson(ran: Ran): Fetched {
  if (ran.ok && isJsonObject(ran.value) && ran.value["ok"] !== false) {
    return { ok: true, value: ran.value };
  }
  const msg = ranMessage(ran);
  return {
    ok: false,
    error: `${ran.what}：${msg.length === 0 ? "退出码不是 0，没说原因" : msg}`,
  };
}

function pluginStatusEnv(
  args: readonly string[],
): Record<string, string | undefined> | undefined {
  // 单独问派工状态时需要 running，汇总模式只给警报。
  if (args.length === 2 && args[0] === "dispatch" && args[1] === "status") {
    return { AIGIT_IN_PLUGIN_STATUS: undefined };
  }
  if (args.length >= 2 && args[1] === "status") {
    return { AIGIT_IN_PLUGIN_STATUS: "1" };
  }
  return undefined;
}

/** 跑一条 aigit（`args` 后面自己加 `--json`），最多等 `timeoutMs`。 */
export async function aigitJsonAsync(
  cwd: string,
  args: readonly string[],
  timeoutMs: number,
): Promise<Fetched> {
  const ran = await runAigitAsync(cwd, args, undefined, timeoutMs);
  if (!ran.ok) return { ok: false, error: ran.error };
  return ranIntoJson(ran.ran);
}

/**
 * 跑一条 aigit（`args` 后面自己加 `--json`），`input` 写进它的标准输入，最多等 `timeoutMs`。
 * 没能跑起来、超时返回 `{ ok: false, error }`；跑完了不管成没成都返回 `{ ok: true, ran }`。
 */
export async function runAigitAsync(
  cwd: string,
  args: readonly string[],
  input: Uint8Array | undefined,
  timeoutMs: number,
): Promise<{ ok: true; ran: Ran } | { ok: false; error: string }> {
  const what = `aigit ${args.join(" ")}`;
  try {
    const out = await kitRunAigitAsync(
      cwd,
      [...args, "--json"],
      input,
      timeoutMs,
      pluginStatusEnv(args),
    );
    let value: JsonValue = null;
    try {
      value = JSON.parse(decoder.decode(out.stdout)) as JsonValue;
    } catch {
      value = null;
    }
    return {
      ok: true,
      ran: { what, ok: out.ok, value, stderr: out.stderr },
    };
  } catch (err) {
    if (isCode(err, "timeout")) {
      return {
        ok: false,
        error: `${what}：超过 ${Math.floor(timeoutMs / 1000)} 秒没结束，停掉了`,
      };
    }
    const msg = err instanceof Error ? err.message : String(err);
    return { ok: false, error: `${what}：${msg}` };
  }
}

/** 跑一条原样参数的 aigit（不额外拼接 `--json`，供 `sendTellAsync` 等使用）。 */
export async function runAigitRawAsync(
  cwd: string,
  args: readonly string[],
  input: Uint8Array | undefined,
  timeoutMs: number,
): Promise<TellExec> {
  const what = `aigit ${args.join(" ")}`;
  try {
    const out = await kitRunAigitAsync(cwd, args, input, timeoutMs);
    return { ok: out.ok, stdout: out.stdout, stderr: out.stderr };
  } catch (err) {
    if (isCode(err, "timeout")) {
      throw new Error(
        `${what}：超过 ${Math.floor(timeoutMs / 1000)} 秒没结束，停掉了`,
      );
    }
    const msg = err instanceof Error ? err.message : String(err);
    throw new Error(`${what}：${msg}`);
  }
}
