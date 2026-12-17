// Blink overlay: the Orb (drag + throw physics, six states), the annotation
// canvas (agent primitives with duration fades), and the autopilot chip/box.
// Physics constants come from the Visual Layer Addendum tuning table; the
// position persists across restarts via orb_settle.
//
// Multi-monitor (§2.5/§6): one overlay window per monitor. Each instance
// learns which monitor it covers (window label -> overlay_info) and works in
// MONITOR-LOCAL LOGICAL px; the Rust runtime maps to/from the canonical
// virtual-desktop physical space (§6.4 DPI rule). Events carry a `monitor`
// index so each overlay only renders what belongs to its screen.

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

// ---------------- which monitor am I on? (§2.5/§6) ----------------
const MON = {
  index: 0,
  name: "",
  ox: 0, // monitor origin in virtual-desktop physical px
  oy: 0,
  scale: window.devicePixelRatio || 1,
};
const monReady = (async () => {
  try {
    const label = window.__TAURI__.window.getCurrentWindow().label || "overlay";
    MON.index = label === "overlay" ? 0 : parseInt(label.replace("overlay-m", ""), 10) || 0;
    const info = await invoke("overlay_info");
    MON.name = info.name || "";
    MON.ox = info.x || 0;
    MON.oy = info.y || 0;
    MON.scale = info.scale || window.devicePixelRatio || 1;
  } catch {
    // single-monitor fallback: stay at index 0, devicePixelRatio scaling
  }
})();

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
let walls = [];          // [minx, miny, maxx, maxy] monitor-local logical
let fullscreenActive = false; // §6.6: hide the Orb while a fullscreen app owns this screen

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

// monitor-local logical rect; the runtime maps it to virtual-desktop
// physical px per §6.4 (the Orb is the only hit-testable element, §6)
function publishRect() {
  invoke("orb_rect", { x: orbPos.x, y: orbPos.y, size: PHYS.size }).catch(() => {});
}

// drag: follows cursor exactly; ring buffer of samples for the flick (§2.1)
orb.addEventListener("pointerdown", (e) => {
  dragging = true;
  physicsOn = false;
  vel = { x: 0, y: 0 };
  samples.length = 0;
  orb.classList.add("dragging");
  orb.setPointerCapture(e.pointerId);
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

// resolve an AABB overlap against one wall: reflect on the axis with the
// smallest penetration, like the screen edges (§2.5 Phase-2 walls)
function resolveWall(x, y, w) {
  const px0 = x, py0 = y, px1 = x + PHYS.size, py1 = y + PHYS.size;
  const hit = px1 > w[0] && px0 < w[2] && py1 > w[1] && py0 < w[3];
  if (!hit) return null;
  const penL = px1 - w[0], penR = w[2] - px0, penT = py1 - w[1], penB = w[3] - py0;
  const minPen = Math.min(penL, penR, penT, penB);
  if (minPen === penT) return { x, y: w[1] - PHYS.size, vx: vel.x, vy: -Math.abs(vel.y) * PHYS.restitution };
  if (minPen === penB) return { x, y: w[3], vx: vel.x, vy: Math.abs(vel.y) * PHYS.restitution };
  if (minPen === penL) return { x: w[0] - PHYS.size, y, vx: -Math.abs(vel.x) * PHYS.restitution, vy: vel.y };
  return { x: w[2], y, vx: Math.abs(vel.x) * PHYS.restitution, vy: vel.y };
}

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
    for (const w of walls) {
      const r = resolveWall(x, y, w);
      if (r) { x = r.x; y = r.y; vel.x = r.vx; vel.y = r.vy; }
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
  // §6.6: while a fullscreen-exclusive app owns this monitor, the layer is
  // hidden and fades are paused (shapes survive, unfaded)
  if (!fullscreenActive && (annotations.length || ripples.length)) drawCanvas(now);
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
      // state transitions are global; position tweens route to the owner
      if (p.monitor != null && p.monitor !== MON.index) {
        setOrbState(p.state, false);
        break;
      }
      setOrbState(p.state, true);
      if (p.x != null && p.y != null) tweenOrb(p.x, p.y);
      break;
    case "orb-click":
      if (p.monitor != null && p.monitor !== MON.index) break;
      if (p.x != null) ripples.push({ x: p.x, y: p.y, born: performance.now() });
      break;
    case "annotate":
      if (p.monitor != null && p.monitor !== MON.index) break;
      annotations.push({ primitive: p.annotation, born: performance.now(), duration: p.annotation.duration_ms || 4000 });
      break;
    case "pipeline-step":
      if (MON.index === 0) {
        chip.innerHTML = "<b>Blink</b> · [" + p.tier + "] " + p.label;
        chip.style.display = "block";
      }
      break;
    case "pipeline-done":
      if (MON.index === 0) { chip.style.display = "none"; showFinal(p.label, false); }
      break;
    case "pipeline-error":
    case "pipeline-step-failed":
      if (MON.index === 0) { chip.style.display = "none"; showFinal(p.label, true); }
      break;
    case "pipeline-cancelled":
      if (MON.index === 0) { chip.style.display = "none"; showFinal(p.label, true); }
      break;
    case "gate":
      if (MON.index === 0) {
        chip.innerHTML = "<b>Blink</b> · waiting for your confirmation — " + p.label;
        chip.style.display = "block";
      }
      setOrbState("blocked", false);
      break;
    case "yield":
      if (MON.index === 0) { chip.style.display = "none"; showFinal(p.label, false); }
      break;
    // legacy autopilot
    case "start":
      if (MON.index === 0) {
        chip.innerHTML = "<b>Blink</b> · " + p.label;
        chip.style.display = "block";
        banner.style.display = "none";
        final.style.display = "none";
      }
      break;
    case "screen":
      if (MON.index === 0) chip.innerHTML = "<b>Blink</b> · step " + p.step + " · watching";
      break;
    case "action":
      if (MON.index === 0) {
        chip.innerHTML = "<b>Blink</b> · step " + p.step + " · " + p.label;
        if (p.x != null && p.y != null) showBox(p.x, p.y, scale, p.label.split(" ")[0]);
        banner.style.display = "none";
      }
      break;
    case "paused":
      if (MON.index === 0) {
        chip.style.display = "none";
        banner.textContent = p.label;
        banner.style.display = "block";
        hideBox();
      }
      break;
    case "resumed":
      if (MON.index === 0) { banner.style.display = "none"; chip.style.display = "block"; }
      break;
    case "stopped":
    case "limit":
    case "error":
      if (MON.index === 0) {
        banner.style.display = "none";
        chip.style.display = "none";
        showFinal(p.label, true);
      }
      break;
    case "done":
    case "answer":
      if (MON.index === 0) {
        banner.style.display = "none";
        chip.style.display = "none";
        showFinal(p.label, false);
      }
      break;
    case "session-end":
      if (MON.index === 0) {
        if (p.label && p.label.toLowerCase().startsWith("error")) {
          showFinal(p.label, true);
        } else if (p.label && !final.textContent) {
          showFinal(p.label, false);
        }
        chip.style.display = "none";
      }
      break;
  }
});

// §6.6 fullscreen hide: emitted only on state change, per monitor
listen("overlay:fullscreen", (ev) => {
  const p = ev.payload;
  if (p.monitor !== MON.index) return;
  const was = fullscreenActive;
  fullscreenActive = !!p.active;
  orb.style.display = fullscreenActive ? "none" : "";
  orbRing.style.display = fullscreenActive ? "none" : "";
  orbState.style.display = fullscreenActive ? "none" : orbState.style.display;
  if (fullscreenActive) {
    physicsOn = false;
    vel = { x: 0, y: 0 };
    if (dragging) dragging = false;
  } else if (was) {
    publishRect(); // re-publish so hover hit-testing follows the visible Orb
  }
});

// §2.5 Phase-2 walls (settings.window_collision): monitor-local logical AABBs
listen("blink://walls", (ev) => {
  const p = ev.payload;
  if (p.monitor == null) { walls = []; return; }
  if (p.monitor !== MON.index) return;
  walls = p.walls || [];
});

// restore the persisted orb position: route by monitor name (§2.6) with the
// v0.4.1-and-below legacy value best-effort-restored on the primary only
(async () => {
  await monReady;
  try {
    const s = await invoke("settings_get");
    if (s && s.orb_x != null && s.orb_y != null) {
      PHYS.size = s.orb_size_px || 56;
      PHYS.friction = s.friction || 0.92;
      PHYS.restitution = s.restitution || 0.55;
      PHYS.throw_threshold = s.throw_threshold || 120;
      orb.style.width = PHYS.size + "px";
      orb.style.height = PHYS.size + "px";
      if (s.orb_monitor && s.orb_monitor === MON.name) {
        setOrb((s.orb_x - MON.ox) / MON.scale, (s.orb_y - MON.oy) / MON.scale);
      } else if (!s.orb_monitor && MON.index === 0) {
        setOrb(s.orb_x / MON.scale, s.orb_y / MON.scale);
      } else {
        setOrb(orbPos.x, orbPos.y);
      }
    } else {
      setOrb(orbPos.x, orbPos.y);
    }
  } catch {
    setOrb(orbPos.x, orbPos.y);
  }
})();
