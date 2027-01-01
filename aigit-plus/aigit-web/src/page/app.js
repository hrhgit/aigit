// aigit 总览的页面：连着服务的推送（SSE），收到总览就重画，收到事件就加一行。不轮询。
"use strict";

let state = null;
let lastSeq = null;
let source = null;
let retry = 0;
const events = [];
const MAX_EVENTS = 200;

const $ = (id) => document.getElementById(id);
const esc = (v) => String(v ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
const short = (id) => (id ? String(id).slice(0, 8) : "");
const NO_DATA = '<div class="empty">没有数据</div>';
const NONE = (text) => `<div class="empty">${esc(text)}</div>`;

function ago(t) {
  if (!t) return "";
  const s = Math.max(0, Math.floor(Date.now() / 1000) - t);
  if (s < 60) return `${s} 秒前`;
  if (s < 3600) return `${Math.floor(s / 60)} 分钟前`;
  if (s < 86400) return `${Math.floor(s / 3600)} 小时前`;
  return `${Math.floor(s / 86400)} 天前`;
}

function installed(name) {
  const p = (state?.plugins || []).find((p) => p.name === name);
  return !!p && p.state !== "missing";
}

function who(b) {
  if (!b) return "主干";
  const name = b.who_text || "";
  const title = b.title ? `<b>${esc(b.title)}</b> ` : "";
  return `${title}<span class="muted">${esc(name)} ${esc(short(b.change))}</span>`;
}

function files(list, total) {
  if (!list || !list.length) return '<span class="muted">—</span>';
  const shown = list.slice(0, 6).map((f) => `<code>${esc(f)}</code>`).join("");
  const more = total > 6 ? ` 等 ${total} 个` : "";
  return shown + more;
}

const STATE_TEXT = { busy: "忙着", idle: "闲着", stuck: "卡住了", none: "没有会话" };

function syncSummary() {
  const s = state.sync;
  if (!s) return "";
  const status = s.paused ? "已暂停" : !s.running ? "已停止" :
    s.offline_since ? "离线，" + ago(s.offline_since) + "断开" :
    s.notification === "listening" ? "已连接通知" : "定时同步";
  return `<div class="sync-summary">共有主干 <b>${esc(s.remote)}</b> <span class="mono">${esc(short(s.shared))}</span>
    <span class="muted">${esc(status)}</span></div>`;
}

function machineSummary(m) {
  const sync = m.sync;
  if (!sync) return "";
  // 正常的不写，只写要注意的。
  const warning = sync.forgotten ? "已注销" : sync.missing ? "来源未见" : sync.stale ? "现状单已过期" : "";
  const info = [sync.main && sync.main !== state.sync?.shared && "主干 " + short(sync.main), sync.written && ago(sync.written) + "同步"];
  return `<span class="muted">${esc(info.filter(Boolean).join(" · "))}</span>
    ${warning ? `<span class="chip warn">${esc(warning)}</span>` : ""}`;
}

function dirRow(m, d, withAgent) {
  const st = withAgent && d.state ? d.state : "";
  const chips = [d.conflicts > 0 && `<span class="chip bad">撞 ${d.conflicts}</span>`, d.gone === true && '<span class="chip warn">目录没了</span>', d.agent?.held && `<span class="chip">${d.agent.held} 句话没送出</span>`];
  const meta = [st && st !== "none" && `<span class="s-${st}">${STATE_TEXT[st] || esc(st)}</span>`, d.change && esc(d.who_text || ""), d.change && `${d.versions} 版`, d.landed > 0 && `落地 ${d.landed} 次`, d.change && ago(d.updated), d.agent?.blocked > 0 && `冲突挡过 ${d.agent.blocked} 次`];
  const name = String(d.dir || "?"), title = d.change ? d.title || short(d.change) : "";
  return `<div class="dir s-${st}"><span class="dot"></span><div><b>${esc(title || name.split("/").pop())}</b> ${chips.filter(Boolean).join("")}
    <div class="meta muted">${[...meta.filter(Boolean), `<span class="mono">${esc(name)}</span>`].join(" · ")}</div>
    ${d.files?.length ? `<div class="files">${files(d.files, d.files_total)}</div>` : ""}</div>${actButtons(m, d, withAgent)}</div>`;
}

// 没有会话、没有改动、也没有别的事的目录，收成一行。
const quiet = (d) => !d.change && (!d.state || d.state === "none") && !d.conflicts && d.gone !== true && !d.agent?.held;
const opened = new Set();

function renderWho() {
  const machines = state.machines || [];
  const withAgent = installed("agent");
  if (!machines.length) return syncSummary() + NONE("没有工作目录");
  const parts = machines.map((m) => {
    const label = m.name || (m.machine ? `机器 ${short(m.machine)}` : "不知道在哪台机器");
    const rows = (dirs) => dirs.map((d) => dirRow(m, d, withAgent)).join("");
    const rest = m.dirs.filter(quiet), key = esc(m.machine || label);
    return `<div class="machine">${esc(label)}${m.local ? '<span class="muted">本机</span>' : ""}${machineSummary(m)}</div>${rows(m.dirs.filter((d) => !quiet(d)))}` +
      (rest.length ? `<details class="rest" data-key="${key}"${opened.has(m.machine || label) ? " open" : ""}><summary>${rest.length} 个目录空着</summary>${rows(rest)}</details>` : "");
  });
  const busy = machines.flatMap((m) => m.dirs).filter((d) => d.state === "busy").length;
  setCount("who", withAgent && busy ? `${busy} 个忙着` : "");
  return syncSummary() + parts.join("");
}

document.addEventListener("toggle", (e) => {
  const key = e.target.dataset?.key;
  if (key) e.target.open ? opened.add(key) : opened.delete(key);
}, true);

// 这一行能做的事：落地页面上看到的这一版；本机装了 aigit-agent 的目录可以挂一句话。
function actButtons(m, d, withAgent) {
  const b = [];
  if (d.change && d.version) {
    b.push(`<button class="act" data-act="land" data-change="${esc(d.change)}" data-version="${esc(d.version)}"
      data-seq="${esc(d.version_seq)}" data-title="${esc(d.title || "")}" data-dir="${esc(d.dir || "")}"
      data-conflicts="${esc(d.conflicts)}">落地</button>`);
  }
  if (m.local && withAgent && d.dir && d.gone !== true) {
    b.push(`<button class="act" data-act="tell" data-dir="${esc(d.dir)}">挂一句话</button>`);
  }
  if (!m.local && m.machine && d.gone !== true) {
    b.push(`<button class="act" data-act="message" data-machine="${esc(m.machine)}">远端留言</button>`);
  }
  return b.length ? `<div class="acts">${b.join("")}</div>` : "";
}

function queueButtons(e) {
  const at = `data-entry="${esc(e.entry)}" data-what="${esc(e.change ? (e.change.title || short(e.change.change)) : e.message || "")}"`;
  const b = [];
  if (e.state === "waiting") b.push(`<button class="act" data-act="retry" ${at}>重试</button>`);
  if (e.state === "waiting" || e.state === "queued") b.push(`<button class="act" data-act="cancel" ${at}>取消</button>`);
  return b.join("");
}

function renderConflicts() {
  const list = state.conflicts || [];
  // 没有就整块不显示。
  $("sec-conflicts").hidden = !list.length && !state.crosscheck?.length;
  let html = list.length
    ? list.map((c) => `<div class="item">${who(c.a)} <span class="chip bad">撞</span> ${who(c.b)}
        <div class="files">${files(c.paths, (c.paths || []).length)} <span class="muted">${ago(c.since)}</span></div></div>`).join("")
    : "";
  if (state.crosscheck?.length) {
    const cc = state.crosscheck;
    html += "<h3>会坏的调用</h3>";
    html += cc.map((h) => `<div class="item">${who(h.a)} → ${who(h.b)}<div class="text">${esc(h.text)}</div></div>`).join("");
  }
  setCount("conflicts", String(list.length + (state.crosscheck || []).length));
  return html;
}

function renderMain() {
  const m = state.main || {};
  let html = "";
  const t = m.tests;
  if (t) {
    const word = { pass: "测试通过", fail: "测试坏了", flaky: "测试时好时坏", unknown: "测试结果不明" }[t.state] || esc(t.state);
    const shared = t.shared;
    const source = shared && (state.machines || []).find(m => m.machine === shared.runner);
    const reason = { different_suite: "测试定义不同", different_environment: "测试环境不同", unverified: "待复核" };
    const origin = shared ? [
      shared.runner === "self" ? "本机运行" : "运行机 " + (source?.name || short(shared.runner)),
      shared.environment, reason[shared.state] || (shared.state === "settled" ? "已复用" : "")
    ].filter(Boolean).join(" · ") : "";
    const running = t.running ? `<span class="chip">在测 ${esc(short(t.running.commit))}</span>` : "";
    const untested = t.untested ? `<span class="chip">${t.untested} 个没测</span>` : "";
    html += `<div class="tests ${esc(t.state)}"><span class="big">${word}</span>
      <span class="muted mono">${esc(short(t.tested))}</span>${running}${untested}
      <span class="muted">${t.source === "note" ? "（来自主干上的说明）" : esc(origin)}</span></div>`;
    for (const f of t.failures || []) {
      if (f.state === "flaky") {
        html += `<div class="item"><span class="chip warn">${esc(f.block)}</span> 时好时坏（不怪某次落地）</div>`;
        continue;
      }
      const c = f.culprit_landing;
      const where = c && c.change ? `坏在 ${who(c.change)}` : c && c.external ? `坏在非落地提交 <code>${esc(short(c.commit))}</code>` : c ? `坏在 <code>${esc(short(c.commit))}</code>` : "还没找到是哪次落地";
      const fixer = c && c.fixer ? `，<b>${esc(c.fixer.who_text || c.fixer.dir || "")}</b> 在修` : "，没人在修";
      html += `<div class="item"><span class="chip bad">${esc(f.block)}</span> ${where}${fixer}
        <span class="muted">连续 ${esc(f.subsequent_failures)} 次</span></div>`;
    }
  }
  if (m.queue === null || m.queue === undefined) html += "<h3>排队</h3>" + NO_DATA;
  else if (m.queue.length) html += "<h3>排队</h3>" + m.queue.map((e) => `<div class="wait"><span class="chip ${e.state === "waiting" ? "warn" : ""}">${esc({ waiting: "在等", queued: "排着", running: "在落" }[e.state] || e.state)}</span>
      <div>${e.change ? who(e.change) : esc(e.message)}<div class="muted">#${esc(e.entry)} · ${ago(e.enqueued)}${e.detail ? " · " + esc(typeof e.detail === "string" ? e.detail : JSON.stringify(e.detail)) : ""}</div></div><div class="acts">${queueButtons(e)}</div></div>`).join("");
  html += "<h3>最近的落地</h3>";
  if (m.landings === null || m.landings === undefined) html += NO_DATA;
  else if (!m.landings.length) html += NONE("主干上还没有提交");
  else html += m.landings.map((l) => {
      const by = l.change ? esc(l.who_text || l.author) : `${esc(l.author)}，不是落地`;
      const undo = l.change ? `<button class="act" data-act="revert" data-landing="${esc(l.commit)}" data-subject="${esc(l.subject)}">撤回</button>` : "";
      return `<div class="landed"><div><b>${esc(l.subject)}</b><div class="muted">${by} · ${ago(l.time)} · <span class="mono">${esc(short(l.commit))}</span></div></div><div class="acts">${undo}</div>${l.tests === "pass" ? '<span class="chip ok">过</span>' : l.tests === "fail" ? '<span class="chip bad">坏</span>' : "<span></span>"}</div>`;
    }).join("");
  setCount("main", "");
  return html;
}

function renderAlarms() {
  const alarms = state.alarms || [];
  const held = state.held || [];
  $("sec-alarms").hidden = !alarms.length;
  $("sec-held").hidden = !held.length;
  const html = alarms.length
    ? alarms.map((a) => `<div class="item"><div class="text">${esc(a.text)}</div><div class="muted">${[esc(a.plugin), a.dir && `<span class="mono">${esc(a.dir)}</span>`, ago(a.since)].filter(Boolean).join(" · ")}</div></div>`).join("")
    : "";
  $("held").innerHTML = held.length
    ? held.map((h) => `<div class="item"><span class="chip">${esc(h.plugin)}</span>${h.todo ? '<span class="chip warn">要办</span>' : '<span class="chip">附注</span>'}
        <span class="mono">${esc(h.dir)}</span> <span class="muted">${esc(h.key)} · ${esc(h.reason)} · ${ago(h.since)}</span>
        <div class="text">${esc(String(h.text || "").slice(0, 400))}</div></div>`).join("")
    : "";
  setCount("alarms", String(alarms.length));
  setCount("held", String(held.length));
  return html;
}

function renderDecisions() {
  const list = state.decisions || [];
  setCount("decisions", String(list.length));
  $("sec-decisions").hidden = !list.length;
  return list.map((d) => `<div class="item"><b>${esc(d.title)}</b> <span class="muted">${ago(d.since)}</span>
    ${d.detail ? `<div class="text muted">${esc(typeof d.detail === "string" ? d.detail : JSON.stringify(d.detail))}</div>` : ""}
    <ol class="opts">${d.options.map((o) => `<li>${esc(o.label)} <span class="muted">${esc(o.effect)}</span></li>`).join("")}</ol></div>`).join("");
}

const KIND = {
  opened: "开始", version: "新版本", conflict_found: "撞上", conflict_cleared: "不撞了", enqueued: "排队",
  candidate: "候选", waiting: "在等", landed: "落地", reverted: "撤回", rejected: "被拒", noop: "已在主干",
  canceled: "取消", closed: "结束", main_advanced: "主干前进", dir_connected: "接入目录",
};

function eventText(e) {
  const d = e.data || {};
  switch (e.kind) {
    case "conflict_found": return `和 ${d.with ? short(d.with) : "主干"}：${(d.paths || []).join("、")}`;
    case "conflict_cleared": return `和 ${d.with ? short(d.with) : "主干"}`;
    case "version": return `第 ${d.seq} 版`;
    case "landed": return `主干 ${short(d.main)}`;
    case "rejected": case "noop": return d.reason || "";
    case "waiting": return d.message || "";
    case "main_advanced": return `${short(d.from)} → ${short(d.to)}`;
    case "opened": return d.title || "";
    case "dir_connected": return d.branch ? `${d.dir || ""}（${d.branch}）` : (d.dir || "");
    default: return d.entry ? `#${d.entry}` : "";
  }
}

function changeLabel(id) {
  if (!id || !state) return "";
  for (const m of state.machines || []) for (const d of m.dirs) if (d.change === id) return d.title || short(id);
  return short(id);
}

function renderEvents() {
  const box = $("events");
  if (!events.length) { box.innerHTML = NONE("页面打开以后还没有新事件"); return; }
  box.innerHTML = events.slice().reverse().map((e) => {
    const t = new Date(e.time * 1000).toLocaleTimeString("zh-CN", { hour12: false });
    return `<div class="ev${e.fresh ? " fresh" : ""}"><span class="muted">${t}</span>
      <span>${esc(KIND[e.kind] || e.kind)}</span><span>${esc(changeLabel(e.change))} <span class="muted">${esc(eventText(e))}</span></span></div>`;
  }).join("");
  for (const e of events) e.fresh = false;
}

const CARD_STATE = {
  waiting: ["等待", ""], active: ["正在做", "ok"],
  stopped: ["暂停 · 已叫停", ""], blocked: ["暂停 · 做不下去", "bad"], failed: ["暂停 · 派工失败", "bad"],
  done: ["关闭 · 已完成", "ok"], dropped: ["关闭 · 已放弃", ""], replaced: ["关闭 · 已换卡", ""],
};

function waitAt(t) {
  if (!t) return "";
  const d = new Date(t * 1000), now = new Date();
  const hm = d.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false });
  const sameDay = d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth() && d.getDate() === now.getDate();
  return sameDay ? hm : d.toLocaleDateString("zh-CN", { month: "numeric", day: "numeric" }) + " " + hm;
}

function waitText(w) {
  if (!w) return "";
  const parts = [`等 ${w.reason || "重试"}`];
  if (w.check_at) {
    const left = w.check_at - Math.floor(Date.now() / 1000);
    parts.push(left > 0 ? `预计 ${waitAt(w.check_at)}` : `已到 ${waitAt(w.check_at)}`);
  }
  return parts.join(" · ");
}

function renderCards() {
  if (!Array.isArray(state.cards)) return NO_DATA;
  const cards = state.cards || [];
  const running = state.dispatch_running && new Set(state.dispatch_running.map((job) => job.id));

  return cards.map((c) => {
    const [text, kind] = CARD_STATE[c.reason || c.state] || [c.state, ""];
    const goal = (c.title || c.goal || "").trim().split("\n")[0];
    const machine = c.worker_machine || c.on || c.machine || localMachine();
    const place = machineName(machine);
    const attrs = `data-card="${esc(c.id)}" data-goal="${esc(goal)}" data-place="${esc(place)}" data-machine="${esc(machine)}"`;
    const button = (op, label) => `<button class="act" data-act="${op}" ${attrs}>${label}</button>`;
    const active = c.state !== "closed";
    const actions = [`<button class="act" data-progress="${esc(c.id)}">进度</button>`];
    if (active) {
      actions.push(button("card-say", "补话"), button("card-move", "换机器"));
      if (c.state === "waiting" && c.wait) actions.push(button("card-continue", "提前继续"));
      actions.push(c.state === "paused" ? button("card-continue", "继续") : button("card-stop", "停止"));
    }
    const meta = [
      [c.to, c.model, c.effort].filter(Boolean).join(" "), place, c.agent,
      active && (c.running != null || (running && machine === localMachine())) &&
        ((c.running ?? running.has(c.id)) ? "派工进程在运行" : "派工进程未运行"),
      c.confirmed == null ? "" : c.confirmed ? "对方已确认" : "待对方确认",
      c.waiting_for?.length && "等 " + c.waiting_for.join("、"),
      waitText(c.wait),
      ago(c.end || c.start), short(c.id),
    ].filter(Boolean).join(" · ");
    return `<div class="item"><span class="chip ${kind}">${esc(text)}</span><b>${esc(goal)}</b><div class="card-actions">${actions.join("")}</div>
      <div class="muted">${esc(meta)}</div>${c.result ? `<div class="text">${esc(c.result)}</div>` : ""}</div>`;
  }).join("") || NONE("这一天没有派出去的卡");
}

function setCount(id, text) {
  const h = $("sec-" + id).querySelector("h2");
  let n = h.querySelector(".n");
  if (!n) { n = document.createElement("span"); n.className = "n"; h.appendChild(n); }
  n.textContent = text;
}

function headline() {
  const m = state.main || {}, t = m.tests?.state, dirs = (state.machines || []).flatMap((x) => x.dirs), open = dirs.filter((d) => d.change).length;
  const word = { pass: "主干正常", fail: "主干测试坏了", flaky: "主干测试时好时坏" }[t] || (open ? `${open} 个改动在做` : "没有进行中的改动");
  const rest = [t && open && `${open} 个改动在做`, m.queue?.length && `${m.queue.length} 个在排队`].filter(Boolean).join("，");
  $("sum").innerHTML = esc(word) + (rest ? `<span>，${esc(rest)}</span>` : "");
}

function render() {
  if (!state) return;
  $("repo").textContent = state.repo || "";
  headline();
  $("sec-cards").hidden = !installed("card");
  $("cards").innerHTML = renderCards();
  refreshProgress();
  $("who").innerHTML = renderWho();
  $("conflicts").innerHTML = renderConflicts();
  $("main").innerHTML = renderMain();
  $("alarms").innerHTML = renderAlarms();
  $("decisions").innerHTML = renderDecisions();
  const errs = state.errors || [];
  $("errors").hidden = !errs.length;
  $("errors").innerHTML = errs.map((e) => `<div><b>${esc(e.what)}</b>：${esc(e.message)}</div>`).join("");
  const missing = (state.plugins || []).filter((p) => p.state === "missing").map((p) => p.name);
  $("footer").textContent = new Date(state.time * 1000).toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false }) + (missing.length ? ` · 没装 ${missing.join("、")}` : "");
  renderEvents();
}

function live(on, text) {
  const el = $("live");
  el.className = on ? "" : "off";
  el.textContent = text;
}

// 页面藏到后台就断开，服务没人看时不再盯着变化。切回来从最后的序号接上。
function connect() {
  clearTimeout(retry);
  source?.close();
  if (document.hidden) return;
  const url = lastSeq === null ? "/api/stream" : `/api/stream?since=${lastSeq}`;
  source = new EventSource(url);
  source.addEventListener("hello", (m) => { lastSeq = JSON.parse(m.data).seq; live(true, ""); });
  source.addEventListener("aigit", (m) => {
    const e = JSON.parse(m.data);
    if (lastSeq !== null && e.seq <= lastSeq) return; // 已经有了
    lastSeq = e.seq;
    e.fresh = true;
    events.push(e);
    if (events.length > MAX_EVENTS) events.splice(0, events.length - MAX_EVENTS);
    renderEvents();
  });
  source.addEventListener("state", (m) => {
    const data = JSON.parse(m.data);
    if (data.loading) {
      live(false, "正在读取仓库状态…");
      return;
    }
    state = data;
    live(true, "");
    render();
  });
  source.addEventListener("gap", (m) => { const g = JSON.parse(m.data); live(true, `中间的事件没补全：${g.message}`); });
  source.onerror = () => {
    live(false, "断了，重连中…");
    // 浏览器自己会重连（带上最后的序号）；它放弃了就自己再连。
    if (source.readyState === EventSource.CLOSED) retry = setTimeout(connect, 3000);
  };
}
document.addEventListener("visibilitychange", connect);

setInterval(() => { if (state) { $("who").innerHTML = renderWho(); } }, 30000); // 只刷新“几分钟前”，不拿数据
connect();
