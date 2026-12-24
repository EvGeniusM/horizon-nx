//! Frame generation (a Horizon setting, off by default): FSR 3.1's frame interpolation
//! makes a frame halfway between each two real ones. The world, without the hand and
//! HUD, is kept at the screen's size each frame; optical flow and the interpolation run
//! on it, the hand and HUD are drawn over the made frame as over the real one, and a
//! present thread shows the made frame, then the real one half a real frame later.
//!
//! The renderer draws into frames of its own while this is on; the present thread
//! copies each to the swapchain, which it alone acquires and presents.
//!
//! With HDR output (the float frame with the HUD's layer) the world kept is light, as the
//! frame holds it before the tone curve; the made frame's light goes through the frame's
//! own passes, the tone curve, the HUD's layer and `Hdr::present`, as the real frame's
//! does (`Renderer::draw_generated`).

#[cfg(test)]
mod hdr_tests;
mod interpolation;
pub(in crate::gfx) mod motion;
mod optical_flow;

use glam::{DMat4, DVec3, Mat4};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Frames to draw into: a pair being drawn, a pair waiting and a pair being shown.
const FRAMES: usize = 6;

/// `HORIZON_FRAMEGEN_DEBUG=generated`: show only made frames (AMD's debug view), so a
/// screenshot or an offscreen frame is the made one; `motion`: the same, each made frame
/// showing what moved on its own in blue (its motion vectors in red and green).
pub(super) fn generated_only() -> bool {
    debug().is_some()
}

fn debug() -> Option<&'static str> {
    static DEBUG: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    DEBUG
        .get_or_init(|| {
            std::env::var("HORIZON_FRAMEGEN_DEBUG")
                .ok()
                .filter(|v| v == "generated" || v == "motion")
        })
        .as_deref()
}

pub struct FrameGen {
    pub on: bool,
    /// The present thread failed to show a frame (or died): until the renderer has
    /// acquired a frame itself, the normal path runs and handles the surface.
    pub paused: bool,
    /// The surface refused its last configuration (HDR's colour space, once the window is on
    /// a display without it) and kept its old swapchain, while wgpu describes its frames by
    /// the new size: the present thread's copy would overrun, a validation error that is
    /// fatal there. Frame generation stays off until the next attempt (`stop_to_configure`).
    pub refused: bool,
    /// Its frames or targets had no room (#13624): off until the surface is configured again
    /// (`stop_to_configure`).
    pub no_room: bool,
    gpu: Option<Gpu>,
    presenter: Option<Presenter>,
    /// When the last real frame was handed over, and the time between real frames.
    last: Option<Instant>,
    interval: Duration,
    /// The last frame's unjittered `view_proj` and camera.
    previous: Option<(DMat4, DVec3)>,
    /// The last frame's hand vertices and the bob and view they were drawn with.
    hand: Vec<crate::mesher::Vertex>,
    hand_view: Mat4,
    /// Offscreen, the frame the made frame is drawn into.
    offscreen_generated: Option<wgpu::Texture>,
    /// Motion vectors for what moves on its own, made on the first frame.
    motion: Option<motion::ObjectMotion>,
    /// Real frames and made ones handed to the screen since `shown_since`, and the share
    /// of real frames that had a made frame over the last half second (the F3 screen's),
    /// `None` while off.
    real: u32,
    made: u32,
    shown_since: Instant,
    pub made_share: Option<f32>,
}

/// What runs on the GPU for one screen size.
struct Gpu {
    size: [u32; 2],
    format: wgpu::TextureFormat,
    flow: optical_flow::OpticalFlow,
    interpolation: interpolation::Interpolation,
    /// The world at the screen's size, this frame's (`current`) and the last one's in turn,
    /// which the interpolation reads as the previous frame instead of a copy; and bindings
    /// that copy each or the interpolation's output (`Post::finish_with`).
    worlds: [wgpu::TextureView; 2],
    world_groups: [wgpu::BindGroup; 2],
    current: usize,
    output_group: wgpu::BindGroup,
    /// The next interpolation has no previous frame.
    reset: bool,
}

/// This frame's camera, for the interpolation.
pub struct Camera {
    /// The world's projection this frame (with TAA's jitter) and without the jitter.
    pub jittered: Mat4,
    pub view_proj: Mat4,
    pub depth: wgpu::TextureView,
    pub render_size: [u32; 2],
    pub jitter: [f32; 2],
    /// This frame's unjittered clip space to the previous frame's, `None` without one.
    pub reproject: Option<Mat4>,
    pub near: f32,
    pub far: f32,
    pub fov_y: f32,
}

impl FrameGen {
    pub fn new() -> Self {
        Self {
            on: false,
            paused: false,
            refused: false,
            no_room: false,
            gpu: None,
            presenter: None,
            last: None,
            interval: Duration::from_millis(16),
            previous: None,
            hand: Vec::new(),
            hand_view: Mat4::IDENTITY,
            offscreen_generated: None,
            motion: None,
            real: 0,
            made: 0,
            shown_since: Instant::now(),
            made_share: None,
        }
    }

    /// `stop`, before the surface is configured again: what it `refused` no longer counts.
    pub fn stop_to_configure(&mut self) {
        self.refused = false;
        self.no_room = false;
        self.stop();
    }

    /// There was no room for its frames or targets: stopped, nothing it made is kept, and it
    /// is off until the surface is configured again.
    pub(super) fn out_of_room(&mut self) {
        self.stop();
        self.drop_made();
    }

    /// `out_of_room` but for the present thread, which shows the frame being drawn: the next
    /// frame finds it `no_room` and stops it.
    pub(super) fn drop_made(&mut self) {
        self.forget();
        self.no_room = true;
    }

    /// Stopped for longer than a menu: turned off, or a shader pack's passes or a native
    /// pipeline draw the frame. What it made goes (~60 MB at 1280x720, and the targets at
    /// the render size), to be made again if it runs again.
    pub(super) fn release(&mut self) {
        self.stop();
        self.forget();
    }

    fn forget(&mut self) {
        self.gpu = None;
        self.offscreen_generated = None;
        self.motion = None;
    }

    /// Ends frame generation's frames and present thread: before the surface is
    /// reconfigured or the renderer acquires from it itself.
    pub fn stop(&mut self) {
        self.presenter = None;
        self.made_share = None;
        (self.real, self.made) = (0, 0);
        self.last = None;
        self.previous = None;
        self.hand.clear();
        if let Some(motion) = &mut self.motion {
            motion.reset();
        }
        if let Some(gpu) = &mut self.gpu {
            gpu.reset = true;
        }
    }

    /// The hand for the made frame, appended to `out`: each vertex halfway between where
    /// it was on screen last frame and where it is now (the hand swings and bobs on its
    /// own, so the world's interpolation can't move it), in this frame's space
    /// (`view`: this frame's bob and view). This frame's hand where the two differ in
    /// shape (another item, the first frame).
    pub fn halfway_hand(
        &mut self,
        hand: &[crate::mesher::Vertex],
        view: Mat4,
        out: &mut Vec<crate::mesher::Vertex>,
    ) {
        let same = self.hand.len() == hand.len()
            && self
                .hand
                .iter()
                .zip(hand)
                .all(|(a, b)| a.layer == b.layer && a.uv == b.uv);
        if same {
            let back = view.inverse();
            out.extend(self.hand.iter().zip(hand).map(|(before, now)| {
                let then = self.hand_view.transform_point3(before.pos.into());
                let mid = (then + view.transform_point3(now.pos.into())) * 0.5;
                crate::mesher::Vertex {
                    pos: back.transform_point3(mid).into(),
                    ..*now
                }
            }));
        } else {
            out.extend_from_slice(hand);
        }
        self.hand.clear();
        self.hand.extend_from_slice(hand);
        self.hand_view = view;
    }

    /// This frame's entity vertices (relative to `camera`) and the entity ids of their
    /// spans (`Frame::entity_motion`), for their own motion vectors; `atlas`: the
    /// entities' textures. Before `generate`, every frame.
    pub fn track_entities(
        &mut self,
        device: &wgpu::Device,
        atlas: &wgpu::TextureView,
        entities: &[crate::mesher::Vertex],
        spans: &[(u32, u64)],
        camera: DVec3,
    ) {
        self.motion
            .get_or_insert_with(|| motion::ObjectMotion::new(device, Some(atlas.clone()), false))
            .track(entities, spans, camera);
    }

    /// This frame's unjittered clip space to the last frame's, from their `view_proj`s
    /// (relative to `camera`); `None` on the first frame.
    pub fn camera_motion(&mut self, view_proj: Mat4, camera: DVec3) -> Option<Mat4> {
        let current = view_proj.as_dmat4();
        let previous = self.previous.replace((current, camera));
        previous.map(|(p, pc)| super::world_post::reprojection(p, pc, current, camera).as_mat4())
    }

    /// Frames to draw the real and the made frame into, from the present thread's
    /// (started for this `config`'s surface) or, offscreen, the offscreen target and
    /// one of its own. `None` once the present thread failed or died: it is stopped and
    /// frame generation `paused`.
    pub fn frames(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        surface: Option<&Arc<wgpu::Surface<'static>>>,
        offscreen: Option<&wgpu::Texture>,
        window: &Arc<winit::window::Window>,
        config: &wgpu::SurfaceConfiguration,
    ) -> Option<(wgpu::Texture, wgpu::Texture)> {
        let Some(surface) = surface else {
            let real = offscreen.cloned().unwrap_or_else(|| frame(device, config));
            if self
                .offscreen_generated
                .as_ref()
                .is_none_or(|t| t.size() != real.size())
            {
                self.offscreen_generated = Some(frame(device, config));
            }
            let generated = self.offscreen_generated.clone().expect("made above");
            return Some((real, generated));
        };
        if self.presenter.as_ref().is_some_and(|p| p.config != *config) {
            self.presenter = None;
        }
        let presenter = self.presenter.get_or_insert_with(|| {
            Presenter::start(device, queue, surface.clone(), window.clone(), config)
        });
        // A closed channel: the thread died.
        let pair = if presenter.failed() {
            None
        } else {
            presenter.free.recv().ok().zip(presenter.free.recv().ok())
        };
        if pair.is_none() {
            self.stop();
            self.paused = true;
        }
        pair
    }

    /// The world's target at the screen's size this frame, where `Post::finish` draws, in
    /// the frame's `format`.
    pub fn world(
        &mut self,
        device: &wgpu::Device,
        post: &super::world_post::Post,
        config: &wgpu::SurfaceConfiguration,
        format: wgpu::TextureFormat,
    ) -> wgpu::TextureView {
        let size = [config.width, config.height];
        if self
            .gpu
            .as_ref()
            .is_none_or(|g| g.size != size || g.format != format)
        {
            let world = || {
                device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("Frame generation world"),
                        size: wgpu::Extent3d {
                            width: size[0],
                            height: size[1],
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    })
                    .create_view(&Default::default())
            };
            let worlds = [world(), world()];
            let interpolation = interpolation::Interpolation::new(device, size);
            self.gpu = Some(Gpu {
                size,
                format,
                flow: optical_flow::OpticalFlow::new(device, size),
                world_groups: worlds.each_ref().map(|w| post.bind(device, w)),
                output_group: post.bind(device, interpolation.output()),
                interpolation,
                worlds,
                current: 0,
                reset: true,
            });
        }
        let gpu = self.gpu.as_ref().expect("made above");
        gpu.worlds[gpu.current].clone()
    }

    /// Copy this frame's world onto `screen` for the real frame, or the made frame's
    /// (`made`, after `generate`); timed as "FG copy".
    pub fn show_world(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        post: &super::world_post::Post,
        screen: &wgpu::TextureView,
        made: bool,
        timing: Option<&mut super::pack_timing::PassTiming>,
    ) {
        let gpu = self.gpu.as_ref().expect("world() ran this frame");
        let group = if made {
            &gpu.output_group
        } else {
            &gpu.world_groups[gpu.current]
        };
        post.finish_as(encoder, screen, group, timing.map(|t| (t, "FG copy")));
    }

    /// Draw the made frame's world onto `generated`. `peak`: on the float frame, the
    /// display's peak in paper whites (`OpticalFlow::dispatch`). Returns false when there is
    /// no made frame (the first after a reset): `generated` then holds this frame's world.
    /// `None` where there was no room for its targets at the render size (#13624): nothing is
    /// drawn, and `no_room` is set.
    /// `timing`: its passes are timed as "FG motion", "FG optical flow", "FG interpolation"
    /// and "FG copy".
    #[allow(clippy::too_many_arguments)]
    pub fn generate(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        post: &super::world_post::Post,
        generated: &wgpu::TextureView,
        camera: &Camera,
        peak: Option<f32>,
        mut timing: Option<&mut super::pack_timing::PassTiming>,
    ) -> Option<bool> {
        let gpu = self.gpu.as_mut().expect("world() ran this frame");
        let reset = gpu.reset || camera.reproject.is_none();
        let reproject = camera.reproject.unwrap_or(Mat4::IDENTITY);
        let motion = self
            .motion
            .as_mut()
            .expect("track_entities() ran this frame");
        // Made when the render size changes, apart from the frame's own (the frame's are made
        // before it is drawn, `frame_targets::made`): what found no room is dropped, never kept.
        let missing = super::frame_targets::made(
            device,
            super::frame_targets::Kind::FrameGeneration,
            || {
                (
                    motion.missing(device, camera.render_size),
                    (gpu.interpolation).missing(device, camera.render_size),
                )
            },
        );
        let Some((motion_missing, interpolation_missing)) = missing else {
            self.no_room = true;
            return None;
        };
        motion.keep(motion_missing);
        gpu.interpolation.keep(interpolation_missing);
        motion.prepare(
            device,
            queue,
            camera.render_size,
            camera.jittered,
            camera.view_proj,
            reproject * camera.view_proj,
        );
        let object_motion = motion.draw(device, encoder, &camera.depth, timing.as_deref_mut());
        let (world, previous) = (&gpu.worlds[gpu.current], &gpu.worlds[1 - gpu.current]);
        let world_group = &gpu.world_groups[gpu.current];
        gpu.flow.dispatch(
            device,
            queue,
            encoder,
            world,
            peak,
            reset,
            timing.as_deref_mut(),
        );
        gpu.interpolation.dispatch(
            device,
            queue,
            encoder,
            &interpolation::Inputs {
                color: world,
                previous,
                depth: &camera.depth,
                render_size: camera.render_size,
                jitter: camera.jitter,
                reproject,
                object_motion: &object_motion,
                near: camera.near,
                far: camera.far,
                fov_y: camera.fov_y,
                reset,
                flow_vectors: gpu.flow.vectors(),
                scene_change: gpu.flow.scene_change(),
            },
            timing.as_deref_mut(),
        );
        let timing = timing.map(|t| (t, "FG copy"));
        if debug() == Some("motion") {
            post.finish_as(encoder, generated, &post.bind(device, &object_motion), timing);
        } else if reset {
            post.finish_as(encoder, generated, world_group, timing);
        } else {
            post.finish_as(encoder, generated, &gpu.output_group, timing);
        }
        gpu.reset = false;
        Some(!reset || debug() == Some("motion"))
    }

    /// The frame is handed over (`present`): its world becomes the previous one, and the next
    /// frame draws into the other.
    fn next_world(&mut self) {
        if let Some(gpu) = &mut self.gpu {
            gpu.current = 1 - gpu.current;
        }
    }

    /// The present thread presented a frame.
    pub fn shown(&self) -> bool {
        self.presenter
            .as_ref()
            .is_some_and(|p| p.shown.load(Ordering::Relaxed))
    }

    /// Hand this frame's pair to the present thread, after the frame's submission: the
    /// made frame (when `made`) goes first.
    pub fn present(&mut self, real: wgpu::Texture, generated: wgpu::Texture, made: bool) {
        self.next_world();
        let now = Instant::now();
        if let Some(last) = self.last {
            // A real frame's time, smoothed: the made frame shows for half of it.
            let dt = (now - last).min(Duration::from_millis(250));
            self.interval = self.interval.mul_f32(0.9) + dt.mul_f32(0.1);
        }
        self.last = Some(now);
        self.real += 1;
        self.made += u32::from(made && !generated_only());
        if now - self.shown_since >= Duration::from_millis(500) {
            self.made_share = Some(self.made as f32 / self.real as f32);
            (self.real, self.made, self.shown_since) = (0, 0, now);
        }
        let Some(presenter) = self.presenter.as_ref() else {
            return;
        };
        let Some(send) = presenter.send.as_ref() else {
            return;
        };
        // This frame is submitted: what the present thread submits from here on goes behind it.
        let index = presenter.handed.fetch_add(1, Ordering::Relaxed) + 1;
        let (first, second, spare) = if generated_only() {
            (None, generated, Some(real))
        } else if made {
            (Some(generated), real, None)
        } else {
            (None, real, Some(generated))
        };
        let _ = send.send(Pair {
            first,
            second,
            spare,
            interval: self.interval,
            index,
        });
    }
}

impl super::Renderer {
    /// Frame generation's part of a frame once the world is drawn (`scaled`): the world at the
    /// screen's size becomes the real frame's on `view_target` (`target`'s), and the made
    /// frame is drawn onto `generated`, the hand and HUD over it (`overlay`) as over the real
    /// one. Returns whether there is a made frame. Where its targets at the render size found
    /// no room, there is none, and nothing it made is kept once the frame is drawn
    /// (`FrameGen::drop_made`): this frame's real one is still shown.
    ///
    /// With HDR output the made frame's world is light, as the real one's: it takes the frame
    /// first and goes through the same passes, the tone curve, the HUD's layer and the last
    /// pass into `generated`, so the two match in brightness, tone curve and HUD; then this
    /// frame's world takes the frame. Under `HORIZON_FRAMEGEN_DEBUG` it is the made frame's
    /// world again, so screenshots, drawn from HDR's targets, show the made frame too.
    pub(super) fn draw_generated(
        &mut self,
        parts: &mut Vec<wgpu::CommandBuffer>,
        encoder: &mut wgpu::CommandEncoder,
        frame: &super::Frame,
        camera: &Camera,
        overlay: &super::Overlay,
        (view_target, target, generated): (&wgpu::TextureView, &wgpu::Texture, &wgpu::Texture),
    ) -> bool {
        let format = self.output.frame.format;
        let world = self
            .frame_gen
            .world(&self.device, &self.world_post, &self.config, format);
        let timing = self.own_timing.as_mut();
        self.world_post
            .finish(&mut self.uploads, encoder, &world, timing);
        let peak = self
            .hdr
            .as_ref()
            .map(|h| (h.peak / h.paper_white.max(1.0)).max(1.0));
        let generated_view = generated.create_view(&wgpu::TextureViewDescriptor {
            format: Some(generated.format().remove_srgb_suffix()),
            ..Default::default()
        });
        let made_onto = match peak {
            Some(_) => (view_target, target),
            None => {
                self.frame_gen.show_world(
                    encoder,
                    &self.world_post,
                    view_target,
                    false,
                    self.own_timing.as_mut(),
                );
                (&generated_view, generated)
            }
        };
        let (device, queue) = (&self.device, &self.queue);
        let outcome = self.frame_gen.generate(
            device,
            queue,
            encoder,
            &self.world_post,
            made_onto.0,
            camera,
            peak,
            self.own_timing.as_mut(),
        );
        let made = outcome == Some(true);
        // With HDR output, a reset's world too under the debug view, which shows `generated`.
        if made || peak.is_some() && generated_only() {
            self.draw_overlay(parts, encoder, frame, made_onto.0, made_onto.1, overlay);
            if let Some(hdr) = &self.hdr {
                hdr.present_staged(&mut self.uploads, encoder, generated, None);
            }
        }
        if peak.is_some() {
            let debug = made && generated_only();
            self.frame_gen.show_world(
                encoder,
                &self.world_post,
                view_target,
                debug,
                self.own_timing.as_mut(),
            );
        }
        if outcome.is_none() {
            self.frame_gen.drop_made();
        }
        made
    }

    /// Hands this frame's pair to the present thread (`FrameGen::present`); once it has
    /// presented, HDR output has shown a frame (`hdr_start`).
    pub(super) fn present_generated(
        &mut self,
        real: wgpu::Texture,
        generated: wgpu::Texture,
        made: bool,
    ) {
        self.frame_gen.present(real, generated, made);
        if self.frame_gen.shown() {
            self.drop_hdr_marker();
        }
    }
}

/// A frame to draw into, like the swapchain's.
fn frame(device: &wgpu::Device, config: &wgpu::SurfaceConfiguration) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Frame generation frame"),
        size: wgpu::Extent3d {
            width: config.width,
            height: config.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: config.format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST,
        view_formats: &config.view_formats,
    })
}

/// One real frame's frames for the present thread: `first` (the made frame) now,
/// `second` (the real one) half an `interval` later; `spare` goes straight back. `index`:
/// the pair's number, counted as `Presenter::handed` counts.
struct Pair {
    first: Option<wgpu::Texture>,
    second: wgpu::Texture,
    spare: Option<wgpu::Texture>,
    interval: Duration,
    index: u64,
}

/// `HORIZON_FRAMEGEN_PACING` (env.txt on the Switch), for a console A/B of how the real frame
/// follows the made one. Either value also logs what the present thread saw every 5 s
/// (`PacingLog`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pacing {
    /// `sleep`, and unset (without the log): the real frame is presented half a real frame
    /// after the made one.
    Sleep,
    /// `fifo`: right after it. With Fifo the display shows each for a refresh at least, and
    /// the copy of the real frame isn't queued behind the next frame's work, which the GPU
    /// runs in order (deko3d's single queue) while the thread sleeps.
    Fifo,
}

impl Pacing {
    /// The pacing, and whether the present thread logs what it saw.
    fn from_env() -> (Self, bool) {
        Self::parse(std::env::var("HORIZON_FRAMEGEN_PACING").ok().as_deref())
    }

    fn parse(value: Option<&str>) -> (Self, bool) {
        match value {
            Some("fifo") => (Pacing::Fifo, true),
            Some("sleep") => (Pacing::Sleep, true),
            Some(other) => {
                log::warn!("Horizon: HORIZON_FRAMEGEN_PACING={other}: fifo or sleep");
                (Pacing::Sleep, false)
            }
            None => (Pacing::Sleep, false),
        }
    }
}

/// What the present thread saw since the last log, under `HORIZON_FRAMEGEN_PACING`.
#[derive(Default)]
struct PacingLog {
    since: Option<Instant>,
    pairs: u32,
    made: u32,
    /// Real frames copied after the renderer had handed over the next pair: their copy and
    /// present are queued behind that frame's work.
    behind: u32,
    /// Milliseconds the acquires of made and of real frames waited, and from the made
    /// frame's present to the real one's.
    acquire_made: Vec<f32>,
    acquire_real: Vec<f32>,
    made_to_real: Vec<f32>,
}

impl PacingLog {
    fn log_if_due(&mut self, pacing: Pacing) {
        let now = Instant::now();
        let since = *self.since.get_or_insert(now);
        if now - since < Duration::from_secs(5) || self.pairs == 0 {
            return;
        }
        let median = |v: &mut Vec<f32>| {
            v.sort_by(f32::total_cmp);
            v.get(v.len() / 2).copied().unwrap_or(0.0)
        };
        let max = |v: &[f32]| v.iter().copied().fold(0.0, f32::max);
        log::info!(
            "Horizon: frame generation pacing ({pacing:?}) over {:.1} s: {} real, {} made; real \
             frames queued behind the next frame: {:.0}%; acquire wait p50/max made {:.1}/{:.1} \
             ms, real {:.1}/{:.1} ms; made to real present p50 {:.1} ms",
            (now - since).as_secs_f32(),
            self.pairs,
            self.made,
            100.0 * self.behind as f32 / self.pairs as f32,
            median(&mut self.acquire_made),
            max(&self.acquire_made),
            median(&mut self.acquire_real),
            max(&self.acquire_real),
            median(&mut self.made_to_real),
        );
        *self = Self {
            since: Some(now),
            ..Self::default()
        };
    }
}

/// Whether the present thread may call `Window::pre_present_notify`.
///
/// On macOS winit implements that call as `dispatch_sync` onto the main queue,
/// and the callback it runs there is empty. This thread is not the main thread.
/// The main thread is blocked in the pair channel until `show` returns, so the
/// sync never runs and the window stops (spinning cursor). Wayland is the
/// platform that uses the notify.
fn notify_before_present(vsync: bool) -> bool {
    vsync && cfg!(not(target_os = "macos"))
}

/// The thread that copies frames to the swapchain and presents them on time.
struct Presenter {
    config: wgpu::SurfaceConfiguration,
    send: Option<mpsc::SyncSender<Pair>>,
    free: mpsc::Receiver<wgpu::Texture>,
    /// The surface gave something other than a frame: the renderer takes it back.
    failed: Arc<AtomicBool>,
    /// A frame was presented.
    shown: Arc<AtomicBool>,
    /// Pairs handed over, each after its frame was submitted.
    handed: Arc<AtomicU64>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Presenter {
    fn start(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        surface: Arc<wgpu::Surface<'static>>,
        window: Arc<winit::window::Window>,
        config: &wgpu::SurfaceConfiguration,
    ) -> Self {
        // One pair waiting at most: the renderer then waits as for a swapchain image.
        let (send, receive) = mpsc::sync_channel::<Pair>(1);
        let (give, free) = mpsc::channel();
        for _ in 0..FRAMES {
            let _ = give.send(frame(device, config));
        }
        let (device, queue) = (device.clone(), queue.clone());
        let vsync = config.present_mode == wgpu::PresentMode::Fifo;
        let failed = Arc::new(AtomicBool::new(false));
        let failed_here = failed.clone();
        let shown = Arc::new(AtomicBool::new(false));
        let shown_here = shown.clone();
        let handed = Arc::new(AtomicU64::new(0));
        let handed_here = handed.clone();
        let (pacing, logged) = Pacing::from_env();
        let thread = thread::Builder::new()
            .name("Frame generation present".into())
            .spawn(move || {
                // How long the acquire waited, and the pairs handed over when its copy was
                // submitted (the frames it is queued behind).
                let show = |texture: &wgpu::Texture| {
                    if failed_here.load(Ordering::Relaxed) {
                        return (Duration::ZERO, 0);
                    }
                    // Anything but a frame (outdated, lost, occluded...): the renderer
                    // stops this thread and acquires itself, handling it as it does
                    // without frame generation. A suboptimal frame still shows.
                    // This runs off the main thread. On macOS the Metal acquire must
                    // not call into AppKit here, and `nextDrawable` must be able to
                    // time out: the main thread waits on this thread for targets.
                    let acquiring = Instant::now();
                    let target = match surface.get_current_texture() {
                        wgpu::CurrentSurfaceTexture::Success(t) => t,
                        wgpu::CurrentSurfaceTexture::Suboptimal(t) => {
                            failed_here.store(true, Ordering::Relaxed);
                            t
                        }
                        _ => {
                            failed_here.store(true, Ordering::Relaxed);
                            return (acquiring.elapsed(), 0);
                        }
                    };
                    let waited = acquiring.elapsed();
                    let mut encoder = device.create_command_encoder(&Default::default());
                    encoder.copy_texture_to_texture(
                        texture.as_image_copy(),
                        target.texture.as_image_copy(),
                        target.texture.size(),
                    );
                    let handed = handed_here.load(Ordering::Relaxed);
                    queue.submit([encoder.finish()]);
                    if notify_before_present(vsync) {
                        window.pre_present_notify();
                    }
                    queue.present(target);
                    shown_here.store(true, Ordering::Relaxed);
                    (waited, handed)
                };
                let mut seen = PacingLog::default();
                let ms = |d: Duration| d.as_secs_f32() * 1000.0;
                while let Ok(pair) = receive.recv() {
                    let mut made_shown = None;
                    if let Some(first) = pair.first {
                        let shown = Instant::now();
                        let (waited, _) = show(&first);
                        let _ = give.send(first);
                        made_shown = Some(Instant::now());
                        if logged {
                            seen.made += 1;
                            seen.acquire_made.push(ms(waited));
                        }
                        // ponytail: sleep pacing; a spin for the last half millisecond
                        // if it shows uneven on some systems.
                        let due = shown + pair.interval / 2;
                        if pacing == Pacing::Sleep
                            && let Some(wait) = due.checked_duration_since(Instant::now())
                        {
                            thread::sleep(wait);
                        }
                    }
                    let (waited, handed) = show(&pair.second);
                    let behind = handed > pair.index;
                    let _ = give.send(pair.second);
                    if let Some(spare) = pair.spare {
                        let _ = give.send(spare);
                    }
                    if logged {
                        seen.pairs += 1;
                        seen.behind += u32::from(behind);
                        seen.acquire_real.push(ms(waited));
                        if let Some(at) = made_shown {
                            seen.made_to_real.push(ms(at.elapsed()));
                        }
                        seen.log_if_due(pacing);
                    }
                }
            })
            .expect("spawn the frame generation present thread");
        Self {
            config: config.clone(),
            send: Some(send),
            free,
            failed,
            shown,
            handed,
            thread: Some(thread),
        }
    }

    /// The surface failed it or the thread died (a panic).
    fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed) || self.thread.as_ref().is_none_or(|t| t.is_finished())
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        self.send = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesher::Vertex;
    use glam::Vec3;

    fn vertex(pos: Vec3) -> Vertex {
        Vertex {
            pos: pos.into(),
            ..bytemuck::Zeroable::zeroed()
        }
    }

    /// `HORIZON_FRAMEGEN_PACING`: unset keeps the sleep without a log; either value logs.
    #[test]
    fn pacing_reads_fifo_or_sleep() {
        assert_eq!(Pacing::parse(None), (Pacing::Sleep, false));
        assert_eq!(Pacing::parse(Some("sleep")), (Pacing::Sleep, true));
        assert_eq!(Pacing::parse(Some("fifo")), (Pacing::Fifo, true));
        assert_eq!(Pacing::parse(Some("vsync")), (Pacing::Sleep, false));
    }

    /// The pacing log starts over once it has logged, and not before 5 s.
    #[test]
    fn the_pacing_log_starts_over_after_logging() {
        let mut seen = PacingLog {
            pairs: 3,
            made: 3,
            behind: 1,
            acquire_made: vec![1.0, 3.0, 2.0],
            ..PacingLog::default()
        };
        seen.log_if_due(Pacing::Fifo);
        assert_eq!(seen.pairs, 3);
        seen.since = Some(Instant::now() - Duration::from_secs(6));
        seen.log_if_due(Pacing::Fifo);
        assert_eq!((seen.pairs, seen.made, seen.behind), (0, 0, 0));
        assert!(seen.acquire_made.is_empty() && seen.since.is_some());
    }

    /// macOS must not hop to the main queue from the present thread. That hop is
    /// what froze the window with upscaling and frame generation on.
    #[test]
    fn the_present_thread_does_not_wait_on_the_main_queue() {
        assert!(!notify_before_present(false));
        assert_eq!(notify_before_present(true), cfg!(not(target_os = "macos")));
    }

    /// A swing lands halfway; a hand still on screen while the camera turns stays still;
    /// another item shows as it is.
    #[test]
    fn the_made_frame_s_hand_is_halfway_on_screen() {
        let mut fg = FrameGen::new();
        let mut out = Vec::new();
        fg.halfway_hand(
            &[vertex(Vec3::new(0.0, 0.0, -1.0))],
            Mat4::IDENTITY,
            &mut out,
        );
        fg.halfway_hand(
            &[vertex(Vec3::new(0.4, 0.0, -1.0))],
            Mat4::IDENTITY,
            &mut out,
        );
        assert!((Vec3::from(out[1].pos) - Vec3::new(0.2, 0.0, -1.0)).length() < 1e-6);
        // The camera turned: the vertex turned with it, the same on screen.
        let turned = Mat4::from_rotation_y(0.3);
        let on_screen = Vec3::new(0.4, 0.0, -1.0);
        let pos = turned.inverse().transform_point3(on_screen);
        fg.halfway_hand(&[vertex(pos)], turned, &mut out);
        assert!((Vec3::from(out[2].pos) - pos).length() < 1e-6);
        let mut other = vertex(Vec3::ZERO);
        other.uv = [0.5, 0.5];
        fg.halfway_hand(&[other], turned, &mut out);
        assert_eq!(out[3].pos, [0.0; 3]);
    }
}
