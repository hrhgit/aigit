// aigit 总览的页面：连着服务的推送（SSE），收到总览就重画，收到事件就加一行。不轮询。
"use strict";

let state = null;
let lastSeq = null;
let source = null;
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
  const warning = sync.forgotten ? "已注销" : sync.missing ? "来源未见" : sync.stale ? "现状单已过期" : "";
  const info = [short(m.machine), sync.main && "主干 " + short(sync.main),
    sync.written && "更新于 " + ago(sync.written), sync.facts?.includes("test") && "发布测试结论"];
  return `<span class="muted">${esc(info.filter(Boolean).join(" · "))}</span>
    ${warning ? `<span class="chip warn">${esc(warning)}</span>` : ""}`;
}

function renderWho() {
  const machines = state.machines || [];
  const withAgent = installed("agent");
  if (!machines.length) return syncSummary() + NONE("没有工作目录");
  let busy = 0;
  const parts = machines.map((m) => {
    const label = m.name || (m.machine ? `机器 ${short(m.machine)}` : "不知道在哪台机器");
    const rows = m.dirs.map((d) => {
      const st = d.state;
      if (st === "busy") busy++;
      const stCell = st ? `<span class="s-${st}"><span class="dot"></span>${STATE_TEXT[st] || esc(st)}</span>` : '<span class="s-nodata muted"><span class="dot"></span>没有数据</span>';
      const ch = d.change
        ? `${d.title ? `<b>${esc(d.title)}</b> ` : ""}<span class="muted mono">${esc(short(d.change))}</span>`
        : '<span class="muted">没有进行中的改动</span>';
      const conf = d.conflicts > 0 ? `<span class="chip bad">撞 ${d.conflicts}</span>` : "";
      const gone = d.gone === true ? '<span class="chip warn">目录没了</span>' : "";
      const held = d.agent && d.agent.held ? `<span class="chip warn">话 ${d.agent.held}</span>` : "";
      const metaParts = [];
      if (d.change) metaParts.push(`${d.versions} 版 · 落地 ${d.landed} 次 · ${ago(d.updated)}`);
      if (d.agent && d.agent.blocked > 0) metaParts.push(`冲突挡过 ${d.agent.blocked} 次`);
      const meta = metaParts.length ? `<span class="muted">${metaParts.join(" · ")}</span>` : "";
      const acts = actButtons(m, d, withAgent);
      return `<tr>
        <td class="mono">${esc(d.dir || "?")}${d.branch ? `<div class="muted">${esc(d.branch)}</div>` : ""}</td>
        <td>${esc(d.who_text || "")}</td>
        ${withAgent ? `<td>${stCell}</td>` : ""}
        <td>${ch} ${conf}${gone}${held}<div>${meta}</div>${acts}</td>
        <td class="files">${files(d.files, d.files_total)}</td></tr>`;
    }).join("");
    const header = `<div class="machine">${esc(label)}${m.local ? ' <span class="muted">（本机）</span>' : ""}
      <span class="muted">${m.dirs.length} 个目录</span> ${machineSummary(m)}</div>`;
    if (!rows) return header;
    return header + `<table><thead><tr><th>目录</th><th>谁</th>${withAgent ? "<th>状态</th>" : ""}<th>改动</th><th>在改的文件</th></tr></thead><tbody>${rows}</tbody></table>`;
  });
  const counts = [state.sync && `${machines.length} 台机器`, withAgent && `${busy} 个忙着`];
  setCount("who", counts.filter(Boolean).join(" · "));
  return syncSummary() + parts.join("");
}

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
  let html = list.length
    ? list.map((c) => `<div class="item">${who(c.a)} <span class="chip bad">撞</span> ${who(c.b)}
        <div class="files">${files(c.paths, (c.paths || []).length)} <span class="muted">${ago(c.since)}</span></div></div>`).join("")
    : NONE("没有冲突");
  if (state.crosscheck !== null && state.crosscheck !== undefined) {
    const cc = state.crosscheck;
    html += `<h3>交叉检查：会坏的调用（${cc.length}）</h3>`;
    html += cc.length
      ? cc.map((h) => `<div class="item">${who(h.a)} → ${who(h.b)}<div class="text">${esc(h.text)}</div></div>`).join("")
      : NONE("没有");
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
  html += "<h3>排队</h3>";
  if (m.queue === null || m.queue === undefined) html += NO_DATA;
  else if (!m.queue.length) html += NONE("没有排队的请求");
  else html += `<table>${m.queue.map((e) => `<tr><td class="mono">#${esc(e.entry)}</td>
      <td><span class="chip ${e.state === "waiting" ? "warn" : ""}">${esc(e.state)}</span></td>
      <td>${e.change ? who(e.change) : esc(e.message)}${e.detail ? `<div class="muted">${esc(typeof e.detail === "string" ? e.detail : JSON.stringify(e.detail))}</div>` : ""}</td>
      <td class="muted">${ago(e.enqueued)}</td><td><div class="acts">${queueButtons(e)}</div></td></tr>`).join("")}</table>`;
  html += "<h3>最近的落地</h3>";
  if (m.landings === null || m.landings === undefined) html += NO_DATA;
  else if (!m.landings.length) html += NONE("主干上还没有提交");
  else html += `<table>${m.landings.map((l) => {
      const tests = l.tests === "pass" ? '<span class="chip ok">过</span>' : l.tests === "fail" ? '<span class="chip bad">坏</span>' : "";
      const by = l.change ? esc(l.who_text || l.author) : `<span class="muted">${esc(l.author)}（不是落地）</span>`;
      const undo = l.change ? `<button class="act" data-act="revert" data-landing="${esc(l.commit)}" data-subject="${esc(l.subject)}">撤回</button>` : "";
      return `<tr><td class="mono">${esc(short(l.commit))}</td><td>${tests}</td><td>${esc(l.subject)}<div class="muted">${by}</div></td><td class="muted">${ago(l.time)}</td><td>${undo}</td></tr>`;
    }).join("")}</table>`;
  setCount("main", m.queue ? `排队 ${m.queue.length}` : "");
  return html;
}

function renderAlarms() {
  const alarms = state.alarms || [];
  const held = state.held || [];
  let html = "<h3>报警</h3>";
  html += alarms.length
    ? alarms.map((a) => `<div class="item"><span class="chip bad">${esc(a.plugin)}</span><span class="chip">${esc(a.kind)}</span>
        ${a.dir ? `<span class="mono muted">${esc(a.dir)}</span>` : ""} <span class="muted">${ago(a.since)}</span><div class="text">${esc(a.text)}</div></div>`).join("")
    : NONE("没有报警");
  html += "<h3>还挂在目录上、没交给 agent 的话</h3>";
  html += held.length
    ? held.map((h) => `<div class="item"><span class="chip">${esc(h.plugin)}</span>${h.todo ? '<span class="chip warn">要办</span>' : '<span class="chip">附注</span>'}
        <span class="mono">${esc(h.dir)}</span> <span class="muted">${esc(h.key)} · ${esc(h.reason)} · ${ago(h.since)}</span>
        <div class="text">${esc(String(h.text || "").slice(0, 400))}</div></div>`).join("")
    : NONE("没有");
  setCount("alarms", `${alarms.length} / ${held.length}`);
  return html;
}

function renderDecisions() {
  const list = state.decisions || [];
  setCount("decisions", String(list.length));
  if (!list.length) return NONE("没有要人决定的事");
  return list.map((d) => `<div class="item"><b>${esc(d.title)}</b> <span class="muted">${ago(d.since)}</span>
    ${d.detail ? `<div class="text muted">${esc(typeof d.detail === "string" ? d.detail : JSON.stringify(d.detail))}</div>` : ""}
    <ol class="opts">${d.options.map((o) => `<li>${esc(o.label)}：<span class="muted">${esc(o.effect)}</span></li>`).join("")}</ol></div>`).join("");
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
    return `<div class="ev${e.fresh ? " fresh" : ""}"><span class="mono muted">#${e.seq}</span><span class="muted">${t}</span>
      <span>${esc(KIND[e.kind] || e.kind)}</span><span>${esc(changeLabel(e.change))} <span class="muted">${esc(eventText(e))}</span></span></div>`;
  }).join("");
  for (const e of events) e.fresh = false;
}

function setCount(id, text) {
  const h = $("sec-" + id).querySelector("h2");
  let n = h.querySelector(".n");
  if (!n) { n = document.createElement("span"); n.className = "n"; h.appendChild(n); }
  n.textContent = text;
}

function render() {
  if (!state) return;
  $("repo").textContent = state.repo || "";
  $("who").innerHTML = renderWho();
  $("conflicts").innerHTML = renderConflicts();
  $("main").innerHTML = renderMain();
  $("alarms").innerHTML = renderAlarms();
  $("decisions").innerHTML = renderDecisions();
  const errs = state.errors || [];
  $("errors").hidden = !errs.length;
  $("errors").innerHTML = errs.map((e) => `<div><b>${esc(e.what)}</b>：${esc(e.message)}</div>`).join("");
  const missing = (state.plugins || []).filter((p) => p.state === "missing").map((p) => p.name);
  $("footer").textContent = `第 ${state.seq} 个事件 · ${new Date(state.time * 1000).toLocaleTimeString("zh-CN", { hour12: false })} 整理` +
    (missing.length ? ` · 没装：${missing.join("、")}` : "");
  renderEvents();
}

function live(on, text) {
  const el = $("live");
  el.className = "live " + (on ? "on" : "off");
  el.textContent = text;
}

function connect() {
  const url = lastSeq === null ? "/api/stream" : `/api/stream?since=${lastSeq}`;
  source = new EventSource(url);
  source.addEventListener("hello", (m) => { lastSeq = JSON.parse(m.data).seq; live(true, "实时"); });
  source.addEventListener("aigit", (m) => {
    const e = JSON.parse(m.data);
    if (lastSeq !== null && e.seq <= lastSeq) return; // 已经有了
    lastSeq = e.seq;
    e.fresh = true;
    events.push(e);
    if (events.length > MAX_EVENTS) events.splice(0, events.length - MAX_EVENTS);
    renderEvents();
  });
  source.addEventListener("state", (m) => { state = JSON.parse(m.data); render(); });
  source.addEventListener("gap", (m) => { const g = JSON.parse(m.data); live(true, `中间的事件没补全：${g.message}`); });
  source.onerror = () => {
    live(false, "断了，重连中…");
    // 浏览器自己会重连（带上最后的序号）；它放弃了就自己再连。
    if (source.readyState === EventSource.CLOSED) setTimeout(connect, 3000);
  };
}

setInterval(() => { if (state) { $("who").innerHTML = renderWho(); } }, 30000); // 只刷新“几分钟前”，不拿数据
connect();
