//! Geometry and image identity for the native HUD, independent of GPU handles.
pub struct HudDraw<'a> {
    pub session: u64,
    pub revision: u64,
    pub rect: [f32; 4],
    pub source: [f32; 4],
    /// Permit a partial source with transparent pixels outside the image.
    pub clip_source: bool,
    /// Clockwise radians around the centre of the original source.
    pub rotation: f32,
    /// Mask to the circle inscribed in the destination rectangle.
    pub round: bool,
    pub size: [u32; 2],
    pub pitch: u32,
    pub rgba: Option<&'a [u8]>,
}

/// Triangle-strip order. Each std140 vec4 holds texel coordinates and
/// the screen-space offset in circle radii (zero for a rectangular draw).
pub(crate) type Corners = [[f32; 4]; 4];

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ImageKey {
    pub session: u64,
    pub revision: u64,
    size: [u32; 2],
    coverage: bool,
}

impl HudDraw<'_> {
    pub(crate) fn image_key(&self, coverage: bool) -> ImageKey {
        ImageKey {
            session: self.session,
            revision: self.revision,
            size: self.size,
            coverage,
        }
    }

    /// Inverse-map the clipped quad into the original image. The GPU
    /// interpolates these four coordinates without changing the texture.
    pub(crate) fn corners(&self, [x, y, w, h]: [f32; 4]) -> Corners {
        let [sx, sy, sw, sh] = self.source;
        let (cx, cy) = (sx + sw * 0.5, sy + sh * 0.5);
        let (sin, cos) = self.rotation.sin_cos();
        let [_, _, width, height] = self.rect;
        let diameter = width.min(height);
        [[x, y], [x + w, y], [x, y + h], [x + w, y + h]].map(|[u, v]| {
            let (dx, dy) = (u - cx, v - cy);
            let (mx, my) = if self.round {
                (
                    2. * dx / sw * width / diameter,
                    2. * dy / sh * height / diameter,
                )
            } else {
                (0., 0.)
            };
            if self.rotation == 0. {
                [u, v, mx, my]
            } else {
                [cx + cos * dx + sin * dy, cy - sin * dx + cos * dy, mx, my]
            }
        })
    }

    /// deko3d packs floor(viewport origin) into unsigned coordinates.
    /// Clip to the display and move the corresponding texel edges by the
    /// same fraction, preserving the mapping at every visible pixel centre.
    pub(crate) fn window(&self, target: [u32; 2]) -> Option<([f32; 4], [f32; 4])> {
        let mut rect = self.rect;
        let mut source = self.source;
        if !self.rotation.is_finite() || !rect.iter().chain(&source).all(|n| n.is_finite()) {
            return None;
        }
        for i in 0..2 {
            let (origin, length) = (rect[i], rect[i + 2]);
            let (start, span) = (source[i], source[i + 2]);
            let extent = self.size[i] as f32;
            if length <= 0. || span <= 0. || extent == 0. {
                return None;
            }
            if self.clip_source {
                if start >= extent || start + span <= 0. {
                    return None;
                }
            } else if start < 0. || span > extent - start {
                return None;
            }
            let left = origin.max(0.);
            let right = (origin + length).min(target[i] as f32);
            if left >= right {
                return None;
            }
            if left != origin || origin + length > target[i] as f32 {
                rect[i] = left;
                rect[i + 2] = right - left;
                source[i] = start + (left - origin) / length * span;
                source[i + 2] = (right - left) / length * span;
            }
        }
        Some((rect, source))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw() -> HudDraw<'static> {
        HudDraw {
            session: 8,
            revision: 12,
            rect: [1152., 0., 128., 128.],
            source: [8.25, 7.5, 32., 32.],
            clip_source: false,
            rotation: 0.,
            round: false,
            size: [48, 48],
            pitch: 192,
            rgba: None,
        }
    }

    #[test]
    fn native_hud_window_clip() {
        let mut d = draw();
        let screen = [1280, 720];
        assert_eq!(d.window(screen), Some((d.rect, d.source)));
        d.rect = [1184., -16., 128., 128.];
        assert_eq!(
            d.window(screen),
            Some(([1184., 0., 96., 112.], [8.25, 11.5, 24., 28.]))
        );
        d.rect = [-16., 624., 128., 128.];
        assert_eq!(
            d.window(screen),
            Some(([0., 624., 112., 96.], [12.25, 7.5, 28., 24.]))
        );
        d.rect[0] = 1280.;
        assert!(d.window(screen).is_none());
        d.rect = draw().rect;
        d.source[0] = 16.25;
        assert!(d.window(screen).is_none());
    }

    #[test]
    fn native_hud_partial_source_keeps_texels_aligned() {
        let mut d = draw();
        let screen = [1280, 720];
        let key = d.image_key(false);
        d.source = [-1.25, 30.75, 32., 32.];
        assert!(d.window(screen).is_none());
        d.clip_source = true;
        let (rect, visible) = d.window(screen).unwrap();
        assert_eq!(rect, d.rect);
        // Keep the full sampling range. Clamping or stretching it would
        // move the visible texels when the image catches up with the view.
        let [tl, _, _, br] = d.corners(visible);
        assert_eq!(tl, [-1.25, 30.75, 0., 0.]);
        assert_eq!(br, [30.75, 62.75, 0., 0.]);
        assert_eq!(d.image_key(false), key);
        for [x, y] in [[-32., 0.], [0., -32.], [48., 0.], [0., 48.]] {
            d.source = [x, y, 32., 32.];
            assert!(d.window(screen).is_none());
        }
    }

    #[test]
    fn native_hud_clockwise_rotation_uses_original_centre() {
        let mut d = draw();
        // Clip the top and the right before rotating. The visible upper left
        // samples the original bottom edge, four texels in from the left.
        d.rect = [1184., -16., 128., 128.];
        d.rotation = std::f32::consts::FRAC_PI_2;
        let (_, visible) = d.window([1280, 720]).unwrap();
        let [tl, tr, bl, _] = d.corners(visible);
        for ([u, v, mx, my], [x, y]) in [
            (tl, [12.25, 39.5]),
            (tr, [12.25, 15.5]),
            (bl, [40.25, 39.5]),
        ] {
            assert!((u - x).abs() < 0.0001 && (v - y).abs() < 0.0001, "{u}, {v}");
            assert_eq!([mx, my], [0., 0.]);
        }
        d.rotation = f32::NAN;
        assert!(d.window([1280, 720]).is_none());
    }

    #[test]
    fn native_hud_round_mask_stays_on_screen_axes_when_clipped() {
        let mut d = draw();
        d.round = true;
        d.rotation = std::f32::consts::FRAC_PI_4;
        d.rect = [-64., -64., 128., 128.];
        let (_, visible) = d.window([1280, 720]).unwrap();
        let [centre, right, bottom, outside] = d.corners(visible);
        assert_eq!(centre, [24.25, 23.5, 0., 0.]);
        assert_eq!(right[2..], [1., 0.]);
        assert_eq!(bottom[2..], [0., 1.]);
        assert_eq!(outside[2..], [1., 1.]);
        // The diagonal corner reaches into the texture padding.
        assert!((outside[0] - 46.8774).abs() < 0.0001);
        assert!((outside[1] - 23.5).abs() < 0.0001);
    }

    #[test]
    fn native_hud_window_reuses_image() {
        let mut d = draw();
        let key = d.image_key(false);
        d.rotation = std::f32::consts::FRAC_PI_4;
        d.round = true;
        assert_eq!(d.image_key(false), key);
        d.source[0] += 0.25;
        d.rect[0] -= 50.;
        assert_eq!(d.image_key(false), key);
        assert_ne!(d.image_key(true), key);
        d.revision += 1;
        assert_ne!(d.image_key(false), key);
    }
}
