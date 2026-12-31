// 多机现状单（格式 2）和 `aigit-part` 分块的严格解析与只读读取。
// 与 `aigit-pro/aigit-multi-kit/src/manifest.rs` 及 `samples/cases.json` 对齐。

import {
  asObject,
  optBool,
  optObject,
  optString,
  optStringArray,
  parseJsonBytes,
  reqInt,
  reqObject,
  reqString,
  reqStringArray,
} from "@aigit/web-kit/kit/decode.ts";
import {
  cmpStr,
  isOid,
  type JsonObject,
  KitError,
  toKitError,
} from "@aigit/web-kit/kit/error.ts";
import type { Git } from "@aigit/web-kit/kit/git.ts";

export const MANIFEST_FORMAT = 2;

const encoder = new TextEncoder();
const PART_PREFIX = encoder.encode("aigit-part ");

export interface ManifestDir {
  path: string | null;
  git_dir: string | null;
  id: string | null;
}

export interface ChangeEntry {
  latest: string | null;
  head: string | null;
  dir: ManifestDir | null;
}

export interface LandedEntry {
  change: string;
  commit: string;
}

export interface ManifestParts {
  versions: string[];
  fact_parts: Record<string, string[]>;
}

export interface Manifest {
  format: number;
  machine: string;
  name: string;
  site: string;
  written: number;
  seq: number;
  branch: string;
  main: string;
  synced_shared: string | null;
  merge_rules: string;
  changes: Record<string, ChangeEntry>;
  landed: Record<string, LandedEntry>;
  pins: string[] | null;
  facts: Record<string, string>;
  parts: ManifestParts;
  drafts_paused: boolean;
}

export interface ForgottenManifest {
  format: number;
  machine: string;
  name: string | null;
  forgotten: true;
  written: number;
  seq: number;
}

export type ParsedManifest =
  | { kind: "active"; manifest: Manifest }
  | { kind: "forgotten"; manifest: ForgottenManifest }
  | {
    kind: "unsupported_format";
    format: number;
    machine: string | null;
    written: number;
    seq: number | null;
  };

export type ManifestReadResult =
  | { ok: true; value: ParsedManifest }
  | { ok: false; error: KitError };

function startsWithBytes(
  haystack: Uint8Array,
  start: number,
  end: number,
  prefix: Uint8Array,
): boolean {
  if (end - start < prefix.length) return false;
  for (let i = 0; i < prefix.length; i++) {
    if (haystack[start + i] !== prefix[i]) return false;
  }
  return true;
}

function replaceBytes(
  input: Uint8Array,
  needle: readonly number[],
  replacement: number,
): Uint8Array {
  const nLen = needle.length;
  const out: number[] = [];
  for (let i = 0; i < input.length; i++) {
    let matched = i + nLen <= input.length;
    if (matched) {
      for (let j = 0; j < nLen; j++) {
        if (input[i + j] !== needle[j]) {
          matched = false;
          break;
        }
      }
    }
    if (matched) {
      out.push(replacement);
      i += nLen - 1;
    } else {
      out.push(input[i]!);
    }
  }
  return new Uint8Array(out);
}

/**
 * 从原始提交对象字节中提取头部 `aigit-part ` 行并按与 Rust `parts::append` 相同的顺序反转义。
 */
export function decodePartBytes(commitBytes: Uint8Array): Uint8Array {
  let pos = 0;
  let payload: Uint8Array | null = null;
  while (pos <= commitBytes.length) {
    let nl = pos;
    while (nl < commitBytes.length && commitBytes[nl] !== 0x0a) {
      nl++;
    }
    if (nl === pos) {
      // 提交头与正文之间的空行：后面不再是头。
      break;
    }
    if (startsWithBytes(commitBytes, pos, nl, PART_PREFIX)) {
      payload = commitBytes.subarray(pos + PART_PREFIX.length, nl);
      break;
    }
    if (nl >= commitBytes.length) break;
    pos = nl + 1;
  }
  if (payload === null) {
    throw new KitError("manifest", "现状单分块缺少 aigit-part");
  }
  // 最后还原 %，以免把原文中的 %00 等再次解码。
  let decoded = replaceBytes(payload, [0x25, 0x30, 0x41], 0x0a); // %0A -> \n
  decoded = replaceBytes(decoded, [0x25, 0x30, 0x44], 0x0d); // %0D -> \r
  decoded = replaceBytes(decoded, [0x25, 0x30, 0x30], 0x00); // %00 -> \0
  decoded = replaceBytes(decoded, [0x25, 0x32, 0x35], 0x25); // %25 -> %
  return decoded;
}

export function concatBytes(chunks: readonly Uint8Array[]): Uint8Array {
  let total = 0;
  for (const c of chunks) total += c.byteLength;
  const out = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) {
    out.set(c, off);
    off += c.byteLength;
  }
  return out;
}

function decodeManifestDir(obj: JsonObject, ctx: string): ManifestDir {
  return {
    path: optString(obj, "path", ctx),
    git_dir: optString(obj, "git_dir", ctx),
    id: optString(obj, "id", ctx),
  };
}

function decodeChangeEntry(raw: unknown, ctx: string): ChangeEntry {
  const obj = asObject(raw, ctx);
  const dirObj = optObject(obj, "dir", ctx);
  return {
    latest: optString(obj, "latest", ctx),
    head: optString(obj, "head", ctx),
    dir: dirObj ? decodeManifestDir(dirObj, `${ctx}.dir`) : null,
  };
}

function decodeLandedEntry(raw: unknown, ctx: string): LandedEntry {
  const obj = asObject(raw, ctx);
  return {
    change: reqString(obj, "change", ctx),
    commit: reqString(obj, "commit", ctx),
  };
}

function decodeChangeMap(
  obj: JsonObject,
  ctx: string,
): Record<string, ChangeEntry> {
  const out: Record<string, ChangeEntry> = {};
  for (const k of Object.keys(obj).sort(cmpStr)) {
    out[k] = decodeChangeEntry(obj[k], `${ctx}.${k}`);
  }
  return out;
}

function decodeLandedMap(
  obj: JsonObject,
  ctx: string,
): Record<string, LandedEntry> {
  const out: Record<string, LandedEntry> = {};
  for (const k of Object.keys(obj).sort(cmpStr)) {
    out[k] = decodeLandedEntry(obj[k], `${ctx}.${k}`);
  }
  return out;
}

function decodeStringMap(
  obj: JsonObject,
  ctx: string,
): Record<string, string> {
  const out: Record<string, string> = {};
  for (const k of Object.keys(obj).sort(cmpStr)) {
    out[k] = reqString(obj, k, ctx);
  }
  return out;
}

function decodeFactPartsMap(
  obj: JsonObject,
  ctx: string,
): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  for (const k of Object.keys(obj).sort(cmpStr)) {
    out[k] = reqStringArray(obj, k, ctx);
  }
  return out;
}

interface Offer {
  changes: Record<string, ChangeEntry>;
  landed: Record<string, LandedEntry>;
  pins: string[];
}

function parseOfferBytes(bytes: Uint8Array): Offer {
  const obj = asObject(parseJsonBytes(bytes, "versions"), "versions");
  const changesObj = reqObject(obj, "changes", "versions");
  const landedObj = reqObject(obj, "landed", "versions");
  const pins = optStringArray(obj, "pins", "versions") ?? [];
  return {
    changes: decodeChangeMap(changesObj, "versions.changes"),
    landed: decodeLandedMap(landedObj, "versions.landed"),
    pins,
  };
}

function keysEqual(a: readonly string[], b: readonly string[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

/**
 * 解析现状单 JSON；遇到不支持的格式号返回 `unsupported_format`。
 */
export async function parseManifestBytesAsync(
  bytes: Uint8Array,
  readParts: (ids: readonly string[]) => Promise<Uint8Array>,
): Promise<ParsedManifest> {
  const val = parseJsonBytes(bytes, "manifest.json");
  if (typeof val !== "object" || val === null || Array.isArray(val)) {
    throw new KitError("manifest", "现状单不是 JSON 对象");
  }
  const obj = val as JsonObject;
  const rawFmt = obj["format"];
  if (
    typeof rawFmt !== "number" ||
    !Number.isInteger(rawFmt) ||
    rawFmt < 0
  ) {
    throw new KitError("manifest", "现状单缺少整数 format 字段");
  }
  const format = rawFmt > 0xffffffff ? 0xffffffff : rawFmt;
  if (format !== MANIFEST_FORMAT) {
    return {
      kind: "unsupported_format",
      format,
      machine: typeof obj["machine"] === "string" ? obj["machine"] : null,
      written: typeof obj["written"] === "number" &&
          Number.isInteger(obj["written"])
        ? obj["written"]
        : 0,
      seq: typeof obj["seq"] === "number" && Number.isInteger(obj["seq"])
        ? obj["seq"]
        : null,
    };
  }
  if (obj["forgotten"] === true) {
    const manifest: ForgottenManifest = {
      format,
      machine: reqString(obj, "machine", "forgotten"),
      name: optString(obj, "name", "forgotten"),
      forgotten: true,
      written: reqInt(obj, "written", "forgotten"),
      seq: reqInt(obj, "seq", "forgotten"),
    };
    return { kind: "forgotten", manifest };
  }

  const machine = reqString(obj, "machine", "manifest");
  const name = reqString(obj, "name", "manifest");
  const site = reqString(obj, "site", "manifest");
  const written = reqInt(obj, "written", "manifest");
  const seq = reqInt(obj, "seq", "manifest");
  const branch = reqString(obj, "branch", "manifest");
  const main = reqString(obj, "main", "manifest");
  const synced_shared = optString(obj, "synced_shared", "manifest");
  const merge_rules = reqString(obj, "merge_rules", "manifest");
  const versions = reqStringArray(obj, "versions", "manifest");
  const rawChanges = optObject(obj, "changes", "manifest");
  if (rawChanges) decodeChangeMap(rawChanges, "manifest.changes");
  const rawLanded = optObject(obj, "landed", "manifest");
  if (rawLanded) decodeLandedMap(rawLanded, "manifest.landed");
  optStringArray(obj, "pins", "manifest");
  const rawFacts = optObject(obj, "facts", "manifest");
  const facts = rawFacts ? decodeStringMap(rawFacts, "manifest.facts") : {};
  const rawFactParts = optObject(obj, "fact_parts", "manifest");
  const fact_parts = rawFactParts
    ? decodeFactPartsMap(rawFactParts, "manifest.fact_parts")
    : {};
  const drafts_paused = optBool(obj, "drafts_paused", "manifest") ?? false;

  if (!keysEqual(Object.keys(facts), Object.keys(fact_parts))) {
    throw new KitError("manifest", "事实与分块清单不一致");
  }

  let offer: Offer;
  if (versions.length === 0) {
    offer = { changes: {}, landed: {}, pins: [] };
  } else {
    offer = parseOfferBytes(await readParts(versions));
  }

  const manifest: Manifest = {
    format,
    machine,
    name,
    site,
    written,
    seq,
    branch,
    main,
    synced_shared,
    merge_rules,
    changes: offer.changes,
    landed: offer.landed,
    pins: offer.pins.length > 0 ? offer.pins : null,
    facts,
    parts: { versions, fact_parts },
    drafts_paused,
  };
  return { kind: "active", manifest };
}

export async function readPartsAsync(
  repo: Git,
  partIds: readonly string[],
): Promise<Uint8Array> {
  if (partIds.length === 0) return new Uint8Array(0);
  for (const id of partIds) {
    if (!isOid(id)) {
      throw new KitError("git", `现状单对象读写失败：无效的对象号 ${id}`);
    }
  }
  const commits = await repo.catFileBatchAsync(partIds, "commit");
  const chunks: Uint8Array[] = [];
  for (let i = 0; i < partIds.length; i++) {
    const raw = commits[i];
    if (!raw) {
      throw new KitError("manifest", "缺少现状单分块");
    }
    chunks.push(decodePartBytes(raw));
  }
  return concatBytes(chunks);
}

/** 计算与 Git blob 相同的 SHA-1（40 位）或 SHA-256（64 位）对象号。 */
export async function gitBlobOidAsync(
  bytes: Uint8Array,
  sha256: boolean,
): Promise<string> {
  const header = encoder.encode(`blob ${bytes.byteLength}\0`);
  const full = new Uint8Array(header.byteLength + bytes.byteLength);
  full.set(header, 0);
  full.set(bytes, header.byteLength);
  const digest = await crypto.subtle.digest(
    sha256 ? "SHA-256" : "SHA-1",
    full,
  );
  const arr = new Uint8Array(digest);
  let hex = "";
  for (let i = 0; i < arr.length; i++) {
    hex += arr[i]!.toString(16).padStart(2, "0");
  }
  return hex;
}

/** 只读站点直接重组事实字节，并核对与提供方原始 Git 对象号一致。 */
export async function readFactAsync(
  repo: Git,
  manifest: Manifest,
  name: string,
): Promise<Uint8Array> {
  const partIds = manifest.parts.fact_parts[name];
  if (!partIds) {
    throw new KitError("manifest", `缺少事实 ${name} 的分块`);
  }
  const expected = manifest.facts[name];
  const bytes = await readPartsAsync(repo, partIds);
  if (!expected || !isOid(expected)) {
    throw new KitError("manifest", `事实 ${name} 的内容与对象号不一致`);
  }
  const actual = await gitBlobOidAsync(bytes, expected.length === 64);
  if (actual !== expected.toLowerCase()) {
    throw new KitError("manifest", `事实 ${name} 的内容与对象号不一致`);
  }
  return bytes;
}

/** 批量去重读取多个现状单提交，返回 `oid -> ManifestReadResult`。 */
export async function readCommitsMapAsync(
  repo: Git,
  oids: readonly string[],
): Promise<Map<string, ManifestReadResult>> {
  const unique = [...new Set(oids)].sort(cmpStr);
  const out = new Map<string, ManifestReadResult>();
  if (unique.length === 0) return out;
  const specs = unique.map((oid) => `${oid}:manifest.json`);
  const blobs = await repo.catFileBatchAsync(specs);
  for (let i = 0; i < unique.length; i++) {
    const oid = unique[i]!;
    const blob = blobs[i];
    if (!blob) {
      out.set(oid, {
        ok: false,
        error: new KitError(
          "manifest",
          `读现状单 ${oid} 失败：缺少 manifest.json`,
        ),
      });
      continue;
    }
    try {
      const parsed = await parseManifestBytesAsync(
        blob,
        (ids) => readPartsAsync(repo, ids),
      );
      out.set(oid, { ok: true, value: parsed });
    } catch (err) {
      out.set(oid, { ok: false, error: toKitError(err, "manifest") });
    }
  }
  return out;
}
