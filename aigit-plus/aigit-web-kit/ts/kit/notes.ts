// `refs/notes/aigit` 说明解析：按来源取最后一段，以及 `tests:` 段落的结果和归因提交解析。

export const NOTES_REF = "refs/notes/aigit";
export const SOURCE_TESTS = "tests";

export interface Paragraph {
  source: string;
  text: string;
}

export type TestsOutcome = "pass" | "fail" | "flaky";

export interface TestsNote {
  outcome: TestsOutcome;
  culprits: string[];
}

function isAlnum(ch: string): boolean {
  return /[\p{L}\p{N}]/u.test(ch);
}

/** 识别整行开头的 `来源: `（或全角 `来源：`）前缀。 */
function sourceHeader(line: string): string | null {
  const chars = Array.from(line);
  if (chars.length === 0 || !isAlnum(chars[0]!)) return null;
  let bytePos = chars[0]!.length;
  for (let i = 1; i < chars.length; i++) {
    const ch = chars[i]!;
    if (ch === ":") {
      const rest = line.slice(bytePos + 1);
      if (rest.length === 0 || /^\s/.test(rest)) {
        return line.slice(0, bytePos);
      }
      return null;
    }
    if (ch === "：") {
      return line.slice(0, bytePos);
    }
    if (!(isAlnum(ch) || ch === "-" || ch === "_")) {
      return null;
    }
    bytePos += ch.length;
  }
  return null;
}

interface Block {
  start: number;
  end: number;
  firstLine: string;
}

interface CurrentPara {
  source: string;
  start: number;
  end: number;
}

function flushBlock(
  note: string,
  blk: Block,
  cur: CurrentPara | null,
  out: Paragraph[],
): CurrentPara {
  const src = sourceHeader(blk.firstLine);
  if (src !== null) {
    if (cur !== null) {
      const idx = out.findIndex((p) => p.source === cur.source);
      if (idx >= 0) out.splice(idx, 1);
      out.push({
        source: cur.source,
        text: note.slice(cur.start, cur.end).trimEnd(),
      });
    }
    return { source: src, start: blk.start, end: blk.end };
  }
  if (cur !== null) {
    cur.end = blk.end;
    return cur;
  }
  return { source: "", start: blk.start, end: blk.end };
}

/** 按空行分段，同来源只留最后一段，按最后一次出现的先后排列。 */
export function latestParagraphs(note: string): Paragraph[] {
  const said: Paragraph[] = [];
  let current: CurrentPara | null = null;
  let block: Block | null = null;

  let offset = 0;
  while (offset < note.length) {
    const nl = note.indexOf("\n", offset);
    const nextOffset = nl >= 0 ? nl + 1 : note.length;
    const raw = note.slice(offset, nextOffset);
    const content = raw.replace(/[\r\n]+$/, "");
    const contentEnd = offset + content.length;
    if (content.trim().length === 0) {
      if (block !== null) {
        current = flushBlock(note, block, current, said);
        block = null;
      }
    } else if (block !== null) {
      block.end = contentEnd;
    } else {
      block = { start: offset, end: contentEnd, firstLine: content };
    }
    offset = nextOffset;
  }
  if (block !== null) {
    current = flushBlock(note, block, current, said);
  }
  if (current !== null) {
    const idx = said.findIndex((p) => p.source === current!.source);
    if (idx >= 0) said.splice(idx, 1);
    said.push({
      source: current.source,
      text: note.slice(current.start, current.end).trimEnd(),
    });
  }
  return said;
}

export function latestBySource(note: string, source: string): string | null {
  const found = latestParagraphs(note).find((p) => p.source === source);
  return found ? found.text : null;
}

function parseStructuredCulprit(line: string): string | null {
  const trimmed = line.replace(/^[-* ]+/, "");
  const lower = trimmed.toLowerCase();
  let restIdx = -1;
  if (lower.startsWith("tests-culprit:")) {
    restIdx = "tests-culprit:".length;
  } else if (lower.startsWith("culprit:")) {
    restIdx = "culprit:".length;
  } else if (lower.startsWith("culprit=")) {
    restIdx = "culprit=".length;
  } else {
    return null;
  }
  const val = trimmed.slice(restIdx).trim();
  const match = /^[0-9a-fA-F]+/.exec(val);
  if (!match) return null;
  const hex = match[0];
  return hex.length >= 7 && hex.length <= 40 ? hex.toLowerCase() : null;
}

export function parseTestsNote(note: string): TestsNote | null {
  const para = latestBySource(note, SOURCE_TESTS);
  if (para === null) return null;
  const lines = para.split(/\r?\n/).map((l) => l.trim()).filter((l) =>
    l.length > 0
  );
  const head = lines[0];
  if (!head) return null;
  const sep = head.includes(":") ? ":" : head.includes("：") ? "：" : null;
  if (!sep) return null;
  const rest = head.slice(head.indexOf(sep) + 1).trimStart();
  if (rest.startsWith("pass")) return { outcome: "pass", culprits: [] };
  if (rest.startsWith("flaky")) return { outcome: "flaky", culprits: [] };
  if (!rest.startsWith("fail")) return null;
  const culprits: string[] = [];
  for (let i = 1; i < lines.length; i++) {
    const id = parseStructuredCulprit(lines[i]!);
    if (id !== null && !culprits.includes(id)) culprits.push(id);
  }
  return { outcome: "fail", culprits };
}
