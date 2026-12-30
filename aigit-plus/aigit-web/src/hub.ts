// 服务的中间：记着看到第几个事件、现在的总览，把变化推给连着的页面。

import { lastEventAsync } from "@aigit/web-kit/kit/aigit.ts";
import { isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import {
  type JsonObject,
  type JsonValue,
  nowSecs,
} from "@aigit/web-kit/kit/error.ts";
import { writeConnAll } from "@aigit/web-kit/http.ts";
import {
  SSE_KEEPALIVE_MS,
  SSE_START_BYTES,
  sseEvent,
  sseGap,
  sseHello,
  ssePing,
  sseState,
  sseWork,
} from "@aigit/web-kit/sse.ts";
import { aigitJsonAsync } from "./cmd.ts";
import { FetchCache, type PluginState, type Source } from "./fetch.ts";
import { buildView } from "./view/mod.ts";
import { snapshotWorkAsync } from "./work/mod.ts";

/** 一次读多少个事件。 */
const PAGE = 1000;
/** 被叫醒后再等一会儿，把一阵连着来的事件合成一次。 */
const SETTLE_MS = 150;
const SNAPSHOT_POLL_MS = 1000;
const SSE_WRITE_TIMEOUT_MS = 60_000;

export type RefreshKind = "full" | "snapshots";

type Msg =
  | { kind: "event"; seq: number; text: string }
  | { kind: "state"; text: string }
  | { kind: "work"; rev: number };

class AsyncQueue<T> {
  private readonly items: T[] = [];
  private closed = false;
  private waiter: (() => void) | null = null;

  push(item: T): boolean {
    if (this.closed) return false;
    this.items.push(item);
    if (this.waiter) {
      const w = this.waiter;
      this.waiter = null;
      w();
    }
    return true;
  }

  close(): void {
    this.closed = true;
    if (this.waiter) {
      const w = this.waiter;
      this.waiter = null;
      w();
    }
  }

  isClosed(): boolean {
    return this.closed;
  }

  async nextWithTimeout(
    timeoutMs: number,
  ): Promise<
    { kind: "item"; item: T } | { kind: "timeout" } | { kind: "closed" }
  > {
    if (this.items.length > 0) {
      return { kind: "item", item: this.items.shift()! };
    }
    if (this.closed) return { kind: "closed" };
    return await new Promise((resolve) => {
      let done = false;
      const timer = setTimeout(() => {
        if (done) return;
        done = true;
        if (this.waiter === wake) this.waiter = null;
        resolve({ kind: "timeout" });
      }, timeoutMs);
      const wake = () => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        if (this.items.length > 0) {
          resolve({ kind: "item", item: this.items.shift()! });
        } else {
          resolve({ kind: "closed" });
        }
      };
      this.waiter = wake;
    });
  }
}

class Signal {
  private waiters: Set<() => void> = new Set();

  notifyAll(): void {
    const list = [...this.waiters];
    this.waiters.clear();
    for (const w of list) w();
  }

  wait(): Promise<void> {
    return new Promise((resolve) => {
      this.waiters.add(resolve);
    });
  }

  waitTimeout(ms: number): Promise<boolean> {
    if (ms <= 0) return Promise.resolve(true);
    return new Promise((resolve) => {
      let settled = false;
      const onWake = () => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        resolve(false);
      };
      const timer = setTimeout(() => {
        if (settled) return;
        settled = true;
        this.waiters.delete(onWake);
        resolve(true);
      }, ms);
      this.waiters.add(onWake);
    });
  }
}

export class Hub {
  readonly source: Source;
  private readonly refreshMs: number | null;
  private seq: number;
  private stateText: string;
  private workText: string;
  private workRev = 0;
  private turns: JsonValue = null;
  private readonly clients: Map<number, AsyncQueue<Msg>> = new Map();
  private nextClient = 1;
  private dirty = false;
  private demand: boolean;
  private refreshing = false;
  private refreshedAtMs = Date.now();
  private stopped = false;
  private readonly wake = new Signal();

  private constructor(
    source: Source,
    refreshSecs: number,
    seq: number,
    initialDemand: boolean,
    initialLoading: string,
    initialWorkRev: number,
  ) {
    this.source = source;
    this.refreshMs = refreshSecs > 0 ? refreshSecs * 1000 : null;
    this.seq = seq;
    this.stateText = initialLoading;
    this.workText = initialLoading;
    this.workRev = initialWorkRev;
    this.demand = initialDemand;
  }

  /** 从中心现在的最后一个事件起看，首份总览由后台任务整理。 */
  static async createAsync(
    source: Source,
    refreshSecs: number,
  ): Promise<[Hub, FetchCache]> {
    const seq = await lastEventAsync(source.cwd);
    const loading = JSON.stringify({
      ok: true,
      loading: true,
      seq,
      repo: source.cwd,
    });
    return [
      new Hub(source, refreshSecs, seq, true, loading, 0),
      new FetchCache(),
    ];
  }

  /** 仅供单元测试构造最小 Hub。 */
  static createForTest(source: Source, refreshSecs: number): Hub {
    return new Hub(source, refreshSecs, 0, false, "{}", 1);
  }

  private requestRefresh(): void {
    const freshFor = this.refreshMs !== null
      ? Math.min(this.refreshMs, SNAPSHOT_POLL_MS)
      : SNAPSHOT_POLL_MS;
    const expired = !this.refreshing &&
      this.clients.size === 0 &&
      Date.now() - this.refreshedAtMs >= freshFor;
    if (!this.stopped && (this.dirty || expired)) {
      this.demand = true;
      this.wake.notifyAll();
    }
  }

  state(): string {
    this.requestRefresh();
    return this.stateText;
  }

  work(): string {
    this.requestRefresh();
    return this.workText;
  }

  turn(agent: string, session: string, start: number): JsonValue | null {
    if (!Array.isArray(this.turns)) return null;
    for (const t of this.turns) {
      if (
        isJsonObject(t) &&
        t["start"] === start &&
        t["agent"] === agent &&
        t["session"] === session
      ) {
        return t;
      }
    }
    return null;
  }

  health(): { seq: number; clients: number } {
    return { seq: this.seq, clients: this.clients.size };
  }

  /** 等到有页面连着。服务被叫停时返回 false。 */
  async waitForViewerAsync(): Promise<boolean> {
    while (!this.stopped && this.clients.size === 0) {
      await this.wake.wait();
    }
    return !this.stopped;
  }

  /** 有新事件了：统一记脏；有页面连着就叫醒拿数据的任务，0 个页面连着时留给下次按需刷。 */
  poke(): void {
    if (this.stopped) return;
    this.dirty = true;
    if (this.clients.size > 0) {
      this.wake.notifyAll();
    }
  }

  /** 叫停服务：断开所有 SSE 连接并叫醒拿数据的任务让它自然退出。 */
  stop(): void {
    this.stopped = true;
    for (const q of this.clients.values()) q.close();
    this.clients.clear();
    this.wake.notifyAll();
  }

  /** 拿数据的循环：一直跑到被叫停。 */
  async runAsync(cache: FetchCache): Promise<void> {
    while (true) {
      const refresh = await this.waitForRoundAsync();
      if (refresh === null) break;
      try {
        if (refresh === "full") {
          await this.roundAsync(cache, null);
        } else {
          const plugins = await this.source.pollPluginsAsync(cache);
          if (plugins !== null) {
            await this.roundAsync(cache, plugins);
          }
        }
      } finally {
        this.finishRound(refresh);
      }
    }
  }

  finishRound(refresh: RefreshKind): void {
    if (refresh === "full") {
      this.refreshedAtMs = Date.now();
    }
    this.refreshing = false;
  }

  async waitForRoundAsync(): Promise<RefreshKind | null> {
    let immediate = false;
    while (true) {
      if (this.stopped) return null;
      if (this.demand) {
        immediate = true;
        break;
      }
      if (this.dirty && this.clients.size > 0) {
        immediate = false;
        break;
      }
      if (this.clients.size === 0) {
        await this.wake.wait();
      } else if (this.refreshMs !== null) {
        const elapsed = Date.now() - this.refreshedAtMs;
        const remaining = Math.max(0, this.refreshMs - elapsed);
        if (remaining === 0) {
          immediate = true;
          break;
        }
        const timedOut = await this.wake.waitTimeout(
          Math.min(remaining, SNAPSHOT_POLL_MS),
        );
        if (
          timedOut &&
          Date.now() - this.refreshedAtMs < this.refreshMs &&
          this.clients.size > 0 &&
          !this.stopped &&
          !this.demand &&
          !this.dirty
        ) {
          this.refreshing = true;
          return "snapshots";
        }
      } else {
        await this.wake.wait();
      }
    }

    if (!immediate) {
      const deadline = Date.now() + SETTLE_MS;
      while (!this.stopped && !this.demand) {
        const left = deadline - Date.now();
        if (left <= 0) break;
        await this.wake.waitTimeout(left);
      }
      if (this.stopped) return null;
    }

    if (this.stopped) return null;
    this.dirty = false;
    this.demand = false;
    this.refreshing = true;
    return "full";
  }

  private async roundAsync(
    cache: FetchCache,
    plugins: Map<string, PluginState> | null,
  ): Promise<void> {
    const from = this.seq;
    const { events, error } = await readEventsAsync(this.source, from, null);
    let seq = from;
    for (const e of events) {
      if (isJsonObject(e) && typeof e["seq"] === "number") {
        seq = e["seq"];
      }
      this.broadcast(
        { kind: "event", seq, text: JSON.stringify(e) },
        seq,
      );
    }
    const raw = await this.source.fetchAsync(cache, plugins);
    const now = nowSecs();
    const state = buildView(raw, now);
    state["seq"] = seq;
    state["repo"] = this.source.cwd;
    if (error !== null && Array.isArray(state["errors"])) {
      state["errors"].push({ what: "events", message: error });
    }
    const nextCmp = comparableJson(state);
    if (cache.comparable !== nextCmp) {
      cache.comparable = nextCmp;
      const text = JSON.stringify(state);
      this.stateText = text;
      this.broadcast({ kind: "state", text }, null);
    }

    const work = await snapshotWorkAsync(
      this.source,
      cache.work,
      raw,
      state,
      now,
      from,
      events,
    );
    const nextWorkCmp = comparableJson(work.view);
    this.turns = work.turns;
    if (cache.workComparable !== nextWorkCmp) {
      cache.workComparable = nextWorkCmp;
      this.workText = JSON.stringify(work.view);
      this.workRev += 1;
      this.broadcast({ kind: "work", rev: this.workRev }, null);
    }
  }

  private broadcast(msg: Msg, seq: number | null): void {
    if (seq !== null) {
      this.seq = Math.max(this.seq, seq);
    }
    for (const [id, q] of [...this.clients.entries()]) {
      if (!q.push(msg)) {
        this.clients.delete(id);
      }
    }
  }

  registerClient(): {
    id: number;
    queue: AsyncQueue<Msg>;
    seq: number;
    state: string;
    rev: number;
    release: () => void;
  } | null {
    if (this.stopped) return null;
    this.requestRefresh();
    const id = this.nextClient++;
    const queue = new AsyncQueue<Msg>();
    const wasEmpty = this.clients.size === 0;
    this.clients.set(id, queue);
    if (wasEmpty) {
      this.wake.notifyAll();
    }
    return {
      id,
      queue,
      seq: this.seq,
      state: this.stateText,
      rev: this.workRev,
      release: () => {
        this.clients.delete(id);
        queue.close();
      },
    };
  }

  /** 一个页面连上来推送：先补上 `since` 之后的事件，再给现在的总览，然后有什么推什么。 */
  async streamAsync(conn: Deno.Conn, since: number | null): Promise<void> {
    const client = this.registerClient();
    if (!client) return;
    // 在后台读取 1 字节监听对端断开：对端一关立刻关闭 queue 退出循环。
    const peerWatch = (async () => {
      const buf = new Uint8Array(1);
      try {
        while (!client.queue.isClosed()) {
          const n = await conn.read(buf);
          if (n === null) break;
        }
      } catch {
        // 对端重置或本地关闭
      } finally {
        client.queue.close();
      }
    })();

    try {
      await writeConnAll(conn, SSE_START_BYTES, SSE_WRITE_TIMEOUT_MS);
      let sent = since === null ? client.seq : Math.min(since, client.seq);
      const { events: missed, error } = await readEventsAsync(
        this.source,
        sent,
        client.seq,
      );
      for (const e of missed) {
        const s = isJsonObject(e) && typeof e["seq"] === "number"
          ? e["seq"]
          : sent;
        await writeConnAll(
          conn,
          sseEvent(s, JSON.stringify(e)),
          SSE_WRITE_TIMEOUT_MS,
        );
        sent = Math.max(sent, s);
      }
      if (error !== null) {
        await writeConnAll(conn, sseGap(sent, error), SSE_WRITE_TIMEOUT_MS);
      }
      await writeConnAll(conn, sseHello(sent), SSE_WRITE_TIMEOUT_MS);
      await writeConnAll(conn, sseState(client.state), SSE_WRITE_TIMEOUT_MS);
      await writeConnAll(conn, sseWork(client.rev), SSE_WRITE_TIMEOUT_MS);

      let lastWriteMs = Date.now();
      while (true) {
        const next = await client.queue.nextWithTimeout(500);
        if (next.kind === "closed") break;
        if (next.kind === "timeout") {
          if (Date.now() - lastWriteMs >= SSE_KEEPALIVE_MS) {
            await writeConnAll(conn, ssePing(), SSE_WRITE_TIMEOUT_MS);
            lastWriteMs = Date.now();
          }
          continue;
        }
        const msg = next.item;
        if (msg.kind === "event") {
          if (msg.seq <= sent) continue;
          await writeConnAll(
            conn,
            sseEvent(msg.seq, msg.text),
            SSE_WRITE_TIMEOUT_MS,
          );
          sent = msg.seq;
          lastWriteMs = Date.now();
        } else if (msg.kind === "state") {
          await writeConnAll(conn, sseState(msg.text), SSE_WRITE_TIMEOUT_MS);
          lastWriteMs = Date.now();
        } else {
          await writeConnAll(conn, sseWork(msg.rev), SSE_WRITE_TIMEOUT_MS);
          lastWriteMs = Date.now();
        }
      }
    } finally {
      client.release();
      try {
        conn.close();
      } catch {
        // ignore
      }
      await peerWatch;
    }
  }
}

async function readEventsAsync(
  source: Source,
  since: number,
  upto: number | null,
): Promise<{ events: JsonValue[]; error: string | null }> {
  const events: JsonValue[] = [];
  const error = await visitEventsAsync(
    source,
    since,
    upto,
    (e) => events.push(e),
  );
  return { events, error };
}

export async function visitEventsAsync(
  source: Source,
  since: number,
  upto: number | null,
  visit: (e: JsonValue) => void,
): Promise<string | null> {
  let from = since;
  while (true) {
    if (upto !== null && from >= upto) return null;
    const size = upto === null ? PAGE : Math.min(PAGE, upto - from);
    const res = await aigitJsonAsync(
      source.cwd,
      ["events", "--since", String(from), "--limit", String(size)],
      source.timeoutMs,
    );
    if (!res.ok) return res.error;
    const list = isJsonObject(res.value) && Array.isArray(res.value["events"])
      ? res.value["events"]
      : null;
    if (!list) return null;
    for (const e of list) {
      const seq = isJsonObject(e) && typeof e["seq"] === "number"
        ? e["seq"]
        : from;
      if (upto !== null && seq > upto) return null;
      from = Math.max(from, seq);
      visit(e);
    }
    if (list.length < size) return null;
  }
}

function comparableJson(v: JsonObject): string {
  const copy: JsonObject = { ...v };
  delete copy["time"];
  return JSON.stringify(copy);
}
