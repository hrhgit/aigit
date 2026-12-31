// `fact-message` 的严格解析、校验与目录提取。
// 与 `aigit-pro/aigit-max/aigit-max-kit/src/{message,directory}.rs` 及 `samples/cases.json` 对齐。

import {
  asObject,
  optBool,
  optInt,
  optString,
  optStringArray,
  parseJsonBytes,
  reqArray,
  reqInt,
  reqObject,
  reqString,
} from "@aigit/web-kit/kit/decode.ts";
import {
  cmpStr,
  type JsonObject,
  type JsonValue,
  KitError,
} from "@aigit/web-kit/kit/error.ts";

export const MESSAGE_FORMAT = 1;

export type TurnState = "running" | "waiting" | "done" | "failed" | "lost";

const VALID_TURN_STATES: ReadonlySet<string> = new Set([
  "running",
  "waiting",
  "done",
  "failed",
  "lost",
]);

export interface Message {
  id: string;
  clock: number;
  from_machine: string;
  from_agent: string | null;
  to_machine: string;
  to_agent: string | null;
  to_session: string | null;
  body: string;
  extensions: Record<string, JsonValue>;
}

export interface MessageState {
  format: number;
  clock: number;
  messages: Record<string, Message>;
  extensions: Record<string, JsonValue>;
}

export interface AgentSession {
  agent: string;
  session: string;
  dir: string;
  idle_since: number | null;
  title?: string;
}

export interface SessionSnapshot {
  seen_at: number;
  sessions: AgentSession[];
}

export interface DefaultAgentSnapshot {
  seen_at: number;
  agent: string | null;
}

export interface AgentCapabilities {
  models: string[];
  reasoning_efforts: string[];
}

export interface CapabilitySnapshot {
  seen_at: number;
  agents: Record<string, AgentCapabilities>;
}

export interface SharedTurn {
  agent: string;
  session: string;
  start: number;
  end: number | null;
  state: TurnState;
  text?: string;
  reply?: string;
  text_cut?: boolean;
  reply_cut?: boolean;
  dir?: string;
  last_seen?: number;
}

export interface TurnSnapshot {
  seen_at: number;
  turns: SharedTurn[];
}

export type DirectoryExtension =
  | "sessions"
  | "default_agents"
  | "capabilities"
  | "turns";

export interface DirectoryError {
  extension: DirectoryExtension;
  machine: string | null;
}

export interface Directory {
  sessions: Record<string, SessionSnapshot>;
  default_agents: Record<string, DefaultAgentSnapshot>;
  capabilities: Record<string, CapabilitySnapshot>;
  turns: Record<string, TurnSnapshot>;
  errors: DirectoryError[];
}

function reqUint(obj: JsonObject, key: string, ctx: string): number {
  const n = reqInt(obj, key, ctx);
  if (n < 0) {
    throw new KitError("json", `${ctx}.${key} 应为非负整数`);
  }
  return n;
}

function optUint(obj: JsonObject, key: string, ctx: string): number | null {
  const n = optInt(obj, key, ctx);
  if (n !== null && n < 0) {
    throw new KitError("json", `${ctx}.${key} 应为非负整数或 null`);
  }
  return n;
}

const MESSAGE_BASE_KEYS = new Set([
  "id",
  "clock",
  "from_machine",
  "from_agent",
  "to_machine",
  "to_agent",
  "to_session",
  "body",
]);

const STATE_BASE_KEYS = new Set(["format", "clock", "messages"]);

function decodeMessage(raw: unknown, ctx: string): Message {
  const obj = asObject(raw, ctx);
  const extensions: Record<string, JsonValue> = {};
  for (const k of Object.keys(obj).sort(cmpStr)) {
    if (!MESSAGE_BASE_KEYS.has(k)) {
      extensions[k] = obj[k]!;
    }
  }
  return {
    id: reqString(obj, "id", ctx),
    clock: reqUint(obj, "clock", ctx),
    from_machine: reqString(obj, "from_machine", ctx),
    from_agent: optString(obj, "from_agent", ctx),
    to_machine: reqString(obj, "to_machine", ctx),
    to_agent: optString(obj, "to_agent", ctx),
    to_session: optString(obj, "to_session", ctx),
    body: reqString(obj, "body", ctx),
    extensions,
  };
}

/** 严格解析 `MessageState` JSON 字节。缺字段或类型不符时抛出 `KitError`。 */
export function parseMessageStateBytes(bytes: Uint8Array): MessageState {
  const obj = asObject(
    parseJsonBytes(bytes, "fact-message"),
    "fact-message",
  );
  const format = reqUint(obj, "format", "fact-message");
  if (format > 0xffffffff) {
    throw new KitError("json", "fact-message.format 超出范围");
  }
  const clock = reqUint(obj, "clock", "fact-message");
  const rawMessages = reqObject(obj, "messages", "fact-message");
  const messages: Record<string, Message> = {};
  for (const id of Object.keys(rawMessages).sort(cmpStr)) {
    messages[id] = decodeMessage(
      rawMessages[id],
      `fact-message.messages.${id}`,
    );
  }
  const extensions: Record<string, JsonValue> = {};
  for (const k of Object.keys(obj).sort(cmpStr)) {
    if (!STATE_BASE_KEYS.has(k)) {
      extensions[k] = obj[k]!;
    }
  }
  return { format, clock, messages, extensions };
}

/** 校验 `MessageState`（与 `aigit-max-kit` `MessageState::validate` 一致）。返回错误消息或 null。 */
export function validateMessageState(state: MessageState): string | null {
  if (state.format !== MESSAGE_FORMAT) {
    return `消息数据格式 ${state.format} 不受支持`;
  }
  for (const [id, msg] of Object.entries(state.messages)) {
    if (
      id !== msg.id ||
      id !== `${msg.from_machine}:${msg.clock}` ||
      msg.from_machine.length === 0 ||
      msg.clock === 0 ||
      msg.clock > state.clock ||
      msg.to_machine.length === 0
    ) {
      return "消息编号与发送方信息不一致";
    }
  }
  return null;
}

function validAgentType(agent: string): boolean {
  return agent.length > 0 && !agent.includes("/") && !/\s/.test(agent);
}

function decodeSessionSnapshot(raw: unknown): SessionSnapshot | null {
  try {
    const obj = asObject(raw, "session_snapshot");
    const seen_at = reqInt(obj, "seen_at", "session_snapshot");
    if (seen_at <= 0) return null;
    const rawList = reqArray(obj, "sessions", "session_snapshot");
    const sessions: AgentSession[] = [];
    for (let i = 0; i < rawList.length; i++) {
      const item = asObject(rawList[i], `sessions[${i}]`);
      const agent = reqString(item, "agent", `sessions[${i}]`);
      const session = reqString(item, "session", `sessions[${i}]`);
      const dir = reqString(item, "dir", `sessions[${i}]`);
      const idle_since = optInt(item, "idle_since", `sessions[${i}]`);
      const title = optString(item, "title", `sessions[${i}]`);
      if (agent.length === 0 || session.length === 0 || dir.length === 0) {
        return null;
      }
      const row: AgentSession = { agent, session, dir, idle_since };
      if (title !== null) row.title = title;
      sessions.push(row);
    }
    return { seen_at, sessions };
  } catch {
    return null;
  }
}

function decodeDefaultAgentSnapshot(raw: unknown): DefaultAgentSnapshot | null {
  try {
    const obj = asObject(raw, "default_agent_snapshot");
    const seen_at = reqInt(obj, "seen_at", "default_agent_snapshot");
    if (seen_at <= 0) return null;
    const agent = optString(obj, "agent", "default_agent_snapshot");
    if (agent !== null && !validAgentType(agent)) return null;
    return { seen_at, agent };
  } catch {
    return null;
  }
}

function decodeCapabilitySnapshot(raw: unknown): CapabilitySnapshot | null {
  try {
    const obj = asObject(raw, "capability_snapshot");
    const seen_at = reqInt(obj, "seen_at", "capability_snapshot");
    if (seen_at <= 0) return null;
    const rawAgents = reqObject(obj, "agents", "capability_snapshot");
    const agents: Record<string, AgentCapabilities> = {};
    for (const agent of Object.keys(rawAgents).sort(cmpStr)) {
      if (agent.length === 0) return null;
      const capObj = asObject(rawAgents[agent], `agents.${agent}`);
      const models = optStringArray(capObj, "models", `agents.${agent}`) ?? [];
      const reasoning_efforts =
        optStringArray(capObj, "reasoning_efforts", `agents.${agent}`) ?? [];
      if (
        models.some((m) => m.length === 0) ||
        reasoning_efforts.some((r) => r.length === 0)
      ) {
        return null;
      }
      agents[agent] = { models, reasoning_efforts };
    }
    return { seen_at, agents };
  } catch {
    return null;
  }
}

function decodeTurnSnapshot(raw: unknown): TurnSnapshot | null {
  try {
    const obj = asObject(raw, "turn_snapshot");
    const seen_at = reqInt(obj, "seen_at", "turn_snapshot");
    if (seen_at <= 0) return null;
    const rawTurns = reqArray(obj, "turns", "turn_snapshot");
    const turns: SharedTurn[] = [];
    for (let i = 0; i < rawTurns.length; i++) {
      const item = asObject(rawTurns[i], `turns[${i}]`);
      const agent = reqString(item, "agent", `turns[${i}]`);
      const session = reqString(item, "session", `turns[${i}]`);
      const start = reqUint(item, "start", `turns[${i}]`);
      const end = optUint(item, "end", `turns[${i}]`);
      const state = reqString(item, "state", `turns[${i}]`);
      if (
        agent.length === 0 ||
        session.length === 0 ||
        !VALID_TURN_STATES.has(state)
      ) {
        return null;
      }
      const row: SharedTurn = {
        agent,
        session,
        start,
        end,
        state: state as TurnState,
      };
      const text = optString(item, "text", `turns[${i}]`);
      if (text !== null) row.text = text;
      const reply = optString(item, "reply", `turns[${i}]`);
      if (reply !== null) row.reply = reply;
      const text_cut = optBool(item, "text_cut", `turns[${i}]`);
      if (text_cut !== null) row.text_cut = text_cut;
      const reply_cut = optBool(item, "reply_cut", `turns[${i}]`);
      if (reply_cut !== null) row.reply_cut = reply_cut;
      const dir = optString(item, "dir", `turns[${i}]`);
      if (dir !== null) row.dir = dir;
      const last_seen = optUint(item, "last_seen", `turns[${i}]`);
      if (last_seen !== null) row.last_seen = last_seen;
      turns.push(row);
    }
    return { seen_at, turns };
  } catch {
    return null;
  }
}

function readReports<T>(
  state: MessageState,
  extension: DirectoryExtension,
  errors: DirectoryError[],
  decode: (raw: unknown) => T | null,
): Record<string, T> {
  const reports: Record<string, T> = {};
  if (!Object.prototype.hasOwnProperty.call(state.extensions, extension)) {
    return reports;
  }
  const raw = state.extensions[extension];
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    errors.push({ extension, machine: null });
    return reports;
  }
  const entries = raw as JsonObject;
  for (const machine of Object.keys(entries).sort(cmpStr)) {
    const decoded = machine.length > 0 ? decode(entries[machine]) : null;
    if (decoded !== null) {
      reports[machine] = decoded;
    } else {
      errors.push({ extension, machine });
    }
  }
  return reports;
}

/** 提取 `sessions`、`default_agents`、`capabilities`、`turns` 四个目录和逐项错误。 */
export function readMessageDirectory(state: MessageState): Directory {
  const errors: DirectoryError[] = [];
  const sessions = readReports(
    state,
    "sessions",
    errors,
    decodeSessionSnapshot,
  );
  const default_agents = readReports(
    state,
    "default_agents",
    errors,
    decodeDefaultAgentSnapshot,
  );
  const capabilities = readReports(
    state,
    "capabilities",
    errors,
    decodeCapabilitySnapshot,
  );
  const turns = readReports(state, "turns", errors, decodeTurnSnapshot);
  return { sessions, default_agents, capabilities, turns, errors };
}
