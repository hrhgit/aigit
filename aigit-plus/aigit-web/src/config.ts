// 配置：都在 git 配置的 `aigit-web.*` 里，都有默认值。

import { KitError } from "@aigit/web-kit/kit/error.ts";
import type { Git } from "@aigit/web-kit/kit/git.ts";
import { formatSocketAddr, parseHostPort } from "@aigit/web-kit/http.ts";

/** 默认听的地址：只听本机。 */
export const DEFAULT_LISTEN = "127.0.0.1:7171";
/** 默认隔多少秒重看一次没有事件的变化（插件的状态、会话忙闲）。 */
export const DEFAULT_REFRESH = 10;
/** 页面上列最近多少次落地。 */
export const DEFAULT_LANDINGS = 15;

export interface ListenAddr {
  hostname: string;
  port: number;
  text: string;
}

export interface Config {
  /** 听的地址，只能是本机。 */
  listen: ListenAddr;
  /** 没有事件时隔多少秒重看一次；0 不看。 */
  refresh: number;
  /** 最近的落地列几次。 */
  landings: number;
}

function parseNonNegInt(
  key: string,
  raw: string | null,
  fallback: number,
): number {
  if (raw === null) return fallback;
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) {
    throw new KitError(
      "config",
      `${key} 要是一个不小于 0 的整数，现在是 ${raw}`,
    );
  }
  const n = Number(trimmed);
  if (!Number.isSafeInteger(n) || n < 0) {
    throw new KitError(
      "config",
      `${key} 要是一个不小于 0 的整数，现在是 ${raw}`,
    );
  }
  return n;
}

export function loadConfig(git: Git): Config {
  const listenRaw = git.config("aigit-web.listen");
  const listen = parseListen(listenRaw ?? DEFAULT_LISTEN);
  const refresh = parseNonNegInt(
    "aigit-web.refresh",
    git.config("aigit-web.refresh"),
    DEFAULT_REFRESH,
  );
  const landings = parseNonNegInt(
    "aigit-web.landings",
    git.config("aigit-web.landings"),
    DEFAULT_LANDINGS,
  );
  return { listen, refresh, landings };
}

function parseIpv4(host: string): number[] | null {
  const parts = host.split(".");
  if (parts.length !== 4) return null;
  const out: number[] = [];
  for (const p of parts) {
    if (!/^\d+$/.test(p)) return null;
    if (p.length > 1 && p.startsWith("0")) return null;
    const n = Number(p);
    if (!Number.isInteger(n) || n < 0 || n > 255) return null;
    out.push(n);
  }
  return out;
}

function isIpv6Loopback(host: string): boolean {
  const lower = host.toLowerCase();
  if (lower === "::1") return true;
  if (/^(0{1,4}:){7}0{0,3}1$/.test(lower)) return true;
  return false;
}

function isLikelyIpv6(host: string): boolean {
  return host.includes(":") && /^[0-9a-fA-F:.]+$/.test(host);
}

/**
 * 读 `aigit-web.listen`：`地址:端口`，或只写端口。不是本机的地址拒绝：
 * 开到网络上要令牌，这一版不做（见 `docs/plus/web.md`）。
 */
export function parseListen(raw: string): ListenAddr {
  const text = raw.trim();
  if (/^\d+$/.test(text)) {
    const port = Number(text);
    if (Number.isInteger(port) && port >= 0 && port <= 65535) {
      return { hostname: "127.0.0.1", port, text: `127.0.0.1:${port}` };
    }
    throw new KitError(
      "config",
      `aigit-web.listen 要写成 地址:端口，现在是 ${text}`,
    );
  }
  const parsed = parseHostPort(text);
  if (!parsed || parsed.hostname.length === 0) {
    throw new KitError(
      "config",
      `aigit-web.listen 要写成 地址:端口，现在是 ${text}`,
    );
  }
  const { hostname, port } = parsed;
  if (hostname.toLowerCase() === "localhost") {
    return { hostname: "127.0.0.1", port, text: `127.0.0.1:${port}` };
  }
  const ipv4 = parseIpv4(hostname);
  if (ipv4 !== null) {
    if (ipv4[0] === 127) {
      return { hostname, port, text: formatSocketAddr(hostname, port) };
    }
    throw new KitError(
      "not_local",
      `aigit-web.listen 只能是本机的地址（比如 127.0.0.1:7171），现在是 ${text}；别的机器上看用 ssh -L 转发`,
    );
  }
  if (isLikelyIpv6(hostname)) {
    if (isIpv6Loopback(hostname)) {
      return { hostname: "::1", port, text: `[::1]:${port}` };
    }
    throw new KitError(
      "not_local",
      `aigit-web.listen 只能是本机的地址（比如 127.0.0.1:7171），现在是 ${text}；别的机器上看用 ssh -L 转发`,
    );
  }
  if (/^[A-Za-z0-9.-]+$/.test(hostname)) {
    throw new KitError(
      "not_local",
      `aigit-web.listen 只能是本机的地址（比如 127.0.0.1:7171），现在是 ${text}；别的机器上看用 ssh -L 转发`,
    );
  }
  throw new KitError(
    "config",
    `aigit-web.listen 要写成 地址:端口，现在是 ${text}`,
  );
}
