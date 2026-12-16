import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import AnnotationCanvas from "./AnnotationCanvas";
import Orb from "./Orb";
import RippleLayer from "./RippleLayer";
import { DEFAULT_PARAMS, type PhysicsParams } from "./physics";
import type { OrbAttach, OrbDetach, OverlayFullscreen } from "./types";

function monitorFromQuery(): number {
  const v = Number(new URLSearchParams(window.location.search).get("monitor") ?? "0");
  return Number.isFinite(v) && v >= 0 ? Math.floor(v) : 0;
}

/**
 * One overlay window per monitor (§6.1–6.3):
 * - annotation canvas: always present, purely click-through
 * - Orb: mounted only on the monitor the Orb currently lives on; the Rust
 *   runtime routes `orb:attach` / `orb:detach` on monitor handoff
 * - fullscreen apps: hide the Orb + pause annotation fades for this monitor (§6.6)
 */
export default function OverlayRoot() {
  const monitor = monitorFromQuery();
  const [params, setParams] = useState<PhysicsParams>(DEFAULT_PARAMS);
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

    void invoke<BlinkConfigShape>("get_config").then((cfg) => {
      setParams({
        friction: cfg.orb.friction,
        restitution: cfg.orb.restitution,
        restThreshold: cfg.orb.rest_threshold,
        throwThreshold: cfg.orb.throw_threshold,
        velocityWindowMs: cfg.orb.velocity_sample_window_ms,
      });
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
          sizePx={orbHere.size}
          params={params}
          initialX={orbHere.x}
          initialY={orbHere.y}
          suspended={fullscreen}
        />
      )}
    </div>
  );
}

interface BlinkConfigShape {
  orb: {
    friction: number;
    restitution: number;
    rest_threshold: number;
    throw_threshold: number;
    velocity_sample_window_ms: number;
  };
}
