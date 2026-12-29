// 各机的派工信息和会话按需读，卡片列表仍随仓库状况推送。
"use strict";

let fleet = [];
async function readPage(url) {
  try {
    return await fetch(url).then(r => r.json());
  } catch (error) {
    return { ok: false, message: String(error) };
  }
}

function localMachine() {
  return fleet.find(m => m.self)?.machine || state?.machines?.find(m => m.local)?.machine || "";
}

function machineName(id) {
  return fleet.find(m => m.machine === id)?.name || state?.machines?.find(m => m.machine === id)?.name ||
    (!id || id === localMachine() ? "本机" : id);
}

function describe(value) {
  if (value == null) return "未知";
  if (typeof value === "object") return JSON.stringify(value);
  return String(value);
}

const dispatchText = value => value === true ? "可派工" : value === false ? "未启用派工" : "派工状态未知";
const option = (value, label, disabled = false) =>
  `<option value="${esc(value)}"${disabled ? " disabled" : ""}>${esc(label)}</option>`;

async function refreshMachines() {
  const button = $("refresh-machines");
  button.disabled = true;
  const report = await readPage("/api/models?all=1");
  button.disabled = false;
  fleet = report.machines || [];
  const rows = fleet.map(m => {
    const agents = (m.hosts || []).filter(h => h.ok !== false).map(h => h.agent).join("、");
    const busy = typeof m.busy === "number" ? `${m.busy} 个会话在工作` : m.busy === true ? "忙着" :
      m.busy === false ? "闲着" : "忙闲未知";
    const when = typeof m.written === "number" ? new Date(m.written * 1000).toLocaleString("zh-CN") : describe(m.written);
    return `<div class="item"><b>${esc(m.name || m.machine)}</b> ${m.self ? "本机" : ""}
      <span class="chip">${dispatchText(m.dispatch)}</span> ${esc(busy)}
      <div>${esc(agents || "未列出可用 agent")}</div>
      <div>${esc(describe(m.system))} · 版本 ${esc(describe(m.version))} · 更新 ${esc(when)}</div>
      <code>${esc(m.machine)}</code></div>`;
  });
  $("machine-list").innerHTML = rows.join("") || NONE(report.message || "没有各机信息");
  if (state) $("cards").innerHTML = renderCards();
}

function machinePicker(current) {
  const local = localMachine();
  const choices = [{ machine: local, self: true, dispatch: fleet.find(m => m.self)?.dispatch },
    ...fleet.filter(m => !m.self && m.machine)];
  const options = choices.filter(m => current === undefined || (m.machine && m.machine !== current))
    .map(m => option(m.self && current === undefined ? "" : m.machine,
      `${m.self ? "本机" : machineName(m.machine)} · ${dispatchText(m.dispatch)}`, m.dispatch === false));
  return `<p><label>在哪台机器上做 <select id="card-on">${options.join("")}</select></label></p>`;
}

function moveChoices() {
  const select = $("card-on");
  $("confirm-ok").disabled = !select.value;
  $("card-models").textContent = select.value ? "" : "没有可选的其他机器";
}

const preferenceKey = on => on ? "aigit-card:" + on : "aigit-card";

function choices() {
  const select = $("card-on"), note = $("card-models"), button = $("confirm-ok");
  let request = 0;
  select.onchange = async () => {
    const ticket = ++request;
    const on = select.value;
    button.disabled = true;
    for (const id of ["to", "model", "effort"]) {
      $("card-" + id).replaceChildren();
      $("card-" + id + "-own").hidden = true;
    }
    if (!select.selectedOptions.length) {
      note.textContent = "没有可派工的机器";
      return;
    }
    note.textContent = "正在读取这台机器的模型…";
    const got = await readPage(on ? "/api/models?on=" + encodeURIComponent(on) : "/api/models");
    if (ticket !== request || select !== $("card-on")) return;
    const hosts = (got.hosts || []).filter(h => h.ok !== false && h.agent);
    if (got.dispatch === false || (on && !hosts.length)) {
      note.textContent = got.dispatch === false ? "这台机器未启用派工" : got.message || "这台机器没有可用的 agent";
      return;
    }
    const last = JSON.parse(localStorage.getItem(preferenceKey(on)) || "{}");
    note.textContent = hosts.length ? "" : `请手填模型和强度。 ${got.message || "未列出可用的 agent"}`;
    fill("to", hosts.map(h => h.agent), !on, last.to, to => {
      const host = hosts.find(h => h.agent === to);
      const models = host?.models || [];
      const keep = to === last.to ? last : {};
      fill("model", models.map(m => m.model), !host?.complete, keep.model, name => {
        const efforts = models.find(m => m.model === name)?.efforts || [];
        fill("effort", efforts, !efforts.length, name === keep.model ? keep.effort : undefined);
        button.disabled = !$("card-model").value;
        if (button.disabled) note.textContent = "这家 agent 没有可用模型";
      });
    });
  };
  select.onchange();
}

async function sessionChoices(ds) {
  const select = $("message-on"), to = $("message-to"), note = $("message-note"), button = $("confirm-ok");
  button.disabled = true;
  note.textContent = "正在读取会话…";
  const report = await readPage("/api/sessions");
  if (select !== $("message-on")) return;
  const sessions = (report.sessions || []).filter(s => !s.local && s.machine && s.machine !== localMachine() &&
    s.agent && s.session);
  const ids = [...new Set(sessions.map(s => s.machine))];
  select.innerHTML = ids.map(id => option(id, machineName(id))).join("");
  if (ds.machine) select.value = ds.machine;
  select.onchange = () => {
    const rows = sessions.filter(s => s.machine === select.value);
    to.innerHTML = rows.map(s => {
      const address = s.agent + "/" + s.session;
      return option(address, [address, s.title, s.dir].filter(Boolean).join(" · "));
    }).join("");
    if (ds.to && rows.some(s => s.to_agent === ds.to)) to.value = ds.to;
    button.disabled = !to.value;
    note.textContent = button.disabled ? report.message || "没有找到这台机器的会话" :
      report.fresh === false ? "会话列表可能过期" : "";
  };
  select.onchange();
}

const progressFields = {
  actual: "实际改动", landed: "已落地", pending: "待落地", requests: "请求", reply: "回复",
  log_text: "工作日志", recent: "最近的操作",
};

function progressText(value) {
  if (value == null) return "暂无记录";
  if (Array.isArray(value)) return value.map(progressText).join("\n") || "无";
  if (typeof value === "object") return JSON.stringify(value, null, 2);
  return String(value);
}

async function refreshProgress(id) {
  const dialog = $("progress");
  if (!dialog.open || (id && id !== dialog.dataset.card)) return;
  const card = dialog.dataset.card;
  const body = $("progress-body");
  const row = state.cards?.find(c => c.id === card);
  const signature = JSON.stringify(row);
  if (!id && signature === dialog.dataset.signature) return;
  dialog.dataset.signature = signature;
  const ticket = ++progressRequest;
  const report = await readPage("/api/card?id=" + encodeURIComponent(card));
  if (ticket !== progressRequest || !dialog.open) return;
  const detail = report.card || report;
  if (report.ok === false || report.error) {
    body.innerHTML = NONE(report.message || "读不到卡片进度");
    return;
  }
  const fields = Object.entries(progressFields).map(([key, title]) =>
    `<h3>${title}</h3><div class="text">${esc(progressText(detail[key]))}</div>`).join("");
  const operations = Object.values(detail.operations || row?.operations || {}).map(({ request, pending, response }) => {
    const op = { stop: "停止", resume: "继续", move: "换机器" }[request?.operation?.op] || "操作";
    const result = pending ? "等待对方回复" : response?.ok === true ? "已确认" : response?.message || "未完成";
    return `${op} · ${machineName(request?.machine)} · ${result}`;
  });
  const machine = detail.worker_machine || detail.on || detail.machine || row?.worker_machine || row?.on || row?.machine;
  const waiting = waitText(detail.wait || row?.wait);
  body.innerHTML = `<div class="muted">${esc(card)} · ${esc(machineName(machine))}</div>
    <div class="text">${esc(detail.goal || row?.goal)}</div>
    ${waiting ? `<h3>定时等待</h3><div class="text">${esc(waiting)}</div>` : ""}
    ${operations.length ? `<h3>卡片操作</h3><div class="text">${esc(operations.join("\n"))}</div>` : ""}
    ${detail.details_error ? `<p class="warn">${esc(detail.details_error.message || "读取详细进度失败")}</p>` : ""}
    ${detail.details_pending ? '<p class="warn">对方的详细进度还没传齐，可以刷新重看。</p>' : ""}
    ${fields}`;
}

let progressRequest = 0;
$("refresh-progress").onclick = () => refreshProgress($("progress").dataset.card);
$("refresh-machines").onclick = refreshMachines;
$("cards").addEventListener("click", event => {
  const id = event.target.closest("[data-progress]")?.dataset.progress;
  if (!id) return;
  const dialog = $("progress");
  dialog.dataset.card = id;
  $("progress-body").textContent = "正在读取进度…";
  dialog.showModal();
  refreshProgress(id);
});
refreshMachines();
