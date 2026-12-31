// 现状单按提交号缓存。消息只留单子所属机器的会话和请求。
// 与 `aigit-pro/aigit-site/src/sheets.rs` 对齐。

import { isJsonObject, parseJsonBytes } from "@aigit/web-kit/kit/decode.ts";
import {
  type JsonObject,
  type JsonValue,
  toKitError,
} from "@aigit/web-kit/kit/error.ts";
import type { Git } from "@aigit/web-kit/kit/git.ts";
import {
  type Manifest,
  type ManifestReadResult,
  readCommitsMapAsync,
  readFactAsync,
} from "./manifest.ts";
import {
  type AgentSession,
  parseMessageStateBytes,
  readMessageDirectory,
  type SharedTurn,
  validateMessageState,
} from "./message.ts";
import { parseMachineRef } from "./refs.ts";

interface Sheet {
  manifest: Manifest | null;
  forgotten: boolean;
  report: JsonValue;
  cards: JsonValue[];
  errors: string[];
}

export interface Machines {
  active: Manifest[];
  forgotten: Set<string>;
  rows: JsonValue[];
  reported: JsonValue[];
  cards: JsonValue[];
  errors: JsonValue[];
}

function sheetError(id: string, message: string): JsonObject {
  return { machine: id, what: id, message };
}

function sessionToJson(s: AgentSession): JsonObject {
  const row: JsonObject = {
    agent: s.agent,
    session: s.session,
    dir: s.dir,
    idle_since: s.idle_since,
  };
  if (s.title !== undefined) row["title"] = s.title;
  return row;
}

function turnToJson(t: SharedTurn): JsonObject {
  const row: JsonObject = {
    agent: t.agent,
    session: t.session,
    start: t.start,
    end: t.end,
    state: t.state,
  };
  if (t.text !== undefined) row["text"] = t.text;
  if (t.reply !== undefined) row["reply"] = t.reply;
  if (t.text_cut !== undefined) row["text_cut"] = t.text_cut;
  if (t.reply_cut !== undefined) row["reply_cut"] = t.reply_cut;
  if (t.dir !== undefined) row["dir"] = t.dir;
  if (t.last_seen !== undefined) row["last_seen"] = t.last_seen;
  return row;
}

function readMessageInto(sheet: Sheet, id: string, bytes: Uint8Array): void {
  let state;
  try {
    state = parseMessageStateBytes(bytes);
  } catch {
    sheet.errors.push("读不懂 fact-message");
    return;
  }
  const invalid = validateMessageState(state);
  if (invalid !== null) {
    sheet.errors.push(`fact-message：${invalid}`);
    return;
  }
  const directory = readMessageDirectory(state);
  for (const e of directory.errors) {
    sheet.errors.push(`读不懂 fact-message 的 ${e.extension} 目录`);
  }
  const turns = directory.turns[id] ?? null;
  const sessions = directory.sessions[id] ?? null;
  sheet.report = {
    machine: id,
    local: false,
    turns_at: turns ? turns.seen_at : null,
    turns: turns ? turns.turns.map(turnToJson) : null,
    sessions_at: sessions ? sessions.seen_at : null,
    sessions: sessions ? sessions.sessions.map(sessionToJson) : null,
  };
}

async function readSheetAsync(
  parsed: ManifestReadResult,
  repo: Git,
): Promise<Sheet> {
  const sheet: Sheet = {
    manifest: null,
    forgotten: false,
    report: null,
    cards: [],
    errors: [],
  };
  if (!parsed.ok) {
    sheet.errors.push(`读不懂现状单：${parsed.error.message}`);
    return sheet;
  }
  const value = parsed.value;
  if (value.kind === "forgotten") {
    sheet.forgotten = true;
    return sheet;
  }
  if (value.kind === "unsupported_format") {
    sheet.errors.push(`现状单格式 ${value.format} 不受支持`);
    return sheet;
  }
  const m = value.manifest;
  if (Object.prototype.hasOwnProperty.call(m.facts, "message")) {
    try {
      const bytes = await readFactAsync(repo, m, "message");
      readMessageInto(sheet, m.machine, bytes);
    } catch (err) {
      sheet.errors.push(toKitError(err, "manifest").message);
    }
  }
  if (Object.prototype.hasOwnProperty.call(m.facts, "card")) {
    let cards: JsonValue[] | null = null;
    try {
      const bytes = await readFactAsync(repo, m, "card");
      const data = parseJsonBytes(bytes, "fact-card");
      if (
        isJsonObject(data) &&
        data["format"] === 2 &&
        Array.isArray(data["cards"])
      ) {
        cards = data["cards"].map((card) =>
          isJsonObject(card) ? { ...card, machine: m.machine } : card
        );
      }
    } catch {
      cards = null;
    }
    if (cards !== null) {
      sheet.cards = cards;
    } else {
      sheet.errors.push("读不懂 fact-card，需要任务卡格式 2");
    }
  }
  sheet.manifest = m;
  return sheet;
}

export class Sheets {
  private readonly entries: Map<string, Sheet> = new Map();

  async readAsync(
    repo: Git,
    refs: ReadonlyMap<string, string>,
  ): Promise<Machines> {
    const machines: Array<[string, string]> = [];
    for (const [name, oid] of refs) {
      const id = parseMachineRef(name);
      if (id !== null) machines.push([id, oid]);
    }
    const missing: string[] = [];
    for (const [, oid] of machines) {
      if (!this.entries.has(oid)) missing.push(oid);
    }
    if (missing.length > 0) {
      const fresh = await readCommitsMapAsync(repo, missing);
      for (const [oid, parsed] of fresh) {
        this.entries.set(oid, await readSheetAsync(parsed, repo));
      }
    }

    const rows: JsonValue[] = [];
    const errors: JsonValue[] = [];
    const reported: JsonValue[] = [];
    const cards: JsonValue[] = [];
    const active: Manifest[] = [];
    const forgotten = new Set<string>();

    for (const [id, oid] of machines) {
      const sheet = this.entries.get(oid)!;
      if (sheet.forgotten) {
        forgotten.add(id);
        continue;
      }
      let row: JsonObject = { machine: id };
      if (sheet.manifest !== null) {
        const m = sheet.manifest;
        if (m.machine === id) {
          row = {
            machine: id,
            name: m.name,
            site: m.site,
            written: m.written,
            main: m.main,
          };
          active.push(m);
          reported.push(sheet.report);
          cards.push(...sheet.cards);
        } else {
          errors.push(sheetError(id, "现状单机器号与引用不一致"));
        }
      }
      rows.push(row);
      for (const msg of sheet.errors) {
        errors.push(sheetError(id, msg));
      }
    }
    return { active, forgotten, rows, reported, cards, errors };
  }
}
