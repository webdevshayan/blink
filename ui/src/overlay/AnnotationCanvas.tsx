import { useCallback, useEffect, useRef } from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { startLoop as startCanvasLoop } from "./physics";
import type {
  Annotation,
  AnnotationClear,
  AnnotationEmit,
  AnnotationPause,
  Obstacles,
} from "./types";

interface Item {
  id: number;
  primitive: Annotation;
  durationMs: number | null;
  userDrawn: boolean;
  elapsed: number;
  paused: boolean;
}

/**
 * Full-screen click-through Canvas2D annotation renderer (spec §4).
 *
 * - DPR-aware: canvas.width = physical px, ctx scaled by devicePixelRatio (§4.2)
 * - 60 fps redraw only while something animates (fades, laser); static otherwise
 * - never interactive: the container stays `pointer-events: none` (§4)
 */
export default function AnnotationCanvas() {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const items = useRef<Item[]>([]);
  const stopLoop = useRef<(() => void) | null>(null);
  const lastFrame = useRef<number>(0);

  const draw = useCallback(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    const dpr = window.devicePixelRatio || 1;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, window.innerWidth, window.innerHeight);

    for (const it of items.current) {
      const a = it.primitive;
      const color = ("color" in a && a.color) || defaultColor(a);
      ctx.globalAlpha = alphaFor(it);
      ctx.strokeStyle = color;
      ctx.fillStyle = color;
      ctx.lineWidth = ("stroke_width" in a && a.stroke_width) || 3;
      ctx.lineCap = "round";
      ctx.lineJoin = "round";

      switch (a.kind) {
        case "circle": {
          ctx.beginPath();
          ctx.arc(a.x, a.y, a.r, 0, Math.PI * 2);
          ctx.stroke();
          break;
        }
        case "rect": {
          if (a.fill) ctx.fillRect(a.x, a.y, a.w, a.h);
          else ctx.strokeRect(a.x, a.y, a.w, a.h);
          break;
        }
        case "arrow": {
          const angle = Math.atan2(a.to[1] - a.from[1], a.to[0] - a.from[0]);
          const head = Math.max(8, ctx.lineWidth * 3.5);
          ctx.beginPath();
          ctx.moveTo(a.from[0], a.from[1]);
          ctx.lineTo(a.to[0], a.to[1]);
          ctx.stroke();
          ctx.beginPath();
          ctx.moveTo(a.to[0], a.to[1]);
          ctx.lineTo(a.to[0] - head * Math.cos(angle - Math.PI / 7), a.to[1] - head * Math.sin(angle - Math.PI / 7));
          ctx.lineTo(a.to[0] - head * Math.cos(angle + Math.PI / 7), a.to[1] - head * Math.sin(angle + Math.PI / 7));
          ctx.closePath();
          ctx.fill();
          break;
        }
        case "line": {
          ctx.beginPath();
          ctx.moveTo(a.from[0], a.from[1]);
          ctx.lineTo(a.to[0], a.to[1]);
          ctx.stroke();
          break;
        }
        case "highlight": {
          ctx.globalAlpha = alphaFor(it) * 0.35;
          ctx.fillRect(a.x, a.y, a.w, a.h);
          break;
        }
        case "text": {
          ctx.font = `${a.size ?? 16}px ui-sans-serif, system-ui, sans-serif`;
          ctx.textBaseline = "alphabetic";
          ctx.fillText(a.text, a.x, a.y);
          break;
        }
        case "freehand": {
          ctx.beginPath();
          ctx.moveTo(a.points[0][0], a.points[0][1]);
          for (const [x, y] of a.points.slice(1)) ctx.lineTo(x, y);
          ctx.stroke();
          break;
        }
        case "laser": {
          // temporary dot, fades in ~1 s (§4.1)
          const life = it.durationMs ? Math.min(it.elapsed / it.durationMs, 1) : 1;
          const fade = Math.pow(1 - life, 1.5);
          ctx.globalAlpha = fade;
          const glow = ctx.createRadialGradient(a.x, a.y, 0, a.x, a.y, 14);
          glow.addColorStop(0, color);
          glow.addColorStop(0.45, color);
          glow.addColorStop(1, "transparent");
          ctx.fillStyle = glow;
          ctx.beginPath();
          ctx.arc(a.x, a.y, 14, 0, Math.PI * 2);
          ctx.fill();
          ctx.globalAlpha = fade;
          ctx.fillStyle = "#ffffff";
          ctx.beginPath();
          ctx.arc(a.x, a.y, 3, 0, Math.PI * 2);
          ctx.fill();
          break;
        }
        case "clear":
          break;
      }
      ctx.globalAlpha = 1;
    }
  }, []);

  const ensureLoop = useCallback(() => {
    if (stopLoop.current) return;
    lastFrame.current = performance.now();
    stopLoop.current = startCanvasLoop(() => {
      const now = performance.now();
      const dt = now - lastFrame.current;
      lastFrame.current = now;
      for (const it of items.current) {
        if (!it.paused) it.elapsed += dt;
      }
      items.current = items.current.filter(
        (it) => it.durationMs === null || it.elapsed < it.durationMs,
      );
      draw();
      // 60 fps only while something animates; static otherwise (§4.2).
      const animating = items.current.some((it) => it.durationMs !== null);
      if (!animating) {
        stopLoop.current?.();
        stopLoop.current = null;
      }
    });
  }, [draw]);

  useEffect(() => {
    const unlisteners: Promise<UnlistenFn>[] = [];

    unlisteners.push(
      listen<AnnotationEmit>("annotation:emit", (e) => {
        const { id, primitive, duration_ms, user_drawn } = e.payload;
        if (primitive.kind === "clear") {
          items.current = [];
          draw();
          return;
        }
        items.current.push({
          id,
          primitive,
          durationMs: duration_ms,
          userDrawn: user_drawn,
          elapsed: 0,
          paused: false,
        });
        ensureLoop();
      }),
    );

    unlisteners.push(
      listen<AnnotationClear>("annotation:clear", (e) => {
        const task = e.payload.task_id;
        if (task === null) items.current = [];
        else items.current = items.current.filter((it) => !it.userDrawn); // agent task shapes die with the task
        draw();
      }),
    );

    unlisteners.push(
      listen<AnnotationPause>("annotation:pause", (e) => {
        for (const it of items.current) it.paused = e.payload.paused;
        if (!e.payload.paused) ensureLoop();
        draw();
      }),
    );

    unlisteners.push(
      listen<Obstacles>("orb:obstacles", () => {
        // Obstacle rects are consumed by the Orb physics controller; the
        // canvas only acknowledges the event to keep the payload contract.
      }),
    );

    const onResize = () => {
      const canvas = canvasRef.current;
      if (!canvas) return;
      const dpr = window.devicePixelRatio || 1;
      canvas.width = Math.round(window.innerWidth * dpr);
      canvas.height = Math.round(window.innerHeight * dpr);
      draw();
    };
    onResize();
    window.addEventListener("resize", onResize);

    return () => {
      stopLoop.current?.();
      stopLoop.current = null;
      window.removeEventListener("resize", onResize);
      void Promise.all(unlisteners).then((fns) => fns.forEach((fn) => fn()));
    };
  }, [draw, ensureLoop]);

  return <canvas ref={canvasRef} className="annotation-canvas" />;
}

function alphaFor(it: Item): number {
  if (it.durationMs === null) return 1;
  if (it.durationMs === 0) return 0;
  const remain = Math.max(it.durationMs - it.elapsed, 0);
  const fadeSpan = Math.min(it.durationMs * 0.25, 750) || 1;
  return Math.min(Math.max(remain / fadeSpan, 0), 1);
}

function defaultColor(a: Annotation): string {
  switch (a.kind) {
    case "highlight":
      return "#facc15";
    case "laser":
      return "#ef4444";
    default:
      return "#2563eb";
  }
}
