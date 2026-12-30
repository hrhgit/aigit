// 工作记录页与仓库状况页共用的 SSE 响应头与帧格式。

const encoder = new TextEncoder();

/** 没有东西推时隔多久发一个心跳注释，让断了的连接早点被发现。 */
export const SSE_KEEPALIVE_MS = 15_000;

export const SSE_HEADERS: Record<string, string> = {
  "Content-Type": "text/event-stream; charset=utf-8",
  "Cache-Control": "no-store",
  "X-Accel-Buffering": "no",
  "Connection": "keep-alive",
};

export const SSE_START_BYTES: Uint8Array = encoder.encode(
  "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n" +
    "Cache-Control: no-store\r\nX-Accel-Buffering: no\r\nConnection: keep-alive\r\n\r\n" +
    "retry: 2000\n\n",
);

export function encodeSse(text: string): Uint8Array {
  return encoder.encode(text);
}

export function sseRetry(): Uint8Array {
  return encodeSse("retry: 2000\n\n");
}

export function sseEvent(seq: number, jsonText: string): Uint8Array {
  return encodeSse(`id: ${seq}\nevent: aigit\ndata: ${jsonText}\n\n`);
}

export function sseHello(seq: number): Uint8Array {
  return encodeSse(`id: ${seq}\nevent: hello\ndata: {"seq":${seq}}\n\n`);
}

export function sseState(jsonText: string): Uint8Array {
  return encodeSse(`event: state\ndata: ${jsonText}\n\n`);
}

export function sseWork(rev: number): Uint8Array {
  return encodeSse(`event: work\ndata: {"rev":${rev}}\n\n`);
}

export function sseGap(since: number, message: string): Uint8Array {
  const payload = JSON.stringify({ since, message });
  return encodeSse(`event: gap\ndata: ${payload}\n\n`);
}

export function ssePing(): Uint8Array {
  return encodeSse(": ping\n\n");
}
