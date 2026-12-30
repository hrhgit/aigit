// 问题记录：读主干上的问题文件，只看不改。打开和回到这一页时重取。
"use strict";
const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => "&#" + c.charCodeAt(0) + ";");
const STATUS = { open: "没解决", fixed: "已修好", wontfix: "不改", duplicate: "重复" };
let D = { issues: [], candidates: [], broken: [] };

// 正文只认代码、加粗、列表和链接，别的照原样放。先转义再换标记。
const inline = (s) => esc(s).replace(/`([^`]+)`/g, "<code>$1</code>").replace(/\*\*([^*]+)\*\*/g, "<b>$1</b>")
  .replace(/\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g, '<a href="$2" rel="noreferrer">$1</a>').replace(/\[([^\]]+)\]\([^)]*\)/g, "$1");
function body(text) {
  return text.split(/^```.*$/m).map((part, i) => i % 2 ? `<pre>${esc(part.trim())}</pre>`
    : part.trim().split(/\n{2,}/).filter(Boolean).map((p) => `<p>${p.split("\n").map(inline).join("<br>")}</p>`).join("")).join("");
}

function item(i) {
  const kind = i.status === "open" && i.kind !== "need" ? "bad" : "";
  return `<details class="issue" id="${esc(i.name)}"><summary><span class="chip ${kind}">${i.kind === "need" ? "需求 · " : ""}${STATUS[i.status] || esc(i.status)}</span><b>${esc(i.title)}</b>
    <span class="muted">${esc(i.area)} · ${esc(i.name.slice(0, 10))}${i.seen.length > 1 ? ` · 碰到 ${i.seen.length} 次` : ""}</span></summary>
    ${body(i.body)}<p class="muted">${i.seen.map((s) => "看到：" + esc(s)).join("<br>")}<br>${esc(i.path)}</p></details>`;
}

function draw() {
  const status = $("status").value, kind = $("kind").value, area = $("area").value, find = $("q").value.trim().toLowerCase();
  const open = D.issues.filter((i) => i.status === "open"), needs = open.filter((i) => i.kind === "need").length;
  const bugs = open.length - needs;
  $("sum").innerHTML = (bugs ? `${bugs} 个问题没解决` : "没有没解决的问题") + (needs ? `，${needs} 个需求没做` : "");
  const shown = D.issues.filter((i) => (!status || (i.status === "open") === (status === "open")) && (!area || i.area === area)
    && (!kind || (i.kind === "need") === (kind === "need"))
    && (!find || `${i.title}\n${i.name}\n${i.body}`.toLowerCase().includes(find)));
  const opened = new Set([...document.querySelectorAll("details[open]")].map((d) => d.id));
  $("list").innerHTML = shown.map(item).join("") || '<p class="muted">没有对得上的。</p>';
  opened.forEach((id) => { const d = $(id); if (d) d.open = true; });
  $("sec-candidates").hidden = !D.candidates.length;
  $("candidates").innerHTML = D.candidates.map((c) => `<div class="item">${esc(c.what)} <span class="muted">${c.times} 次 · 候选号 ${esc(c.id)}</span></div>`).join("");
  $("sec-broken").hidden = !D.broken.length;
  $("broken").innerHTML = D.broken.map((b) => `<div class="item"><code>${esc(b.path)}</code> ${esc(b.why)}</div>`).join("");
}

async function load() {
  let said;
  try { said = await (await fetch("/api/issues")).json(); } catch { said = { ok: false, message: "连不上网页服务" }; }
  $("errors").hidden = said.ok !== false;
  if (said.ok === false) { $("errors").textContent = "没拿到问题记录：" + (said.message || said.error); return; }
  D = said;
  const area = $("area").value, all = [...new Set(D.issues.map((i) => i.area))].sort();
  $("area").innerHTML = '<option value="">所有模块</option>' + all.map((a) => `<option${a === area ? " selected" : ""}>${esc(a)}</option>`).join("");
  draw();
}
for (const id of ["status", "kind", "area", "q"]) $(id).addEventListener("input", draw);
document.addEventListener("visibilitychange", () => { if (!document.hidden) load(); });
load();
