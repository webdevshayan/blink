const { listen } = window.__TAURI__.event;
const chip = document.getElementById("chip");
const box = document.getElementById("box");
const boxLabel = document.getElementById("boxLabel");
const banner = document.getElementById("banner");
const final = document.getElementById("final");

let boxTimer = null;
let finalTimer = null;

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

listen("blink://event", (ev) => {
  const p = ev.payload;
  const scale = p.scale || 1;
  switch (p.kind) {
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
