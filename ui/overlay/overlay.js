// Blink overlay: the Orb (drag + throw physics, six states), the annotation
// canvas (agent primitives with duration fades), and the autopilot chip/box.
// Physics constants come from the Visual Layer Addendum tuning table; the
// position persists across restarts via orb_settle.

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const chip = document.getElementById("chip");
const box = document.getElementById("box");
const boxLabel = document.getElementById("boxLabel");
const banner = document.getElementById("banner");
const final = document.getElementById("final");
const orb = document.getElementById("orb");
const orbRing = document.getElementById("orbRing");
const orbState = document.getElementById("orbState");
const canvas = document.getElementById("canvas");
const ctx = canvas.getContext("2d");

let boxTimer = null;
let finalTimer = null;

// ---------------- orb physics (§2 tuning table) ----------------
const PHYS = {
  friction: 0.92,          // per 60 fps frame
  restitution: 0.55,       // bounce energy kept
  throw_threshold: 120,    // px/s: below = drop, not throw
  rest_threshold: 8,       // px/s: clean stop
  sample_window_ms: 100,   // velocity sample ring
  size: 56,
};

const orbPos = { x: Math.max(20, window.innerWidth - 140), y: Math.max(20, window.innerHeight - 140) };
let vel = { x: 0, y: 0 };
let dragging = false;
let physicsOn = false;
const samples = [];
let lastFrame = performance.now();

function setOrb(x, y) {
  orbPos.x = Math.min(window.innerWidth - PHYS.size, Math.max(0, x));
  orbPos.y = Math.min(window.innerHeight - PHYS.size, Math.max(0, y));
  orb.style.left = orbPos.x + "px";
  orb.style.top = orbPos.y + "px";
  orbRing.style.left = orbPos.x - 3 + "px";
  orbRing.style.top = orbPos.y - 3 + "px";
  orbState.style.left = orbPos.x + PHYS.size / 2 + "px";
  orbState.style.top = orbPos.y + PHYS.size + 6 + "px";
  publishRect();
}

// physical-px rect of the orb, so the Rust watcher can toggle click-through
function publishRect() {
  const scale = window.devicePixelRatio || 1;
  invoke("orb_rect", {
    x: Math.round(orbPos.x * scale),
    y: Math.round(orbPos.y * scale),
    size: Math.round(PHYS.size * scale),
  }).catch(() => {});
}

// drag: follows cursor exactly; ring buffer of samples for the flick (§2.1)
orb.addEventListener("pointerdown", (e) => {
  dragging = true;
  physicsOn = false;
  vel = { x: 0, y: 0 };
  samples.length = 0;
  orb.classList.add("dragging");
  orb.setPointerCapture(e.pointerId);
  // The user's grab cancels any in-flight agent move (§3.3).
  invoke("orb_grabbed").catch(() => {});
});
orb.addEventListener("pointermove", (e) => {
  if (!dragging) return;
  const now = performance.now();
  samples.push({ x: e.clientX, y: e.clientY, t: now });
  while (samples.length > 2 && now - samples[0].t > PHYS.sample_window_ms) samples.shift();
  setOrb(e.clientX - PHYS.size / 2, e.clientY - PHYS.size / 2);
});
orb.addEventListener("pointerup", (e) => {
  dragging = false;
  orb.classList.remove("dragging");
  invoke("orb_released").catch(() => {});
  // throw velocity from the ~100 ms window (§2.1)
  const now = performance.now();
  const old = samples.find((s) => now - s.t <= PHYS.sample_window_ms) || samples[0];
  if (old) {
    const dt = Math.max(1, now - old.t) / 1000;
    vel = { x: (e.clientX - old.x) / dt, y: (e.clientY - old.y) / dt };
    const speed = Math.hypot(vel.x, vel.y);
    if (speed >= PHYS.throw_threshold) physicsOn = true; // throw (§2.2)
  }
  invoke("orb_settle", { x: orbPos.x, y: orbPos.y, resting: !physicsOn }).catch(() => {});
});

// physics loop (§2.3): momentum + friction + screen-edge bounce
function physicsTick(now) {
  const dt = Math.min(50, now - lastFrame) / 1000;
  lastFrame = now;
  if (physicsOn && !dragging) {
    let { x, y } = orbPos;
    x += vel.x * dt;
    y += vel.y * dt;
    const maxX = window.innerWidth - PHYS.size;
    const maxY = window.innerHeight - PHYS.size;
    if (x < 0) { x = 0; vel.x = Math.abs(vel.x) * PHYS.restitution; }
    if (x > maxX) { x = maxX; vel.x = -Math.abs(vel.x) * PHYS.restitution; }
    if (y < 0) { y = 0; vel.y = Math.abs(vel.y) * PHYS.restitution; }
    if (y > maxY) { y = maxY; vel.y = -Math.abs(vel.y) * PHYS.restitution; }
    // obstacles: visible top-level window edges in Phase-2 mode (§2.4)
    const pad = PHYS.size / 2;
    for (const r of OBSTACLES) {
      if (x > r.minX - pad && x < r.maxX + pad && y > r.minY - pad && y < r.maxY + pad) {
        const penL = x - (r.minX - pad), penR = (r.maxX + pad) - x;
        const penT = y - (r.minY - pad), penB = (r.maxY + pad) - y;
        const m = Math.min(penL, penR, penT, penB);
        if (m === penL) { x = r.minX - pad; vel.x = Math.abs(vel.x) * PHYS.restitution; }
        else if (m === penR) { x = r.maxX + pad; vel.x = -Math.abs(vel.x) * PHYS.restitution; }
        else if (m === penT) { y = r.minY - pad; vel.y = Math.abs(vel.y) * PHYS.restitution; }
        else { y = r.maxY + pad; vel.y = -Math.abs(vel.y) * PHYS.restitution; }
      }
    }
    const decay = Math.pow(PHYS.friction, dt * 60);
    vel.x *= decay;
    vel.y *= decay;
    setOrb(x, y);
    if (Math.hypot(vel.x, vel.y) < PHYS.rest_threshold) {
      vel = { x: 0, y: 0 };
      physicsOn = false;
      invoke("orb_settle", { x: orbPos.x, y: orbPos.y, resting: true }).catch(() => {});
    }
  }
  requestAnimationFrame(physicsTick);
}
requestAnimationFrame(physicsTick);

function setOrbState(state, showLabel) {
  orb.classList.remove("listening", "thinking", "acting", "blocked", "error");
  orbRing.classList.remove("thinking", "acting");
  if (state && state !== "idle") {
    orb.classList.add(state);
    orbRing.classList.add(state);
  }
  if (showLabel && state) {
    orbState.textContent = state;
    orbState.style.display = "block";
    clearTimeout(orbState._t);
    orbState._t = setTimeout(() => (orbState.style.display = "none"), 1800);
  }
}

// tween the orb to a target when the agent moves it (§3.1, 150-250 ms)
let tween = null;
function tweenOrb(tx, ty) {
  tween = { from: { ...orbPos }, to: { x: tx, y: ty }, start: performance.now(), ms: 220 };
}
function tweenTick(now) {
  if (tween) {
    const t = Math.min(1, (now - tween.start) / tween.ms);
    const ease = t < 0.5 ? 2 * t * t : 1 - Math.pow(-2 * t + 2, 2) / 2;
    setOrb(
      tween.from.x + (tween.to.x - tween.from.x) * ease,
      tween.from.y + (tween.to.y - tween.from.y) * ease
    );
    if (t >= 1) tween = null;
  }
  requestAnimationFrame(tweenTick);
}
requestAnimationFrame(tweenTick);

// ---------------- annotation canvas (§4) ----------------
let annotations = []; // {primitive, born, duration}
let ripples = [];     // {x, y, born}
const DPR = window.devicePixelRatio || 1;
function fitCanvas() {
  canvas.width = window.innerWidth * DPR;
  canvas.height = window.innerHeight * DPR;
  ctx.setTransform(DPR, 0, 0, DPR, 0, 0);
  drawCanvas(performance.now());
}
fitCanvas();
window.addEventListener("resize", fitCanvas);

const COLORS = {
  circle: "#2563eb", rect: "#2563eb", arrow: "#22d3ee", line: "#22d3ee",
  highlight: "#facc15", text: "#e8ecf4", freehand: "#facc15", laser: "#ef4444",
};
const INK_W = 3;

function drawAnnotation(a, now) {
  const age = now - a.born;
  if (a.duration && age > a.duration) return;
  const alpha = a.duration ? Math.max(0, Math.min(1, (a.duration - age) / 600)) : 1;
  const p = a.primitive;
  ctx.globalAlpha = alpha;
  ctx.strokeStyle = p.color || COLORS[p.kind] || "#2563eb";
  ctx.fillStyle = ctx.strokeStyle;
  ctx.lineWidth = p.stroke_width || INK_W;
  ctx.lineCap = "round";
  switch (p.kind) {
    case "circle":
      ctx.beginPath();
      ctx.arc(p.x, p.y, p.r, 0, Math.PI * 2);
      ctx.stroke();
      break;
    case "rect":
      if (p.fill) { ctx.globalAlpha = alpha * 0.35; ctx.fillRect(p.x, p.y, p.w, p.h); ctx.globalAlpha = alpha; }
      ctx.strokeRect(p.x, p.y, p.w, p.h);
      break;
    case "highlight":
      ctx.globalAlpha = alpha * 0.4;
      ctx.fillRect(p.x, p.y, p.w, p.h);
      ctx.globalAlpha = alpha;
      ctx.strokeRect(p.x, p.y, p.w, p.h);
      break;
    case "arrow": {
      line(p.from.x, p.from.y, p.to.x, p.to.y);
      const ang = Math.atan2(p.to.y - p.from.y, p.to.x - p.from.x);
      for (const off of [-2.4, 2.4]) {
        const tip = ang + off * 0.5;
        line(p.to.x, p.to.y, p.to.x - Math.cos(tip) * 14, p.to.y - Math.sin(tip) * 14);
      }
      break;
    }
    case "line":
      line(p.from.x, p.from.y, p.to.x, p.to.y);
      break;
    case "freehand":
      for (let i = 1; i < p.points.length; i++) line(p.points[i - 1][0], p.points[i - 1][1], p.points[i][0], p.points[i][1]);
      break;
    case "laser":
      ctx.beginPath();
      ctx.arc(p.x, p.y, 6, 0, Math.PI * 2);
      ctx.fill();
      break;
    case "text":
      ctx.font = `${p.size || 16}px "Segoe UI", system-ui, sans-serif`;
      ctx.fillStyle = p.color || COLORS.text;
      ctx.fillText(p.text, p.x, p.y + 14);
      break;
    case "clear":
      break;
  }
  ctx.globalAlpha = 1;
  function line(x1, y1, x2, y2) {
    ctx.beginPath();
    ctx.moveTo(x1, y1);
    ctx.lineTo(x2, y2);
    ctx.stroke();
  }
}

function drawCanvas(now) {
  ctx.clearRect(0, 0, window.innerWidth, window.innerHeight);
  for (const a of annotations) drawAnnotation(a, now);
  annotations = annotations.filter((a) => !a.duration || now - a.born < a.duration + 50);
  // click ripples (§3.1)
  for (const r of ripples) {
    const t = (now - r.born) / 600;
    if (t > 1) continue;
    ctx.globalAlpha = 1 - t;
    ctx.strokeStyle = "#e8ecf4";
    ctx.lineWidth = 3;
    ctx.beginPath();
    ctx.arc(r.x, r.y, 12 + 34 * t, 0, Math.PI * 2);
    ctx.stroke();
    ctx.globalAlpha = 1;
  }
  ripples = ripples.filter((r) => now - r.born < 600);
}

function renderLoop(now) {
  if (annotations.length || ripples.length) drawCanvas(now);
  requestAnimationFrame(renderLoop);
}
requestAnimationFrame(renderLoop);

// ---------------- autopilot chip / box (existing) ----------------
function showBox(x, y, scale, label) {
  const lx = x / scale;
  const ly = y / scale;
  box.style.left = lx - 65 + "px";
  box.style.top = ly - 45 + "px";
  box.style.display = "block";
  boxLabel.textContent = label;
  boxLabel.style.left = lx + "px";
  boxLabel.style.top = ly - 45 - 26 + "px";
  boxLabel.style.display = "block";
  clearTimeout(boxTimer);
  boxTimer = setTimeout(hideBox, 1500);
}
function hideBox() {
  box.style.display = "none";
  boxLabel.style.display = "none";
}
function showFinal(text, isErr) {
  final.textContent = text;
  final.className = isErr ? "err" : "";
  final.style.display = "block";
  clearTimeout(finalTimer);
  finalTimer = setTimeout(() => (final.style.display = "none"), 8000);
}

// ---------------- events ----------------
listen("blink://event", (ev) => {
  const p = ev.payload;
  const scale = p.scale || 1;
  switch (p.kind) {
    case "orb":
      setOrbState(p.state, true);
      if (p.x != null && p.y != null) tweenOrb(p.x / scale, p.y / scale);
      break;
    case "orb-click":
      if (p.x != null) ripples.push({ x: p.x / scale, y: p.y / scale, born: performance.now() });
      break;
    case "annotate":
      annotations.push({ primitive: p.annotation, born: performance.now(), duration: p.duration_ms !== undefined ? p.duration_ms : (p.annotation.duration_ms || 4000) });
      break;
    case "pipeline-step":
      chip.innerHTML = "<b>Blink</b> · [" + p.tier + "] " + p.label;
      chip.style.display = "block";
      break;
    case "pipeline-done":
      chip.style.display = "none";
      showFinal(p.label, false);
      break;
    case "pipeline-error":
    case "pipeline-step-failed":
      chip.style.display = "none";
      showFinal(p.label, true);
      break;
    case "pipeline-cancelled":
      chip.style.display = "none";
      showFinal(p.label, true);
      break;
    case "gate":
      chip.innerHTML = "<b>Blink</b> · waiting for your confirmation — " + p.label;
      chip.style.display = "block";
      setOrbState("blocked", false);
      break;
    case "yield":
      chip.style.display = "none";
      showFinal(p.label, false);
      break;
    // legacy autopilot
    case "start":
      chip.innerHTML = "<b>Blink</b> · " + p.label;
      chip.style.display = "block";
      banner.style.display = "none";
      final.style.display = "none";
      break;
    case "screen":
      chip.innerHTML = "<b>Blink</b> · step " + p.step + " · watching";
      break;
    case "action":
      chip.innerHTML = "<b>Blink</b> · step " + p.step + " · " + p.label;
      if (p.x != null && p.y != null) showBox(p.x, p.y, scale, p.label.split(" ")[0]);
      banner.style.display = "none";
      break;
    case "paused":
      chip.style.display = "none";
      banner.textContent = p.label;
      banner.style.display = "block";
      hideBox();
      break;
    case "resumed":
      banner.style.display = "none";
      chip.style.display = "block";
      break;
    case "stopped":
    case "limit":
    case "error":
      banner.style.display = "none";
      chip.style.display = "none";
      showFinal(p.label, true);
      break;
    case "done":
    case "answer":
      banner.style.display = "none";
      chip.style.display = "none";
      showFinal(p.label, false);
      break;
    case "session-end":
      if (p.label && p.label.toLowerCase().startsWith("error")) {
        showFinal(p.label, true);
      } else if (p.label && !final.textContent) {
        showFinal(p.label, false);
      }
      chip.style.display = "none";
      break;
  }
});

// restore the persisted orb position
(async () => {
  try {
    const s = await invoke("settings_get");
    if (s && s.orb_x != null) {
      PHYS.size = s.orb_size_px || 56;
      PHYS.friction = s.friction || 0.92;
      PHYS.restitution = s.restitution || 0.55;
      PHYS.throw_threshold = s.throw_threshold || 120;
      orb.style.width = PHYS.size + "px";
      orb.style.height = PHYS.size + "px";
      const scale = window.devicePixelRatio || 1;
      setOrb(s.orb_x / scale, s.orb_y / scale);
    } else {
      setOrb(orbPos.x, orbPos.y);
    }
  } catch {
    setOrb(orbPos.x, orbPos.y);
  }
})();


// ---------------- visual-layer command surface (b1 port, §3-§6) ----------------
// Complements the pipeline-driven events above with the agent tool surface:
// orb:yield cancel mirror, live feel knobs, tool-path clears, Phase-2
// obstacles, fullscreen suspension, the Right-Alt user draw lane and the Orb
// settings menu.

// The user's grab cancels any in-flight agent move within 50 ms (§3.3).
listen("orb:yield", () => { tween = null; });

// Live feel knobs from the settings surface / config.toml [orb] (§2.6).
listen("orb:config", (ev) => {
  const o = (ev.payload && ev.payload.orb) || {};
  if (o.size_px) { PHYS.size = o.size_px; orb.style.width = PHYS.size + "px"; orb.style.height = PHYS.size + "px"; publishRect(); }
  if (o.friction) PHYS.friction = o.friction;
  if (o.restitution) PHYS.restitution = o.restitution;
  if (o.throw_threshold) PHYS.throw_threshold = o.throw_threshold;
  if (o.rest_threshold) PHYS.rest_threshold = o.rest_threshold;
  if (o.velocity_sample_window_ms) PHYS.sample_window_ms = o.velocity_sample_window_ms;
});

// Tool-path clears: task clears kill agent shapes, user clears kill only the
// user's persistent marks (duration 0 = user-drawn, §4.1).
listen("annotation:clear", (ev) => {
  const t = (ev && ev.payload) || {};
  if (t.user_only) {
    annotations = annotations.filter((a) => a.duration !== 0);
  } else if (t.task_id === null || t.task_id === undefined) {
    annotations = [];
  } else {
    annotations = annotations.filter((a) => a.duration === 0);
  }
  drawCanvas(performance.now());
});

// Phase-2 advanced mode: visible window edges as obstacles (§2.4).
let OBSTACLES = [];
listen("orb:obstacles", (ev) => {
  if (ev.payload && ev.payload.monitor === 0) {
    OBSTACLES = (ev.payload.rects || []).map((r) => ({ minX: r[0], minY: r[1], maxX: r[2], maxY: r[3] }));
  }
});

// Fullscreen apps hide the Orb and wipe transient marks (§6.6).
listen("overlay:fullscreen", (ev) => {
  const active = ev.payload && ev.payload.active;
  if (active) {
    orb.style.display = "none";
    orbRing.style.display = "none";
    orbState.style.display = "none";
    annotations = annotations.filter((a) => a.duration === 0);
    drawCanvas(performance.now());
  } else {
    orb.style.display = "block";
    orbRing.style.display = "block";
  }
});

// ---- user draw lane (§4.1): hold Right-Alt, draw, release submits ----
let drawing = false;
let stroke = [];
window.addEventListener("keydown", (e) => {
  if (e.code === "AltRight" && !e.repeat) {
    e.preventDefault();
    drawing = true;
    canvas.style.pointerEvents = "auto";
    invoke("overlay_hittest", { enabled: true }).catch(() => {});
  } else if (e.ctrlKey && e.shiftKey && e.code === "Backspace") {
    e.preventDefault();
    invoke("annotations_clear_user").catch(() => {});
  } else if (e.key === "Escape" && stroke.length) {
    stroke = [];
    drawCanvas(performance.now());
  }
});
window.addEventListener("keyup", (e) => {
  if (e.code === "AltRight" && !stroke.length) {
    drawing = false;
    canvas.style.pointerEvents = "none";
    invoke("overlay_hittest", { enabled: false }).catch(() => {});
  }
});
canvas.addEventListener("pointerdown", (e) => {
  if (!drawing) return;
  stroke = [[e.clientX, e.clientY]];
});
canvas.addEventListener("pointermove", (e) => {
  if (!drawing || !stroke.length) return;
  const last = stroke[stroke.length - 1];
  if (Math.abs(e.clientX - last[0]) < 3 && Math.abs(e.clientY - last[1]) < 3) return;
  stroke.push([e.clientX, e.clientY]);
  drawCanvas(performance.now());
  ctx.globalAlpha = 0.9;
  ctx.strokeStyle = "#f97316";
  ctx.lineWidth = 4;
  ctx.beginPath();
  ctx.moveTo(stroke[0][0], stroke[0][1]);
  for (const pt of stroke.slice(1)) ctx.lineTo(pt[0], pt[1]);
  ctx.stroke();
  ctx.globalAlpha = 1;
});
function endStroke(e) {
  if (!drawing || !stroke.length) return;
  const pts = stroke.slice();
  stroke = [];
  drawing = false;
  canvas.style.pointerEvents = "none";
  invoke("overlay_hittest", { enabled: false }).catch(() => {});
  if (pts.length >= 2) {
    invoke("annotate_user", { primitive: { kind: "freehand", points: pts }, monitor: 0 }).catch(() => {});
  }
  drawCanvas(performance.now());
}
canvas.addEventListener("pointerup", endStroke);
canvas.addEventListener("pointercancel", endStroke);

// ---- Orb settings surface (Phase 4c, §2.4 + §2.6): right-click the Orb ----
let windowCollision = false;
invoke("get_config").then((cfg) => {
  if (cfg && cfg.orb) windowCollision = !!cfg.orb.window_collision;
}).catch(() => {});
let menuEl = null;
function closeOrbMenu() {
  if (menuEl) { menuEl.remove(); menuEl = null; invoke("overlay_hittest", { enabled: false }).catch(() => {}); }
}
function openOrbMenu(x, y) {
  closeOrbMenu();
  invoke("overlay_hittest", { enabled: true }).catch(() => {});
  menuEl = document.createElement("div");
  menuEl.className = "orb-menu";
  menuEl.style.left = Math.max(4, Math.min(x, window.innerWidth - 186)) + "px";
  menuEl.style.top = Math.max(4, Math.min(y, window.innerHeight - 120)) + "px";
  menuEl.setAttribute("role", "menu");
  const b1 = document.createElement("button");
  b1.type = "button"; b1.className = "orb-menu__item"; b1.setAttribute("role", "menuitem");
  b1.textContent = "Window collision: " + (windowCollision ? "on" : "off");
  b1.addEventListener("click", () => {
    closeOrbMenu();
    invoke("orb_set_window_collision", { enabled: !windowCollision }).catch(() => {});
  });
  const b2 = document.createElement("button");
  b2.type = "button"; b2.className = "orb-menu__item"; b2.setAttribute("role", "menuitem");
  b2.textContent = "Reset position";
  b2.addEventListener("click", () => { closeOrbMenu(); invoke("orb_reset_position").catch(() => {}); });
  const hint = document.createElement("div");
  hint.className = "orb-menu__hint";
  hint.textContent = "right-click the orb to reopen";
  menuEl.appendChild(b1); menuEl.appendChild(b2); menuEl.appendChild(hint);
  document.body.appendChild(menuEl);
}
orb.addEventListener("contextmenu", (e) => {
  e.preventDefault();
  openOrbMenu(e.clientX, e.clientY);
});
window.addEventListener("keydown", (e) => { if (e.key === "Escape") closeOrbMenu(); });
window.addEventListener("pointerdown", (e) => {
  if (!menuEl) return;
  const el = e.target;
  if (el && el.closest && el.closest(".orb-menu")) return;
  closeOrbMenu();
}, true);
