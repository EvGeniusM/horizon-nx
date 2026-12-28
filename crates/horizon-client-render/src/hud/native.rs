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
                for part in batch.parts(blur, before) {
                    order.push(match part {
                        PartDraw::Vertices(r) if r.end <= batch.blur_at => Left,
                        PartDraw::Vertices(_) => Right,
                        PartDraw::Native(p) if p.key.revision == 1 => Port1,
                        PartDraw::Native(_) => Port2,
                    });
                }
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

use super::{HudBatch, HudRenderer};
use horizon_hooks::native::map::{Ack, FrameKey, HudPacket};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

#[derive(Default)]
pub(super) struct Markers {
    draws: Vec<(u32, HudPacket)>,
    split: usize,
}

impl HudBatch {
    pub fn native_hud(&mut self, packet: HudPacket) {
        self.native.draws.push((self.vertices.len() as u32, packet));
    }

    pub fn mark_blur(&mut self) {
        self.blur_at = self.vertices.len() as u32;
        self.native.split = self.native.draws.len();
    }

    fn parts(&self, blur: bool, before: bool) -> impl Iterator<Item = PartDraw<'_>> {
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
        markers
            .iter()
            .map(|(at, p)| (*at, Some(p)))
            .chain([(end, None)])
            .flat_map(move |(at, packet)| {
                let range = start..at;
                start = at;
                [
                    (!range.is_empty()).then_some(PartDraw::Vertices(range)),
                    packet.map(PartDraw::Native),
                ]
                .into_iter()
                .flatten()
            })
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
        || !packet.rect.iter().all(|v| v.is_finite())
        || !packet.source.iter().all(|v| v.is_finite())
        || x < 0.
        || y < 0.
        || sw <= 0.
        || sh <= 0.
        || sw > packet.width as f32 - x
        || sh > packet.height as f32 - y
        || w <= 0.
        || h <= 0.
    {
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
        // A model's depth and its glint must stay in the same pass. Reject
        // misplaced markers before splitting any of the layer's runs.
        if batch.native.draws.is_empty()
            || batch.native.draws.iter().any(|(at, _)| {
                batch.blends.iter().any(|(r, b)| match b {
                    super::Blend::Depth(_) => r.start < *at && *at < r.end,
                    super::Blend::DepthGlint(_) => r.contains(at),
                    _ => false,
                })
            })
        {
            self.draw_range(encoder, target, coverage, depth, batch, size, range, timing);
            return;
        }
        let mut timed = false;
        for part in batch.parts(blur, before) {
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
                        continue;
                    }
                    #[cfg(all(target_os = "horizon", feature = "deko3d"))]
                    {
                        use wgpu_deko3d::hud::{HudDraw, HudError};
                        // The swapchain allows two earlier frames by default.
                        // Reserve one further slot for the frame being built.
                        let Some(lease) = self.native.ring.reserve(packet.key, self.native.limit)
                        else {
                            self.native.defer("busy");
                            continue;
                        };
                        let (rect, source) = placement(packet, self.zoom);
                        let draw = HudDraw {
                            session: packet.key.session,
                            revision: packet.key.revision,
                            rect,
                            source,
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
                            }
                            Err(reason) => self.native.defer(reason),
                        }
                    }
                    #[cfg(not(all(target_os = "horizon", feature = "deko3d")))]
                    {
                        let _ = (device, &parts);
                        self.native.defer("deko3d unavailable");
                    }
                }
            }
        }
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
