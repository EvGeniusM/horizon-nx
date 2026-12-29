#[cfg(test)]
mod tests {
    use super::*;
    use horizon_hooks::native::map::{FrameKey, HudPacket};

    #[test]
    fn native_hud_order() {
        #[derive(Debug, PartialEq)]
        enum Part {
            Left,
            Port1,
            Port2,
            Blur,
            Right,
        }
        use Part::*;
        let order = |left, right, blur| {
            let mut batch = HudBatch::scratch([640, 480]);
            if left {
                batch.quad([[0.; 2]; 4], [[0.; 2]; 4], 0);
            }
            batch.native_hud(packet(1));
            batch.native_hud(packet(2));
            batch.mark_blur();
            if right {
                batch.quad([[0.; 2]; 4], [[0.; 2]; 4], 0);
            }
            let mut order = Vec::new();
            for before in [true, false] {
                batch.draw_parts(blur, before, |part| {
                    order.push(match part {
                        PartDraw::Vertices(r) if r.end <= batch.blur_at => Left,
                        PartDraw::Vertices(_) => Right,
                        PartDraw::Native(p) if p.key.revision == 1 => Port1,
                        PartDraw::Native(_) => Port2,
                    });
                    true
                });
                if before && blur {
                    order.push(Blur);
                }
            }
            order
        };
        assert_eq!(order(true, true, true), [Left, Port1, Port2, Blur, Right]);
        assert_eq!(order(false, false, true), [Port1, Port2, Blur]);
        assert_eq!(order(false, true, false), [Port1, Port2, Right]);
        assert_eq!(order(true, false, false), [Left, Port1, Port2]);
    }

    #[test]
    fn native_hud_skips_only_the_unrecorded_overlay() {
        let atlas = HudAtlas::fonts(&Default::default()).unwrap();
        let mut batch = HudBatch::scratch([640, 480]);
        for revision in 1..=2 {
            let mut draw = packet(revision);
            draw.overlay.push(Overlay::Quad {
                points: [[0.; 2]; 4],
                color: u32::MAX,
            });
            batch.native_hud_with_overlay(draw, &atlas, &crate::hud_kit::icon::NoItems);
            // Ordinary HUD after each image, including chat after the last.
            batch.quad([[0.; 2]; 4], [[0.; 2]; 4], 0);
        }
        batch.mark_blur();
        let ranges = |recorded: [bool; 2]| {
            let mut drawn = Vec::new();
            batch.draw_parts(true, true, |part| match part {
                PartDraw::Native(packet) => recorded[packet.key.revision as usize - 1],
                PartDraw::Vertices(range) => {
                    drawn.push(range);
                    true
                }
            });
            drawn
        };
        assert_eq!(ranges([true, true]), [0..12, 12..24]);
        assert_eq!(ranges([false, true]), [6..12, 12..24]);
        assert_eq!(ranges([true, false]), [0..12, 18..24]);
        assert_eq!(ranges([false, false]), [6..12, 18..24]);
    }

    #[test]
    fn native_hud_icon_fallback() {
        use horizon_hooks::native::map::SpritePart;
        let mut atlas = HudAtlas::fonts(&Default::default()).unwrap();
        let draw = |atlas: &HudAtlas, image: Icon| {
            let mut batch = HudBatch::scratch([640, 480]);
            let mut draw = packet(1);
            draw.overlay.push(Overlay::Icon {
                image,
                fallback: vec![Overlay::Quad {
                    points: [[1.; 2]; 4],
                    color: 0xff804020,
                }],
            });
            batch.native_hud_with_overlay(draw, atlas, &crate::hud_kit::icon::NoItems);
            let mut skipped = 0;
            batch.draw_parts(false, false, |part| {
                if let PartDraw::Vertices(range) = part {
                    skipped += range.len();
                }
                false
            });
            assert_eq!(skipped, 0);
            if batch.vertices.len() == 6 {
                assert_eq!(batch.vertices[0].color, crate::hud::rgba(128, 64, 32, 255));
            }
            batch.vertices.len()
        };
        let composite = || Icon::Sprites {
            parts: ["one", "two", "gloss"]
                .into_iter()
                .map(|name| SpritePart {
                    name: name.into(),
                    rect: [2., 2., 4., 4.],
                    optional: name == "gloss",
                })
                .collect(),
            outline: Some(u32::MAX),
        };
        atlas.sprites.insert("one".into(), atlas.white);
        assert_eq!(draw(&atlas, composite()), 6);
        atlas.sprites.insert("two".into(), atlas.white);
        assert_eq!(draw(&atlas, composite()), 24);
        atlas.sprites.insert("gloss".into(), atlas.white);
        assert_eq!(draw(&atlas, composite()), 30);
        assert_eq!(
            draw(
                &atlas,
                Icon::Item {
                    id: "missing:item".into(),
                    rect: [2., 2., 6.]
                }
            ),
            6
        );
    }

    fn packet(revision: u64) -> HudPacket {
        HudPacket {
            key: FrameKey {
                session: 1,
                device: 2,
                revision,
            },
            width: 3,
            height: 2,
            pitch: 16,
            rgba: Some(vec![255; 28].into()),
            rect: [1., 2., 3., 2.],
            source: [0., 0., 3., 2.],
            clip_source: false,
            rotation: 0.,
            round: false,
            overlay: Default::default(),
        }
    }

    #[test]
    fn native_hud_validation() {
        let p = packet(1);
        assert!(valid(&p, 2));
        assert!(!valid(&p, 3));
        assert!(!valid(
            &HudPacket {
                pitch: 11,
                ..p.clone()
            },
            2
        ));
        assert!(!valid(
            &HudPacket {
                rgba: Some(vec![0; 27].into()),
                ..p.clone()
            },
            2
        ));
        assert!(!valid(
            &HudPacket {
                width: u32::MAX,
                ..p.clone()
            },
            2
        ));
        assert!(!valid(
            &HudPacket {
                rotation: f32::INFINITY,
                ..p.clone()
            },
            2
        ));
        assert!(!valid(
            &HudPacket {
                rect: [f32::NAN; 4],
                ..p
            },
            2
        ));
    }

    #[test]
    fn native_hud_source_pan() {
        let first = packet(7);
        let mut moved = HudPacket {
            source: [0.5, 0.25, 2.5, 1.75],
            rgba: None,
            ..first.clone()
        };
        assert!(valid(&moved, 2));
        let (rect, source) = placement(&moved, 2.);
        assert_eq!(rect, [2., 4., 6., 4.]);
        assert_eq!(source, moved.source);
        assert_eq!(moved.key, first.key);
        for bad in [
            [f32::NAN, 0., 1., 1.],
            [-0.25, 0., 1., 1.],
            [0., 0., 0., 1.],
            [0., 0., 1., -1.],
            [0.51, 0., 2.5, 1.],
            [0., 1., 1., 1.25],
        ] {
            moved.source = bad;
            assert!(!valid(&moved, 2), "{bad:?}");
        }
        moved.clip_source = true;
        moved.source = [-0.25, 1., 1., 1.25];
        assert!(valid(&moved, 2));
        for bad in [
            [f32::NAN, 0., 1., 1.],
            [-1., 0., 1., 1.],
            [0., -1., 1., 1.],
            [3., 0., 1., 1.],
            [0., 2., 1., 1.],
            [1., 0., 0., 1.],
        ] {
            moved.source = bad;
            assert!(!valid(&moved, 2), "{bad:?}");
        }
    }

    #[test]
    fn native_hud_lease() {
        let mut ring = Ring::default();
        let key = packet(1).key;
        let cancelled = ring.reserve(key, 1).unwrap();
        assert!(ring.reserve(key, 1).is_none());
        drop(cancelled);
        assert!(ring.ack().is_none());
        let sent = ring.reserve(key, 1).unwrap();
        sent.store(17, Ordering::Release);
        assert_eq!(ring.ack().unwrap().key, key);
        assert!(ring.ack().is_none());
        assert!(ring.reserve(key, 1).is_none());
        // The HAL holds this object on the command buffer up to fence retirement.
        drop(sent);
        assert!(ring.reserve(key, 1).is_some());
    }
}

use super::{HudAtlas, HudBatch, HudRenderer};
use crate::hud_kit::icon::IconPainter;
use crate::hud_layout::abgr;
use horizon_hooks::native::map::{Ack, FrameKey, HudPacket, Icon, Overlay};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

#[derive(Default)]
pub(super) struct Markers {
    draws: Vec<(std::ops::Range<u32>, HudPacket)>,
    split: usize,
}

impl HudBatch {
    pub fn native_hud(&mut self, packet: HudPacket) {
        let at = self.vertices.len() as u32;
        self.native.draws.push((at..at, packet));
    }

    fn native_icon(&mut self, atlas: &HudAtlas, items: &dyn IconPainter, image: Icon) -> bool {
        match image {
            Icon::Item { id, rect } => {
                let start = self.vertices.len();
                let blends = self.blends.len();
                if items.item(self, &id, rect) {
                    return true;
                }
                self.vertices.truncate(start);
                self.blends.truncate(blends);
                false
            }
            Icon::Sprites { parts, outline } => {
                // Resolve all required sprites against this resource generation
                // before emitting even the first outline vertex.
                if !parts.iter().any(|p| !p.optional)
                    || parts
                        .iter()
                        .any(|p| !p.optional && !atlas.sprites.contains_key(&p.name))
                {
                    return false;
                }
                if let Some(color) = outline {
                    for part in parts.iter().filter(|p| !p.optional) {
                        let [x, y, w, h] = part.rect;
                        self.fill(atlas, x - 1., y - 1., w + 2., h + 2., abgr(color));
                    }
                }
                for part in parts {
                    let [x, y, w, h] = part.rect;
                    self.sprite_scaled(atlas, &part.name, x, y, w, h, u32::MAX);
                }
                true
            }
        }
    }

    fn native_overlay(&mut self, overlay: Vec<Overlay>, atlas: &HudAtlas, items: &dyn IconPainter) {
        for item in overlay {
            match item {
                Overlay::Icon { image, fallback } => {
                    if !self.native_icon(atlas, items, image) {
                        self.native_overlay(fallback, atlas, items);
                    }
                }
                Overlay::Quad { points, color } => self.fill_quad(atlas, points, abgr(color)),
                Overlay::Text {
                    at: [x, y],
                    text,
                    color,
                } => {
                    let left = (x - Self::text_width(atlas, &text) / 2.).round();
                    self.text(atlas, &text, left, y.round(), abgr(color), true);
                }
            }
        }
    }

    pub fn native_hud_with_overlay(
        &mut self,
        mut packet: HudPacket,
        atlas: &HudAtlas,
        items: &dyn IconPainter,
    ) {
        let start = self.vertices.len() as u32;
        self.native_overlay(std::mem::take(&mut packet.overlay), atlas, items);
        self.native
            .draws
            .push((start..self.vertices.len() as u32, packet));
    }

    pub fn mark_blur(&mut self) {
        self.blur_at = self.vertices.len() as u32;
        self.native.split = self.native.draws.len();
    }

    /// The callback reports whether the native image was recorded. Its overlay
    /// shares the next vertex run on success and is skipped on failure.
    fn draw_parts(&self, blur: bool, before: bool, mut draw: impl FnMut(PartDraw<'_>) -> bool) {
        let split = if blur { self.native.split } else { 0 };
        let vertex = if blur { self.blur_at } else { 0 };
        let (markers, mut start, end) = if before {
            (&self.native.draws[..split], 0, vertex)
        } else {
            (
                &self.native.draws[split..],
                vertex,
                self.vertices.len() as u32,
            )
        };
        for (overlay, packet) in markers {
            // A marker between a model and its glint cannot split their depth pass.
            let misplaced = self.blends.iter().any(|(r, b)| match b {
                super::Blend::Depth(_) => r.start < overlay.start && overlay.start < r.end,
                super::Blend::DepthGlint(_) => r.contains(&overlay.start),
                _ => false,
            });
            if misplaced && overlay.is_empty() {
                continue;
            }
            if start < overlay.start {
                draw(PartDraw::Vertices(start..overlay.start));
            }
            start = if !misplaced && draw(PartDraw::Native(packet)) {
                overlay.start
            } else {
                overlay.end
            };
        }
        if start < end {
            draw(PartDraw::Vertices(start..end));
        }
    }
}

enum PartDraw<'a> {
    Vertices(std::ops::Range<u32>),
    Native(&'a HudPacket),
}

// Screenshot zoom changes the destination only. The source remains in
// texture coordinates, including its fractional offset between texels.
#[cfg(any(test, all(target_os = "horizon", feature = "deko3d")))]
fn placement(packet: &HudPacket, zoom: f32) -> ([f32; 4], [f32; 4]) {
    (packet.rect.map(|n| n * zoom), packet.source)
}

fn valid(packet: &HudPacket, device: u64) -> bool {
    let [x, y, sw, sh] = packet.source;
    let [_, _, w, h] = packet.rect;
    if packet.key.device != device
        || !(1..=4096).contains(&packet.width)
        || !(1..=4096).contains(&packet.height)
        || !packet.rotation.is_finite()
        || !packet.rect.iter().all(|v| v.is_finite())
        || !packet.source.iter().all(|v| v.is_finite())
        || sw <= 0.
        || sh <= 0.
        || w <= 0.
        || h <= 0.
    {
        return false;
    }
    if packet.clip_source {
        if x >= packet.width as f32 || y >= packet.height as f32 || x + sw <= 0. || y + sh <= 0. {
            return false;
        }
    } else if x < 0. || y < 0. || sw > packet.width as f32 - x || sh > packet.height as f32 - y {
        return false;
    }
    let row = packet.width * 4;
    packet.rgba.as_ref().is_none_or(|bytes| {
        packet.pitch >= row
            && u64::from(packet.pitch) * u64::from(packet.height - 1) + u64::from(row)
                <= bytes.len() as u64
    })
}

// Only the HAL recording and this slot own the signal. Cancellation drops
// the former immediately, submission keeps it alive until fence retirement.
#[derive(Default)]
struct Ring(Vec<(FrameKey, Arc<AtomicU64>, bool)>);
impl Ring {
    #[cfg(any(test, all(target_os = "horizon", feature = "deko3d")))]
    fn reserve(&mut self, key: FrameKey, limit: usize) -> Option<Arc<AtomicU64>> {
        self.0.retain(|(_, signal, read)| {
            Arc::strong_count(signal) > 1 || (!*read && signal.load(Ordering::Acquire) != 0)
        });
        if self.0.len() >= limit {
            return None;
        }
        let signal = Arc::new(AtomicU64::new(0));
        self.0.push((key, signal.clone(), false));
        Some(signal)
    }
    fn ack(&mut self) -> Option<Ack> {
        for (key, signal, read) in &mut self.0 {
            if !*read && signal.load(Ordering::Acquire) != 0 {
                *read = true;
                return Some(Ack {
                    key: *key,
                    submitted: true,
                });
            }
        }
        None
    }
}

pub(super) struct Native {
    device: u64,
    ring: Ring,
    deferred: u64,
    #[cfg(all(target_os = "horizon", feature = "deko3d"))]
    cache: wgpu_deko3d::hud::Cache,
    #[cfg(all(target_os = "horizon", feature = "deko3d"))]
    limit: usize,
}
impl Default for Native {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            device: NEXT.fetch_add(1, Ordering::Relaxed),
            ring: Ring::default(),
            deferred: 0,
            #[cfg(all(target_os = "horizon", feature = "deko3d"))]
            cache: Default::default(),
            #[cfg(all(target_os = "horizon", feature = "deko3d"))]
            limit: std::env::var("WGPU_DEKO3D_FRAME_LATENCY")
                .ok()
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|v| *v > 0)
                .unwrap_or(2)
                .min(3) as usize
                + 1, // dkp_swapchain_latency caps at frame_fences - 1
        }
    }
}

impl HudRenderer {
    pub fn native_device(&self) -> u64 {
        self.native.device
    }
    pub fn native_ack(&mut self) -> Option<Ack> {
        self.native.ring.ack()
    }
}

impl HudRenderer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_layer(
        &mut self,
        device: &wgpu::Device,
        parts: &mut Vec<wgpu::CommandBuffer>,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        coverage: Option<&wgpu::TextureView>,
        depth: &wgpu::TextureView,
        batch: &HudBatch,
        size: [u32; 2],
        blur: bool,
        before: bool,
        mut timing: Option<&mut crate::gfx::pack_timing::PassTiming>,
    ) {
        let split = if blur { batch.blur_at } else { 0 };
        let range = if before {
            0..split
        } else {
            split..batch.vertices.len() as u32
        };
        if batch.native.draws.is_empty() {
            self.draw_range(encoder, target, coverage, depth, batch, size, range, timing);
            return;
        }
        let mut timed = false;
        batch.draw_parts(blur, before, |part| {
            match part {
                PartDraw::Vertices(vertices) => {
                    self.draw_range(
                        encoder,
                        target,
                        coverage,
                        depth,
                        batch,
                        size,
                        vertices,
                        if timed { None } else { timing.as_deref_mut() },
                    );
                    timed = true;
                }
                PartDraw::Native(packet) => {
                    if !valid(packet, self.native.device) {
                        self.native.defer("invalid packet");
                        return false;
                    }
                    #[cfg(all(target_os = "horizon", feature = "deko3d"))]
                    {
                        use wgpu_deko3d::hud::{HudDraw, HudError};
                        // The swapchain allows two earlier frames by default.
                        // Reserve one further slot for the frame being built.
                        let Some(lease) = self.native.ring.reserve(packet.key, self.native.limit)
                        else {
                            self.native.defer("busy");
                            return false;
                        };
                        let (rect, source) = placement(packet, self.zoom);
                        let draw = HudDraw {
                            session: packet.key.session,
                            revision: packet.key.revision,
                            rect,
                            source,
                            clip_source: packet.clip_source,
                            rotation: packet.rotation,
                            round: packet.round,
                            size: [packet.width, packet.height],
                            pitch: packet.pitch,
                            rgba: packet.rgba.as_deref(),
                        };
                        match self
                            .native
                            .cache
                            .record_hud(device, target, coverage, size, draw, lease)
                        {
                            Ok(raw) => {
                                // Ensure regular attachment transitions and resource
                                // tracking even with an empty left-hand neighbour.
                                let colors = [
                                    Some(super::hud_coverage::attachment(target)),
                                    coverage.map(super::hud_coverage::attachment),
                                ];
                                let attachments = wgpu::RenderPassDescriptor {
                                    label: Some("Native HUD attachments"),
                                    color_attachments: &colors
                                        [..1 + usize::from(coverage.is_some())],
                                    ..Default::default()
                                };
                                encoder.begin_render_pass(&attachments);
                                let next = device.create_command_encoder(&Default::default());
                                parts.push(std::mem::replace(encoder, next).finish());
                                parts.push(raw);
                                // Core transitions a surface to PRESENT after
                                // each command buffer. Restore COLOR_TARGET
                                // so even an immediate blur/readback sees a
                                // render-to-copy barrier on this encoder.
                                encoder.begin_render_pass(&attachments);
                            }
                            Err(HudError::Lost | HudError::Missing) => {
                                self.native = Native::default();
                                self.native.defer("full upload required");
                                return false;
                            }
                            Err(reason) => {
                                self.native.defer(reason);
                                return false;
                            }
                        }
                    }
                    #[cfg(not(all(target_os = "horizon", feature = "deko3d")))]
                    {
                        let _ = (device, &parts);
                        self.native.defer("deko3d unavailable");
                        return false;
                    }
                }
            }
            true
        });
    }
}

impl Native {
    fn defer(&mut self, reason: impl std::fmt::Debug) {
        self.deferred = self.deferred.saturating_add(1);
        if self.deferred.is_power_of_two() {
            log::warn!("native HUD deferred={} reason={reason:?}", self.deferred);
        }
    }
}
