import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  DEFAULT_PARAMS,
  OrbPhysics,
  VelocitySampler,
  easeInOut,
  isThrow,
  startLoop,
  type PhysicsParams,
  type Rect,
} from "./physics";
import type { OrbMoveTo, OrbState, OrbYield } from "./types";

interface OrbProps {
  monitor: number;
  sizePx: number;
  params: PhysicsParams;
  /** live Phase 4c setting: treat visible window edges as obstacles (§2.4) */
  windowCollision: boolean;
  initialX: number;
  initialY: number;
  /** pause physics (fullscreen app foregrounded, §6.6) */
  suspended: boolean;
}

type Mode = "idle" | "drag" | "throw" | "tween";

/**
 * The Blink Orb — the agent's body on the desktop (spec §1–§3).
 *
 * - drag: follows the cursor exactly, no smoothing (§2.1)
 * - throw: momentum + friction + bounce off screen edges (§2.2–2.3)
 * - states: idle / listening / thinking / acting / blocked / error (§3.2)
 * - the user's hand always wins: grabbing emits `orb_grabbed` and any
 *   in-flight agent move is cancelled within 50 ms (§3.3)
 * - right-click: the Phase 4c settings surface (window-collision toggle,
 *   reset position) — the only menu the Orb owns
 */
export default function Orb({
  monitor,
  sizePx,
  params,
  windowCollision,
  initialX,
  initialY,
  suspended,
}: OrbProps) {
  const ref = useRef<HTMLDivElement>(null);
  const pos = useRef({ x: initialX, y: initialY });
  const mode = useRef<Mode>("idle");
  const sampler = useRef(new VelocitySampler(params.velocityWindowMs));
  const physics = useRef<OrbPhysics | null>(null);
  const stopLoop = useRef<(() => void) | null>(null);
  const stopTween = useRef<(() => void) | null>(null);
  const grabOffset = useRef({ x: 0, y: 0 });
  const [state, setState] = useState<OrbState>("idle");
  const [dragging, setDragging] = useState(false);
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);

  const paint = useCallback(() => {
    if (ref.current) {
      ref.current.style.transform = `translate3d(${pos.current.x}px, ${pos.current.y}px, 0)`;
    }
  }, []);

  const report = useCallback(
    (resting: boolean) => {
      void invoke("orb_moved_to", {
        monitor,
        x: pos.current.x,
        y: pos.current.y,
        resting,
      });
      void invoke("orb_hitbox", {
        monitor,
        x: pos.current.x,
        y: pos.current.y,
        sizePx,
      });
    },
    [monitor, sizePx],
  );

  const haltAll = useCallback(() => {
    stopLoop.current?.();
    stopTween.current?.();
    stopLoop.current = null;
    stopTween.current = null;
    physics.current = null;
    mode.current = "idle";
  }, []);

  // ---- drag (user) ---------------------------------------------------------
  const onPointerDown = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      setMenu(null);
      haltAll();
      mode.current = "drag";
      setDragging(true);
      grabOffset.current = {
        x: e.clientX - pos.current.x,
        y: e.clientY - pos.current.y,
      };
      sampler.current.reset();
      sampler.current.push(performance.now(), pos.current.x, pos.current.y);
      e.currentTarget.setPointerCapture(e.pointerId);
      // The user's grab cancels any in-flight agent move (§3.3).
      void invoke("orb_grabbed");
    },
    [haltAll],
  );

  const onPointerMove = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      if (mode.current !== "drag") return;
      pos.current = {
        x: e.clientX - grabOffset.current.x,
        y: e.clientY - grabOffset.current.y,
      };
      paint();
      sampler.current.push(performance.now(), pos.current.x, pos.current.y);
      void invoke("orb_hitbox", { monitor, x: pos.current.x, y: pos.current.y, sizePx });
    },
    [monitor, paint, sizePx],
  );

  const onPointerUp = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      if (mode.current !== "drag") return;
      e.currentTarget.releasePointerCapture(e.pointerId);
      setDragging(false);
      mode.current = "idle";
      void invoke("orb_released");

      // Spec §2.2: < throw_threshold px/s → drop, no physics.
      const { vx, vy } = sampler.current.velocity();
      if (!isThrow(vx, vy, params.throwThreshold) || suspended) {
        report(true);
        return;
      }

      // Spec §2.3: throw — momentum, friction, edge bounces.
      const bounds: Rect = {
        minX: 0,
        minY: 0,
        maxX: window.innerWidth - sizePx,
        maxY: window.innerHeight - sizePx,
      };
      const body = new OrbPhysics(pos.current.x, pos.current.y, vx, vy);
      physics.current = body;
      mode.current = "throw";
      stopLoop.current = startLoop((dt) => {
        const out = body.step(params, bounds, [], sizePx / 2, dt);
        pos.current = { x: body.x, y: body.y };
        paint();
        if (out.bounces.length > 0) void invoke("orb_hitbox", { monitor, x: body.x, y: body.y, sizePx });
        if (out.cameToRest) {
          haltAll();
          report(true);
        }
      });
    },
    [haltAll, monitor, paint, params, report, sizePx, suspended],
  );

  // ---- settings surface (Phase 4c) ----------------------------------------
  const onContextMenu = useCallback((e: React.MouseEvent<HTMLDivElement>) => {
    e.preventDefault();
    // Keep the 172px menu inside the monitor window.
    const x = Math.min(e.clientX, window.innerWidth - 186);
    const y = Math.min(e.clientY, window.innerHeight - 120);
    setMenu({ x: Math.max(4, x), y: Math.max(4, y) });
  }, []);

  const toggleWindowCollision = useCallback(() => {
    setMenu(null);
    void invoke("orb_set_window_collision", { enabled: !windowCollision }).catch(() => {});
  }, [windowCollision]);

  const resetPosition = useCallback(() => {
    setMenu(null);
    void invoke("orb_reset_position").catch(() => {});
  }, []);

  // Dismiss the menu on Escape or any click outside it.
  useEffect(() => {
    if (menu === null) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setMenu(null);
    };
    const onDown = (e: PointerEvent) => {
      const el = e.target as HTMLElement | null;
      if (el && el.closest(".orb-menu")) return;
      setMenu(null);
    };
    window.addEventListener("keydown", onKey);
    window.addEventListener("pointerdown", onDown, true);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("pointerdown", onDown, true);
    };
  }, [menu]);

  // Keep the velocity sampler in lockstep with the live config (§2.6 feel).
  useEffect(() => {
    sampler.current = new VelocitySampler(params.velocityWindowMs);
  }, [params.velocityWindowMs]);

  // ---- agent moves (§3.1) --------------------------------------------------
  useEffect(() => {
    const unlisteners: Promise<UnlistenFn>[] = [];

    unlisteners.push(
      listen<OrbMoveTo>("orb:move", (e) => {
        // If the user is holding the orb, the agent has already yielded
        // (orb_grabbed was invoked on pointerdown) — ignore stale moves.
        if (mode.current === "drag") return;
        haltAll();
        const from = { ...pos.current };
        const to = { x: e.payload.x, y: e.payload.y };
        const dur = Math.max(1, e.payload.tween_ms);
        mode.current = "tween";
        const startedAt = performance.now();
        stopTween.current = startLoop(() => {
          const t = Math.min((performance.now() - startedAt) / dur, 1);
          const k = easeInOut(t);
          pos.current = { x: from.x + (to.x - from.x) * k, y: from.y + (to.y - from.y) * k };
          paint();
          void invoke("orb_hitbox", { monitor, x: pos.current.x, y: pos.current.y, sizePx });
          if (t >= 1) {
            haltAll();
            report(true);
          }
        });
      }),
    );

    unlisteners.push(
      listen<OrbYield>("orb:yield", () => {
        // Defensive mirror of the Rust-side cancellation: stop any agent
        // animation the moment the yield event arrives (≤ 50 ms, §3.3).
        if (mode.current === "tween" || mode.current === "throw") haltAll();
      }),
    );

    unlisteners.push(
      listen<{ state: OrbState }>("orb:state", (e) => setState(e.payload.state)),
    );

    return () => {
      void Promise.all(unlisteners).then((fns) => fns.forEach((fn) => fn()));
    };
  }, [haltAll, monitor, paint, report, sizePx]);

  // Persist the configured start position once mounted.
  useEffect(() => {
    paint();
    report(true);
    return () => haltAll();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <>
      <div
        ref={ref}
        className={`orb orb--${state}${dragging ? " orb--dragging" : ""}`}
        style={{ width: sizePx, height: sizePx }}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerUp}
        onContextMenu={onContextMenu}
        data-state={state}
        aria-label={`Blink orb: ${state}`}
      />
      {menu !== null && (
        <div className="orb-menu" style={{ left: menu.x, top: menu.y }} role="menu">
          <button
            type="button"
            className="orb-menu__item"
            role="menuitem"
            onClick={toggleWindowCollision}
          >
            Window collision: {windowCollision ? "on" : "off"}
          </button>
          <button
            type="button"
            className="orb-menu__item"
            role="menuitem"
            onClick={resetPosition}
          >
            Reset position
          </button>
          <div className="orb-menu__hint">right-click the orb to reopen</div>
        </div>
      )}
    </>
  );
}

export { DEFAULT_PARAMS };
