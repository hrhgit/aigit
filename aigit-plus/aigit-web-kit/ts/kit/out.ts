// 往标准输出写给人或程序看的东西：读端已关闭时安静退出 141（与 git 和 Rust 插件一致）。

const encoder = new TextEncoder();

/** 读端关闭时的退出码（128 + SIGPIPE）。 */
export const BROKEN_PIPE = 141;

function isBrokenPipe(err: unknown): boolean {
  if (err instanceof Deno.errors.BrokenPipe) return true;
  if (err && typeof err === "object") {
    const code = (err as { code?: unknown }).code;
    if (code === "EPIPE" || code === "BROKEN_PIPE") return true;
  }
  return false;
}

/** 写一行到标准输出。读端已关闭时安静以 141 退出，不写标准错误。 */
export function writeLine(text: string): void {
  const bytes = encoder.encode(`${text}\n`);
  try {
    let offset = 0;
    while (offset < bytes.length) {
      const n = Deno.stdout.writeSync(bytes.subarray(offset));
      if (n <= 0) break;
      offset += n;
    }
  } catch (err) {
    if (isBrokenPipe(err)) {
      Deno.exit(BROKEN_PIPE);
    }
    writeStderr(
      `写标准输出出错：${err instanceof Error ? err.message : String(err)}`,
    );
  }
}

export function writeJsonLine(value: unknown): void {
  writeLine(JSON.stringify(value));
}

export function writeStderr(text: string): void {
  const bytes = encoder.encode(`${text}\n`);
  try {
    let offset = 0;
    while (offset < bytes.length) {
      const n = Deno.stderr.writeSync(bytes.subarray(offset));
      if (n <= 0) break;
      offset += n;
    }
  } catch {
    // 写标准错误失败不再抛出，避免次生崩溃。
  }
}
