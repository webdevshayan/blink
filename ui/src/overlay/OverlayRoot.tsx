import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import AnnotationCanvas from "./AnnotationCanvas";
import Orb from "./Orb";
import RippleLayer from "./RippleLayer";
import { DEFAULT_PARAMS, type PhysicsParams } from "./physics";
import type { OrbAttach, OrbConfigChanged, OrbDetach, OverlayFullscreen } from "./types";

function monitorFromQuery(): number {
  const v = Number(new URLSearchParams(window.location.search).get("monitor") ?? "0");
  return Number.isFinite(v) && v >= 0 ? Math.floor(v) : 0;
}

interface OrbConfigShape {
  size_px: number;
  friction: number;
  restitution: number;
  throw_threshold: number;
  rest_threshold: number;
  velocity_sample_window_ms: number;
  window_collision: boolean;
}

interface BlinkConfigShape {
  orb: OrbConfigShape;
}

/**
 * One overlay window per monitor (§6.1–6.3):
 * - annotation canvas: always present, purely click-through
 * - Orb: mounted only on the monitor the Orb currently lives on; the Rust
 *   runtime routes `orb:attach` / `orb:detach` on monitor handoff
 * - fullscreen apps: hide the Orb + pause annotation fades for this monitor (§6.6)
 * - `orb:config`: the Phase 4c settings surface changed the live config
 */
export default function OverlayRoot() {
  const monitor = monitorFromQuery();
  const [params, setParams] = useState<PhysicsParams>(DEFAULT_PARAMS);
  const [sizePx, setSizePx] = useState(56);
  const [windowCollision, setWindowCollision] = useState(false);
  const [orbHere, setOrbHere] = useState<{ x: number; y: number; size: number } | null>(null);
  const [fullscreen, setFullscreen] = useState(false);

  useEffect(() => {
    const unlisteners: Promise<UnlistenFn>[] = [];

    unlisteners.push(
      listen<OrbAttach>("orb:attach", (e) => {
        if (e.payload.monitor === monitor) {
          setOrbHere({ x: e.payload.x, y: e.payload.y, size: e.payload.size_px });
        }
      }),
    );
    unlisteners.push(
      listen<OrbDetach>("orb:detach", (e) => {
        if (e.payload.monitor === monitor) setOrbHere(null);
      }),
    );
    unlisteners.push(
      listen<OverlayFullscreen>("overlay:fullscreen", (e) => {
        if (e.payload.monitor === monitor) {
          setFullscreen(e.payload.active);
          if (e.payload.active) {
            void invoke("annotations_clear", { taskId: null }).catch(() => {});
          }
        }
      }),
    );
    unlisteners.push(
      listen<OrbConfigChanged>("orb:config", (e) => {
        const orb = e.payload.orb;
        setParams({
          friction: orb.friction,
          restitution: orb.restitution,
          restThreshold: orb.rest_threshold,
          throwThreshold: orb.throw_threshold,
          velocityWindowMs: orb.velocity_sample_window_ms,
        });
        setSizePx(orb.size_px);
        setWindowCollision(orb.window_collision);
      }),
    );

    void invoke<BlinkConfigShape>("get_config").then((cfg) => {
      const orb = cfg.orb;
      setParams({
        friction: orb.friction,
        restitution: orb.restitution,
        restThreshold: orb.rest_threshold,
        throwThreshold: orb.throw_threshold,
        velocityWindowMs: orb.velocity_sample_window_ms,
      });
      setSizePx(orb.size_px);
      setWindowCollision(orb.window_collision);
    });

    void invoke("overlay_ready", { monitor });

    return () => {
      void Promise.all(unlisteners).then((fns) => fns.forEach((fn) => fn()));
    };
  }, [monitor]);

  return (
    <div className="overlay-root">
      <AnnotationCanvas />
      <RippleLayer />
      {orbHere !== null && !fullscreen && (
        <Orb
          key={monitor}
          monitor={monitor}
          sizePx={orbHere.size || sizePx}
          params={params}
          windowCollision={windowCollision}
          initialX={orbHere.x}
          initialY={orbHere.y}
          suspended={fullscreen}
        />
      )}
    </div>
  );
}
