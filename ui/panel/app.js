const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const LS = {
  get key() { return localStorage.getItem("blink.key") || ""; },
  set key(v) { localStorage.setItem("blink.key", v); },
  get model() { return localStorage.getItem("blink.model") || ""; },
  set model(v) { localStorage.setItem("blink.model", v); },
  get custom() { return localStorage.getItem("blink.custom") || ""; },
  set custom(v) { localStorage.setItem("blink.custom", v); },
  get provider() { return localStorage.getItem("blink.provider") || "cloud"; },
  set provider(v) { localStorage.setItem("blink.provider", v); },
  get localModel() { return localStorage.getItem("blink.localModel") || "qwen3:0.8b"; },
  set localModel(v) { localStorage.setItem("blink.localModel", v); },
  get ollamaUrl() { return localStorage.getItem("blink.ollamaUrl") || "http://127.0.0.1:11434"; },
  set ollamaUrl(v) { localStorage.setItem("blink.ollamaUrl", v); },
};

let running = false;
let paused = false;

function setStatus(text, cls) {
  const s = $("status");
  s.textContent = text;
  s.className = "status " + (cls || "");
  const dot = $("statusDot");
  dot.className = "dot " + (cls === "run" ? "run" : cls === "pause" ? "pause" : cls === "err" ? "err" : "idle");
}

function addLine(kind, text) {
  const ul = $("transcript");
  const li = document.createElement("li");
  li.className = kind;
  li.textContent = text;
  ul.appendChild(li);
  // cap the DOM: unbounded transcript nodes were a slow memory leak
  while (ul.children.length > 120) ul.removeChild(ul.firstChild);
  ul.scrollTop = ul.scrollHeight;
}

function addChat(kind, text) {
  const ul = $("chatLog");
  const li = document.createElement("li");
  li.className = kind;
  li.textContent = text;
  ul.appendChild(li);
  while (ul.children.length > 120) ul.removeChild(ul.firstChild);
  ul.scrollTop = ul.scrollHeight;
}

function addAsr(kind, text) {
  const ul = $("asrLog");
  const li = document.createElement("li");
  li.className = kind;
  li.textContent = text;
  ul.appendChild(li);
  while (ul.children.length > 120) ul.removeChild(ul.firstChild);
  ul.scrollTop = ul.scrollHeight;
}

function setRunning(v) {
  running = v;
  $("startBtn").hidden = v;
  $("stopBtn").hidden = !v;
  $("steerBox").hidden = !v;
}

function setPipelineRunning(v) {
  $("runBtn").hidden = v;
  $("runCancelBtn").hidden = !v;
}

// tabs
const TABS = [["tabSession","viewSession"],["tabVoice","viewVoice"],["tabModels","viewModels"],["tabChat","viewChat"],["tabSettings","viewSettings"]];
for (const [tabId, viewId] of TABS) {
  $(tabId).addEventListener("click", () => {
    for (const [t] of TABS) $(t).classList.toggle("active", t === tabId);
    for (const [, v] of TABS) $(v).hidden = v !== viewId;
  });
}

// dedicated Settings desktop app (its own window, not a panel tab)
$("openSettingsApp").addEventListener("click", async () => {
  try { await invoke("settings_open"); } catch (e) { addLine("err", String(e)); }
});

// ---- settings ----
$("apiKey").value = LS.key;
$("custom").value = LS.custom;
$("provider").value = LS.provider;
$("localModel").value = LS.localModel;
$("ollamaUrl").value = LS.ollamaUrl;
function toggleProviderRows() {
  const p = $("provider").value;
  $("cloudRow").hidden = p !== "cloud";
  $("localRow").hidden = p !== "local";
  $("offlineHint").hidden = p !== "offline";
}
toggleProviderRows();
$("provider").addEventListener("change", () => { LS.provider = $("provider").value; toggleProviderRows(); });
$("localModel").addEventListener("change", () => { LS.localModel = $("localModel").value; });
$("ollamaUrl").addEventListener("change", () => { LS.ollamaUrl = $("ollamaUrl").value; });

$("saveKeyBtn").addEventListener("click", async () => {
  const key = $("apiKey").value.trim();
  if (!key) return;
  LS.key = key;
  try { await invoke("byok_set", { slot: "openrouter", key }); } catch (e) { $("keyInfo").textContent = "key store: " + e; return; }
  $("keyInfo").textContent = "saved to OS key store";
});
$("saveAsrBtn").addEventListener("click", async () => {
  try { await invoke("byok_set", { slot: "asr", key: $("asrKey").value.trim() }); $("asrKey").value = ""; $("asrKey").placeholder = "saved ✓ (leave blank to keep)"; }
  catch (e) { addAsr("err", "key store: " + e); }
});
$("saveSettingsBtn").addEventListener("click", async () => {
  LS.custom = $("custom").value;
  LS.model = $("model").value;
  try {
    await invoke("settings_set", { settings: {
      provider: $("provider").value,
      cloud_model: LS.model,
      local_model: $("localModel").value,
      ollama_base_url: $("ollamaUrl").value,
      asr_provider: "cloud",
      asr_base_url: "https://api.groq.com/openai/v1",
      asr_model: "whisper-large-v3",
      speed: $("speed").value,
      allow_dangerous: $("allowDangerous").checked,
      custom_instructions: $("custom").value,
    }});
    $("settingsMsg").textContent = "settings saved";
    setTimeout(() => ($("settingsMsg").textContent = ""), 1500);
  } catch (e) { $("settingsMsg").textContent = "error: " + e; }
});

$("validateBtn").addEventListener("click", async () => {
  const key = $("apiKey").value.trim() || LS.key;
  if (!key) { $("keyInfo").textContent = "paste a key first"; return; }
  $("keyInfo").textContent = "checking…";
  try {
    const r = await invoke("openrouter_validate", { key });
    if (r.ok) {
      LS.key = key;
      $("keyInfo").textContent = `key OK — usage ${r.usage}${r.limit ? "/" + r.limit : ""}${r.is_free_tier ? " · free tier" : ""}`;
    } else {
      $("keyInfo").textContent = "invalid: " + (r.error || "unknown");
    }
  } catch (e) {
    $("keyInfo").textContent = "error: " + e;
  }
});

$("refreshModelsBtn").addEventListener("click", async () => {
  const key = $("apiKey").value.trim() || LS.key;
  if (!key) { $("modelInfo").textContent = "paste + save your key first"; return; }
  $("modelInfo").textContent = "fetching free vision models…";
  const sel = $("model");
  try {
    const r = await invoke("openrouter_models", { key });
    sel.innerHTML = "";
    for (const m of r.vision) {
      const o = document.createElement("option");
      o.value = m.id;
      o.textContent = `${m.id} · ${(m.ctx / 1024).toFixed(0)}k ctx`;
      sel.appendChild(o);
    }
    if (r.vision.length === 0) {
      const o = document.createElement("option");
      o.value = "";
      o.textContent = "no free vision models found";
      sel.appendChild(o);
    }
    if (LS.model && [...sel.options].some((o) => o.value === LS.model)) sel.value = LS.model;
    else if (r.vision.length > 0) { sel.value = r.vision[0].id; LS.model = sel.value; }
    $("modelInfo").textContent = `${r.vision.length} free vision models · ${r.free_count} free text models`;
  } catch (e) {
    $("modelInfo").textContent = "error: " + e;
  }
});

// ---- session: tool-first pipeline ----
$("runBtn").addEventListener("click", async () => {
  const goal = $("goal").value.trim();
  if (!goal) { setStatus("type a goal first", "err"); return; }
  setPipelineRunning(true);
  $("gateBox").hidden = true;
  $("transcript").innerHTML = "";
  setStatus("running pipeline…", "run");
  try {
    const summary = await invoke("pipeline_run", { goal });
    setStatus("done — " + summary, "run");
  } catch (e) {
    setStatus(String(e), "err");
    addLine("err", String(e));
  }
  setPipelineRunning(false);
});
$("runCancelBtn").addEventListener("click", async () => {
  await invoke("pipeline_cancel");
  setStatus("stopping…", "pause");
});
$("gateYes").addEventListener("click", async () => {
  if (window._gateId != null) await invoke("gate_resolve", { gateId: window._gateId, approve: true });
  $("gateBox").hidden = true;
  setStatus("confirmed — continuing…", "run");
});
$("gateNo").addEventListener("click", async () => {
  if (window._gateId != null) await invoke("gate_resolve", { gateId: window._gateId, approve: false });
  $("gateBox").hidden = true;
  setStatus("denied — action skipped", "pause");
});

// ---- session: legacy visual autopilot ----
$("startBtn").addEventListener("click", async () => {
  if (LS.provider === "offline") { setStatus("offline mode is on — the visual autopilot needs the cloud tier", "err"); return; }
  const key = LS.key;
  const model = LS.model || $("model").value;
  if (!key) { setStatus("add your OpenRouter key in Settings first", "err"); return; }
  if (!model) { setStatus("pick a model in Settings first", "err"); return; }
  $("transcript").innerHTML = "";
  setRunning(true);
  paused = false;
  $("resumeBtn").hidden = true;
  setStatus("starting…", "run");
  try {
    await invoke("start_agent", {
      goal: $("goal").value,
      key,
      model,
      speed: $("speed").value,
      customInstructions: LS.custom || null,
    });
  } catch (e) {
    setStatus(String(e), "err");
    addLine("err", String(e));
    setRunning(false);
  }
});
$("stopBtn").addEventListener("click", async () => {
  await invoke("stop_agent");
  setStatus("stopping…", "pause");
});
$("resumeBtn").addEventListener("click", async () => {
  paused = false;
  $("resumeBtn").hidden = true;
  await invoke("resume_agent");
  setStatus("resumed", "run");
});
$("steerBtn").addEventListener("click", async () => {
  const t = $("steer").value.trim();
  if (!t) return;
  $("steer").value = "";
  addLine("user", "you: " + t);
  if (/^resume$/i.test(t)) {
    paused = false;
    $("resumeBtn").hidden = true;
    await invoke("resume_agent");
    return;
  }
  await invoke("steer_agent", { text: t });
});
$("steer").addEventListener("keydown", (ev) => { if (ev.key === "Enter") $("steerBtn").click(); });

// ---- voice ----
$("pttBtn").addEventListener("pointerdown", async () => {
  $("pttBtn").classList.add("live");
  $("voiceStatus").textContent = "capturing… release to transcribe";
  try { await invoke("voice_start", { alwaysOn: false }); } catch (e) { $("voiceStatus").textContent = String(e); }
  try { await invoke("ptt_press"); } catch (e) { $("voiceStatus").textContent = String(e); }
});
$("pttBtn").addEventListener("pointerup", async () => {
  $("pttBtn").classList.remove("live");
  $("voiceStatus").textContent = "transcribing…";
  try { await invoke("ptt_release"); } catch (e) { $("voiceStatus").textContent = String(e); }
});
$("alwaysOn").addEventListener("change", async (ev) => {
  try {
    if (ev.target.checked) {
      await invoke("voice_start", { alwaysOn: true });
      $("voiceStatus").textContent = "always-listening — speak a goal";
    } else {
      await invoke("voice_stop");
      $("voiceStatus").textContent = "mic off";
    }
  } catch (e) { $("voiceStatus").textContent = String(e); ev.target.checked = false; }
});
$("voiceStopBtn").addEventListener("click", async () => {
  $("alwaysOn").checked = false;
  await invoke("voice_stop");
  $("voiceStatus").textContent = "mic off";
});

// ---- models ----
const ROLE_NAMES = { decision: "decision", tools: "tool calling", vision: "vision", judge: "judge", expert: "expert" };
let fleetState = { models: [] };

async function loadFleet() {
  try {
    const r = await invoke("offline_list");
    fleetState = r;
    $("fleetStatus").textContent = r.engine
      ? `engine ✓ · ${r.models.filter((m) => m.downloaded).length}/${r.models.length} downloaded`
      : "engine missing (reinstall or set BLINK_LLAMA_SERVER)";
    const wrap = $("fleet");
    wrap.innerHTML = "";
    const card = document.createElement("div");
    card.className = "pack";
    const title = document.createElement("b");
    title.textContent = `offline fleet · ${r.models.reduce((s, m) => s + (m.downloaded ? m.mb : 0), 0)} of ${r.models.reduce((s, m) => s + m.mb, 0)} MB on disk`;
    card.appendChild(title);
    for (const m of r.models) {
      const row = document.createElement("div");
      row.className = "packModel";
      row.id = "fleet-" + m.id;
      const badge = document.createElement("span");
      badge.textContent = `${ROLE_NAMES[m.role] || m.role}`;
      badge.className = "muted";
      row.innerHTML = `<span>${m.label}</span><span class="muted">${m.params} · ${m.mb} MB · ${m.license}${m.core ? " · core" : ""}</span>`;
      row.insertBefore(badge, row.firstChild);
      const status = document.createElement("span");
      status.className = "muted";
      if (m.downloaded) {
        const testBtn = document.createElement("button");
        testBtn.textContent = "test";
        testBtn.addEventListener("click", async () => {
          testBtn.textContent = "…";
          try {
            const t = await invoke("offline_test", { role: m.role });
            status.textContent = `✓ ${t.ms} ms — “${t.reply}”`;
          } catch (e) { status.textContent = "✗ " + e; }
        });
        const delBtn = document.createElement("button");
        delBtn.textContent = "remove";
        delBtn.addEventListener("click", async () => {
          delBtn.disabled = true;
          try {
            await invoke("offline_delete", { id: m.id });
            status.textContent = "";
            delBtn.disabled = false;
            loadFleet();
          } catch (e) { status.textContent = "✗ " + e; delBtn.disabled = false; }
        });
        row.appendChild(testBtn);
        row.appendChild(delBtn);
      } else {
        const dlBtn = document.createElement("button");
        dlBtn.textContent = `download (${m.mb} MB)`;
        dlBtn.addEventListener("click", () => downloadFleetModel(m.id, dlBtn, status));
        row.appendChild(dlBtn);
      }
      row.appendChild(status);
      card.appendChild(row);
    }
    wrap.appendChild(card);
  } catch (e) {
    $("fleetStatus").textContent = "error: " + e;
  }
}

async function downloadFleetModel(id, btn, status) {
  btn.disabled = true;
  btn.textContent = "downloading…";
  try {
    await invoke("offline_download", { id });
    status.textContent = "";
    loadFleet();
  } catch (e) {
    btn.textContent = "download";
    btn.disabled = false;
    status.textContent = "✗ " + e;
  }
}

$("fleetCoreBtn").addEventListener("click", async () => {
  const btn = $("fleetCoreBtn");
  const core = fleetState.models.filter((m) => m.core && !m.downloaded);
  if (core.length === 0) { btn.textContent = "core already on disk ✓"; return; }
  btn.disabled = true;
  for (const m of core) {
    btn.textContent = `downloading ${m.id}…`;
    try {
      await invoke("offline_download", { id: m.id });
      loadFleet();
    } catch (e) { addLine("err", `fleet download: ${e}`); break; }
  }
  btn.textContent = "download core trio (~1.0 GB)";
  btn.disabled = false;
  loadFleet();
});
$("fleetStopBtn").addEventListener("click", async () => {
  await invoke("offline_stop_all");
  addLine("info", "local engines stopped");
});

async function loadModels() {
  try {
    const r = await invoke("models_list");
    $("ollamaStatus").textContent = r.ollama.available ? `running · ${r.ollama.models.length} models` : "not detected (install ollama.com)";
    const packs = $("packs");
    packs.innerHTML = "";
    for (const p of r.packs) {
      const card = document.createElement("div");
      card.className = "pack";
      const title = document.createElement("b");
      title.textContent = `${p.name} · ~${p.size_mb} MB`;
      card.appendChild(title);
      for (const m of p.models) {
        const row = document.createElement("div");
        row.className = "packModel";
        const have = r.ollama.models.some((n) => n.toLowerCase().startsWith(m.id.toLowerCase().split(":")[0]));
        row.innerHTML = `<span>${m.id}</span><span class="muted">${m.role} · ${m.size_mb} MB · ${m.license}</span>`;
        const btn = document.createElement("button");
        btn.textContent = have ? "installed" : "pull";
        btn.disabled = have;
        btn.addEventListener("click", async () => {
          btn.textContent = "pulling…"; btn.disabled = true;
          try {
            await invoke("model_pull", { id: m.id });
            btn.textContent = "installed";
          } catch (e) { btn.textContent = "pull"; addLine("err", "pull: " + e); }
        });
        row.appendChild(btn);
        card.appendChild(row);
      }
      packs.appendChild(card);
    }
  } catch (e) {
    $("ollamaStatus").textContent = "error: " + e;
  }
}
loadFleet();
loadModels();

// ---- chat ----
$("chatBtn").addEventListener("click", async () => {
  const msg = $("chatInput").value.trim();
  if (!msg) return;
  $("chatInput").value = "";
  addChat("user", "you: " + msg);
  if (LS.provider !== "offline" && !LS.key) { addChat("err", "add your OpenRouter key in Settings first"); return; }
  if (LS.provider === "offline") addChat("info", "thinking (offline fleet)…");
  else addChat("info", "thinking…");
  try {
    const reply = await invoke("chat_send", {
      key: LS.key,
      model: LS.model || "meta-llama/llama-3.3-70b-instruct:free",
      message: msg,
      withScreen: $("withScreen").checked,
    });
    $("chatLog").lastChild.remove();
    addChat("", "blink: " + reply);
  } catch (e) {
    $("chatLog").lastChild.remove();
    addChat("err", "error: " + e);
  }
});
$("chatInput").addEventListener("keydown", (ev) => { if (ev.key === "Enter") $("chatBtn").click(); });

// Esc ×2 stops everything
let escTimes = [];
document.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape") {
    const now = Date.now();
    escTimes = escTimes.filter((t) => now - t < 900);
    escTimes.push(now);
    if (escTimes.length >= 2) { invoke("stop_agent"); invoke("pipeline_cancel"); }
  }
});

// ---- events from the backend ----
listen("blink://event", (ev) => {
  const p = ev.payload;
  switch (p.kind) {
    // pipeline
    case "pipeline-step":
      addLine("action", `[${p.tier}] ${p.label}`);
      setStatus(p.label, "run");
      break;
    case "pipeline-step-failed":
      addLine("err", p.label);
      setStatus(p.label, "err");
      break;
    case "pipeline-done":
      addLine("done", p.label);
      setStatus("done — " + p.label, "run");
      setPipelineRunning(false);
      break;
    case "pipeline-error":
      addLine("err", p.label);
      setStatus(p.label, "err");
      setPipelineRunning(false);
      break;
    case "pipeline-cancelled":
      addLine("err", p.label);
      setStatus(p.label, "pause");
      setPipelineRunning(false);
      break;
    case "gate":
      window._gateId = p.gate_id;
      $("gateAction").textContent = p.label;
      $("gateBox").hidden = false;
      addLine("info", "confirmation needed: " + p.label);
      break;
    case "gate-blocked":
      addLine("err", p.label);
      setStatus(p.label, "err");
      break;
    case "yield":
      addLine("info", p.label);
      setStatus("paused — you took over (mouse move)", "pause");
      setPipelineRunning(false);
      break;
    case "gates-expired":
      addLine("info", p.label);
      $("gateBox").hidden = true;
      break;
    // voice
    case "asr-partial":
      addAsr("info", "… " + p.label);
      break;
    case "asr-final":
      addAsr("", "✓ " + p.label);
      addLine("user", "voice: " + p.label);
      setStatus("voice: " + p.label, "run");
      break;
    case "asr-error":
      addAsr("err", p.label);
      break;
    case "model-pull":
      addLine("info", `pull ${p.model}: ${p.label}`);
      break;
    // offline fleet downloads
    case "offline-dl": {
      const row = $("fleet-" + p.model);
      if (row) {
        const status = row.querySelector("span.muted:last-of-type");
        if (status) status.textContent = `${(p.done / 1048576).toFixed(0)} / ${(p.total / 1048576).toFixed(0)} MB`;
      }
      break;
    }
    case "offline-dl-done":
      addLine("done", `downloaded ${p.model} — verified`);
      loadFleet();
      break;
    // visual autopilot (legacy cloud loop)
    case "start":
      setRunning(true);
      setStatus(p.label, "run");
      addLine("info", p.label);
      break;
    case "screen":
      setStatus(`step ${p.step} — looking at the screen`, "run");
      break;
    case "action":
      addLine("action", `step ${p.step} — ${p.label}`);
      setStatus(`step ${p.step} — ${p.label}`, "run");
      break;
    case "paused":
      paused = true;
      $("resumeBtn").hidden = false;
      setStatus("paused — you took over. press Resume or type resume", "pause");
      addLine("err", p.label);
      break;
    case "resumed":
      paused = false;
      $("resumeBtn").hidden = true;
      setStatus("resumed", "run");
      break;
    case "done":
      addLine("done", p.label);
      setStatus(p.label, "run");
      break;
    case "stopped":
    case "limit":
    case "error":
      addLine("err", p.label);
      setStatus(p.label, "err");
      setRunning(false);
      break;
    case "session-end":
      setRunning(false);
      paused = false;
      $("resumeBtn").hidden = true;
      if (!p.label.toLowerCase().startsWith("error")) setStatus("done — " + p.label, "run");
      break;
  }
});

// prefill
if (LS.key) {
  $("refreshModelsBtn").click();
} else {
  invoke("byok_status").then((s) => {
    if (s.openrouter) $("keyInfo").textContent = "key stored in OS key store ✓";
  });
}

// Right-Alt "look here" lane (Addendum Phase 2): the user highlighted a
// screen region; Blink captured it. Surface the note in the transcript and
// pre-fill the composer so the goal text is ready to send.
listen("blink://look-here", (ev) => {
  const d = (ev && ev.payload) || {};
  addLine("user", d.note || "look here");
  const g = $("goal");
  if (g && !g.value.trim()) g.value = "look here";
});
