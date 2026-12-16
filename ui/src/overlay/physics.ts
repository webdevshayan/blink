// Keep semantics in sync with crates/blink-overlay/src/orb_physics.rs (spec §2).
//
// 2D top-down physics: momentum, friction, edge bounce. No gravity —
// "a hockey puck on ice on your desktop, which also happens to be the AI's hand."

export interface PhysicsParams {
  /** velocity multiplier per 60fps frame while thrown (0.92) */
  friction: number;
  /** bounce energy kept at screen edges (0.55) */
  restitution: number;
  /** px/s below which the orb stops cleanly (8) */
  restThreshold: number;
  /** px/s below which a release is a drop, not a throw (120) */
  throwThreshold: number;
  /** ms of pointer samples used to compute flick velocity (100) */
  velocityWindowMs: number;
}

export const DEFAULT_PARAMS: PhysicsParams = {
  friction: 0.92,
  restitution: 0.55,
  restThreshold: 8,
  throwThreshold: 120,
  velocityWindowMs: 100,
};

export const MAX_SPEED_PX_S = 20_000;
export const DEFAULT_ORB_SIZE_PX = 56;

export interface Rect {
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
}

export type Edge = "left" | "right" | "top" | "bottom";

export interface FrameResult {
  bounces: Edge[];
  cameToRest: boolean;
}

export function inflate(r: Rect, by: number): Rect {
  return { minX: r.minX - by, minY: r.minY - by, maxX: r.maxX + by, maxY: r.maxY + by };
}

/** Spec §2.1: ring buffer of the last ~100ms of (x, y, t) samples. */
export class VelocitySampler {
  private samples: { t: number; x: number; y: number }[] = [];

  constructor(private windowMs = DEFAULT_PARAMS.velocityWindowMs) {}

  reset(): void {
    this.samples = [];
  }

  push(t: number, x: number, y: number): void {
    this.samples.push({ t, x, y });
    while (this.samples.length > 2 && t - this.samples[0].t > this.windowMs) {
      this.samples.shift();
    }
    if (this.samples.length > 64) {
      this.samples.shift();
    }
  }

  /** velocity = (last_pos - sample_from_~100ms_ago) / dt */
  velocity(): { vx: number; vy: number } {
    const first = this.samples[0];
    const last = this.samples[this.samples.length - 1];
    if (!first || !last || first === last) return { vx: 0, vy: 0 };
    const dt = (last.t - first.t) / 1000;
    if (dt < 0.008) return { vx: 0, vy: 0 };
    return { vx: (last.x - first.x) / dt, vy: (last.y - first.y) / dt };
  }
}

export function isThrow(vx: number, vy: number, threshold: number): boolean {
  return Math.hypot(vx, vy) >= threshold;
}

export const easeInOut = (t: number): number =>
  t < 0.5 ? 2 * t * t : 1 - Math.pow(-2 * t + 2, 2) / 2;

/** One orb body. Call step() at 60 Hz from a requestAnimationFrame loop. */
export class OrbPhysics {
  resting = false;

  constructor(
    public x: number,
    public y: number,
    public vx: number,
    public vy: number,
  ) {}

  speed(): number {
    return Math.hypot(this.vx, this.vy);
  }

  // Spec §2.3 pseudocode, 1:1.
  step(params: PhysicsParams, bounds: Rect, obstacles: Rect[], orbRadius: number, dt: number): FrameResult {
    const out: FrameResult = { bounces: [], cameToRest: false };
    if (this.resting || dt <= 0) return out;

    const sp = this.speed();
    if (sp > MAX_SPEED_PX_S) {
      const k = MAX_SPEED_PX_S / sp;
      this.vx *= k;
      this.vy *= k;
    }

    this.x += this.vx * dt;
    this.y += this.vy * dt;

    const f = Math.pow(params.friction, dt * 60);
    this.vx *= f;
    this.vy *= f;

    // Screen bounds — cannot leave the desktop (§2.4).
    for (let i = 0; i < 4; i++) {
      let hit = false;
      if (this.x < bounds.minX) {
        this.x = bounds.minX;
        if (this.vx < 0) {
          this.vx = -this.vx * params.restitution;
          out.bounces.push("left");
          hit = true;
        }
      }
      if (this.x > bounds.maxX) {
        this.x = bounds.maxX;
        if (this.vx > 0) {
          this.vx = -this.vx * params.restitution;
          out.bounces.push("right");
          hit = true;
        }
      }
      if (this.y < bounds.minY) {
        this.y = bounds.minY;
        if (this.vy < 0) {
          this.vy = -this.vy * params.restitution;
          out.bounces.push("top");
          hit = true;
        }
      }
      if (this.y > bounds.maxY) {
        this.y = bounds.maxY;
        if (this.vy > 0) {
          this.vy = -this.vy * params.restitution;
          out.bounces.push("bottom");
          hit = true;
        }
      }
      if (!hit) break;
    }

    // Obstacles — visible top-level window edges in advanced mode (§2.4).
    for (const r of obstacles) {
      const b = inflate(r, orbRadius);
      if (this.x >= b.minX && this.x <= b.maxX && this.y >= b.minY && this.y <= b.maxY) {
        const penL = this.x - b.minX;
        const penR = b.maxX - this.x;
        const penT = this.y - b.minY;
        const penB = b.maxY - this.y;
        const m = Math.min(penL, penR, penT, penB);
        if (m === penL) {
          this.x = b.minX;
          if (this.vx > 0) {
            this.vx = -this.vx * params.restitution;
            out.bounces.push("left");
          }
        } else if (m === penR) {
          this.x = b.maxX;
          if (this.vx < 0) {
            this.vx = -this.vx * params.restitution;
            out.bounces.push("right");
          }
        } else if (m === penT) {
          this.y = b.minY;
          if (this.vy > 0) {
            this.vy = -this.vy * params.restitution;
            out.bounces.push("top");
          }
        } else {
          this.y = b.maxY;
          if (this.vy < 0) {
            this.vy = -this.vy * params.restitution;
            out.bounces.push("bottom");
          }
        }
      }
    }

    if (this.speed() < params.restThreshold) {
      this.vx = 0;
      this.vy = 0;
      this.resting = true;
      out.cameToRest = true;
    }
    return out;
  }
}

/** rAF loop with clamped dt (seconds). Returns a stop function. */
export function startLoop(onFrame: (dtSec: number) => void): () => void {
  let raf = 0;
  let last = performance.now();
  let stopped = false;
  const tick = (now: number) => {
    if (stopped) return;
    const dt = Math.min((now - last) / 1000, 0.05);
    last = now;
    onFrame(dt);
    raf = requestAnimationFrame(tick);
  };
  raf = requestAnimationFrame(tick);
  return () => {
    stopped = true;
    cancelAnimationFrame(raf);
  };
}
