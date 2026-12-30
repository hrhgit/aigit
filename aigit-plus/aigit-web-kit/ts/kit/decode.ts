// 严格 JSON 校验：必填字段缺失或类型不对直接报 `json` 错误，不能悄悄变成 undefined 或空值。

import {
  type JsonArray,
  type JsonObject,
  type JsonValue,
  KitError,
} from "./error.ts";

export function parseJson(text: string, label: string): JsonValue {
  try {
    return JSON.parse(text) as JsonValue;
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    throw new KitError("json", `解析 ${label} 失败：${msg}`);
  }
}

export function parseJsonBytes(bytes: Uint8Array, label: string): JsonValue {
  return parseJson(new TextDecoder().decode(bytes), label);
}

export function isJsonObject(v: unknown): v is JsonObject {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

export function asObject(v: unknown, ctx: string): JsonObject {
  if (!isJsonObject(v)) {
    throw new KitError("json", `${ctx} 应为 JSON 对象`);
  }
  return v;
}

export function asArray(v: unknown, ctx: string): JsonArray {
  if (!Array.isArray(v)) {
    throw new KitError("json", `${ctx} 应为 JSON 数组`);
  }
  return v as JsonArray;
}

function requirePresent(obj: JsonObject, key: string, ctx: string): JsonValue {
  if (!Object.prototype.hasOwnProperty.call(obj, key)) {
    throw new KitError("json", `${ctx} 缺少必填字段 ${key}`);
  }
  return obj[key]!;
}

export function reqString(obj: JsonObject, key: string, ctx: string): string {
  const v = requirePresent(obj, key, ctx);
  if (typeof v !== "string") {
    throw new KitError("json", `${ctx}.${key} 应为字符串`);
  }
  return v;
}

export function reqBool(obj: JsonObject, key: string, ctx: string): boolean {
  const v = requirePresent(obj, key, ctx);
  if (typeof v !== "boolean") {
    throw new KitError("json", `${ctx}.${key} 应为布尔值`);
  }
  return v;
}

export function reqInt(obj: JsonObject, key: string, ctx: string): number {
  const v = requirePresent(obj, key, ctx);
  if (typeof v !== "number" || !Number.isInteger(v)) {
    throw new KitError("json", `${ctx}.${key} 应为整数`);
  }
  return v;
}

export function reqNumber(obj: JsonObject, key: string, ctx: string): number {
  const v = requirePresent(obj, key, ctx);
  if (typeof v !== "number" || !Number.isFinite(v)) {
    throw new KitError("json", `${ctx}.${key} 应为数字`);
  }
  return v;
}

export function reqArray(obj: JsonObject, key: string, ctx: string): JsonArray {
  const v = requirePresent(obj, key, ctx);
  return asArray(v, `${ctx}.${key}`);
}

export function reqObject(
  obj: JsonObject,
  key: string,
  ctx: string,
): JsonObject {
  const v = requirePresent(obj, key, ctx);
  return asObject(v, `${ctx}.${key}`);
}

export function optString(
  obj: JsonObject,
  key: string,
  ctx: string,
): string | null {
  const v = obj[key];
  if (v === undefined || v === null) return null;
  if (typeof v !== "string") {
    throw new KitError("json", `${ctx}.${key} 应为字符串或 null`);
  }
  return v;
}

export function optInt(
  obj: JsonObject,
  key: string,
  ctx: string,
): number | null {
  const v = obj[key];
  if (v === undefined || v === null) return null;
  if (typeof v !== "number" || !Number.isInteger(v)) {
    throw new KitError("json", `${ctx}.${key} 应为整数或 null`);
  }
  return v;
}

export function optBool(
  obj: JsonObject,
  key: string,
  ctx: string,
): boolean | null {
  const v = obj[key];
  if (v === undefined || v === null) return null;
  if (typeof v !== "boolean") {
    throw new KitError("json", `${ctx}.${key} 应为布尔值或 null`);
  }
  return v;
}

export function optArray(
  obj: JsonObject,
  key: string,
  ctx: string,
): JsonArray | null {
  const v = obj[key];
  if (v === undefined || v === null) return null;
  return asArray(v, `${ctx}.${key}`);
}

export function optObject(
  obj: JsonObject,
  key: string,
  ctx: string,
): JsonObject | null {
  const v = obj[key];
  if (v === undefined || v === null) return null;
  return asObject(v, `${ctx}.${key}`);
}

export function reqStringArray(
  obj: JsonObject,
  key: string,
  ctx: string,
): string[] {
  const arr = reqArray(obj, key, ctx);
  return arr.map((item, idx) => {
    if (typeof item !== "string") {
      throw new KitError("json", `${ctx}.${key}[${idx}] 应为字符串`);
    }
    return item;
  });
}

export function optStringArray(
  obj: JsonObject,
  key: string,
  ctx: string,
): string[] | null {
  const arr = optArray(obj, key, ctx);
  if (arr === null) return null;
  return arr.map((item, idx) => {
    if (typeof item !== "string") {
      throw new KitError("json", `${ctx}.${key}[${idx}] 应为字符串`);
    }
    return item;
  });
}

/** 读出字段作为 JSON 值，缺失时返回 null（只用于允许省略且按 null 透传的视图字段）。 */
export function fieldOrNull(obj: JsonObject, key: string): JsonValue {
  const v = obj[key];
  return v === undefined ? null : v;
}
