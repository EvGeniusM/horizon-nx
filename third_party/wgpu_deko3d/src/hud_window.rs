//! Geometry and image identity for the native HUD, independent of GPU handles.
pub struct HudDraw<'a> {
    pub session: u64,
    pub revision: u64,
    pub rect: [f32; 4],
    pub source: [f32; 4],
    pub size: [u32; 2],
    pub pitch: u32,
    pub rgba: Option<&'a [u8]>,
}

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

    /// deko3d packs floor(viewport origin) into unsigned coordinates.
    /// Clip to the display and move the corresponding texel edges by the
    /// same fraction, preserving the mapping at every visible pixel centre.
    pub(crate) fn window(&self, target: [u32; 2]) -> Option<([f32; 4], [f32; 4])> {
        let mut rect = self.rect;
        let mut source = self.source;
        if !rect.iter().chain(&source).all(|n| n.is_finite()) {
            return None;
        }
        for i in 0..2 {
            let (origin, length) = (rect[i], rect[i + 2]);
            let (start, span) = (source[i], source[i + 2]);
            if length <= 0. || start < 0. || span <= 0. || span > self.size[i] as f32 - start {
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
    fn native_hud_window_reuses_image() {
        let mut d = draw();
        let key = d.image_key(false);
        d.source[0] += 0.25;
        d.rect[0] -= 50.;
        assert_eq!(d.image_key(false), key);
        assert_ne!(d.image_key(true), key);
        d.revision += 1;
        assert_ne!(d.image_key(false), key);
    }
}
