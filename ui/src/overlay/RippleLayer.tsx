import { useEffect, useState } from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { OrbRipple } from "./types";

interface Ripple extends OrbRipple {
  key: number;
}

/** Click feedback: the Orb pulses and a ripple ring expands at the point (§3.1). */
export default function RippleLayer() {
  const [ripples, setRipples] = useState<Ripple[]>([]);

  useEffect(() => {
    let key = 0;
    let unlisten: UnlistenFn | null = null;
    let disposed = false;
    listen<OrbRipple>("orb:ripple", (e) => {
      const r = { ...e.payload, key: key++ };
      setRipples((rs) => [...rs, r]);
      window.setTimeout(() => {
        setRipples((rs) => rs.filter((x) => x.key !== r.key));
      }, 650);
    }).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  return (
    <>
      {ripples.map((r) => (
        <span key={r.key} className="ripple" style={{ left: r.x, top: r.y }} />
      ))}
    </>
  );
}
