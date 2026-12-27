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

let D = null, NOW = 0, DAY = 0, M = [], S = [], nodes = {}, parts = [], seen = 0;
let T = null, sel = null, range = "day", view = innerWidth <= 620 ? "list" : "line", find = "";
const fold = new Set(), full = new Map();
try { const s = JSON.parse(localStorage.getItem("aigit-work") || "{}"); range = s.range || range; view = s.view || view; } catch { /* 存不了就用默认的 */ }

// 页面上每一段是一个节点：号不随刷新变，选中的那一段留得住。
function load(data) {
  D = data; NOW = D.time; DAY = new Date(NOW * 1000).setHours(0, 0, 0, 0) / 1000; nodes = {};
  M = D.machines.map((m) => ({ ...m, key: "m/" + m.machine, seen: m.local ? NOW : m.written || 0, name: m.name ? m.name.replace(/\.local$/, "") : m.local ? "这台机器" : "不知道哪台机器" }));
  M.forEach((m) => { nodes[m.key] = { kind: "machine", m, words: m.name.toLowerCase() }; });
  S = D.sessions.map((s) => ({ ...s, m: M.find((m) => m.machine === s.machine) || M[0] }));
  S.forEach((s) => {
    s.key = `${s.machine}/${s.agent}/${s.session}`;
    s.turns.forEach((q, i) => {
      q.id = `${s.key}/${q.start}/${i}`; q.s = s; q.next = s.turns[i + 1];
      q.on = q.state === "running" || q.state === "waiting";
      // 没看到结束的，画到最后一次看到它动为止。别的机器只知道到它最后一次同步。
      q.stop = q.state === "running" ? (s.m.local ? NOW : s.m.seen) : q.end ?? Math.max(q.last_seen || q.start, q.start);
      q.open = s.changes.filter((c) => c.open && c.turn === q.start);
      nodes[q.id] = { kind: "turn", q };
    });
    s.changes.forEach((c) => { c.id = `${s.key}/c/${c.change}`; c.s = s; nodes[c.id] = { kind: "change", c }; });
    s.loose = s.changes.filter((c) => c.turn == null || c.landings.length).sort((a, b) => a.start - b.start);
    s.name = line(s.title)[0] || line(s.turns.find((q) => q.text)?.text)[0] || (s.session ? "没有标题" : "来源未知");
    s.last = Math.max(0, ...s.turns.map((q) => q.stop), ...s.changes.map((c) => c.end));
  });
  Object.values(nodes).forEach((n) => {
    if (n.kind === "machine") return;
    const { q, c } = n, own = q || c;
    n.words = [q?.text, q?.reply, c?.title, own.s.name, own.s.dir, ...(c?.conflict || []), ...own.landings.flatMap((l) => [l.subject, ...(l.files || [])])].join("\n").toLowerCase();
  });
  if (!nodes[sel]) sel = S.flatMap((s) => s.turns).sort((a, b) => b.on - a.on || b.start - a.start)[0]?.id || S.flatMap((s) => s.changes).sort((a, b) => b.end - a.end)[0]?.id || M[0]?.key;
}

const at = () => T ?? NOW;
const doing = (q) => q.state === "running" && q.start <= at() && at() <= q.stop;
const from = () => (range === "day" ? DAY : 0);

// 时间轴：长时间没有动静的一段压成固定宽，别的按真实比例。
function axis() {
  const iv = S.flatMap((s) => [...s.turns.map((q) => [q.start, q.stop]), ...s.loose.map((c) => [c.start, c.end])]);
  parts = [];
  iv.filter((x) => x[1] >= from()).sort((a, b) => a[0] - b[0]).forEach(([a, b]) => {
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

function block(id, a, b, cls, text, lane) {
  const hit = find && nodes[id].words.includes(find) ? " hit" : "";
  const row = lane === undefined ? "" : `top:${4 + lane * 22}px;bottom:auto;height:18px;line-height:18px;`;
  return `<button type="button" class="blk ${cls}${a > at() ? " later" : ""}${id === sel ? " sel" : ""}${hit}" data-id="${esc(id)}" title="${esc(text)}" aria-label="${esc(when(a) + " " + text)}" style="${row}left:${pc(X(a))};width:max(6px,calc(${pc(X(b) - X(a))} - 2px))">${esc(text)}</button>`;
}
const marks = (ls) => ls.map((l) => `<span class="land${l.shared === false ? " own" : ""}${l.time > at() ? " later" : ""}" style="left:${pc(X(l.time))}"></span>`).join("");
const track = (h, st = "") => `<div class="track"${st}>${seen < NOW - STALE ? `<span class="dark" style="left:${pc(X(seen))}"></span>` : ""}${h}<span class="now" style="left:${pc(X(at()))}"></span></div>`;
function stack(cs) {
  const ends = [];
  cs.forEach((c) => { let i = ends.findIndex((e) => e <= X(c.start)); if (i < 0) i = ends.length; ends[i] = Math.max(X(c.end), X(c.start) + .012); c.lane = i; });
  return ends.length;
}
const said = (q) => line(q.text).join(" ") || "没有原话";

// 会话在所看那一刻的样子。只说看到的：别的机器上的不说“在做”以外的猜测。
function sessionState(s) {
  const t = at(), q = s.turns.filter((q) => q.start <= t).at(-1), stuck = s.changes.filter((c) => c.open && c.conflict && c.start <= t).length;
  const bad = stuck ? [`${stuck} 个改动和主干冲突`, "you"] : null;
  if (!q) return bad || (s.changes.some((c) => c.start <= t) ? ["最近动静 " + when(Math.max(...s.changes.filter((c) => c.start <= t).map((c) => Math.min(c.end, t)))), ""] : ["还没开始", ""]);
  if (doing(q)) {
    const quiet = q.last_seen && T === null ? NOW - q.last_seen : 0;
    return [quiet > 1800 ? `没看到结束，${span(quiet)}没动静` : "在做，" + span(t - q.start), ""];
  }
  if (bad) return bad;
  if (q.state === "waiting") return ["停着，后台还有活在跑", ""];
  if (q.state === "failed" && t >= q.stop) return ["中断了，" + span(t - q.stop) + "前", "you"];
  if (q.state === "lost") return ["没看到怎么结束", ""];
  return ["停了 " + span(Math.max(0, t - q.stop)), ""];
}
const fresh = (m) => m.local ? "本机" : !m.seen ? "没有同步信息" : NOW - m.seen < STALE ? span(NOW - m.seen) + "前同步过" : "最后同步在 " + when(m.seen);
const trunk = (m) => m.ahead == null ? "" : [m.ahead && `有 ${m.ahead} 次提交还没共享`, m.behind && `主干落后 ${m.behind} 次提交`].filter(Boolean).join("，") || "主干一致";
const machHead = (m) => `<div class="mach"><div class="who"><button type="button" class="fold" data-fold="${esc(m.key)}" aria-expanded="${!fold.has(m.key)}" aria-label="收起或展开 ${esc(m.name)}">${fold.has(m.key) ? "▸" : "▾"}</button><button type="button" data-id="${esc(m.key)}">${esc(m.name)}</button></div><span>${[fresh(m), trunk(m)].filter(Boolean).join(" · ")}${at() > m.seen + STALE ? ' · <span class="you">这一刻的情况不知道</span>' : ""}</span></div>`;
function nothing(m) {
  if (m.local && !D.recording) return '没有请求记录。装上 aigit-agent 并在 agent 里开启 hook 以后才有。';
  if (!m.local && !m.turns) return "它还没有上报过请求记录，要那台机器也装上新版。";
  return `${range === "day" ? "今天" : "两周内"}没有工作记录。`;
}
// 正在做的在前，其余按最后动静。
const sessionsOf = (m) => S.filter((s) => s.m === m && s.last >= from()).sort((a, b) => b.turns.some(doing) - a.turns.some(doing) || b.last - a.last);
const STATE = { running: "run", waiting: "wait", failed: "cut", lost: "cut", done: "" };

function lane(s) {
  const [st, c] = sessionState(s), f = from(), loose = s.loose.filter((c) => c.end >= f), n = stack(loose), turns = s.turns.filter((q) => q.stop >= f);
  const label = `<div class="lab"><b title="${esc(s.name)}">${esc(s.name)}</b><span class="${c || "soft"}">${esc(host(s.agent))} · ${st}</span></div>`;
  const blocks = turns.map((q) => block(q.id, q.start, q.stop, q.state === "running" && !doing(q) && T !== null ? "" : STATE[q.state] || "", said(q)));
  const changes = loose.map((c) => block(c.id, c.start, c.end, c.open && c.conflict ? "bad" : "", c.landings[0]?.subject || c.title || "没有标题", c.lane));
  const landings = [...turns.flatMap((q) => q.landings), ...loose.flatMap((c) => c.landings)].filter((l) => l.time >= f);
  const rows = turns.length
    ? track(blocks.join("") + marks(landings.filter((l) => !loose.some((c) => c.landings.includes(l))))) + (n ? track(changes.join("") + marks(loose.flatMap((c) => c.landings)), ` style="height:${n * 22 + 14}px"`) : "")
    : track(changes.join("") + marks(landings), ` style="height:${n * 22 + 14}px"`);
  return `<div class="group"><div class="row">${label}<div>${rows}</div></div></div>`;
}
function drawLine() {
  let h = "";
  M.forEach((m) => {
    seen = m.seen; h += machHead(m);
    if (!fold.has(m.key)) h += sessionsOf(m).map(lane).join("") || `<p class="soft">${nothing(m)}</p>`;
  });
  const has = (f) => S.some((s) => s.turns.some(f)), own = S.some((s) => [...s.turns, ...s.changes].some((x) => x.landings.some((l) => l.shared === false)));
  const key = [["做完的一段", '<i class="blk"></i>', true], ["正在做", '<i class="blk run"></i>', true], ["停着，后台还在跑", '<i class="blk wait"></i>', has((q) => q.state === "waiting")],
    ["中断，或没看到结束", '<i class="blk cut"></i>', has((q) => q.state === "failed" || q.state === "lost")], ["和主干冲突", '<i class="blk bad"></i>', S.some((s) => s.changes.some((c) => c.open && c.conflict))],
    [M.length > 1 ? "进了共有主干" : "进了主干", '<i class="land"></i>', true], ["还没共享给别的机器", '<i class="land own"></i>', own], ["没同步，之后不知道", '<i class="dark"></i>', M.some((m) => m.seen < NOW - STALE)]];
  $("rows").innerHTML = h + `<div class="key">${key.filter((k) => k[2]).map((k) => `<span>${k[1]}${k[0]}</span>`).join("")}</div>`;
}
function drawList() {
  const item = (id, t, text, reply, bits) => `<button type="button" class="item${id === sel ? " sel" : ""}${find && nodes[id].words.includes(find) ? " hit" : ""}" data-id="${esc(id)}"><span class="soft">${when(t)}</span><span>${esc(text.slice(0, 110))}${reply ? `<p>${esc(reply.slice(0, 110))}</p>` : ""}${bits ? `<p>${bits}</p>` : ""}</span></button>`;
  $("rows").innerHTML = M.map((m) => {
    if (fold.has(m.key)) return machHead(m);
    const g = sessionsOf(m).map((s) => {
      const [st, c] = sessionState(s);
      const rows = [
        ...s.turns.filter((q) => q.stop >= from() && q.start <= at()).map((q) => [q.start, item(q.id, q.start, said(q), line(q.reply)[0], [doing(q) && "正在做", q.landings.length && `落地 ${q.landings.length} 次`].filter(Boolean).join(" · "))]),
        ...s.loose.filter((c) => c.end >= from() && c.start <= at()).map((c) => [c.start, item(c.id, c.start, c.landings[0]?.subject || c.title || "没有标题", "", changeWord(c))]),
      ].sort((a, b) => b[0] - a[0]);
      return rows.length ? `<h3>${esc(s.name)} <span class="${c || "soft"}">${esc(host(s.agent))} · ${st}</span></h3>` + rows.map((r) => r[1]).join("") : "";
    }).join("");
    return machHead(m) + (g || `<p class="soft">${nothing(m)}</p>`);
  }).join("");
}
const changeWord = (c) => c.landings.length ? `落地 ${c.landings.length} 次` : !c.open ? "已关闭，没有落地" : c.conflict ? "没落地，和主干冲突" : "还没落地";

function drawWait() {
  const t = at(), h = [];
  if (T === null) (D.decisions || []).forEach((d) => h.push(`<div><b>要你决定</b> <a href="/overview#sec-decisions">${esc(d.title)}</a> <span class="soft">${d.since ? span(NOW - d.since) + "前" : ""}</span></div>`));
  const left = S.flatMap((s) => s.changes).filter((c) => c.open && c.conflict && c.start <= t && t - c.end > LEFT && !c.s.turns.some(doing));
  if (left.length) h.push(`<div><b>没人接手</b> <button type="button" data-id="${esc(left[0].id)}">${left.length} 个改动和主干冲突，最近一次动静在 ${span(t - Math.max(...left.map((c) => c.end)))}前</button> <span class="soft">${[...new Set(left.map((c) => c.s.m.name))].map(esc).join("、")}</span></div>`);
  $("wait").className = h.length ? "" : "none"; $("wait").innerHTML = h.join("") || "没有要你处理的事。";
}

const fileList = (fs, open, total) => fs?.length ? `<details${open ? " open" : ""}><summary>${total || fs.length} 个文件</summary><div class="files">${fs.map((f) => `<button type="button" data-find="${esc(f)}" title="看哪些请求动过它">${esc(f)}</button>`).join("")}</div></details>` : "";
const landing = (l) => `<div class="ans">${esc(l.subject || "标题读不到")}<br><span class="soft">${when(l.time)} 落地${l.shared === false ? "，还没共享给别的机器" : ""} · ${esc(l.commit.slice(0, 9))}${l.conflicts ? ` · 途中撞过 ${l.conflicts} 次` : ""}${l.rejected ? ` · 被拒过 ${l.rejected} 次` : ""}</span>${fileList(l.files, false, l.files_total)}</div>`;
const openChange = (c) => `<div class="ans"><button type="button" data-id="${esc(c.id)}">${esc(c.title || "没有标题")}</button><br><span class="${c.conflict ? "you" : "soft"}">${changeWord(c)}</span></div>`;
function turnDetail(q) {
  const f = q.s.m.local ? full.get(q.id) : null, t = f || q, remote = !q.s.m.local;
  const word = { running: `已经做了 ${span(q.stop - q.start)}`, waiting: `做了 ${span(q.stop - q.start)}，后台还有活在跑`, done: `做了 ${span(q.stop - q.start)}`, failed: `做了 ${span(q.stop - q.start)}后中断`, lost: "没看到怎么结束" }[q.state];
  let h = `<span class="soft">${when(q.start)}，${word} · ${esc(q.s.name)} · ${esc(q.s.m.name)}</span>`;
  h += q.text ? `<h2 class="q">${esc(line(t.text)[0])}</h2>${line(t.text).length > 1 ? `<p class="full">${esc(t.text)}${f?.text_cut ? "\n（后面的没有记）" : ""}</p>` : ""}` : `<h2 class="q">${esc(q.s.name)}</h2><p class="soft">${remote ? "原话留在那台机器上。" : "没有收到这次请求的原话。"}</p>`;
  if (q.reply) h += `<h3>它停下时说</h3><p class="full">${esc(plain(t.reply))}${f?.reply_cut ? "\n（后面的没有记）" : ""}</p>`;
  else if (q.state === "running") h += `<h3>正在做</h3><p class="soft">${q.last_seen ? "最近一次看到它动在 " + when(q.last_seen) + "。" : "还没有结果。"}</p>`;
  if (q.landings.length) h += "<h3>落地的</h3>" + q.landings.map(landing).join("");
  if (q.open.length) h += "<h3>还没落地的</h3>" + q.open.map(openChange).join("");
  if (q.next) h += `<h3>接下来</h3><p><button type="button" class="link" data-id="${esc(q.next.id)}">${esc(said(q.next).slice(0, 90))}</button></p>`;
  return h + `<p class="note">${q.s.dir ? esc(q.s.dir) + "<br>" : ""}落地按会话号和记下版本的时间对到这次请求。</p>`;
}
function changeDetail(c) {
  let h = `<span class="soft">${when(c.start)} · ${esc(host(c.s.agent))} · ${esc(c.s.m.name)}</span><h2 class="q">${esc(c.landings[0]?.subject || c.title || "没有标题")}</h2>`;
  if (c.s.title) h += `<h3>所在会话</h3><p>${esc(c.s.name)}</p>`;
  h += c.landings.length ? "<h3>落地的</h3>" + c.landings.map(landing).join("") : `<p class="${c.open && c.conflict ? "you" : "soft"}">${changeWord(c)}。</p>`;
  if (c.conflict?.length) h += "<h3>撞在这些文件</h3>" + fileList(c.conflict, true);
  const turn = c.s.turns.find((q) => q.start === c.turn);
  if (turn && !c.landings.length) return h + `<h3>来自这次请求</h3><p><button type="button" class="link" data-id="${esc(turn.id)}">${esc(said(turn).slice(0, 120))}</button></p>`;
  return h + `<p class="note">不知道是哪次请求改的：那时还没有请求记录。${c.s.session ? "会话号 " + esc(c.s.session) : "这次改动没有会话号"}。</p>`;
}
function machineDetail(m) {
  const n = S.filter((s) => s.m === m);
  return `<span class="soft">${fresh(m)}</span><h2 class="q">${esc(m.name)}</h2>${trunk(m) ? `<p>${trunk(m)}。</p>` : ""}${m.site ? `<p class="soft">${esc(m.site)}</p>` : ""}<h3>两周内有记录的会话</h3>` +
    (n.sort((a, b) => b.last - a.last).map((s) => { const x = s.turns.at(-1) || s.changes.at(-1); return `<div class="ans"><button type="button" data-id="${esc(x.id)}">${esc(s.name)}</button><br><span class="soft">${esc(host(s.agent))} · 最近动静 ${when(s.last)}</span></div>`; }).join("") || `<p class="soft">${nothing(m)}</p>`) +
    `<p class="note">${m.sessions ? `它一共上报过 ${m.sessions.count} 个会话，名单更新于 ${when(m.sessions.at)}。` : ""}${m.local ? "" : "别的机器只报会话标题、每次请求的起止和状态，以及改动和落地。原话和回复留在那台机器上。"}</p>`;
}
function drawDetail() {
  const n = nodes[sel];
  $("detail").innerHTML = !n ? '<p class="soft">还没有工作记录。</p>' : n.kind === "turn" ? turnDetail(n.q) : n.kind === "change" ? changeDetail(n.c) : machineDetail(n.m);
  // 总表只带开头，长的再取全文。
  if (n?.kind !== "turn" || !n.q.s.m.local) return;
  const q = n.q, mark = q.end + q.state, had = full.get(q.id);
  if (had?.mark === mark || Math.max((q.text || "").length, (q.reply || "").length) < 390) return;
  const id = q.id; full.set(id, { ...(had || q), mark });
  fetch("/api/turn?" + new URLSearchParams({ agent: q.s.agent, session: q.s.session, start: q.start })).then((r) => r.json())
    .then((r) => { if (r.ok) { full.set(id, { ...r.turn, mark }); if (sel === id) drawDetail(); } }).catch(() => full.delete(id));
}

function drawTicks() {
  // 要紧的标签先放，会碰到已有标签的不画。
  const w = $("ticks").clientWidth || 600, put = [], all = [];
  parts.forEach((p) => { if (p.a < DAY) all.push([X(p.a + 60), when(p.a + 60)]); });
  parts.forEach((p) => { const step = p.b - p.a > 10800 ? 3600 : 1800; for (let t = Math.ceil(p.a / step) * step; t < p.b; t += step) all.push([X(t), hm(t)]); });
  parts.forEach((p, i) => { if (i) all.push([p.x - (p.x - parts[i - 1].x - parts[i - 1].w) / 2, "隔 " + span(p.a - parts[i - 1].b), "gap"]); });
  $("ticks").innerHTML = all.filter(([x, t]) => {
    const r = (t.length * 3.9 + 9) / w; if (x - r < -.02 || x + r > 1.02 || put.some((q) => Math.abs(q[0] - x) < q[1] + r)) return false;
    put.push([x, r]); return true;
  }).map(([x, t, c]) => `<i class="${c || ""}" style="left:${pc(x)}">${t}</i>`).join("");
}
function draw() {
  if (!D) return;
  axis();
  for (const [id, v] of [["range", range], ["view", view]]) $(id).querySelectorAll("button").forEach((b) => b.setAttribute("aria-pressed", b.dataset.v === v));
  $("back").hidden = T === null; $("asof").textContent = (T === null ? "截至 " : "正在看 ") + when(at());
  if (document.activeElement !== $("cursor") || T === null) $("cursor").value = Math.round(X(at()) * 1000);
  $("cursor").setAttribute("aria-valuetext", when(at())); drawTicks();
  // 重画会换掉所有按钮，键盘焦点要还回去。
  const held = document.activeElement?.closest?.("#rows [data-id], #rows [data-fold]"), focus = held && [held.dataset.id ? "id" : "fold", held.dataset.id || held.dataset.fold];
  view === "line" ? drawLine() : drawList(); $("left").classList.toggle("dim", !!find);
  if (focus) $("rows").querySelector(`[data-${focus[0]}="${CSS.escape(focus[1])}"]`)?.focus({ preventScroll: true });
  drawWait(); drawDetail();
  $("errors").hidden = !D.errors.length; $("errors").innerHTML = D.errors.map((e) => `<div>${esc(e.what)}：${esc((String(e.message).split("\n")[0]).slice(0, 160))}</div>`).join("");
}
function pick(id, go) {
  if (!nodes[id]) return;
  sel = id; const n = nodes[id]; if ((n.q?.stop ?? n.c?.end ?? NOW) < DAY) range = "all"; draw();
  if (go && matchMedia("(max-width:1080px)").matches) $("detail").scrollIntoView({ block: "start" });
}

document.addEventListener("click", (e) => {
  const b = e.target.closest("button"); if (!b || !D) return;
  if (b.dataset.fold) { fold.has(b.dataset.fold) ? fold.delete(b.dataset.fold) : fold.add(b.dataset.fold); draw(); }
  else if (b.dataset.id) pick(b.dataset.id, true);
  else if (b.dataset.find) { find = b.dataset.find.toLowerCase(); $("q").value = b.dataset.find; draw(); }
  else if (b.id === "back") { T = null; draw(); }
  else if (b.dataset.v) {
    b.parentNode.id === "range" ? range = b.dataset.v : view = b.dataset.v;
    try { localStorage.setItem("aigit-work", JSON.stringify({ range, view })); } catch { /* 存不了就只管这一次 */ }
    draw();
  }
});
$("q").addEventListener("input", (e) => { find = e.target.value.trim().toLowerCase(); draw(); });
$("cursor").addEventListener("input", (e) => { const v = +e.target.value; T = v >= 998 ? null : back(v / 1000); draw(); });
document.addEventListener("keydown", (e) => {
  if (!/^Arrow(Left|Right)$/.test(e.key) || !document.activeElement?.classList.contains("blk")) return;
  const q = nodes[sel]?.q, n = q && q.s.turns[q.s.turns.indexOf(q) + (e.key === "ArrowRight" ? 1 : -1)]; if (!n) return;
  e.preventDefault(); pick(n.id); $("rows").querySelector(`[data-id="${CSS.escape(n.id)}"]`)?.focus();
});
addEventListener("resize", () => draw());

// 服务说变了就取一次；正在取时又变了，取完再取一次。
let busy = false, again = false;
async function refresh() {
  if (busy) { again = true; return; }
  busy = true;
  try { const r = await fetch("/api/work"); load(await r.json()); draw(); } catch { live(false, "没取到，等下次变化"); }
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
connect();
}
