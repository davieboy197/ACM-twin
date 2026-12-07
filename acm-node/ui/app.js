// ACM Twin UI — vanilla JS against the node's real JSON API.
// No fake data: every list, number and status here comes from
// /api/*. Empty states say the store is empty; errors say so.

const $ = (s) => document.querySelector(s);
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({
  "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
}[c]));
const shortId = (id) => (id && id.length > 16 ? id.slice(0, 8) + "…" + id.slice(-6) : id || "—");
const fmtTime = (unix) => new Date(unix * 1000).toLocaleString();

let status = null;
let devices = null;

function showError(msg) {
  const bar = $("#error-bar");
  if (!msg) { bar.classList.add("hidden"); bar.textContent = ""; return; }
  bar.textContent = msg;
  bar.classList.remove("hidden");
}

async function api(path, opts) {
  const res = await fetch(path, opts);
  const text = await res.text();
  let data = null;
  try { data = JSON.parse(text); } catch { /* non-JSON error page */ }
  if (!res.ok) {
    throw new Error((data && data.error) || `Request failed (${res.status})`);
  }
  return data;
}

// ── Navigation ─────────────────────────────────────────────────────

document.querySelectorAll("#nav button").forEach((btn) => {
  btn.addEventListener("click", () => {
    document.querySelectorAll("#nav button").forEach((b) => b.classList.remove("active"));
    btn.classList.add("active");
    document.querySelectorAll(".page").forEach((p) => p.classList.remove("active"));
    const page = btn.dataset.page;
    $("#page-" + page).classList.add("active");
    if (page === "devices") loadDevices();
    if (page === "memory") loadMemory();
    if (page === "tasks") loadTasksPage();
    if (page === "card") loadCard();
    if (page === "settings") loadSettings();
  });
});

// ── Status / Twin page ─────────────────────────────────────────────

async function loadStatus() {
  try {
    status = await api("/api/status");
  } catch (e) { showError("Could not reach the node: " + e.message); return; }
  $("#twin-short").textContent = "Twin " + shortId(status.twin_id);
  $("#backend-label").textContent = "Backend: " + status.chat_backend;
  $("#chat-backend-pill").textContent = status.chat_backend;
  $("#assistant-sub").textContent = `Your Twin assistant — ${status.chat_backend}.`;
  $("#twin-id").textContent = status.twin_id;
  $("#twin-assistant").textContent = status.assistant_name + " (your Twin assistant)";
  $("#twin-storage").textContent = status.storage_backend === "keychain"
    ? "OS keychain"
    : "Encrypted file (no OS keychain on this machine)";
  $("#twin-keychain").textContent = status.keychain_available
    ? "Available on this machine"
    : "Not available on this machine";
  $("#twin-keyfile").textContent = status.key_file;
  $("#stat-paired").textContent = status.paired_devices;
  $("#stat-memory").textContent = status.memory_entries;
  $("#stat-summaries").textContent = status.summaries;
  $("#stat-chat").textContent = status.chat_messages;
  $("#stat-reminders").textContent = `${status.reminders_pending} pending` +
    (status.reminders_due ? ` (${status.reminders_due} due now)` : "");
  $("#stat-mcp").textContent = status.mcp_running ? "Running" : "Off";
  const steps = [
    { done: true, label: "Twin created", detail: "Your Twin identity exists on this device." },
    { done: status.paired_devices > 0, label: "Pair a device", detail: status.paired_devices > 0 ? `${status.paired_devices} paired.` : "Pair another device on the Devices page so work can travel." },
    { done: status.chat_messages > 0, label: "Talk to Guy", detail: status.chat_messages > 0 ? `${status.chat_messages} messages so far.` : "Say hello on the Assistant page." },
    { done: status.memory_entries > 0, label: "Something in Twin Memory", detail: status.memory_entries > 0 ? `${status.memory_entries} entries.` : "Add a memory, or let chat summaries fill it in." },
  ];
  $("#setup-list").innerHTML = steps.map((s) => `<li class="${s.done ? "done" : ""}"><span class="tick">${s.done ? "✓" : "·"}</span><span><strong>${esc(s.label)}</strong><br><span class="muted small">${esc(s.detail)}</span></span></li>`).join("");
  const lan = $("#lan-help");
  if (status.lan_url) {
    lan.innerHTML = `From another device on this home network, open <span class="mono">${esc(status.lan_url)}</span> — but only after starting the app with <span class="mono">ACM_UI_HOST=0.0.0.0</span>. Right now it answers on localhost only.`;
  } else {
    lan.textContent = "This app is on localhost only right now. To open it from a phone on the same home network, restart it with ACM_UI_HOST=0.0.0.0 and open the address shown in the terminal.";
  }
}

// ── Chat ───────────────────────────────────────────────────────────

function renderChat(messages) {
  const chat = $("#chat");
  if (!messages.length) {
    chat.innerHTML = `<div class="empty-chat"><strong>No conversation yet.</strong><br>Say hello to Guy — your history is saved on this device and will still be here after a reload.</div>`;
    return;
  }
  chat.innerHTML = messages.map((m) => {
    if (m.role === "user") {
      return `<div class="msg user"><div class="who">You</div>${esc(m.content)}</div>`;
    }
    return `<div class="msg assistant"><div class="who">Guy</div>${esc(m.content)}</div>`;
  }).join("");
  chat.scrollTop = chat.scrollHeight;
}

function renderAnswer(m, steps, meta) {
  const chat = $("#chat");
  const empty = chat.querySelector(".empty-chat");
  if (empty) empty.remove();
  const div = document.createElement("div");
  div.className = "msg assistant";
  let html = `<div class="who">Guy</div>${esc(m)}`;
  if (steps && steps.length) {
    html += `<div class="steps">` + steps.map((s) => `<div class="step">${esc(s.label)}${s.detail ? " — " + esc(s.detail.replace(/<[^>]*>/g, "")) : ""}</div>`).join("") + `</div>`;
  }
  if (meta) html += `<div class="meta">${esc(meta)}</div>`;
  div.innerHTML = html;
  chat.appendChild(div);
  chat.scrollTop = chat.scrollHeight;
}

async function loadHistory() {
  try {
    const data = await api("/api/chat/history");
    renderChat(data.messages);
  } catch (e) { showError("Could not load conversation history: " + e.message); }
}

async function sendChat(text) {
  const chat = $("#chat");
  const empty = chat.querySelector(".empty-chat");
  if (empty) empty.remove();
  const mine = document.createElement("div");
  mine.className = "msg user";
  mine.innerHTML = `<div class="who">You</div>${esc(text)}`;
  chat.appendChild(mine);
  chat.scrollTop = chat.scrollHeight;
  $("#typing").classList.remove("hidden");
  $("#chat-send").disabled = true;
  try {
    const res = await api("/api/chat", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ message: text }),
    });
    const ranOn = res.ran_on === (status && status.twin_id) ? "this device" : shortId(res.ran_on);
    const meta = [`Backend: ${res.backend}`, `Ran on: ${ranOn}`].join(" · ") +
      (res.summary_recorded ? " · Summary saved to Twin Memory" : "");
    renderAnswer(res.answer, res.steps, meta);
    loadStatus();
  } catch (e) {
    renderAnswer("Sorry — I could not answer that: " + e.message, [], "");
  } finally {
    $("#typing").classList.add("hidden");
    $("#chat-send").disabled = false;
    $("#chat-input").focus();
  }
}

$("#chat-form").addEventListener("submit", (e) => {
  e.preventDefault();
  const input = $("#chat-input");
  const text = input.value.trim();
  if (!text) return;
  input.value = "";
  sendChat(text);
});
document.querySelectorAll("#suggestions button").forEach((b) => {
  b.addEventListener("click", () => sendChat(b.dataset.msg));
});

// ── Devices ────────────────────────────────────────────────────────

function capabilityHtml(cap, note) {
  if (!cap) return `<p class="muted">${esc(note || "No capability advertised.")}</p>`;
  const ram = cap.ram_gb ? `${cap.ram_gb.toFixed(1)} GB RAM` : "RAM not reported";
  return `<dl class="kv">
    <dt>CPU cores</dt><dd>${esc(String(cap.cpu_cores))}</dd>
    <dt>Memory</dt><dd>${esc(ram)}</dd>
    <dt>NPU</dt><dd>${cap.has_npu ? "Yes" : "No"}</dd>
    <dt>Power</dt><dd>${cap.plugged_in ? "Plugged in" : "On battery"}</dd>
  </dl><p class="muted small">${esc(note || "")}</p>`;
}

async function loadDevices() {
  try {
    devices = await api("/api/devices");
    const pairing = await api("/api/pairing");
    const t = devices.this_device;
    $("#this-device").innerHTML = `<div class="device-row"><span><strong>${esc(t.name)}</strong><br><span class="mono small">${esc(t.id)}</span></span><span class="tag ok">paired</span></div>`
      + capabilityHtml(t.capability, t.capability_note)
      + `<p class="muted small">${esc(t.gpu_note)}</p>`;
    const list = $("#paired-list");
    if (!devices.paired.length) {
      list.innerHTML = `<p class="muted">No devices paired yet. Pair another device and it will appear here with its capability once it advertises one.</p>`;
    } else {
      list.innerHTML = devices.paired.map((d) => `<div class="device-row"><span><strong>${esc(d.name)}</strong><br><span class="mono small">${esc(d.id)}</span><br><span class="muted small">${esc(d.capability_note)}</span></span><span>${d.revoked ? '<span class="tag private">revoked</span>' : '<span class="tag ok">paired</span>'}</span></div>`).join("");
    }
    const live = $("#pairing-live");
    if (pairing.pending_code) {
      live.innerHTML = `<p>A device is connecting now — read this code to them:</p><div class="code-big">${esc(pairing.pending_code.code)}</div><p class="muted small">From ${esc(shortId(pairing.pending_code.peer))}. The code is only valid for this connection.</p>`;
    } else {
      live.innerHTML = `<p class="muted">Waiting for a device to connect… No pairing in progress.</p>`;
    }
  } catch (e) { showError("Could not load devices: " + e.message); }
}

// Poll the live pairing code while the Devices page is open.
setInterval(() => {
  if ($("#page-devices").classList.contains("active")) loadDevices();
}, 3000);

$("#pair-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const form = e.target;
  const body = Object.fromEntries(new FormData(form).entries());
  $("#pair-result").textContent = "Pairing…";
  try {
    const res = await api("/api/pair", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    $("#pair-result").textContent = "Paired with " + shortId(res.paired) + ". " + (res.note || "");
    form.reset();
    loadDevices(); loadStatus();
  } catch (err) { $("#pair-result").textContent = "Pairing failed: " + err.message; }
});

// ── Memory ─────────────────────────────────────────────────────────

async function loadMemory() {
  try {
    const data = await api("/api/memory");
    $("#memory-count").textContent = `(${data.count})`;
    const entries = data.entries.filter((e) => !e.is_summary);
    const summaries = data.entries.filter((e) => e.is_summary);
    $("#memory-list").innerHTML = entries.length ? `<table><thead><tr><th>Key</th><th>Value</th><th>Version</th><th>Privacy</th><th>Stays / travels</th></tr></thead><tbody>${
      entries.map((e) => `<tr><td class="mono">${esc(e.key)}</td><td>${esc(e.value)}</td><td>${e.version}</td><td>${e.private ? '<span class="tag private">private</span>' : '<span class="tag">shared</span>'}</td><td>${e.locality === "mesh" ? (e.can_leave_for_untrusted ? "travels (mesh)" : "travels to paired only") : "on this device"}</td></tr>`).join("")
    }</tbody></table>` : `<p class="muted">Twin Memory is empty. Add a memory above, or chat — finished turns are summarised here automatically.</p>`;
    $("#summary-list").innerHTML = summaries.length ? summaries.map((e) => {
      let summary = e.value, facts = [];
      try { const parsed = JSON.parse(e.value); summary = parsed.summary || e.value; facts = parsed.facts || []; } catch { /* plain text */ }
      return `<div class="device-row"><span><strong>${esc(summary)}</strong>${facts.length ? "<br><span class='muted small'>Facts: " + esc(facts.join("; ")) + "</span>" : ""}</span><span class="muted small">v${e.version}</span></div>`;
    }).join("") : `<p class="muted">No conversation summaries yet. They appear here after you chat.</p>`;
  } catch (e) { showError("Could not load Twin Memory: " + e.message); }
}

$("#memory-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const form = e.target;
  const fd = new FormData(form);
  const body = { key: fd.get("key"), value: fd.get("value"), private: fd.get("private") === "on" };
  try {
    await api("/api/memory", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    form.reset();
    loadMemory(); loadStatus();
  } catch (err) { showError("Could not save memory: " + err.message); }
});

// ── Tasks & reminders ──────────────────────────────────────────────

async function loadTasksPage() {
  try {
    devices = devices || await api("/api/devices");
    const sel = $("#task-device");
    const opts = [{ id: devices.this_device.id, name: "This device" }]
      .concat(devices.paired.map((d) => ({ id: d.id, name: "Paired device " + shortId(d.id) })));
    sel.innerHTML = opts.map((o) => `<option value="${esc(o.id)}">${esc(o.name)}</option>`).join("");
    const data = await api("/api/reminders");
    const list = $("#reminder-list");
    if (!data.reminders.length) {
      list.innerHTML = `<p class="muted">No reminders set. Say “remind me to … in 30 minutes” in the chat, or set one here.</p>`;
    } else {
      list.innerHTML = data.reminders.map((r) => `<div class="device-row"><span>${r.done ? "<s>" : ""}${esc(r.text)}${r.done ? "</s>" : ""}<br><span class="muted small">Due ${fmtTime(r.due_unix)}${r.due && !r.done ? " — due now" : ""}</span></span><span>${r.done ? '<span class="tag">done</span>' : `<button data-done="${esc(r.id)}">Mark done</button>`}</span></div>`).join("");
      list.querySelectorAll("[data-done]").forEach((b) => b.addEventListener("click", async () => {
        await api(`/api/reminders/${b.dataset.done}/done`, { method: "POST" });
        loadTasksPage();
      }));
    }
  } catch (e) { showError("Could not load tasks page: " + e.message); }
}

$("#task-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const form = e.target;
  const fd = new FormData(form);
  const body = {
    device_id: fd.get("device_id"),
    text: fd.get("text"),
    code: fd.get("code") || "",
    address: fd.get("address") || "",
  };
  const out = $("#task-result");
  out.innerHTML = `<p class="muted">Sending…</p>`;
  try {
    const res = await api("/api/tasks", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    const reply = res.output || (res.reply && (res.reply.output || JSON.stringify(res.reply)));
    out.innerHTML = `<div class="card" style="margin-top:12px"><h2>Ran on ${esc(shortId(res.ran_on))}</h2><p>${esc(reply || "Done.")}</p><p class="muted small">Via ${esc(res.via)}.</p></div>`;
    form.querySelector('[name="text"]').value = "";
  } catch (err) { out.innerHTML = `<p style="color:var(--danger)">Task failed: ${esc(err.message)}</p>`; }
});

// ── Agent Card ─────────────────────────────────────────────────────

async function loadCard() {
  try {
    const data = await api("/api/card");
    const card = data.card;
    $("#card-view").innerHTML = `<dl class="kv">
      <dt>Agent</dt><dd>${esc(card.name)} — ${esc(card.description || "")}</dd>
      <dt>Version</dt><dd>${esc(card.version || "")}</dd>
      <dt>Verified against Twin</dt><dd class="mono small">${esc(card.verified_against_twin_id || "")}</dd>
      <dt>Signatures</dt><dd>${(card.signatures || []).length} (JWS, Twin-signed)</dd>
      <dt>Skills</dt><dd>${(card.skills || []).map((s) => esc(s.name || s.id || "")).join(", ") || "—"}</dd>
    </dl><pre>${esc(JSON.stringify(card, null, 2))}</pre>`;
  } catch (e) { showError("Could not load the Agent Card: " + e.message); }
}

// ── Settings / MCP ─────────────────────────────────────────────────

async function loadSettings() {
  try {
    const mcp = await api("/api/mcp");
    $("#mcp-state").textContent = mcp.running ? `Running (pid ${mcp.pid})` : "Off";
    $("#mcp-toggle").textContent = mcp.running ? "Turn MCP off" : "Turn MCP on";
    const log = $("#mcp-log");
    if (mcp.running && mcp.log.length) {
      log.classList.remove("hidden");
      log.textContent = mcp.log.join("\n");
    } else { log.classList.add("hidden"); }
    if (status) {
      $("#about-version").textContent = status.version;
      $("#about-backend").textContent = status.chat_backend;
      $("#about-ollama").textContent = status.ollama_reachable ? "Yes — a local Ollama is listening" : "No — nothing on localhost:11434";
      $("#about-iroh").textContent = status.iroh_listening ? `Listening on ${status.iroh_listening}` : "Not listening";
      $("#about-uptime").textContent = `${Math.floor(status.uptime_secs / 60)} min ${status.uptime_secs % 60} s`;
    }
  } catch (e) { showError("Could not load settings: " + e.message); }
}

$("#mcp-toggle").addEventListener("click", async () => {
  try {
    const current = await api("/api/mcp");
    await api("/api/mcp", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ enabled: !current.running }),
    });
    loadSettings(); loadStatus();
  } catch (e) { showError("Could not change the MCP server: " + e.message); }
});

// ── Boot ───────────────────────────────────────────────────────────

loadStatus();
loadHistory();
