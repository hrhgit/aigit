// 网页上动手：先在确认框里说清会做什么，确认了才发 POST /api/do（带上服务给页面的口令），
// 命令的结果照原样列在“网页上动手的记录”里。之后的变化随事件推来，不轮询。
"use strict";

const TOKEN = document.querySelector('meta[name="aigit-web-token"]').content;
const acts = [];
let busy = false;

// 每种动手：确认框的标题、说明、按钮字，和要发的请求。`ds` 是按钮上的 data-*。
const PLANS = {
  card: () => {

    const field = (id, label, value = "") => `<p><label>${label}<input type="text" id="card-${id}" value="${esc(value)}"></label></p>`;
    return {
      title: "发任务卡",
      body: `<p class="muted">发出后，指定的 agent 立刻在自己的工作目录里开工，不询问权限，做完自动落地。</p>
        ${field("title", "短标题（可不填）")}
        <p><label>目标<textarea id="card-goal" rows="4"></textarea></label></p>
        ${field("done_when", "怎样算做完（可不填）")}
        <p><label>边界，不能越过的，一行一条（可不填）<textarea id="card-bounds" rows="2"></textarea></label></p>
        ${field("files", "预计改的文件，空格隔开（可不填）")}
        ${machinePicker()}
        ${pick("to", "哪家 agent")}${pick("model", "模型")}${pick("effort", "思考强度")}
        <p class="muted" id="card-models" role="status"></p>`,
      ok: "发出",
      ready: choices,
      req: () => {
        const get = (id) => $("card-" + id)?.value.trim() || "";
        const req = { op: "card", bounds: get("bounds").split("\n").filter((b) => b.trim()), files: get("files").split(/\s+/).filter(Boolean) };
        for (const id of ["title", "goal", "done_when", "to", "model", "effort", "on"]) if (get(id)) req[id] = get(id) === OTHER ? get(id + "-own") : get(id);
        localStorage.setItem(preferenceKey(req.on), JSON.stringify({ to: req.to, model: req.model, effort: req.effort }));
        return req;
      },
    };
  },
  "card-say": (ds) => ({
    title: "给任务卡补话",
    body: `<p>「${esc(ds.goal)}」 · ${esc(ds.place)}</p>
      <label>补充的话<textarea id="card-say" rows="4" required></textarea></label>`,
    ok: "发出",
    req: () => ({ op: "card-say", card: ds.card, text: $("card-say").value }),
  }),
  "card-move": (ds) => ({
    title: "换机器",
    body: `<p>「${esc(ds.goal)}」 · 当前在 ${esc(ds.place)}</p>
      ${machinePicker(ds.machine)}<p class="muted" id="card-models" role="status"></p>`,
    ok: "换过去",
    ready: () => moveChoices(ds),
    req: () => ({ op: "card-move", card: ds.card, on: $("card-on").value }),
  }),
  message: (ds) => ({
    title: "给远端会话留言",
    body: `<p><label>机器 <select id="message-on"></select></label></p>
      <p><label>接收会话 <select id="message-to" required></select></label></p>
      <p class="muted" id="message-note" role="status"></p>
      <p><label>仓库内的文件（可不填）<input id="message-path" type="text" value="${esc(ds.path)}"></label></p>
      <p><label>留言<textarea id="message-text" rows="4" required></textarea></label></p>
      <p><label><input type="checkbox" id="message-todo" checked> 要它办的事</label></p>`,
    ok: "发出",
    ready: () => sessionChoices(ds),
    req: () => ({
      op: "message", on: $("message-on").value, to: $("message-to").value,
      text: $("message-text").value, path: $("message-path").value.trim() || undefined,
      todo: $("message-todo").checked,
    }),
  }),
  "card-stop": (ds) => ({
    title: "停下这张卡",
    body: `<p>停下「${esc(ds.goal)}」 · ${esc(ds.place)}。正在做的 agent 会被结束，改动和会话都留着，之后可以继续（<code>aigit card stop ${esc(short(ds.card))}</code>）。</p>`,
    ok: "停下",
    req: () => ({ op: "card-stop", card: ds.card }),
  }),
  "card-continue": (ds) => ({
    title: "继续这张卡",
    body: `<p>「${esc(ds.goal)}」 · ${esc(ds.place)}，在原来的会话里接着做（<code>aigit card continue ${esc(short(ds.card))}</code>）。</p>
      <p><label>补充告诉它的话（可不填）<textarea id="card-say" rows="3"></textarea></label></p>`,
    ok: "继续",
    req: () => ({ op: "card-continue", card: ds.card, say: $("card-say").value }),
  }),
  land: (ds) => ({
    title: "落地这个改动",
    body: `<p>把改动 <b>${esc(ds.title || short(ds.change))}</b> <span class="mono muted">${esc(short(ds.change))}</span>
      的第 ${esc(ds.seq)} 版 <span class="mono">${esc(short(ds.version))}</span> 落到主干。</p>
      <p class="muted">目录 <span class="mono">${esc(ds.dir)}</span>。和在那个目录里运行 <code>aigit land</code> 发的是同一个请求，
      只是落的是页面上看到的这一版，不先记下目录里还没记的修改，也不动那个目录里的文件。</p>
      ${ds.conflicts > 0 ? `<p class="warn">它和别的改动或主干有 ${esc(ds.conflicts)} 处冲突，和主干冲突的会被拒。</p>` : ""}`,
    ok: "落地",
    req: () => ({ op: "land", change: ds.change, version: ds.version }),
  }),
  retry: (ds) => ({
    title: "重试排队的请求",
    body: `<p>撤掉第 ${esc(ds.entry)} 号请求（${esc(ds.what)}）“还要等”的结论，让检查程序重新看一次（<code>aigit queue retry ${esc(ds.entry)}</code>）。</p>`,
    ok: "重试",
    req: () => ({ op: "retry", entry: Number(ds.entry) }),
  }),
  cancel: (ds) => ({
    title: "取消排队的请求",
    body: `<p>取消第 ${esc(ds.entry)} 号请求（${esc(ds.what)}）（<code>aigit queue cancel ${esc(ds.entry)}</code>）。改动本身还开着，之后可以再落地。</p>`,
    ok: "取消它",
    req: () => ({ op: "cancel", entry: Number(ds.entry) }),
  }),
  revert: (ds) => ({
    title: "撤回一次落地",
    body: `<p>撤回落地 <span class="mono">${esc(short(ds.landing))}</span>「${esc(ds.subject)}」（<code>aigit revert ${esc(short(ds.landing))}</code>）。</p>
      <p class="warn">主干上会加一个撤回提交，各个目录跟着主干把这次的内容退掉。这一步回不去：要恢复只能再落地一次。</p>
      <p><label><input type="checkbox" id="sure"> 我知道这一步回不去</label></p>`,
    ok: "撤回",
    danger: true,
    req: () => ({ op: "revert", landing: ds.landing }),
  }),
  tell: (ds) => ({
    title: "给这个目录挂一句话",
    body: `<p>挂在 <span class="mono">${esc(ds.dir || short(ds.change))}</span> 上，由 aigit-agent 在合适的时候交给那里的 agent，不打断它（<code>aigit agent tell</code>）。</p>
      <p><input type="text" id="tell-to" placeholder="接收者编号（不填文件时必填）"></p>
      <p><textarea id="tell-text" rows="4" placeholder="要说的话"></textarea></p>
      <p><label><input type="checkbox" id="tell-todo" checked> 要它办的事（不挂文件时这一轮做完时交）</label></p>
      <p><input type="text" id="tell-paths" placeholder="仓库内的文件，空格隔开。未指定接收者时发给最近修改者"></p>`,
    ok: "挂上",
    req: () => {
      const paths = $("tell-paths").value.split(/\s+/).filter(Boolean);
      const req = { op: "tell", text: $("tell-text").value, todo: $("tell-todo").checked, paths };
      const to = $("tell-to").value.trim();
      if (to) req.to = to;
      if (ds.change) req.change = ds.change;
      else req.dir = ds.dir;
      return req;
    },
  }),
};

// 下拉里选“手填”时露出旁边的输入框：宿主没列全或答不上时用。
const OTHER = "手填…";
const pick = (id, label) => `<p><label>${label} <select id="card-${id}"></select></label>
  <input type="text" id="card-${id}-own" aria-label="${label}，手填" hidden></p>`;

function fill(id, values, own, want, change) {
  const select = $("card-" + id), input = $("card-" + id + "-own");
  const options = values.map((v) => `<option value="${esc(v)}">${esc(v)}</option>`);
  if (own) options.push(`<option>${OTHER}</option>`);
  select.innerHTML = options.join("");
  input.value = "";
  if (values.includes(want)) select.value = want;
  else if (own && (want || !values.length)) { select.value = OTHER; input.value = want || ""; }
  select.onchange = () => { input.hidden = select.value !== OTHER; change?.(select.value); };
  select.onchange();
}

function ask(plan) {
  const dlg = $("confirm");
  $("confirm-title").textContent = plan.title;
  $("confirm-body").innerHTML = plan.body;
  const ok = $("confirm-ok");
  ok.textContent = plan.ok;
  ok.className = plan.danger ? "danger" : "primary";
  const sure = $("sure");
  ok.disabled = !!sure;
  if (sure) sure.onchange = () => { ok.disabled = !sure.checked; };
  dlg.returnValue = "";
  return new Promise((resolve) => {
    dlg.onclose = () => resolve(dlg.returnValue === "ok" ? plan.req() : null);
    dlg.showModal();
    plan.ready?.();
  });
}

async function act(name, ds) {
  if (busy) return;
  const req = await ask(PLANS[name](ds));
  if (!req) return;
  busy = true;
  document.body.classList.add("acting");
  const row = { time: Date.now() / 1000, req, out: null };
  acts.push(row);
  renderActs();
  try {
    const r = await fetch("/api/do", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-Aigit-Web-Token": TOKEN },
      body: JSON.stringify(req),
    });
    row.out = await r.json().catch(() => ({ ok: false, error: "http", message: `服务回答 ${r.status}` }));
  } catch (e) {
    row.out = { ok: false, error: "network", message: `没连上服务：${e}` };
  }
  busy = false;
  document.body.classList.remove("acting");
  renderActs();
  if (row.out.ok && req.op.startsWith("card")) refreshProgress(req.card);
}

function renderActs() {
  $("sec-acts").hidden = !acts.length;
  $("acts").innerHTML = acts.slice().reverse().map((a) => {
    const t = new Date(a.time * 1000).toLocaleTimeString("zh-CN", { hour12: false });
    const o = a.out;
    const chip = !o ? '<span class="chip">在做…</span>'
      : o.ok ? `<span class="chip ok">${o.pending ? "排上了" : "成了"}</span>`
      : `<span class="chip bad">没成${o.error ? `：${esc(o.error)}` : ""}</span>`;
    const raw = o ? JSON.stringify({ answer: o.answer, entry: o.entry }, null, 1) : "";
    return `<div class="item"><span class="muted">${t}</span> ${chip} <code>${esc(o?.command || a.req.op)}</code>
      ${o?.message ? `<div class="text">${esc(o.message)}</div>` : ""}
      ${o && (o.answer || o.entry) ? `<details><summary class="muted">命令的回答</summary><pre>${esc(raw)}</pre></details>` : ""}</div>`;
  }).join("");
}

document.addEventListener("click", (ev) => {
  const b = ev.target.closest("button[data-act]");
  if (b && PLANS[b.dataset.act]) act(b.dataset.act, { ...b.dataset });
});
