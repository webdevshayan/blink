const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const LS = {
  get key() { return localStorage.getItem("sky.key") || ""; },
  set key(v) { localStorage.setItem("sky.key", v); },
  get model() { return localStorage.getItem("sky.model") || ""; },
  set model(v) { localStorage.setItem("sky.model", v); },
  get custom() { return localStorage.getItem("sky.custom") || ""; },
  set custom(v) { localStorage.setItem("sky.custom", v); },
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
  ul.scrollTop = ul.scrollHeight;
}

function addChat(kind, text) {
  const ul = $("chatLog");
  const li = document.createElement("li");
  li.className = kind;
  li.textContent = text;
  ul.appendChild(li);
  ul.scrollTop = ul.scrollHeight;
}

function setRunning(v) {
  running = v;
  $("startBtn").hidden = v;
  $("stopBtn").hidden = !v;
  $("steerBox").hidden = !v;
}

// tabs
for (const [tabId, viewId] of [["tabSession", "viewSession"], ["tabChat", "viewChat"], ["tabSettings", "viewSettings"]]) {
  $(tabId).addEventListener("click", () => {
    for (const t of ["tabSession", "tabChat", "tabSettings"]) $(t).classList.toggle("active", t === tabId);
    for (const v of ["viewSession", "viewChat", "viewSettings"]) $(v).hidden = v !== viewId;
  });
}

// settings persistence
$("apiKey").value = LS.key;
$("custom").value = LS.custom;
$("saveKeyBtn").addEventListener("click", () => {
  LS.key = $("apiKey").value.trim();
  $("keyInfo").textContent = "saved";
});
$("saveSettingsBtn").addEventListener("click", () => {
  LS.custom = $("custom").value;
  LS.model = $("model").value;
  $("settingsMsg").textContent = "settings saved";
  setTimeout(() => ($("settingsMsg").textContent = ""), 1500);
});
$("speed").addEventListener("change", () => localStorage.setItem("sky.speed", $("speed").value));
$("speed").value = localStorage.getItem("sky.speed") || "normal";
$("model").addEventListener("change", () => { LS.model = $("model").value; });

$("validateBtn").addEventListener("click", async () => {
  const key = $("apiKey").value.trim();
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
  const key = $("apiKey").value.trim();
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

// session
$("startBtn").addEventListener("click", async () => {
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

// chat
$("chatBtn").addEventListener("click", async () => {
  const msg = $("chatInput").value.trim();
  if (!msg) return;
  $("chatInput").value = "";
  addChat("user", "you: " + msg);
  if (!LS.key) { addChat("err", "add your OpenRouter key in Settings first"); return; }
  addChat("info", "thinking…");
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

// Esc x2 in panel also stops
let escTimes = [];
document.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape") {
    const now = Date.now();
    escTimes = escTimes.filter((t) => now - t < 900);
    escTimes.push(now);
    if (escTimes.length >= 2) invoke("stop_agent");
  }
});

// events from the backend
listen("blink://event", (ev) => {
  const p = ev.payload;
  switch (p.kind) {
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
    case "result":
      break;
    case "steer":
      addLine("user", "you: " + p.label);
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
    case "answer":
    case "done":
      addLine("done", p.label);
      setStatus(p.label, "run");
      break;
    case "stopped":
      addLine("err", p.label);
      setStatus(p.label, "err");
      setRunning(false);
      paused = false;
      break;
    case "limit":
      addLine("info", p.label);
      setStatus(p.label, "err");
      setRunning(false);
      break;
    case "error":
      addLine("err", p.label);
      setStatus(p.label, "err");
      break;
    case "session-end":
      setRunning(false);
      paused = false;
      $("resumeBtn").hidden = true;
      if (!p.label.toLowerCase().startsWith("error")) setStatus("done — " + p.label, "run");
      break;
  }
});

// prefill model select if key exists
if (LS.key) {
  $("refreshModelsBtn").click();
}
