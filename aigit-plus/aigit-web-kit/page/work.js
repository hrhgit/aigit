// 工作记录：仓库任务时间轴 + 活跃目录影响范围双向联动。数据来自 /api/work，服务说变了才重取，不轮询。
"use strict";
{
const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => "&#" + c.charCodeAt(0) + ";");
const hm = (t) => new Date(t * 1000).toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false });
const when = (t) => t < DAY ? new Date(t * 1000).toLocaleDateString("zh-CN", { month: "numeric", day: "numeric" }) + " " + hm(t) : hm(t);
const waitTime = (t) => (t < DAY || t >= DAY + 86400) ? new Date(t * 1000).toLocaleDateString("zh-CN", { month: "numeric", day: "numeric" }) + " " + hm(t) : hm(t);
const waitLabel = (w) => w ? [
  `等 ${w.reason || "重试"}`,
  w.check_at && (w.check_at > at() ? "预计 " + waitTime(w.check_at) : "已到 " + waitTime(w.check_at)),
].filter(Boolean).join(" · ") : "";
const span = (s) => s < 60 ? "不到 1 分钟" : s < 3600 ? Math.round(s / 60) + " 分钟" : s < 172800 ? (s / 3600).toFixed(1).replace(".0", "") + " 小时" : Math.round(s / 86400) + " 天";
const plain = (s) => String(s || "").replace(/\*\*|`/g, "").replace(/^#+ /gm, "").replace(/\[([^\]]+)\]\([^)]*\)/g, "$1");
const HOST = { claude: "Claude", codex: "Codex", agy: "agy", dsh: "dsh" };
const host = (h) => HOST[h] || h || "未知宿主";
const linesOf = (s) => plain(s).split("\n").map((l) => l.trim()).filter(Boolean);
const STALE = 900, LEFT = 3600, FEW = 12;

let D = null, NOW = 0, DAY = 0, M = [], TASKS = [], taskById = {}, nodes = {}, parts = [], W = 600;
let T = null, sel = null, range = "day", view = innerWidth <= 620 ? "list" : "line", find = "", pathFilter = "";
let hoverTaskId = null, hoverPath = "";
const wide = new Set(), treeClosed = new Set(), treeOpened = new Set(), full = new Map();
try { const s = JSON.parse(localStorage.getItem("aigit-work") || "{}"); range = s.range || range; view = s.view || view; } catch { /* 存不了就用默认的 */ }

const normPath = (p) => String(p || "").trim().replace(/^\.\//, "").replace(/\/+/g, "/");
const pathMatches = (target, filter) => {
  if (!filter) return true;
  if (target === filter) return true;
  if (filter.endsWith("/")) return target.startsWith(filter) || (target.endsWith("/") && filter.startsWith(target));
  return target.endsWith("/") && filter.startsWith(target);
};
const taskTouches = (task, filter) => !filter || task.allPaths.some((p) => pathMatches(p, filter));

// 把一组文件/目录路径聚合成最多 2 个直观的模块/目录标签，方便在任务行上一眼感知影响范围。
function summarizeAreas(actual, planned) {
  const pick = (list, isPlan) => {
    const map = new Map();
    for (const raw of list) {
      const p = normPath(raw); if (!p) continue;
      const segs = p.replace(/\/$/, "").split("/");
      let prefix, label;
      if (segs.length === 1) { prefix = p; label = p; }
      else if (segs.length === 2) { prefix = segs[0] + "/"; label = segs[0]; }
      else { prefix = segs[0] + "/" + segs[1] + "/"; label = segs[1]; }
      if (!map.has(prefix)) map.set(prefix, { prefix, label, count: 0, plan: isPlan });
      map.get(prefix).count++;
    }
    return [...map.values()].sort((a, b) => b.count - a.count || a.label.localeCompare(b.label));
  };
  const act = pick(actual, false);
  return act.length ? act : pick(planned, true);
}

function load(data) {
  D = data; NOW = D.time; DAY = new Date(NOW * 1000).setHours(0, 0, 0, 0) / 1000;
  nodes = {}; taskById = {};
  $("overview").hidden = $("issues").hidden = D.has_overview === false;
  $("no-conflicts").hidden = D.has_conflicts !== false;
  M = (D.machines || []).map((m) => ({
    ...m, seen: m.local ? NOW : m.written || 0,
    name: m.name ? m.name.replace(/\.local$/, "") : m.local ? "本机" : m.machine ? m.machine.slice(0, 8) : "未知机器",
  }));
  const machineOf = (id) => M.find((m) => m.machine === id) || M[0] || { machine: id || "", name: id ? id.slice(0, 8) : "本机", local: true, seen: NOW };

  TASKS = (D.tasks || []).map((raw) => {
    const m = machineOf(raw.machine);
    const key = `t/${raw.machine || ""}/${raw.id}`;
    const task = { ...raw, key, m };
    task.named = !!task.title;
    task.title ||= linesOf(task.goal)[0] || "没有目标";
    task.planPaths = [...new Set((task.files || []).map(normPath).filter(Boolean))];
    task.actualPaths = [...new Set((task.actual || []).map(normPath).filter(Boolean))];
    task.allPaths = [...new Set([...task.actualPaths, ...task.planPaths])];
    task.areas = summarizeAreas(task.actualPaths, task.planPaths);
    task.turns = (task.turns || []).map((q, i, arr) => {
      const turn = { ...q, task, next: arr[i + 1], id: `${key}/q/${q.start}/${i}` };
      turn.on = turn.state === "running" || turn.state === "waiting";
      turn.stop = turn.state === "running"
        ? (NOW - m.seen < STALE ? NOW : m.seen)
        : turn.end ?? Math.max(turn.start, Math.min(turn.last_seen || turn.start, turn.next?.start ?? Infinity));
      nodes[turn.id] = { kind: "turn", q: turn, task };
      return turn;
    });
    const maxTurnStop = task.turns.length ? Math.max(...task.turns.map((q) => q.stop)) : 0;
    const maxLand = (task.landings || []).length ? Math.max(...task.landings.map((l) => l.time || 0)) : 0;
    const ongoing = task.state !== "closed";
    task.first = Math.min(task.start || Infinity, ...task.turns.map((q) => q.start));
    if (!Number.isFinite(task.first)) task.first = task.start || NOW;
    task.stop = ongoing
      ? Math.max(task.last || task.start, maxTurnStop, maxLand, task.turns.some((q) => q.on) ? (NOW - m.seen < STALE ? NOW : m.seen) : 0)
      : Math.max(task.end || task.last || task.start, maxTurnStop, maxLand);
    if (task.state === "waiting") task.stop = Math.max(task.stop, NOW);
    task.words = [
      task.id, task.title, task.goal, task.result, task.done_when, task.plan, task.wait?.reason, ...(task.bounds || []), ...(task.lessons || []),
      ...task.allPaths, task.dir, m.name, host(task.agent),
      ...task.turns.flatMap((q) => [q.text, q.reply]),
      ...(task.landings || []).flatMap((l) => [l.subject, ...(l.files || [])]),
    ].join("\n").toLowerCase();
    nodes[key] = { kind: "task", task };
    taskById[task.id] = task;
    return task;
  });

  if (!nodes[sel]) {
    const active = TASKS.find((t) => isLive(t)) || TASKS[0];
    sel = active?.key || null;
  }
}

const at = () => T ?? NOW;
const from = () => (range === "day" ? DAY : 0);
const doingTurn = (q) => q.start <= at() && at() <= q.stop && (T !== null || q.state === "running");
const isLive = (task) => {
  const t = at();
  if (task.turns.some(doingTurn)) return true;
  if (task.state === "active" && task.start <= t && (task.end == null || t <= task.end)) return true;
  return false;
};
const isQueued = (task) => task.state === "waiting" && task.start <= at();
const isBad = (task) => (task.conflict?.length > 0 && task.state === "active") || task.reason === "failed" || task.reason === "blocked";

function taskIntervals(task) {
  if (task.turns.length) return task.turns.map((q) => [q.start, q.stop, doingTurn(q)]);
  const a = task.start, b = Math.max(task.stop, a + 60);
  if (b - a < 3600) return [[a, b, isLive(task)]];
  return [[a, a + 60, false], [b - 60, b, isLive(task)]];
}

function visibleByTime() {
  const f = from(), t = at();
  return TASKS.filter((task) => {
    const active = task.state !== "closed";
    return task.first <= t && (active || task.stop >= f);
  });
}

function sortedTasks(list) {
  const rank = (task) => {
    if (task.turns.some(doingTurn)) return 0;
    if (task.conflict?.length && task.state === "active") return 1;
    if (task.state === "active") return 2;
    if (task.state === "waiting") return 3;
    if (task.state === "paused") return 4;
    return 5;
  };
  return [...list].sort((a, b) => rank(a) - rank(b) || b.stop - a.stop || b.start - a.start);
}

function axis(baseTasks) {
  const iv = baseTasks.flatMap(taskIntervals);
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
const HOSTS = { claude: "M8 2v12M2 8h12M3.8 3.8l8.4 8.4M12.2 3.8l-8.4 8.4", codex: "m3 4.5 3.5 3.5L3 11.5M8.5 12H13", agy: "m3 12.5 5-9 5 9M5 9.5h6", dsh: "M4.5 3.5H7a4.5 4.5 0 0 1 0 9H4.5z", "": "M4 8h8M8 4v8" };
const CARD_STATE = {
  waiting: ["等待", ""], active: ["正在做", "run"],
  stopped: ["暂停 · 已叫停", ""], blocked: ["暂停 · 做不下去", "you"], failed: ["暂停 · 派工失败", "you"],
  done: ["关闭 · 已完成", ""], dropped: ["关闭 · 已放弃", ""], replaced: ["关闭 · 已换卡", ""],
};
const cardState = (task) => CARD_STATE[task.reason || task.state] || [task.state, ""];

// 活跃目录树：只聚合当前时间范围里被任务触及过的目录和文件，并自动压缩单子目录链。
function buildTree(tasks) {
  const root = { name: "", path: "", dir: true, children: new Map(), tasks: new Set(), live: false, bad: false };
  const touch = (node, task) => {
    node.tasks.add(task.key);
    if (isLive(task) || isQueued(task)) node.live = true;
    if (isBad(task)) node.bad = true;
  };
  let fileCount = 0;
  const seenFiles = new Set();
  for (const task of tasks) {
    for (const raw of task.allPaths) {
      const isDir = raw.endsWith("/");
      const segs = raw.replace(/\/$/, "").split("/").filter(Boolean);
      if (!segs.length) continue;
      if (!isDir) seenFiles.add(raw);
      let cur = root, acc = "";
      for (let i = 0; i < segs.length; i++) {
        const last = i === segs.length - 1;
        const seg = segs[i];
        const nodeIsDir = !last || isDir;
        acc = acc ? `${acc}/${seg}` : seg;
        const key = nodeIsDir ? acc + "/" : acc;
        if (!cur.children.has(key)) {
          cur.children.set(key, { name: seg, path: key, dir: nodeIsDir, children: new Map(), tasks: new Set(), live: false, bad: false });
        }
        cur = cur.children.get(key);
        touch(cur, task);
      }
    }
  }
  fileCount = seenFiles.size;
  const compact = (node) => {
    const kids = [...node.children.values()].map(compact);
    kids.sort((a, b) => (b.dir - a.dir) || (b.live - a.live) || (b.tasks.size - a.tasks.size) || a.name.localeCompare(b.name));
    node.list = kids;
    if (node.path && node.dir && kids.length === 1 && kids[0].dir && kids[0].tasks.size === node.tasks.size) {
      const only = kids[0];
      return { ...only, name: `${node.name}/${only.name}` };
    }
    return node;
  };
  return { root: compact(root), fileCount };
}

function drawTree(tasks) {
  const { root, fileCount } = buildTree(tasks);
  $("scope-meta").textContent = fileCount ? `${fileCount} 个文件` : tasks.length ? "仅目录计划" : "";
  $("scope-clear").hidden = !pathFilter;
  if (!root.list.length) {
    $("tree").innerHTML = '<div class="tree-empty">这一段时间还没有涉及文件的任务。</div>';
    $("scope-hint").hidden = true;
    return;
  }
  const rows = [];
  const walk = (nodesList, depth) => {
    for (const n of nodesList) {
      const hasKids = n.dir && n.list.length > 0;
      const defaultOpen = depth === 0 || (pathFilter && (pathFilter.startsWith(n.path) || n.path.startsWith(pathFilter)));
      const open = hasKids && (treeOpened.has(n.path) || (defaultOpen && !treeClosed.has(n.path)));
      const active = pathFilter === n.path;
      const dot = n.bad ? '<i class="tdot bad" title="存在冲突或失败"></i>' : n.live ? '<i class="tdot live" title="有进行中的任务"></i>' : "";
      const toggle = hasKids
        ? `<button type="button" class="tw" data-tree-toggle="${esc(n.path)}" aria-expanded="${open}" aria-label="展开或收起 ${esc(n.path)}">${icon(CHEV)}</button>`
        : '<span class="tw-pad"></span>';
      rows.push(`<div class="tn ${n.dir ? "dir" : "file"}${active ? " active" : ""}" style="--d:${depth}" data-path="${esc(n.path)}">${toggle}<button type="button" class="tp" data-path-filter="${esc(n.path)}" title="${esc(n.path)} · 涉及 ${n.tasks.size} 个任务"><span class="tp-name">${esc(n.dir ? n.name + "/" : n.name)}</span>${dot}<span class="tc">${n.tasks.size}</span></button></div>`);
      if (open) walk(n.list, depth + 1);
    }
  };
  walk(root.list, 0);
  $("tree").innerHTML = rows.join("");
  applyHighlight();
}

function focusedTask() {
  if (hoverTaskId && nodes[hoverTaskId]?.task) return nodes[hoverTaskId].task;
  const n = nodes[sel];
  return n?.task || null;
}

// 悬停或选中任务时，通过纯 class 切换在目录树上高亮影响范围，绝不重建 DOM。
function applyHighlight() {
  const tree = $("tree"), hint = $("scope-hint");
  const task = focusedTask();
  if (!task || !task.allPaths.length) {
    tree.classList.remove("hl");
    tree.querySelectorAll(".hl-actual,.hl-plan").forEach((el) => el.classList.remove("hl-actual", "hl-plan"));
    hint.hidden = true;
    return;
  }
  tree.classList.add("hl");
  hint.hidden = false;
  hint.textContent = (hoverTaskId ? "预览范围：" : "当前任务：") + task.title;
  const isAct = (p) => task.actualPaths.some((f) => pathMatches(f, p));
  const isPlan = (p) => task.planPaths.some((f) => pathMatches(f, p));
  tree.querySelectorAll(".tn[data-path]").forEach((el) => {
    const p = el.dataset.path;
    const a = isAct(p), pl = !a && isPlan(p);
    el.classList.toggle("hl-actual", a);
    el.classList.toggle("hl-plan", pl);
  });
}

// 悬停目录树节点时，双向高亮时间轴/清单里涉及该路径的任务，纯 class 切换。
function applyPathHover(path) {
  hoverPath = path || "";
  $("rows").querySelectorAll("[data-task]").forEach((el) => {
    const task = nodes[el.dataset.task]?.task;
    el.classList.toggle("path-hit", !!(hoverPath && task && taskTouches(task, hoverPath)));
  });
}

function taskStateText(task) {
  const t = at(), ago = (x) => t - x < 60 ? "刚刚" : span(t - x) + "前";
  if (task.conflict?.length && task.state === "active") return [`${task.conflict.length} 处冲突`, "you"];
  if (task.state === "waiting" && task.wait) return [waitLabel(task.wait), ""];
  if (task.state !== "active") return cardState(task);
  const current = task.turns.filter(doingTurn).at(-1);
  if (current) return [span(Math.max(0, t - current.start)), "run"];
  return ["正在做 · " + ago(Math.min(task.stop, t)), "run"];
}

function areaPills(task) {
  if (!task.areas.length) return "";
  const shown = task.areas.slice(0, 2).map((a) =>
    `<button type="button" class="area${a.plan ? " plan" : ""}" data-path-filter="${esc(a.prefix)}" title="只看影响 ${esc(a.prefix)} 的任务">${esc(a.label)}</button>`
  ).join("");
  const total = task.actual_total || task.actualPaths.length;
  const suffix = total > 0 ? `<span class="area-more">${total} 文件</span>` : task.areas.length > 2 ? `<span class="area-more">+${task.areas.length - 2}</span>` : "";
  return `<div class="areas">${shown}${suffix}</div>`;
}

function whoBadge(task) {
  const cls = isBad(task) ? " bad" : isLive(task) ? " live" : isQueued(task) ? " queue" : "";
  return `<span class="who${cls}" title="${esc(host(task.agent))}">${icon(HOSTS[task.agent] || HOSTS[""])}</span>`;
}

function taskLabel(task) {
  const [st, cls] = taskStateText(task);
  const meta = [
    `<span class="${cls || "soft"}">${esc(st)}</span>`,
    M.length > 1 && `<span class="tag">${esc(task.m.name)}</span>`,
    task.auto && '<span class="tag">自动</span>',
  ].filter(Boolean).join("");
  return `<div class="lab">${whoBadge(task)}<div class="lab-main"><button type="button" class="lab-title" data-id="${esc(task.key)}" title="${esc(task.title)}">${esc(task.title)}</button><div class="tmeta">${meta}</div>${areaPills(task)}</div></div>`;
}

function marks(ls) {
  const g = [];
  [...ls].sort((a, b) => a.time - b.time).forEach((l) => {
    const x = X(l.time) * W, p = g.at(-1), late = l.time > at(), own = l.shared === false;
    if (p && x - p.x < 13 && p.late === late && p.own === own) { p.n++; p.sum += x; p.x = x; } else g.push({ x, sum: x, n: 1, late, own });
  });
  return g.map((p) => `<span class="land${p.n > 1 ? " many" : ""}${p.own ? " own" : ""}${p.late ? " later" : ""}" style="left:${pc(p.sum / p.n / W)}">${p.n > 1 ? p.n : ""}</span>`).join("");
}

const TURN_CLS = { running: "run", waiting: "wait", failed: "cut", lost: "cut", done: "" };
const said = (q) => linesOf(q.text || q.task?.goal).join(" ");

function block(id, a, b, cls, text) {
  const wideEnough = X(b) * W - X(a) * W >= 64;
  return `<button type="button" class="blk ${cls}${a > at() ? " later" : ""}${id === sel ? " sel" : ""}" data-id="${esc(id)}" aria-label="${esc(when(a) + " " + (text || "没有原话"))}" style="left:${pc(X(a))};width:max(6px,calc(${pc(X(b) - X(a))} - 2px))">${wideEnough ? esc(text) : ""}</button>`;
}

function taskLane(task) {
  const f = from();
  const turns = task.turns.filter((q) => q.stop >= f);
  const landings = (task.landings || []).filter((l) => l.time >= f);
  const spanA = Math.max(task.first, f), spanB = Math.max(task.stop, spanA + 60);
  const hasSel = sel === task.key || task.turns.some((q) => q.id === sel);
  const hit = !find || task.words.includes(find);
  const staleBar = task.m.seen < NOW - STALE ? `<span class="dark" style="left:${pc(X(task.m.seen))}"></span>` : "";

  let inner = "";
  if (task.state === "waiting") {
    const label = X(spanB) * W - X(spanA) * W >= 60 ? "等待" : "";
    inner = `<button type="button" class="span queue${sel === task.key ? " sel" : ""}${spanA > at() ? " later" : ""}" data-id="${esc(task.key)}" style="left:${pc(X(spanA))};width:max(18px,calc(${pc(X(spanB) - X(spanA))} - 2px))">${label}</button>`;
  } else if (turns.length) {
    inner = `<button type="button" class="span${sel === task.key ? " sel" : ""}${spanA > at() ? " later" : ""}" data-id="${esc(task.key)}" aria-label="查看任务 ${esc(task.title)}" style="left:${pc(X(spanA))};width:max(8px,calc(${pc(X(spanB) - X(spanA))} - 2px))"></button>`
      + turns.map((q) => block(q.id, Math.max(q.start, f), q.stop, doingTurn(q) ? "run" : q.state === "running" ? "" : TURN_CLS[q.state], said(q))).join("");
  } else {
    const cls = isBad(task) ? " bad" : isLive(task) ? " live" : "";
    const wideEnough = X(spanB) * W - X(spanA) * W >= 64;
    inner = `<button type="button" class="span solo${cls}${sel === task.key ? " sel" : ""}${spanA > at() ? " later" : ""}" data-id="${esc(task.key)}" style="left:${pc(X(spanA))};width:max(8px,calc(${pc(X(spanB) - X(spanA))} - 2px))">${wideEnough ? esc(task.title) : ""}</button>`;
  }

  return `<div class="lane row${hasSel ? " has" : ""}${hit ? " hit" : ""}" data-task="${esc(task.key)}">${taskLabel(task)}<div class="track">${staleBar}${inner}${marks(landings)}</div></div>`;
}

function paginate(tasks) {
  if (find || pathFilter || wide.has("all-tasks") || tasks.length <= FEW + 2) return [tasks, 0];
  const keep = tasks.filter((t, i) => i < FEW || isLive(t) || isQueued(t) || isBad(t) || sel === t.key || t.turns.some((q) => q.id === sel));
  return [keep, tasks.length - keep.length];
}

function drawLine(tasks) {
  const [shown, hidden] = paginate(tasks);
  const body = shown.length
    ? shown.map(taskLane).join("") + (hidden ? `<button type="button" class="more" data-wide="all-tasks">还有 ${hidden} 个较早的任务</button>` : "")
    : `<p class="none">${emptyHint()}</p>`;
  const any = (fn) => TASKS.some(fn);
  const key = [
    ["正在做", "blk run"],
    ["已完成", "blk"],
    ["等待", "span queue", any((t) => t.state === "waiting")],
    ["冲突或失败", "blk bad", any(isBad)],
    ["中断或没看到结束", "blk cut", any((t) => t.turns.some((q) => q.state === "failed" || q.state === "lost"))],
    ["落地", "land"],
    ["落地了，还没共享", "land own", any((t) => (t.landings || []).some((l) => l.shared === false))],
  ].filter((k) => k[2] !== false);
  $("rows").innerHTML = body + `<details id="key"${wide.has("key") ? " open" : ""}><summary>图例</summary><div>${key.map((k) => `<span><i class="${k[1]}"></i>${k[0]}</span>`).join("")}</div></details>`;
}

function drawList(tasks) {
  const [shown, hidden] = paginate(tasks);
  if (!shown.length) { $("rows").innerHTML = `<p class="none">${emptyHint()}</p>`; return; }
  const html = shown.map((task) => {
    const [st, cls] = taskStateText(task);
    const hasSel = sel === task.key || task.turns.some((q) => q.id === sel);
    const summary = linesOf(task.result)[0] || "";
    const landings = (task.landings || []).length;
    const right = [
      `<span class="${cls || "soft"}">${esc(st)}</span>`,
      landings ? `落地 ${landings}` : "",
      M.length > 1 ? task.m.name : "",
    ].filter(Boolean).join(" · ");
    return `<div class="item${hasSel ? " sel" : ""}" data-task="${esc(task.key)}">${whoBadge(task)}<div class="item-body"><div class="item-head"><button type="button" class="lab-title" data-id="${esc(task.key)}">${esc(task.title)}</button>${task.auto ? '<span class="tag">自动</span>' : ""}</div>${areaPills(task)}${summary ? `<p>${esc(summary.slice(0, 120))}</p>` : ""}</div><div class="item-right">${right}</div></div>`;
  }).join("");
  $("rows").innerHTML = `<div class="list">${html}</div>` + (hidden ? `<button type="button" class="more" data-wide="all-tasks">还有 ${hidden} 个较早的任务</button>` : "");
}

function emptyHint() {
  if (pathFilter) return `这一段时间没有影响 ${pathFilter} 的任务。`;
  if (find) return "没有找到匹配的任务或文件。";
  return T !== null ? "那时还没有任务记录。" : range === "day" ? "今天还没有任务记录。" : "两周内没有任务记录。";
}

function drawTop(timeTasks) {
  const t = at(), f = Math.max(from(), D.since);
  const liveCount = timeTasks.filter(isLive).length;
  const queuedCount = timeTasks.filter(isQueued).length;
  const commits = new Set();
  for (const task of TASKS) for (const l of task.landings || []) if (l.time >= f && l.time <= t) commits.add(l.commit);
  const land = `${range === "day" ? "今天" : "两周"}落地 ${commits.size} 次`;
  const partsTop = [];
  if (liveCount) partsTop.push(`${liveCount} 个任务在做`);
  if (queuedCount) partsTop.push(`${queuedCount} 个等待`);
  $("sum").innerHTML = partsTop.length ? `${partsTop.join("，")}<span>，${land}</span>` : `没有进行中的任务<span>，${land}</span>`;
  $("when").textContent = T === null ? hm(t) : "正在看 " + when(t);
  $("back").hidden = T === null; $("live").hidden = T !== null;

  // 顶部轻状态条：目录筛选胶囊 + 多机同步异常提醒。
  const chips = [];
  if (pathFilter) {
    chips.push(`<span class="pill-filter">目录筛选：<code>${esc(pathFilter)}</code><button type="button" data-clear-path="1" aria-label="清除目录筛选">×</button></span>`);
  }
  for (const m of M) {
    if (!m.local && m.seen && NOW - m.seen >= STALE) {
      chips.push(`<span class="mach-warn">${esc(m.name)} 最后同步于 ${esc(when(m.seen))}</span>`);
    } else if (!m.local && (m.ahead || m.behind)) {
      const gap = [m.ahead && `领先 ${m.ahead}`, m.behind && `落后 ${m.behind}`].filter(Boolean).join(" / ");
      chips.push(`<span>${esc(m.name)} 主干${esc(gap)}</span>`);
    }
  }
  $("banner").hidden = !chips.length;
  $("banner").innerHTML = chips.join("");

  const h = [], row = (tag, title, note) => `<${tag}><i></i><b>${esc(title)}</b><span class="soft">${esc(note)}</span></${tag.split(" ")[0]}>`;
  if (T === null && D.has_overview !== false) (D.decisions || []).forEach((d) => h.push(row('a href="/overview#sec-decisions"', d.title, d.since ? span(NOW - d.since) : "")));
  const stuck = timeTasks.filter((task) => task.state === "active" && task.conflict?.length && t - task.stop > LEFT && !task.turns.some(doingTurn));
  if (stuck.length) h.push(row(`button type="button" data-id="${esc(stuck[0].key)}"`, `${stuck.length} 个冲突任务没人接手`, span(t - Math.max(...stuck.map((x) => x.stop)))));
  $("wait").innerHTML = h.join("");
}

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
const fileList = (fs) => `<div class="files">${fs.map((f) => { const i = f.lastIndexOf("/", f.length - 2) + 1; return `<button type="button" data-path-filter="${esc(f)}" title="${esc(f)} · 点击只看涉及它的任务"><bdi>${esc(f.slice(0, i))}<b>${esc(f.slice(i))}</b></bdi></button>`; }).join("")}</div>`;
const filesFold = (key, fs, total) => {
  if (!fs?.length) return ["", ""];
  const on = wide.has(key);
  return [`<button type="button" class="${on ? "open" : ""}" data-wide="${esc(key)}" aria-expanded="${on}">${icon(CHEV, "chev")}${total || fs.length} 个文件</button>`, on ? fileList(fs) : ""];
};
const landingRow = (l, title) => {
  const [head, body] = filesFold("f/" + l.commit, l.files, l.files_total);
  return `<div class="stop${l.shared === false ? " own" : ""}">${l.subject === title ? "" : `<b>${esc(l.subject || "标题读不到")}</b>`}<div class="meta"><span>${when(l.time)}</span>${head}<span>${esc(l.commit.slice(0, 8))}</span>${l.shared === false ? "<span>还没共享</span>" : ""}${l.conflicts ? `<span>撞过 ${l.conflicts} 次</span>` : ""}${l.rejected ? `<span>被拒 ${l.rejected} 次</span>` : ""}</div>${body}</div>`;
};
const h3 = (t, n) => `<h3>${t}${n > 0 ? `<span>${n}</span>` : ""}</h3>`;
const PILL = { running: ["进行中", "run"], waiting: ["后台还在跑", "run"], done: ["已停下", ""], failed: ["中断", "you"], lost: ["没看到结束", ""] };
const period = (a, b) => when(a) + (hm(a) === hm(b) ? "" : " – " + (new Date(a * 1000).getDate() === new Date(b * 1000).getDate() ? hm(b) : when(b)));

const PART_STATE = { ready: "已落地", waiting: "已做完，等落地", reverted: "被撤回", parked: "被停放", dropped: "已放弃", replaced: "已放弃" };
const partText = (p) => p.name + (p.state ? `（${PART_STATE[p.state] || "未做完"}）` : "") + (p.what ? `：${p.what}` : "");
// 前置写成“卡号”或“卡号:模块名”。
function splitRef(ref) {
  const at = ref.indexOf(":");
  return at < 0 ? [ref, ""] : [ref.slice(0, at), ref.slice(at + 1)];
}

function taskDetail(task) {
  const [word, pillCls] = cardState(task);
  const restGoal = linesOf(task.goal).slice(task.named ? 0 : 1).join("\n");
  const sub = [
    M.length > 1 && task.m.name,
    task.agent && host(task.agent),
    task.to && `派给 ${task.to}${task.model ? " " + task.model : ""}${task.effort ? " " + task.effort : ""}`,
    period(task.first, task.stop),
    task.minutes && `预计 ${task.minutes} 分钟`,
  ].filter(Boolean).join(" · ");

  let h = `<div class="bar"><span class="pill ${pillCls}">${esc(word)}</span>${task.auto ? '<span class="tag">自动建卡</span>' : ""}<span class="soft">${esc(task.id)}</span></div>`;
  h += `<h2>${esc(task.title)}</h2><p class="sub">${esc(sub)}</p>`;
  if (restGoal) h += `<div class="say">${long("g/" + task.key, restGoal, false)}</div>`;

  if (task.conflict?.length) {
    h += h3("冲突的文件", task.conflict.length) + fileList(task.conflict);
  }

  const plannedMatch = (f) => task.planPaths.some((p) => pathMatches(f, p));
  const extra = task.planPaths.length ? task.actualPaths.filter((f) => !plannedMatch(f)) : [];
  if (task.actualPaths.length) {
    h += h3("实际影响的文件", task.actual_total || task.actualPaths.length) + fileList(task.actualPaths);
  }
  if (task.planPaths.length) {
    h += h3("预计要改", task.planPaths.length) + fileList(task.planPaths);
  }
  if (extra.length) {
    h += h3("预计之外也改了", extra.length) + fileList(extra);
  }

  const kvs = [
    ["正在等", task.waiting_for?.join("、")],
    ["模块", (task.parts || []).map(partText).join("\n")],
    ["定时等待", task.wait && [waitLabel(task.wait), task.wait.since && `始于 ${waitTime(task.wait.since)}`].filter(Boolean).join(" · ")],
    ["对方机器", task.confirmed == null ? "" : task.confirmed ? "已确认" : "待确认"],
    ["仍在主干的提交", task.live_landings?.join("、")],
    ["怎样算做完", task.done_when],
    ["打算", task.plan],
    ["边界", (task.bounds || []).join("；")],
    ["约定变化", (task.alters || []).join("；")],
    ["结果", task.result],
    ["没做完或没验证", (task.left || []).join("\n")],
    ["走不通的路", (task.lessons || []).join("\n")],
  ].filter(([, v]) => v);
  if (kvs.length) {
    h += h3("任务说明", 0) + `<div class="kv">${kvs.map(([k, v]) => `<div class="kv-row text"><b>${esc(k)}</b>${rich(v)}</div>`).join("")}</div>`;
  }

  const links = [...(task.after || []).map((ref) => { const [id, part] = splitRef(ref); return [part ? `等模块 ${part}` : "等", id]; }), ...(task.follows ? [["接着", task.follows]] : []), ...(task.replaced_by ? [["改由", task.replaced_by]] : [])];
  if (links.length) {
    h += h3("关联任务", links.length) + `<div class="refs">${links.map(([kind, id]) => {
      const ref = taskById[id];
      return ref
        ? `<button type="button" class="ref-btn" data-id="${esc(ref.key)}">${esc(kind)} ${esc(id)} · ${esc(ref.title.slice(0, 24))}</button>`
        : `<span class="ref-btn">${esc(kind)} ${esc(id)}</span>`;
    }).join("")}</div>`;
  }

  if (task.landings?.length) {
    h += h3("落地提交", task.landings.length) + `<div class="stops">${task.landings.map((l) => landingRow(l, task.title)).join("")}</div>`;
  }

  if (task.turns.length) {
    h += h3("对话轮次", task.turns.length) + `<div class="stops">${task.turns.map((q) => {
      const [tw, tc] = PILL[q.state] || [q.state, ""];
      return `<div class="stop ${tc}"><button type="button" data-id="${esc(q.id)}">${esc(said(q).slice(0, 120) || "没有原话")}</button><div class="meta"><span>${tw}</span><span>${period(q.start, q.stop)}</span>${q.landings?.length ? `<span>落地 ${q.landings.length} 次</span>` : ""}</div></div>`;
    }).join("")}</div>`;
  }
  return h + (task.dir ? `<p class="foot">${esc(task.dir)}</p>` : "");
}

function turnDetail(q) {
  const task = q.task, f = task.m.local ? full.get(q.id) : null, t = f || q;
  const [word, c] = PILL[q.state] || [q.state, ""];
  const i = task.turns.indexOf(q), text = (t.text || "").trim();
  const ls = linesOf(text), head = ls[0] || task.title;
  const rest = text.split("\n").slice(text.split("\n").findIndex((l) => l.trim()) + 1).join("\n").trim();
  const step = (d, n, name) => `<button type="button" data-id="${esc(n?.id)}" aria-label="${name}"${n ? "" : " disabled"}>${icon(d)}</button>`;

  let h = `<button type="button" class="back-task" data-id="${esc(task.key)}">← 回到任务：${esc(task.title.slice(0, 28))}</button>`;
  h += `<div class="bar"><span class="pill ${c}">${word}</span><span>${q.state === "lost" ? "" : span(Math.max(0, q.stop - q.start))}</span><span class="step">${task.turns.length > 1 ? step("M10 3 5 8l5 5", task.turns[i - 1], "上一轮") + `${i + 1} / ${task.turns.length}` + step(CHEV, task.turns[i + 1], "下一轮") : ""}</span></div>`;
  h += `<h2>${esc(head)}</h2><p class="sub">${[M.length > 1 && task.m.name, task.agent && host(task.agent), q.state === "running" ? when(q.start) + " 开始" : period(q.start, q.stop)].filter(Boolean).join(" · ")}</p>`;
  if (!q.text) h += `<p class="sub">${task.m.local ? "没有收到原话。" : "原话留在那台机器上。"}</p>`;
  if (rest) h += `<div class="say">${long("t/" + q.id, rest, f?.text_cut)}</div>`;
  if (q.reply) h += h3("回复", 0) + long("r/" + q.id, t.reply, f?.reply_cut);
  if (q.landings?.length) h += h3("本轮落地", q.landings.length) + `<div class="stops">${q.landings.map((l) => landingRow(l, head)).join("")}</div>`;
  return h + (task.dir ? `<p class="foot">${esc(task.dir)}</p>` : "");
}

let shownDetail = "";
function drawDetail() {
  const n = nodes[sel];
  const h = !n ? '<p class="sub">还没有任务记录。</p>' : n.kind === "turn" ? turnDetail(n.q) : taskDetail(n.task);
  if (h !== shownDetail) $("detail").innerHTML = shownDetail = h;
  if (n?.kind !== "turn" || !n.task.m.local || !n.task.agent || !n.task.session) return;
  const q = n.q, mark = q.end + q.state, had = full.get(q.id);
  if (had?.mark === mark || Math.max((q.text || "").length, (q.reply || "").length) < 390) return;
  const id = q.id; full.set(id, { ...(had || q), mark });
  fetch("/api/turn?" + new URLSearchParams({ agent: n.task.agent, session: n.task.session, start: q.start }))
    .then((r) => r.json())
    .then((r) => { if (r.ok) { full.set(id, { ...r.turn, mark }); if (sel === id) drawDetail(); } })
    .catch(() => full.delete(id));
}

function drawAxis(tasks) {
  const put = [], all = [];
  if (T !== null) all.push([X(T), hm(T), "run"]);
  parts.forEach((p, i) => { if (p.a < DAY) all.push([X(p.a + 60), when(p.a + 60), "day"]); else if (i) all.push([X(p.a + 60), hm(p.a + 60), ""]); });
  for (const step of [3600, 1800]) parts.forEach((p) => { for (let t = Math.ceil(p.a / step) * step; t < p.b; t += step) all.push([X(t), hm(t), ""]); });
  const ok = all.filter((k) => {
    const t = k[1], r = (t.length * 3.6 + 12) / W, x = k[3] = k[2] === "day" ? Math.max(k[0], r) : k[0];
    if (x - r < -.03 || x + r > 1.03 || put.some((q) => Math.abs(q[0] - x) < q[1] + r)) return false;
    put.push([x, r]); return true;
  });
  $("ticks").innerHTML = ok.map(([, t, c, x]) => `<span class="${c}" style="left:${pc(x)}">${t}</span>`).join("");
  const gaps = parts.slice(1).map((p, i) => `<i class="gap" style="left:${pc(parts[i].x + parts[i].w)};width:${pc(p.x - parts[i].x - parts[i].w)}"></i>`);
  $("over").innerHTML = ok.filter((k) => k[2] !== "run").map(([x]) => `<i style="left:${pc(x)}"></i>`).join("") + gaps.join("") + `<i class="at" style="left:${pc(X(at()))}"></i>`;

  const iv = tasks.flatMap(taskIntervals), n = Math.max(1, Math.floor(W / 5)), H = 40;
  const bins = Array.from({ length: n }, (_, i) => {
    const x = (i + .5) / n; if (!parts.some((p) => x >= p.x && x <= p.x + p.w)) return null;
    const t = back(x), half = (back(Math.min(1, x + .5 / n)) - t) || 30, on = iv.filter((v) => v[0] <= t + half && v[1] >= t - half);
    return { x: i * (W / n), t, all: on.length, hot: on.filter((v) => v[2]).length };
  }).filter(Boolean), top = Math.max(3, ...bins.map((b) => b.all));
  const bar = (b, a, z, c) => z > a ? `<rect class="${c}" x="${(b.x + 1).toFixed(1)}" y="${(H - z / top * H).toFixed(1)}" width="3" height="${((z - a) / top * H).toFixed(1)}" rx="1"/>` : "";
  $("wave").innerHTML = `<svg viewBox="0 0 ${W} ${H}" preserveAspectRatio="none">${bins.map((b) => bar(b, 0, b.hot, b.t <= at() ? "hot" : "off") + bar(b, b.hot, b.all, b.t <= at() ? "on" : "off")).join("")}</svg>`;
  if (document.activeElement !== $("cursor") || T === null) $("cursor").value = Math.round(X(at()) * 1000);
  $("cursor").setAttribute("aria-valuetext", when(at()));
}

const ERROR = { "agent turns": "读不到请求记录，aigit-agent 可能要升级", "message turns": "读不到别的机器的请求记录，aigit-message 可能要升级", "card ls": "读不到任务卡，请检查 aigit-card 是否正常", events: "读不到改动的经过" };

function draw() {
  if (!D) return;
  const timeTasks = sortedTasks(visibleByTime());
  const shownTasks = timeTasks.filter((t) => (!find || t.words.includes(find)) && taskTouches(t, pathFilter));
  axis(shownTasks.length ? shownTasks : timeTasks);
  W = $("ticks").clientWidth || 600;
  $("tip").hidden = true;
  for (const [id, v] of [["range", range], ["view", view]]) $(id).querySelectorAll("button").forEach((b) => b.setAttribute("aria-pressed", b.dataset.v === v));
  drawTop(timeTasks);
  drawAxis(shownTasks.length ? shownTasks : timeTasks);
  $("over").hidden = view !== "line";
  drawTree(timeTasks);
  view === "line" ? drawLine(shownTasks) : drawList(shownTasks);
  $("left").classList.toggle("dim", !!find);
  drawDetail();
  applyHighlight();
  if (hoverPath) applyPathHover(hoverPath);
  $("errors").hidden = !(D.errors || []).length;
  $("errors").innerHTML = (D.errors || []).map((e) => `<div title="${esc(e.message)}">${ERROR[e.what] || `${esc(e.what)}：${esc(String(e.message).split("\n")[0].slice(0, 160))}`}</div>`).join("");
}

function pick(id, go) {
  if (!nodes[id]) return;
  if (id !== sel) $("detail").scrollTop = 0;
  sel = id;
  const task = nodes[id].task;
  if (task && task.stop < DAY && task.state === "closed") range = "all";
  draw();
  if (go && matchMedia("(max-width:1020px)").matches) $("detail").scrollIntoView({ block: "start" });
}

document.addEventListener("click", (e) => {
  const b = e.target.closest("button"); if (!b || !D) return;
  if (b.dataset.treeToggle) {
    const p = b.dataset.treeToggle;
    const isOpen = b.getAttribute("aria-expanded") === "true";
    if (isOpen) { treeOpened.delete(p); treeClosed.add(p); } else { treeClosed.delete(p); treeOpened.add(p); }
    draw();
  } else if (b.dataset.pathFilter) {
    const p = normPath(b.dataset.pathFilter);
    pathFilter = pathFilter === p ? "" : p;
    draw();
  } else if (b.id === "scope-clear" || b.dataset.clearPath) {
    pathFilter = "";
    draw();
  } else if (b.dataset.wide) {
    wide.has(b.dataset.wide) ? wide.delete(b.dataset.wide) : wide.add(b.dataset.wide);
    draw();
  } else if (b.dataset.id) {
    pick(b.dataset.id, !b.closest("#detail"));
  } else if (b.id === "back") {
    T = null; draw();
  } else if (b.dataset.v) {
    b.parentNode.id === "range" ? range = b.dataset.v : view = b.dataset.v;
    try { localStorage.setItem("aigit-work", JSON.stringify({ range, view })); } catch {}
    draw();
  }
});

document.addEventListener("toggle", (e) => { if (e.target.id === "key") e.target.open ? wide.add("key") : wide.delete("key"); }, true);
$("q").addEventListener("input", (e) => { find = e.target.value.trim().toLowerCase(); draw(); });
$("cursor").addEventListener("input", (e) => { const v = +e.target.value; T = v >= 998 ? null : back(v / 1000); draw(); });

document.addEventListener("keydown", (e) => {
  if (e.key === "/" && !/^(INPUT|TEXTAREA)$/.test(document.activeElement?.tagName)) { e.preventDefault(); $("q").focus(); return; }
  if (e.key === "Escape" && (find || pathFilter)) { find = $("q").value = ""; pathFilter = ""; draw(); return; }
  if (!/^Arrow(Left|Right)$/.test(e.key) || !document.activeElement?.classList.contains("blk")) return;
  const q = nodes[sel]?.q, n = q && q.task.turns[q.task.turns.indexOf(q) + (e.key === "ArrowRight" ? 1 : -1)];
  if (!n) return;
  e.preventDefault(); pick(n.id); $("rows").querySelector(`[data-id="${CSS.escape(n.id)}"]`)?.focus();
});

// 双向悬停感应：悬停任务 → 目录树高亮；悬停目录 → 任务行高亮。均只切换 CSS 类，不重建 DOM。
$("rows").addEventListener("pointerover", (e) => {
  if (e.pointerType !== "mouse") return;
  const row = e.target.closest("[data-task]");
  const next = row ? row.dataset.task : null;
  if (next !== hoverTaskId) { hoverTaskId = next; applyHighlight(); }
  const b = e.target.closest(".blk[data-id],.span[data-id]"), n = b && nodes[b.dataset.id], tip = $("tip");
  tip.hidden = !n; if (!n) return;
  if (n.kind === "turn") {
    const q = n.q;
    tip.innerHTML = `<b>${esc((said(q) || "没有原话").slice(0, 200))}</b><span>${[period(q.start, q.stop), PILL[q.state]?.[0], q.landings?.length && `落地 ${q.landings.length} 次`].filter(Boolean).join(" · ")}</span>`;
  } else {
    const t = n.task;
    tip.innerHTML = `<b>${esc(t.title.slice(0, 200))}</b><span>${[period(t.first, t.stop), taskStateText(t)[0], t.actual_total && `${t.actual_total} 个文件`].filter(Boolean).join(" · ")}</span>`;
  }
  const r = b.getBoundingClientRect(), w = tip.offsetWidth, h = tip.offsetHeight;
  tip.style.left = Math.max(12, Math.min(r.left, innerWidth - w - 12)) + "px";
  tip.style.top = (r.bottom + h + 16 > innerHeight ? r.top - h - 8 : r.bottom + 8) + "px";
});
$("rows").addEventListener("pointerleave", () => {
  $("tip").hidden = true;
  if (hoverTaskId !== null) { hoverTaskId = null; applyHighlight(); }
});
$("tree").addEventListener("pointerover", (e) => {
  if (e.pointerType !== "mouse") return;
  const tn = e.target.closest(".tn[data-path]");
  const next = tn ? tn.dataset.path : "";
  if (next !== hoverPath) applyPathHover(next);
});
$("tree").addEventListener("pointerleave", () => { if (hoverPath) applyPathHover(""); });
addEventListener("scroll", () => { $("tip").hidden = true; }, { passive: true });
addEventListener("resize", () => draw());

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
// 页面藏到后台就断开，切回来重新连上，顺带取最新的。
let es = null, retry = 0;
function connect() {
  clearTimeout(retry);
  es?.close();
  if (document.hidden) return;
  es = new EventSource("/api/stream");
  es.addEventListener("hello", () => live(true, ""));
  es.addEventListener("work", refresh);
  es.onerror = () => { live(false, "· 和服务断开了，正在重连"); if (es.readyState === EventSource.CLOSED) retry = setTimeout(connect, 3000); };
}
document.addEventListener("visibilitychange", connect);
setInterval(() => { if (D && !document.hidden) { const was = D.time; NOW = Math.floor(Date.now() / 1000); if (NOW - was > 20) { load({ ...D, time: NOW }); draw(); } } }, 30000);
refresh();
connect();
}
