// Mirror of crates/blink-orb/src/events.rs — Rust and TypeScript stay in lockstep.
import type { Edge } from "./physics";
export type { Edge };

export type Point = [number, number];

export type OrbState = "idle" | "listening" | "thinking" | "acting" | "blocked" | "error";

export interface CircleAnnotation {
  kind: "circle";
  x: number;
  y: number;
  r: number;
  color?: string;
  stroke_width?: number;
  duration_ms?: number;
}
export interface RectAnnotation {
  kind: "rect";
  x: number;
  y: number;
  w: number;
  h: number;
  color?: string;
  fill?: boolean;
  duration_ms?: number;
}
export interface ArrowAnnotation {
  kind: "arrow";
  from: Point;
  to: Point;
  color?: string;
  duration_ms?: number;
}
export interface LineAnnotation {
  kind: "line";
  from: Point;
  to: Point;
  color?: string;
  stroke_width?: number;
  duration_ms?: number;
}
export interface HighlightAnnotation {
  kind: "highlight";
  x: number;
  y: number;
  w: number;
  h: number;
  color?: string;
  duration_ms?: number;
}
export interface TextAnnotation {
  kind: "text";
  x: number;
  y: number;
  text: string;
  size?: number;
  color?: string;
  duration_ms?: number;
}
export interface FreehandAnnotation {
  kind: "freehand";
  points: Point[];
  color?: string;
  stroke_width?: number;
  duration_ms?: number;
}
export interface LaserAnnotation {
  kind: "laser";
  x: number;
  y: number;
}
export interface ClearAnnotation {
  kind: "clear";
}

export type Annotation =
  | CircleAnnotation
  | RectAnnotation
  | ArrowAnnotation
  | LineAnnotation
  | HighlightAnnotation
  | TextAnnotation
  | FreehandAnnotation
  | LaserAnnotation
  | ClearAnnotation;

export interface AnnotationEmit {
  id: number;
  primitive: Annotation;
  /** resolved fade duration; null = persists until cleared */
  duration_ms: number | null;
  user_drawn: boolean;
}

export interface AnnotationClear {
  task_id: string | null;
  /** true = wipe only user-drawn shapes (Phase 4c hotkey lane) */
  user_only?: boolean;
}

export interface AnnotationPause {
  paused: boolean;
}

export interface OrbAttach {
  monitor: number;
  x: number;
  y: number;
  size_px: number;
}

export interface OrbDetach {
  monitor: number;
}

export interface OrbMoveTo {
  x: number;
  y: number;
  tween_ms: number;
}

export interface OrbRipple {
  x: number;
  y: number;
}

export interface OrbStatePayload {
  state: OrbState;
  reason: string;
}

export interface OrbYield {
  cancelled_generation: number | null;
  reason: string;
}

export interface OverlayFullscreen {
  monitor: number;
  active: boolean;
}

/** [minX, minY, maxX, maxY] in monitor-local logical px (§2.4 advanced mode). */
export interface Obstacles {
  monitor: number;
  rects: [number, number, number, number][];
}

// ---- Phase 4c settings surface --------------------------------------------

/** Live-tunable orb feel knobs (mirror of blink_orb::config::OrbFeelOverride). */
export interface OrbFeelOverride {
  size_px?: number;
  friction?: number;
  restitution?: number;
  throw_threshold?: number;
  rest_threshold?: number;
  window_collision?: boolean;
}

/** The full [orb] block as shipped by the `orb:config` event. */
export interface OrbConfigShape {
  x: number;
  y: number;
  monitor: string;
  size_px: number;
  friction: number;
  restitution: number;
  throw_threshold: number;
  rest_threshold: number;
  velocity_sample_window_ms: number;
  window_collision: boolean;
  annotation_duration_ms: number;
}

export interface OrbConfigChanged {
  orb: OrbConfigShape;
}
