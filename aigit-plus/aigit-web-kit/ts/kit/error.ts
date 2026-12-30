// 错误码、时间、短编号、对象号校验与 64 位 FNV-1a 散列。

export type JsonPrimitive = string | number | boolean | null;
export type JsonValue = JsonPrimitive | JsonObject | JsonArray;
export interface JsonObject {
  [key: string]: JsonValue;
}
export type JsonArray = JsonValue[];

/** 带结构化错误码的插件错误。判断错误类型时只认 code，不比对 message。 */
export class KitError extends Error {
  readonly code: string;

  constructor(code: string, message: string) {
    super(message);
    this.name = "KitError";
    this.code = code;
  }

  toJson(): JsonObject {
    return {
      ok: false,
      error: this.code,
      message: this.message,
      data: null,
    };
  }
}

export function isCode(err: unknown, code: string): boolean {
  return err instanceof KitError && err.code === code;
}

export function toKitError(err: unknown, fallbackCode = "io"): KitError {
  if (err instanceof KitError) return err;
  if (err instanceof Error) return new KitError(fallbackCode, err.message);
  return new KitError(fallbackCode, String(err));
}

/** 现在的 Unix 秒数。 */
export function nowSecs(): number {
  return Math.floor(Date.now() / 1000);
}

/** 提交号、改动号截短给人看（最多前 8 个字符，按 Unicode 码点切）。 */
export function shortId(id: string): string {
  return takeChars(id, 8);
}

/** 按 Unicode 码点取前 n 个字符。 */
export function takeChars(text: string, maxChars: number): string {
  let count = 0;
  let i = 0;
  while (i < text.length && count < maxChars) {
    const cp = text.codePointAt(i);
    if (cp === undefined) break;
    i += cp > 0xffff ? 2 : 1;
    count++;
  }
  return text.slice(0, i);
}

/** 按 Unicode 码点计算字符数。 */
export function charCount(text: string): number {
  let count = 0;
  for (let i = 0; i < text.length;) {
    const cp = text.codePointAt(i);
    if (cp === undefined) break;
    i += cp > 0xffff ? 2 : 1;
    count++;
  }
  return count;
}

/** Unix 秒数写成 `2026-12-30 06:38:49 UTC`。 */
export function utcTime(secs: number): string {
  const s = Math.trunc(secs);
  const days = Math.floor(s / 86_400);
  const rem = s - days * 86_400;
  const z = days + 719_468;
  const era = Math.floor(z / 146_097);
  const doe = z - era * 146_097;
  const yoe = Math.floor(
    (doe - Math.floor(doe / 1460) + Math.floor(doe / 36_524) -
      Math.floor(doe / 146_096)) / 365,
  );
  const doy = doe -
    (365 * yoe + Math.floor(yoe / 4) - Math.floor(yoe / 100));
  const mp = Math.floor((5 * doy + 2) / 153);
  const day = doy - Math.floor((153 * mp + 2) / 5) + 1;
  const month = mp < 10 ? mp + 3 : mp - 9;
  const year = yoe + era * 400 + (month <= 2 ? 1 : 0);
  const h = Math.floor(rem / 3600);
  const m = Math.floor((rem % 3600) / 60);
  const sec = rem % 60;
  const pad = (n: number, w = 2) => String(n).padStart(w, "0");
  return `${pad(year, 4)}-${pad(month)}-${pad(day)} ${pad(h)}:${pad(m)}:${
    pad(sec)
  } UTC`;
}

/** 40 或 64 位十六进制 Git 对象号。 */
export function isOid(s: string): boolean {
  if (s.length !== 40 && s.length !== 64) return false;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    const hex = (c >= 48 && c <= 57) || (c >= 65 && c <= 70) ||
      (c >= 97 && c <= 102);
    if (!hex) return false;
  }
  return true;
}

/** ASCII 字典序比较（与 Rust `str::cmp` 一致，不随系统语言环境变化）。 */
export function cmpStr(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

const FNV_OFFSET_HI = 0xcbf29ce4;
const FNV_OFFSET_LO = 0x84222325;

/** 流式 64 位 FNV-1a 散列器（与 Rust `aigit_plugin_kit::util::Fnv1a64` 一致，用 32 位运算避免每字节 BigInt 分配）。 */
export class Fnv1a64 {
  private hi = FNV_OFFSET_HI;
  private lo = FNV_OFFSET_LO;

  update(bytes: Uint8Array): this {
    let hi = this.hi;
    let lo = this.lo;
    for (let i = 0; i < bytes.length; i++) {
      lo = (lo ^ bytes[i]!) >>> 0;
      // 0x00000100_000001b3 = 2^40 + 0x1b3；lo * 0x1b3 <= 435 * 2^32 < 2^41 < MAX_SAFE_INTEGER
      const loProd = lo * 0x1b3;
      const carry = Math.floor(loProd / 4294967296);
      hi = (Math.imul(hi, 0x1b3) + ((lo << 8) >>> 0) + carry) >>> 0;
      lo = loProd >>> 0;
    }
    this.hi = hi;
    this.lo = lo;
    return this;
  }

  finish(): bigint {
    return (BigInt(this.hi >>> 0) << 32n) | BigInt(this.lo >>> 0);
  }
}

export function fnv1a64(bytes: Uint8Array): bigint {
  return new Fnv1a64().update(bytes).finish();
}
