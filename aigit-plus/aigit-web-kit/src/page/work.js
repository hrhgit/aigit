// 工作记录：每台机器、每个会话一条线，一次请求一段。数据来自 /api/work，服务说变了才重取，不轮询。
"use strict";
{
const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => "&#" + c.charCodeAt(0) + ";");
const hm = (t) => new Date(t * 1000).toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false });
const when = (t) => t < DAY ? new Date(t * 1000).toLocaleDateString("zh-CN", { month: "numeric", day: "numeric" }) + " " + hm(t) : hm(t);
const span = (s) => s < 60 ? "不到 1 分钟" : s < 3600 ? Math.round(s / 60) + " 分钟" : s < 172800 ? (s / 3600).toFixed(1).replace(".0", "") + " 小时" : Math.round(s / 86400) + " 天";
const plain = (s) => String(s || "").replace(/\*\*|`/g, "").replace(/^#+ /gm, "").replace(/\[([^\]]+)\]\([^)]*\)/g, "$1");
const HOST = { claude: "Claude", codex: "Codex", agy: "agy", dsh: "dsh" };
const host = (h) => HOST[h] || h || "不知道是谁";
const line = (s) => plain(s).split("\n").map((l) => l.trim()).filter(Boolean);
// 别的机器多久没同步就算不知道现在的情况；开着没人动的改动多久算没人接手。
const STALE = 900, LEFT = 3600;

let D = null, NOW = 0, DAY = 0, M = [], S = [], nodes = {}, parts = [], W = 600;
let T = null, sel = null, range = "day", view = innerWidth <= 620 ? "list" : "line", find = "";
const fold = new Set(), wide = new Set(), full = new Map();
try { const s = JSON.parse(localStorage.getItem("aigit-work") || "{}"); range = s.range || range; view = s.view || view; } catch { /* 存不了就用默认的 */ }

// 页面上每一段是一个节点：号不随刷新变，选中的那一段留得住。
function load(data) {
  D = data; NOW = D.time; DAY = new Date(NOW * 1000).setHours(0, 0, 0, 0) / 1000; nodes = {};
  $("overview").hidden = $("issues").hidden = D.has_overview === false;
  $("no-conflicts").hidden = D.has_conflicts !== false;
  M = D.machines.map((m) => ({ ...m, key: "m/" + m.machine, seen: m.local ? NOW : m.written || 0, name: m.name ? m.name.replace(/\.local$/, "") : m.local ? "这台机器" : D.has_overview === false && m.machine ? m.machine.slice(0, 8) : "不知道哪台机器" }));
  M.forEach((m) => { nodes[m.key] = { kind: "machine", m, words: m.name.toLowerCase() }; });
  S = D.sessions.map((s) => ({ ...s, m: M.find((m) => m.machine === s.machine) || M[0] }));
  S.forEach((s) => {
    s.key = `${s.machine}/${s.agent}/${s.session}`;
    s.turns.forEach((q, i) => {
      q.id = `${s.key}/${q.start}/${i}`; q.s = s; q.next = s.turns[i + 1];
      q.on = q.state === "running" || q.state === "waiting";
      // 没看到结束的，画到下一次请求开始为止，没有下一次就画到最后一次看到会话动。别的机器很久没同步，就只知道到最后一次同步。
      q.stop = q.state === "running" ? (NOW - s.m.seen < STALE ? NOW : s.m.seen) : q.end ?? Math.max(q.start, Math.min(q.last_seen || q.start, q.next?.start ?? Infinity));
      q.card = s.cards.findLast((c) => c.start <= q.stop && (c.end == null || c.end >= q.start));
      q.open = s.changes.filter((c) => c.open && c.turn === q.start);
      nodes[q.id] = { kind: "turn", q };
    });
    s.changes.forEach((c) => { c.id = `${s.key}/c/${c.change}`; c.s = s; nodes[c.id] = { kind: "change", c }; });
    s.loose = s.changes.filter((c) => c.turn == null || c.landings.length).sort((a, b) => a.start - b.start);
    s.name = line(s.cards.at(-1)?.goal)[0] || line(s.title)[0] || line(s.turns.find((q) => q.text)?.text)[0] || (s.session ? "没有标题" : "来源未知");
    s.first = Math.min(...s.turns.map((q) => q.start), ...s.changes.map((c) => c.start));
    s.last = Math.max(0, ...s.turns.map((q) => q.stop), ...s.changes.map((c) => c.end));
  });
  Object.values(nodes).forEach((n) => {
    if (n.kind === "machine") return;
    const { q, c } = n, own = q || c;
    const cards = q ? [q.card].filter(Boolean) : own.s.cards.filter((card) => card.start <= c.end && (card.end == null || card.end >= c.start));
    n.words = [...cards.flatMap((card) => [card.goal, card.result, ...card.files, ...card.actual]), q?.text, q?.reply, c?.title, own.s.name, own.s.dir, ...(c?.conflict || []), ...own.landings.flatMap((l) => [l.subject, ...(l.files || [])])].join("\n").toLowerCase();
  });
  if (!nodes[sel]) sel = S.flatMap((s) => s.turns).sort((a, b) => b.on - a.on || b.start - a.start)[0]?.id || S.flatMap((s) => s.changes).sort((a, b) => b.end - a.end)[0]?.id || M[0]?.key;
}

const at = () => T ?? NOW;
// 看过去时，那一刻落在起止之间的就是在做，不管它后来怎么结束。
const doing = (q) => q.start <= at() && at() <= q.stop && (T !== null || q.state === "running");
const from = () => (range === "day" ? DAY : 0);

// 会话在动的时段。改动开着不等于有人在做：开得久的只算头尾两下。
const active = (s) => [...s.turns.map((q) => [q.start, q.stop, doing(q)]), ...s.loose.flatMap((c) => c.end - c.start < 3600 ? [[c.start, c.end]] : [[c.start, c.start + 60], [c.end - 60, c.end]])];
// 时间轴：长时间没有动静的一段压成固定宽，别的按真实比例。
function axis() {
  const iv = S.flatMap(active);
  parts = [];
  iv.filter((x) => x[1] >= from()).map(([a, b]) => [Math.max(a, from()), b]).sort((a, b) => a[0] - b[0]).forEach(([a, b]) => {
    const l = parts.at(-1); l && a - l.b < 2400 ? l.b = Math.max(l.b, b) : parts.push({ a, b });
  });
  if (!parts.length) parts.push({ a: NOW - 3600, b: NOW });
  parts.forEach((p) => { p.a -= 60; p.b = Math.max(p.b, p.a + 600); });
  const last = parts.at(-1); NOW - last.b < 2400 ? last.b = Math.max(last.b, NOW) : parts.push({ a: NOW - 600, b: NOW });
  const end = parts.at(-1); if (end.b > NOW) { end.a -= end.b - NOW; end.b = NOW; }
  const gap = Math.min(parts.length > 3 ? .03 : .07, .4 / parts.length), room = 1 - gap * (parts.length - 1), sum = parts.reduce((n, p) => n + p.b - p.a, 0);
  let x = 0; parts.forEach((p) => { p.x = x; p.w = (p.b - p.a) / sum * room; x += p.w + gap; });
}
const X = (t) => { for (const p of parts) { if (t < p.a) return p.x; if (t <= p.b) return p.x + (t - p.a) / (p.b - p.a) * p.w; } return 1; };
const back = (x) => { for (const p of parts) { if (x < p.x) return p.a; if (x <= p.x + p.w) return p.a + (x - p.x) / p.w * (p.b - p.a); } return NOW; };
const pc = (n) => (n * 100).toFixed(3) + "%";

const icon = (d, c = "") => `<svg class="${c}" viewBox="0 0 16 16" aria-hidden="true"><path d="${d}"/></svg>`;
const CHEV = "m6 3 5 5-5 5";
const HOSTS = { claude: "M8 2v12M2 8h12M3.8 3.8l8.4 8.4M12.2 3.8l-8.4 8.4", codex: "m3 4.5 3.5 3.5L3 11.5M8.5 12H13", agy: "m3 12.5 5-9 5 9M5 9.5h6", dsh: "M4.5 3.5H7a4.5 4.5 0 0 1 0 9H4.5z", "": "M5.8 6.2A2.2 2.2 0 1 1 9 8.1c-.7.4-1 .8-1 1.5M8 12.2v.1" };
const label = (s) => {
  const [st, c] = sessionState(s);
  return `<div class="lab"><span class="who${s.turns.some(doing) ? " live" : ""}" title="${esc(host(s.agent))}">${icon(HOSTS[s.agent] || HOSTS[""])}</span><b title="${esc(s.name)}">${esc(s.name)}</b><span class="${c || "soft"}">${st}</span></div>`;
};
const said = (q) => line(q.text || q.card?.goal).join(" ");

function block(id, a, b, cls, text, row) {
  const hit = find && nodes[id].words.includes(find) ? " hit" : "";
  // 放不下几个字就不写，半个字没有用；移上去能看到全文。
  const wide = X(b) * W - X(a) * W >= 64;
  return `<button type="button" class="blk ${cls}${a > at() ? " later" : ""}${id === sel ? " sel" : ""}${hit}" data-id="${esc(id)}" aria-label="${esc(when(a) + " " + (text || "没有原话"))}" style="${row ?? ""}left:${pc(X(a))};width:max(6px,calc(${pc(X(b) - X(a))} - 2px))">${wide ? esc(text) : ""}</button>`;
}
// 挨得太近的落地合成一个带数字的点。
function marks(ls, y) {
  const g = [];
  [...ls].sort((a, b) => a.time - b.time).forEach((l) => {
    const x = X(l.time) * W, p = g.at(-1), late = l.time > at(), own = l.shared === false;
    if (p && x - p.x < 13 && p.late === late && p.own === own) { p.n++; p.sum += x; p.x = x; } else g.push({ x, sum: x, n: 1, late, own });
  });
  return g.map((p) => `<span class="land${p.n > 1 ? " many" : ""}${p.own ? " own" : ""}${p.late ? " later" : ""}" style="left:${pc(p.sum / p.n / W)};${y ? `top:${y - (p.n > 1 ? 3 : 0)}px` : ""}">${p.n > 1 ? p.n : ""}</span>`).join("");
}
const track = (h, m, height) => `<div class="track"${height ? ` style="height:${height}px"` : ""}>${m.seen < NOW - STALE ? `<span class="dark" style="left:${pc(X(m.seen))}"></span>` : ""}${h}</div>`;
function stack(cs) {
  const ends = [];
  cs.forEach((c) => { let i = ends.findIndex((e) => e <= X(c.start)); if (i < 0) i = Math.min(ends.length, 3); ends[i] = Math.max(X(c.end), X(c.start) + .012); c.lane = i; });
  return ends.length;
}

// 会话在所看那一刻的样子。只说看到的；正常的情况说得越短越好。
function sessionState(s) {
  const t = at(), q = s.turns.filter((q) => q.start <= t).at(-1), stuck = s.changes.filter((c) => c.open && c.conflict && c.start <= t).length;
  const bad = stuck ? [`${stuck} 个改动冲突`, "you"] : null, ago = (x) => t - x < 60 ? "刚刚" : span(t - x) + "前";
  if (!q) { const c = s.changes.filter((c) => c.start <= t); return bad || (c.length ? [ago(Math.max(...c.map((c) => Math.min(c.end, t)))), ""] : ["", ""]); }
  if (doing(q)) {
    const quiet = q.last_seen && T === null ? NOW - q.last_seen : 0;
    return quiet > 1800 ? [`${span(quiet)}没动静`, ""] : [span(t - q.start), "run"];
  }
  if (bad) return bad;
  if (q.state === "waiting") return ["后台还在跑", "run"];
  if (q.state === "failed" && t >= q.stop) return ["中断于 " + when(q.stop), "you"];
  if (q.state === "lost") return ["没看到结束", ""];
  return [ago(q.stop), ""];
}
// 机器只在有要说的时候才说。
const trunk = (m) => [m.ahead && `${m.ahead} 次提交没共享`, m.behind && `落后主干 ${m.behind} 次提交`].filter(Boolean);
const synced = (m) => m.local ? [] : !m.seen ? ["没有同步信息"] : NOW - m.seen < STALE ? [] : ["最后同步 " + when(m.seen)];
const machHead = (m) => `<div class="mach"><button type="button" class="fold" data-fold="${esc(m.key)}" aria-expanded="${!fold.has(m.key)}" aria-label="收起或展开 ${esc(m.name)}">${icon(CHEV)}</button><button type="button" data-id="${esc(m.key)}">${esc(m.name)}</button><span>${[m.local && "本机", ...synced(m), ...trunk(m)].filter(Boolean).join(" · ")}</span></div>`;
function nothing(m) {
  if (D.has_overview === false && D.errors.some((e) => e.machine === m.machine)) return "读不懂这台机器的记录。";
  if (m.local && !D.recording) return "还没有请求记录。";
  if (!m.local && !m.turns) return D.has_overview === false ? "没有上报过请求。" : "没有上报过请求，那台机器要装新版。";
  return T !== null ? "那时还没有记录。" : range === "day" ? "今天没有记录。" : "两周内没有记录。";
}
// 正在做的在前，其余按最后动静；早就停了的先收着。
const FEW = 6;
function sessionsOf(m) {
  const all = S.filter((s) => s.m === m && s.last >= from() && s.first <= at()).sort((a, b) => b.turns.some(doing) - a.turns.some(doing) || b.last - a.last);
  if (find || wide.has(m.key) || all.length <= FEW + 1) return [all, 0];
  const keep = all.filter((s, i) => i < FEW || s.turns.some((q) => q.id === sel) || s.changes.some((c) => c.id === sel || c.open && c.conflict));
  return [keep, all.length - keep.length];
}
const more = (m, n) => n ? `<button type="button" class="more" data-wide="${esc(m.key)}">还有 ${n} 个较早的会话</button>` : "";
const STATE = { running: "run", waiting: "wait", failed: "cut", lost: "cut", done: "" };
const has = (s) => s.turns.some((q) => q.id === sel) || s.changes.some((c) => c.id === sel);

function lane(s) {
  const f = from(), loose = s.loose.filter((c) => c.end >= f), n = stack(loose), turns = s.turns.filter((q) => q.stop >= f), y = 12 + n * 20;
  const bars = turns.map((q) => block(q.id, q.start, q.stop, doing(q) ? "run" : q.state === "running" ? "" : STATE[q.state], said(q)));
  const small = loose.map((c) => block(c.id, c.start, c.end, c.open && c.conflict ? "bad" : "", c.landings[0]?.subject || c.title || "没有标题", `top:${12 + c.lane * 20}px;height:16px;line-height:16px;border-radius:5px;font-size:11.5px;`));
  const land = (xs) => xs.flatMap((x) => x.landings).filter((l) => l.time >= f);
  const rows = (turns.length ? track(bars.join("") + marks(land(turns)), s.m) : "") + (n ? track(small.join("") + marks(land(loose), y + 3), s.m, y + 18) : "");
  return `<div class="lane row${has(s) ? " has" : ""}">${label(s)}<div>${rows}</div></div>`;
}
function drawLine() {
  const h = M.map((m) => {
    if (fold.has(m.key)) return machHead(m);
    const [ss, n] = sessionsOf(m);
    return machHead(m) + (ss.map(lane).join("") + more(m, n) || `<p class="none">${nothing(m)}</p>`);
  });
  const any = (f) => S.some((s) => s.turns.some(f));
  const key = [["停下了", "blk"], ["正在做", "blk run"], ["停下了，后台还在跑", "blk wait", any((q) => q.state === "waiting")], ["中断，或没看到结束", "blk cut", any((q) => q.state === "failed" || q.state === "lost")],
    ["和主干冲突", "blk bad", S.some((s) => s.changes.some((c) => c.open && c.conflict))], ["落地", "land"], ["落地了，还没共享给别的机器", "land own", S.some((s) => [...s.turns, ...s.changes].some((x) => x.landings.some((l) => l.shared === false)))],
    ["没同步，不知道", "dark", M.some((m) => m.seen < NOW - STALE)]].filter((k) => k[2] !== false);
  $("rows").innerHTML = h.join("") + `<details id="key"${wide.has("key") ? " open" : ""}><summary>图例</summary><div>${key.map((k) => `<span><i class="${k[1]}"></i>${k[0]}</span>`).join("")}</div></details>`;
}
const changeWord = (c) => c.landings.length ? `落地 ${c.landings.length} 次` : !c.open ? "关闭了，没有落地" : c.conflict ? "和主干冲突" : "还没落地";
function drawList() {
  const item = (id, t, text, reply, bits) => [t, `<button type="button" class="item${id === sel ? " sel" : ""}${find && nodes[id].words.includes(find) ? " hit" : ""}" data-id="${esc(id)}"><time>${when(t)}</time><b>${esc(text.slice(0, 110))}</b><span class="soft">${bits || ""}</span>${reply ? `<p>${esc(reply.slice(0, 110))}</p>` : ""}</button>`];
  $("rows").innerHTML = M.map((m) => {
    if (fold.has(m.key)) return machHead(m);
    const [ss, n] = sessionsOf(m);
    const g = ss.map((s) => {
      const rows = [
        ...s.turns.filter((q) => q.stop >= from() && q.start <= at()).map((q) => item(q.id, q.start, said(q) || "没有原话", line(q.reply)[0], doing(q) ? '<span class="run">进行中</span>' : q.landings.length ? `落地 ${q.landings.length}` : "")),
        ...s.loose.filter((c) => c.end >= from() && c.start <= at()).map((c) => item(c.id, c.start, c.landings[0]?.subject || c.title || "没有标题", "", c.open && c.conflict ? '<span class="you">冲突</span>' : c.landings.length ? "落地 " + c.landings.length : changeWord(c))),
      ].sort((a, b) => b[0] - a[0]);
      return rows.length ? `<div class="list">${label(s)}${rows.map((r) => r[1]).join("")}</div>` : "";
    }).join("");
    return machHead(m) + (g + more(m, n) || `<p class="none">${nothing(m)}</p>`);
  }).join("");
}

function drawTop() {
  const t = at(), busy = S.filter((s) => s.turns.some(doing)).length, f = Math.max(from(), D.since);
  const landed = S.flatMap((s) => [...s.turns, ...s.changes]).flatMap((x) => x.landings).filter((l) => l.time >= f && l.time <= t).length;
  const land = `${range === "day" ? "今天" : "两周"}落地 ${landed} 次`;
  // 没有请求记录就不知道有没有人在做，不说。
  $("sum").innerHTML = busy || D.recording ? `${busy ? `${busy} 个会话在做` : "没有会话在做"}<span>，${land}</span>` : land;
  $("when").textContent = T === null ? hm(t) : "正在看 " + when(t); $("back").hidden = T === null; $("live").hidden = T !== null;
  const h = [], row = (tag, title, note) => `<${tag}><i></i><b>${esc(title)}</b><span class="soft">${esc(note)}</span></${tag.split(" ")[0]}>`;
  if (T === null && D.has_overview !== false) (D.decisions || []).forEach((d) => h.push(row('a href="/overview#sec-decisions"', d.title, d.since ? span(NOW - d.since) : "")));
  const left = S.flatMap((s) => s.changes).filter((c) => c.open && c.conflict && c.start <= t && t - c.end > LEFT && !c.s.turns.some(doing));
  if (left.length) h.push(row(`button type="button" data-id="${esc(left[0].id)}"`, `${left.length} 个冲突的改动没人接手`, span(t - Math.max(...left.map((c) => c.end)))));
  $("wait").innerHTML = h.join("");
}

// 回复里常用的几种写法：段落、列表、标题、加粗、代码。别的原样显示。
const inline = (s) => esc(s).replace(/`([^`]+)`/g, "<code>$1</code>").replace(/\*\*(.+?)\*\*/g, "<b>$1</b>").replace(/\[([^\]]+)\]\([^)]*\)/g, "$1");
function rich(s) {
  let h = "", ul = false, pre = null;
  const list = (on) => { if (on !== ul) h += on ? "<ul>" : "</ul>"; ul = on; };
  for (const l of String(s).split("\n")) {
    if (/^\s*```/.test(l)) { if (pre === null) { list(false); pre = []; } else { h += `<pre>${esc(pre.join("\n"))}</pre>`; pre = null; } continue; }
    if (pre) { pre.push(l); continue; }
    const li = l.match(/^\s*(?:[-*]|\d+[.、])\s+(.*)/), t = l.trim();
    if (li) { list(true); h += `<li>${inline(li[1])}</li>`; continue; }
    if (!t || /^[-|: ]+$/.test(t)) { if (!t) list(false); continue; }
    list(false); h += /^#+ /.test(t) ? `<p><b>${inline(t.replace(/^#+ /, ""))}</b></p>` : `<p>${inline(t.replace(/^\||\|$/g, "").replace(/\s*\|\s*/g, " · "))}</p>`;
  }
  list(false); return pre ? h + `<pre>${esc(pre.join("\n"))}</pre>` : h;
}
function long(key, s, cut) {
  const big = s.length > 320 || s.split("\n").length > 9, on = wide.has(key);
  return `<div class="text${big && !on ? " clip" : ""}">${rich(s)}${cut && (on || !big) ? '<p class="soft">后面的没有记下来。</p>' : ""}</div>${big ? `<button type="button" class="toggle" data-wide="${esc(key)}">${on ? "收起" : "展开全文"}</button>` : ""}`;
}
const fileList = (fs) => `<div class="files">${fs.map((f) => { const i = f.lastIndexOf("/", f.length - 2) + 1; return `<button type="button" data-find="${esc(f)}" title="${esc(f)}，点一下看谁动过它"><bdi>${esc(f.slice(0, i))}<b>${esc(f.slice(i))}</b></bdi></button>`; }).join("")}</div>`;
const files = (key, fs, total) => {
  if (!fs?.length) return ["", ""];
  const on = wide.has(key);
  return [`<button type="button" class="${on ? "open" : ""}" data-wide="${esc(key)}" aria-expanded="${on}">${icon(CHEV, "chev")}${total || fs.length} 个文件</button>`,
    on ? fileList(fs) : ""];
};
const landing = (l, title) => {
  const [head, body] = files("f/" + l.commit, l.files, l.files_total);
  return `<div class="stop${l.shared === false ? " own" : ""}">${l.subject === title ? "" : `<b>${esc(l.subject || "标题读不到")}</b>`}<div class="meta"><span>${when(l.time)}</span>${head}<span>${esc(l.commit.slice(0, 8))}</span>${l.shared === false ? "<span>还没共享</span>" : ""}${l.conflicts ? `<span>撞过 ${l.conflicts} 次</span>` : ""}${l.rejected ? `<span>被拒 ${l.rejected} 次</span>` : ""}</div>${body}</div>`;
};
const h3 = (t, n) => `<h3>${t}${n > 1 ? `<span>${n}</span>` : ""}</h3>`;
const landed = (ls, title) => ls.length ? h3("落地", ls.length) + `<div class="stops">${ls.map((l) => landing(l, title)).join("")}</div>` : "";
const PILL = { running: ["进行中", "run"], waiting: ["后台还在跑", "run"], done: ["已停下", ""], failed: ["中断", "you"], lost: ["没看到结束", ""] };
const period = (a, b) => when(a) + (hm(a) === hm(b) ? "" : " – " + (new Date(a * 1000).getDate() === new Date(b * 1000).getDate() ? hm(b) : when(b)));

function cardDetail(card) {
  const state = { open: "进行中", done: "完成", dropped: "已放弃", replaced: "已换卡", queued: "排队中", failed: "没做成" }[card.state];
  const planned = (file) => card.files.some((f) => f === file || f.endsWith("/") && file.startsWith(f));
  const extra = card.files.length ? card.actual.filter((file) => !planned(file)) : [];
  let h = h3("任务卡") + `<div class="stop"><b>${esc(card.goal)}</b><div class="meta">${[state, period(card.start, card.end ?? at()), card.to && `派给 ${card.to} ${card.model} ${card.effort}`, card.minutes && `预计 ${card.minutes} 分钟`].filter(Boolean).join(" · ")}</div>`;
  for (const [name, value] of [["怎样算做完", card.done_when], ["边界", (card.bounds || []).join("\n")], ["结果", card.result], ["走不通的路", card.lessons.join("\n")]]) {
    if (value) h += `<p class="text">${name}　${esc(value)}</p>`;
  }
  h += "</div>";
  if (card.files.length) h += h3("预计要改", card.files.length) + fileList(card.files);
  if (extra.length) h += h3("预计之外也改了", extra.length) + fileList(extra);
  return h;
}
function turnDetail(q) {
  const s = q.s, f = s.m.local ? full.get(q.id) : null, t = f || q, [word, c] = PILL[q.state], i = s.turns.indexOf(q), text = (t.text || "").trim();
  const head = plain(text).split("\n").find((l) => l.trim())?.trim() || q.card?.goal || s.name, rest = text.split("\n").slice(text.split("\n").findIndex((l) => l.trim()) + 1).join("\n").trim();
  const step = (d, n, name) => `<button type="button" data-id="${esc(n?.id)}" aria-label="${name}"${n ? "" : " disabled"}>${icon(d)}</button>`;
  let h = `<div class="bar"><span class="pill ${c}">${word}</span><span>${q.state === "lost" ? "" : span(q.stop - q.start)}</span><span class="step">${s.turns.length > 1 ? step("M10 3 5 8l5 5", s.turns[i - 1], "上一次请求") + `${i + 1} / ${s.turns.length}` + step(CHEV, q.next, "下一次请求") : ""}</span></div>`;
  h += `<h2>${esc(head)}</h2><p class="sub">${[head !== s.name && esc(s.name), M.length > 1 && esc(s.m.name), q.state === "running" ? when(q.start) + " 开始" : period(q.start, q.stop)].filter(Boolean).join(" · ")}</p>`;
  if (!q.text) h += `<p class="sub">${s.m.local ? "没有收到原话。" : "原话留在那台机器上。"}</p>`;
  if (rest) h += `<div class="say">${long("t/" + q.id, rest, f?.text_cut)}</div>`;
  if (q.reply) h += h3("回复") + long("r/" + q.id, t.reply, f?.reply_cut);
  if (q.card) h += cardDetail(q.card);
  h += landed(q.landings);
  if (q.open.length) h += h3("还没落地", q.open.length) + `<div class="stops">${q.open.map((c) => `<div class="stop ${c.conflict ? "bad" : "own"}"><button type="button" data-id="${esc(c.id)}">${esc(c.title || "没有标题")}</button><div class="meta">${changeWord(c)}</div></div>`).join("")}</div>`;
  return h + (s.dir ? `<p class="foot">${esc(s.dir)}</p>` : "");
}
function changeDetail(c) {
  const s = c.s, title = c.landings[0]?.subject || c.title || "没有标题", turn = s.turns.find((q) => q.start === c.turn);
  let h = `<div class="bar"><span class="pill ${c.open && c.conflict ? "you" : ""}">${changeWord(c)}</span></div><h2>${esc(title)}</h2><p class="sub">${[s.session ? esc(host(s.agent)) : "不知道是谁改的", M.length > 1 && esc(s.m.name), period(c.start, c.end)].filter(Boolean).join(" · ")}</p>`;
  if (c.conflict?.length) h += h3("冲突的文件", c.conflict.length) + `<div class="files">${c.conflict.map((f) => `<button type="button" data-find="${esc(f)}"><bdi>${esc(f)}</bdi></button>`).join("")}</div>`;
  h += landed(c.landings, title);
  if (turn) h += h3("来自这次请求") + `<div class="stops"><div class="stop"><button type="button" data-id="${esc(turn.id)}">${esc(said(turn).slice(0, 120) || "没有原话")}</button><div class="meta">${when(turn.start)}</div></div></div>`;
  else if (s.title) h += h3("所在会话") + `<p class="text">${esc(s.name)}</p>`;
  return h + (s.dir ? `<p class="foot">${esc(s.dir)}</p>` : "");
}
function machineDetail(m) {
  const n = S.filter((s) => s.m === m).sort((a, b) => b.last - a.last), note = [...synced(m), ...trunk(m)];
  return `<div class="bar"><span class="pill">${m.local ? "本机" : note.length ? "有落差" : "已同步"}</span></div><h2>${esc(m.name)}</h2><p class="sub">${note.join(" · ") || (m.local ? "主干和别的机器一致" : span(NOW - m.seen) + "前同步，主干一致")}</p>` +
    h3("两周内的会话", n.length) + (n.length ? `<div class="stops">${n.map((s) => `<div class="stop"><button type="button" data-id="${esc((s.turns.at(-1) || s.changes.at(-1)).id)}">${esc(s.name)}</button><div class="meta"><span>${esc(host(s.agent))}</span><span>${when(s.last)}</span></div></div>`).join("")}</div>` : `<p class="text">${nothing(m)}</p>`) +
    (m.site ? `<p class="foot">${esc(m.site)}</p>` : "");
}
let shown = "";
function drawDetail() {
  const n = nodes[sel], h = !n ? '<p class="sub">还没有工作记录。</p>' : n.kind === "turn" ? turnDetail(n.q) : n.kind === "change" ? changeDetail(n.c) : machineDetail(n.m);
  if (h !== shown) $("detail").innerHTML = shown = h;
  // 总表只带开头，长的再取全文。
  if (n?.kind !== "turn" || !n.q.s.m.local) return;
  const q = n.q, mark = q.end + q.state, had = full.get(q.id);
  if (had?.mark === mark || Math.max((q.text || "").length, (q.reply || "").length) < 390) return;
  const id = q.id; full.set(id, { ...(had || q), mark });
  fetch("/api/turn?" + new URLSearchParams({ agent: q.s.agent, session: q.s.session, start: q.start })).then((r) => r.json())
    .then((r) => { if (r.ok) { full.set(id, { ...r.turn, mark }); if (sel === id) drawDetail(); } }).catch(() => full.delete(id));
}

function drawAxis() {
  // 要紧的标签先放：正在看的时刻、换了一天、每段开头，再是整点；会碰到已有标签的不画。
  const put = [], all = [];
  if (T !== null) all.push([X(T), hm(T), "run"]);
  parts.forEach((p, i) => { if (p.a < DAY) all.push([X(p.a + 60), when(p.a + 60), "day"]); else if (i) all.push([X(p.a + 60), hm(p.a + 60), ""]); });
  for (const step of [3600, 1800]) parts.forEach((p) => { for (let t = Math.ceil(p.a / step) * step; t < p.b; t += step) all.push([X(t), hm(t), ""]); });
  const ok = all.filter((k) => {
    const t = k[1], r = (t.length * 3.6 + 12) / W, x = k[3] = k[2] === "day" ? Math.max(k[0], r) : k[0]; if (x - r < -.03 || x + r > 1.03 || put.some((q) => Math.abs(q[0] - x) < q[1] + r)) return false;
    put.push([x, r]); return true;
  });
  $("ticks").innerHTML = ok.map(([, t, c, x]) => `<span class="${c}" style="left:${pc(x)}">${t}</span>`).join("");
  const gaps = parts.slice(1).map((p, i) => `<i class="gap" style="left:${pc(parts[i].x + parts[i].w)};width:${pc(p.x - parts[i].x - parts[i].w)}"></i>`);
  $("over").innerHTML = ok.filter((k) => k[2] !== "run").map(([x]) => `<i style="left:${pc(x)}"></i>`).join("") + gaps.join("") + `<i class="at" style="left:${pc(X(at()))}"></i>`;
  // 波形：每一格里同时有几个会话在动，正在做的另外着色。
  const iv = S.flatMap(active), n = Math.max(1, Math.floor(W / 5)), H = 40;
  const bins = Array.from({ length: n }, (_, i) => {
    const x = (i + .5) / n; if (!parts.some((p) => x >= p.x && x <= p.x + p.w)) return null;
    const t = back(x), half = (back(Math.min(1, x + .5 / n)) - t) || 30, on = iv.filter((v) => v[0] <= t + half && v[1] >= t - half);
    return { x: i * (W / n), t, all: on.length, hot: on.filter((v) => v[2]).length };
  }).filter(Boolean), top = Math.max(3, ...bins.map((b) => b.all));
  const bar = (b, from, to, c) => to > from ? `<rect class="${c}" x="${(b.x + 1).toFixed(1)}" y="${(H - to / top * H).toFixed(1)}" width="3" height="${((to - from) / top * H).toFixed(1)}" rx="1"/>` : "";
  $("wave").innerHTML = `<svg viewBox="0 0 ${W} ${H}" preserveAspectRatio="none">${bins.map((b) => bar(b, 0, b.hot, b.t <= at() ? "hot" : "off") + bar(b, b.hot, b.all, b.t <= at() ? "on" : "off")).join("")}</svg>`;
  if (document.activeElement !== $("cursor") || T === null) $("cursor").value = Math.round(X(at()) * 1000);
  $("cursor").setAttribute("aria-valuetext", when(at()));
}
const ERROR = { "agent turns": "读不到请求记录，aigit-agent 可能要升级", "message turns": "读不到别的机器的请求记录，aigit-message 可能要升级", events: "读不到改动的经过" };
function draw() {
  if (!D) return;
  axis(); W = $("ticks").clientWidth || 600; $("tip").hidden = true;
  for (const [id, v] of [["range", range], ["view", view]]) $(id).querySelectorAll("button").forEach((b) => b.setAttribute("aria-pressed", b.dataset.v === v));
  drawTop(); drawAxis(); $("over").hidden = view !== "line";
  // 重画会换掉所有按钮，键盘焦点要还回去。
  const e = document.activeElement?.closest?.("#rows button, #detail button"), k = e && ["id", "fold", "wide", "find"].find((k) => e.dataset[k]), box = e?.closest("#rows, #detail").id, v = k && e.dataset[k];
  view === "line" ? drawLine() : drawList(); $("left").classList.toggle("dim", !!find); $("left").classList.toggle("all", range === "all"); drawDetail();
  if (k && !document.contains(e)) $(box).querySelector(`[data-${k}="${CSS.escape(v)}"]`)?.focus({ preventScroll: true });
  $("errors").hidden = !D.errors.length; $("errors").innerHTML = D.errors.map((e) => `<div title="${esc(e.message)}">${ERROR[e.what] || `${esc(e.what)}：${esc(String(e.message).split("\n")[0].slice(0, 160))}`}</div>`).join("");
}
function pick(id, go) {
  if (!nodes[id]) return;
  if (id !== sel) $("detail").scrollTop = 0;
  sel = id; const n = nodes[id]; if ((n.q?.stop ?? n.c?.end ?? NOW) < DAY) range = "all"; draw();
  if (go && matchMedia("(max-width:1080px)").matches) $("detail").scrollIntoView({ block: "start" });
}

document.addEventListener("click", (e) => {
  const b = e.target.closest("button"); if (!b || !D) return;
  const flip = (set, k) => { set.has(k) ? set.delete(k) : set.add(k); draw(); };
  if (b.dataset.fold) flip(fold, b.dataset.fold);
  else if (b.dataset.wide) flip(wide, b.dataset.wide);
  else if (b.dataset.id) pick(b.dataset.id, !b.closest("#detail"));
  else if (b.dataset.find) { find = b.dataset.find.toLowerCase(); $("q").value = b.dataset.find; draw(); }
  else if (b.id === "back") { T = null; draw(); }
  else if (b.dataset.v) {
    b.parentNode.id === "range" ? range = b.dataset.v : view = b.dataset.v;
    try { localStorage.setItem("aigit-work", JSON.stringify({ range, view })); } catch { /* 存不了就只管这一次 */ }
    draw();
  }
});
document.addEventListener("toggle", (e) => { if (e.target.id === "key") e.target.open ? wide.add("key") : wide.delete("key"); }, true);
$("q").addEventListener("input", (e) => { find = e.target.value.trim().toLowerCase(); draw(); });
$("cursor").addEventListener("input", (e) => { const v = +e.target.value; T = v >= 998 ? null : back(v / 1000); draw(); });
document.addEventListener("keydown", (e) => {
  if (e.key === "/" && !/^(INPUT|TEXTAREA)$/.test(document.activeElement?.tagName)) { e.preventDefault(); $("q").focus(); return; }
  if (e.key === "Escape" && find) { find = $("q").value = ""; draw(); return; }
  if (!/^Arrow(Left|Right)$/.test(e.key) || !document.activeElement?.classList.contains("blk")) return;
  const q = nodes[sel]?.q, n = q && q.s.turns[q.s.turns.indexOf(q) + (e.key === "ArrowRight" ? 1 : -1)]; if (!n) return;
  e.preventDefault(); pick(n.id); $("rows").querySelector(`[data-id="${CSS.escape(n.id)}"]`)?.focus();
});
// 移到一段上：这次请求说了什么、多久、落地几次。
document.addEventListener("pointerover", (e) => {
  const b = e.pointerType === "mouse" && e.target.closest?.(".blk[data-id]"), n = b && nodes[b.dataset.id], tip = $("tip"); tip.hidden = !n; if (!n) return;
  const x = n.q || n.c, end = n.q ? n.q.stop : n.c.end;
  tip.innerHTML = `<b>${esc((n.q ? said(n.q) || "没有原话" : n.c.landings[0]?.subject || n.c.title || "没有标题").slice(0, 200))}</b><span>${[period(x.start, end), n.q && PILL[n.q.state][0], x.landings.length && `落地 ${x.landings.length} 次`].filter(Boolean).join(" · ")}</span>`;
  const r = b.getBoundingClientRect(), w = tip.offsetWidth, h = tip.offsetHeight;
  tip.style.left = Math.max(12, Math.min(r.left, innerWidth - w - 12)) + "px"; tip.style.top = (r.bottom + h + 16 > innerHeight ? r.top - h - 8 : r.bottom + 8) + "px";
});
addEventListener("scroll", () => { $("tip").hidden = true; }, { passive: true });
addEventListener("resize", () => draw());

// 服务说变了就取一次；正在取时又变了，取完再取一次。
let busy = false, again = false;
async function refresh() {
  if (busy) { again = true; return; }
  busy = true;
  try {
    const r = await fetch("/api/work");
    const data = await r.json();
    if (data.loading) {
      live(false, "正在读取工作记录…");
    } else {
      load(data);
      draw();
      live(true, "");
    }
  } catch { live(false, "没取到，等下次变化"); }
  busy = false; if (again) { again = false; refresh(); }
}
function live(on, text) { $("live").textContent = text; $("live").className = on ? "" : "off"; }
function connect() {
  const es = new EventSource("/api/stream");
  es.addEventListener("hello", () => live(true, ""));
  es.addEventListener("work", refresh);
  es.onerror = () => { live(false, "· 和服务断开了，正在重连"); if (es.readyState === EventSource.CLOSED) setTimeout(connect, 3000); };
}
// 只让“做了多久”往前走，不取数据。
setInterval(() => { if (D && !document.hidden) { const was = D.time; NOW = Math.floor(Date.now() / 1000); if (NOW - was > 20) { load({ ...D, time: NOW }); draw(); } } }, 30000);
refresh();
connect();
}
