//! Software rasterizer for the native overlay (spec §6.2's GPU-composited
//! look, realized with a premultiplied-BGRA CPU surface).
//!
//! The shell owns one `Surface` per monitor at monitor size and hands it to
//! `UpdateLayeredWindow` (per-pixel alpha, no GPU stack, no WebView). All
//! colors are non-premultiplied sRGB RGBA in, premultiplied BGRA out — the
//! format layered windows expect.
//!
//! Everything here is pure math over a `Vec<u32>`; it builds and tests on
//! every platform.

/// A monitor-sized RGBA surface in premultiplied BGRA u32 packing (little
/// endian: 0xAARRGGBB read as B|G|R|A bytes for GDI's DWORD layout).
pub struct Surface {
    pub width: usize,
    pub height: usize,
    /// u32 pixels: 0xAARRGGBB (premultiplied).
    pub pixels: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
    /// Premultiplied BGRA word for layered-window blits.
    pub const fn premul_bgra(self) -> u32 {
        let (r, g, b, a) = (self.r as u32, self.g as u32, self.b as u32, self.a as u32);
        let pr = ((r * a + 127) / 255) & 0xFF;
        let pg = ((g * a + 127) / 255) & 0xFF;
        let pb = ((b * a + 127) / 255) & 0xFF;
        (a << 24) | (pr << 16) | (pg << 8) | pb
    }
}

impl Surface {
    pub fn new(width: usize, height: usize) -> Self {
        Self { width, height, pixels: vec![0; width * height] }
    }

    pub fn clear(&mut self) {
        self.pixels.fill(0);
    }

    #[inline]
    pub fn blend_premul(&mut self, x: usize, y: usize, color: u32) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = y * self.width + x;
        let dst = self.pixels[idx];
        let sa = color >> 24;
        if sa == 255 {
            self.pixels[idx] = color;
            return;
        }
        // Standard "over" on premultiplied values: dst = src + dst*(1-sa).
        let inv = 255 - sa;
        let out = over_word(color, dst, inv);
        self.pixels[idx] = out;
    }

    /// Filled anti-aliased disc (the Orb body and its halo).
    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: Rgba) {
        if radius <= 0.0 {
            return;
        }
        let x0 = (cx - radius - 1.0).max(0.0).floor() as isize;
        let x1 = (cx + radius + 1.0).min(self.width as f32).ceil() as isize;
        let y0 = (cy - radius - 1.0).max(0.0).floor() as isize;
        let y1 = (cy + radius + 1.0).min(self.height as f32).ceil() as isize;
        let premul = color.premul_bgra();
        for py in y0.max(0)..y1.min(self.height as isize) {
            for px in x0.max(0)..x1.min(self.width as isize) {
                let d = dist(px as f32 + 0.5, py as f32 + 0.5, cx, cy);
                let cov = coverage(d, radius);
                if cov <= 0.0 {
                    continue;
                }
                let word = scale_word_alpha(premul, cov);
                self.blend_premul(px as usize, py as usize, word);
            }
        }
    }

    /// Anti-aliased ring (Orb outline, ripple rings, ellipse outlines).
    pub fn ring(&mut self, cx: f32, cy: f32, radius: f32, thickness: f32, color: Rgba) {
        if radius <= 0.0 || thickness <= 0.0 {
            return;
        }
        let inner = radius - thickness / 2.0;
        let outer = radius + thickness / 2.0;
        let x0 = (cx - outer - 1.0).max(0.0).floor() as isize;
        let x1 = (cx + outer + 1.0).min(self.width as f32).ceil() as isize;
        let y0 = (cy - outer - 1.0).max(0.0).floor() as isize;
        let y1 = (cy + outer + 1.0).min(self.height as f32).ceil() as isize;
        let premul = color.premul_bgra();
        for py in y0.max(0)..y1.min(self.height as isize) {
            for px in x0.max(0)..x1.min(self.width as isize) {
                let d = dist(px as f32 + 0.5, py as f32 + 0.5, cx, cy);
                let cov = band_coverage(d, inner, outer);
                if cov <= 0.0 {
                    continue;
                }
                let word = scale_word_alpha(premul, cov);
                self.blend_premul(px as usize, py as usize, word);
            }
        }
    }

    /// Axis-aligned ellipse outline (annotation primitive), box + radii.
    pub fn ellipse_ring(
        &mut self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        thickness: f32,
        color: Rgba,
    ) {
        if rx <= 0.0 || ry <= 0.0 {
            return;
        }
        // Approximate coverage via the ellipse-normalized radius: r(d) where
        // 1.0 is exactly on the ellipse. Cheap, good-looking for 2–6 px pens.
        let x0 = (cx - rx - thickness).max(0.0).floor() as isize;
        let x1 = (cx + rx + thickness).min(self.width as f32).ceil() as isize;
        let y0 = (cy - ry - thickness).max(0.0).floor() as isize;
        let y1 = (cy + ry + thickness).min(self.height as f32).ceil() as isize;
        let premul = color.premul_bgra();
        let half = thickness / 2.0;
        for py in y0.max(0)..y1.min(self.height as isize) {
            for px in x0.max(0)..x1.min(self.width as isize) {
                let dx = (px as f32 + 0.5 - cx) / rx;
                let dy = (py as f32 + 0.5 - cy) / ry;
                let n = (dx * dx + dy * dy).sqrt();
                let cov = band_coverage(n, (1.0 - half / rx.min(ry)).max(0.0), 1.0 + half / rx.min(ry));
                if cov <= 0.0 {
                    continue;
                }
                let word = scale_word_alpha(premul, cov);
                self.blend_premul(px as usize, py as usize, word);
            }
        }
    }

    /// Rect outline (annotation primitive), logical px, integer-safe.
    pub fn rect_stroke(
        &mut self,
        min_x: f32,
        min_y: f32,
        max_x: f32,
        max_y: f32,
        thickness: f32,
        color: Rgba,
    ) {
        let half = thickness / 2.0;
        self.stroke_segment(min_x, min_y, max_x, min_y, thickness, color);
        self.stroke_segment(max_x, min_y, max_x, max_y, thickness, color);
        self.stroke_segment(max_x, max_y, min_x, max_y, thickness, color);
        self.stroke_segment(min_x, max_y, min_x, min_y, thickness, color);
        let _ = half;
    }

    /// Thick line segment via a distance field over the segment's bounding box.
    pub fn stroke_segment(&mut self, ax: f32, ay: f32, bx: f32, by: f32, thickness: f32, color: Rgba) {
        let half = thickness / 2.0;
        let x0 = (ax.min(bx) - half - 1.0).max(0.0).floor() as isize;
        let x1 = (ax.max(bx) + half + 1.0).min(self.width as f32).ceil() as isize;
        let y0 = (ay.min(by) - half - 1.0).max(0.0).floor() as isize;
        let y1 = (ay.max(by) + half + 1.0).min(self.height as f32).ceil() as isize;
        let premul = color.premul_bgra();
        let dx = bx - ax;
        let dy = by - ay;
        let len2 = dx * dx + dy * dy;
        for py in y0.max(0)..y1.min(self.height as isize) {
            for px in x0.max(0)..x1.min(self.width as isize) {
                let qx = px as f32 + 0.5;
                let qy = py as f32 + 0.5;
                let d = if len2 <= 0.0 {
                    dist(qx, qy, ax, ay)
                } else {
                    let t = (((qx - ax) * dx + (qy - ay) * dy) / len2).clamp(0.0, 1.0);
                    dist(qx, qy, ax + t * dx, ay + t * dy)
                };
                let cov = coverage(d, half);
                if cov <= 0.0 {
                    continue;
                }
                let word = scale_word_alpha(premul, cov);
                self.blend_premul(px as usize, py as usize, word);
            }
        }
    }

    /// Freehand stroke: chain of segments (user Right-Alt lane, laser trail).
    pub fn stroke_path(&mut self, points: &[(f32, f32)], thickness: f32, color: Rgba) {
        if points.is_empty() {
            return;
        }
        if points.len() == 1 {
            let (x, y) = points[0];
            self.fill_circle(x, y, thickness / 2.0, color);
            return;
        }
        for w in points.windows(2) {
            self.stroke_segment(w[0].0, w[0].1, w[1].0, w[1].1, thickness, color);
        }
    }

    /// Translucent filled rect (the Highlight primitive, §4.1).
    pub fn fill_rect(
        &mut self,
        min_x: f32,
        min_y: f32,
        max_x: f32,
        max_y: f32,
        color: Rgba,
    ) {
        let x0 = (min_x.max(0.0)).floor() as isize;
        let y0 = (min_y.max(0.0)).floor() as isize;
        let x1 = (max_x.min(self.width as f32)).ceil() as isize;
        let y1 = (max_y.min(self.height as f32)).ceil() as isize;
        let premul = color.premul_bgra();
        for py in y0.max(0)..y1.min(self.height as isize) {
            for px in x0.max(0)..x1.min(self.width as isize) {
                self.blend_premul(px as usize, py as usize, premul);
            }
        }
    }
}

#[inline]
fn dist(x: f32, y: f32, cx: f32, cy: f32) -> f32 {
    ((x - cx) * (x - cx) + (y - cy) * (y - cy)).sqrt()
}

/// Pixel coverage of a disc edge: 1 inside, 0 outside, ramp across 1 px.
#[inline]
fn coverage(d: f32, radius: f32) -> f32 {
    (radius - d + 0.5).clamp(0.0, 1.0)
}

/// Coverage of an annulus [inner, outer].
#[inline]
fn band_coverage(d: f32, inner: f32, outer: f32) -> f32 {
    let inside = (d - inner + 0.5).clamp(0.0, 1.0);
    let outside = (outer - d + 0.5).clamp(0.0, 1.0);
    inside.min(outside)
}

/// Scale a premultiplied word's alpha (and hence its colors) by `cov`.
#[inline]
fn scale_word_alpha(word: u32, cov: f32) -> u32 {
    let a = ((word >> 24) & 0xFF) as f32 * cov;
    let a = a.round().clamp(0.0, 255.0) as u32;
    (word & 0x00FF_FFFF) | (a << 24)
}

/// Premultiplied "over": src + dst * (1 - src_alpha) on every channel,
/// alpha included (that composition is what layered windows expect).
#[inline]
fn over_word(src: u32, dst: u32, inv_a: u32) -> u32 {
    fn ch(src: u32, dst: u32, inv: u32) -> u32 {
        ((src + ((dst * inv + 127) / 255)) & 0xFF)
    }
    let a = ch((src >> 24) & 0xFF, (dst >> 24) & 0xFF, inv_a);
    let r = ch((src >> 16) & 0xFF, (dst >> 16) & 0xFF, inv_a);
    let g = ch((src >> 8) & 0xFF, (dst >> 8) & 0xFF, inv_a);
    let b = ch(src & 0xFF, dst & 0xFF, inv_a);
    (a << 24) | (r << 16) | (g << 8) | b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplication_matches_expectations() {
        let c = Rgba::new(255, 0, 0, 128);
        let w = c.premul_bgra();
        let r = (w >> 16) & 0xFF;
        let a = (w >> 24) & 0xFF;
        assert_eq!(a, 128);
        assert_eq!(r, 128, "red premultiplies down to its alpha");
    }

    #[test]
    fn disc_paints_center_and_not_outside() {
        let mut s = Surface::new(64, 64);
        s.fill_circle(32.0, 32.0, 10.0, Rgba::new(0, 255, 0, 255));
        assert_eq!(s.pixels[32 * 64 + 32] >> 24, 255, "center opaque");
        assert_eq!(s.pixels[2 * 64 + 2] >> 24, 0, "corner untouched");
    }

    #[test]
    fn clear_surface_is_all_transparent() {
        let s = Surface::new(10, 10);
        assert!(s.pixels.iter().all(|&p| p == 0));
    }

    #[test]
    fn ring_has_hole_in_middle() {
        let mut s = Surface::new(64, 64);
        s.ring(32.0, 32.0, 20.0, 4.0, Rgba::new(255, 255, 0, 255));
        assert_eq!(s.pixels[32 * 64 + 32] >> 24, 0, "hole transparent");
        assert_eq!(s.pixels[32 * 64 + (32 + 20) as usize] >> 24, 255, "band opaque");
    }

    #[test]
    fn stroke_path_connects_dots() {
        let mut s = Surface::new(200, 50);
        s.stroke_path(&[(10.0, 25.0), (100.0, 25.0), (190.0, 25.0)], 6.0, Rgba::new(255, 0, 255, 255));
        assert_eq!(s.pixels[25 * 200 + 50] >> 24, 255, "mid-span opaque");
        assert_eq!(s.pixels[5 * 200 + 50] >> 24, 0, "off-path untouched");
    }

    #[test]
    fn rect_stroke_edges_present() {
        let mut s = Surface::new(100, 100);
        s.rect_stroke(10.0, 10.0, 90.0, 90.0, 4.0, Rgba::new(0, 128, 255, 255));
        assert_eq!(s.pixels[10 * 100 + 50] >> 24, 255, "top edge");
        assert_eq!(s.pixels[90 * 100 + 50] >> 24, 255, "bottom edge");
        assert_eq!(s.pixels[50 * 100 + 50] >> 24, 0, "interior untouched");
    }

    #[test]
    fn blending_two_halves_makes_opaque() {
        let mut s = Surface::new(4, 4);
        s.fill_circle(2.0, 2.0, 3.0, Rgba::new(255, 0, 0, 128));
        s.fill_circle(2.0, 2.0, 3.0, Rgba::new(255, 0, 0, 128));
        assert_eq!(s.pixels[2 * 4 + 2] >> 24, 192, "two 50% overs compose to ~75% (192)");
    }
}
