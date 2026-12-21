//! GPU frame time from timestamp queries, read back a few frames late so the
//! CPU never waits for it. Frames whose readback slot is still busy go untimed.
//!
//! Where the GPU can only time pass boundaries (Apple GPUs on Metal), a
//! one-thread compute pass stamps the frame's start, and a render pass over
//! the frame's target that shades one pixel with every write masked stamps
//! its end (Metal leaves the timestamps of a pass that does nothing at zero).
//! A pass that loads the target runs after every pass that draws into it; a
//! compute pass, which depends on nothing, ran alongside them. Metal also
//! resolves timestamps without waiting for the passes that write them, so
//! they are resolved in a later frame, once the GPU has finished this one.
//! Resolved in the frame itself, the end was mostly the one an earlier frame
//! left in the query, and frames read about 0.01 ms.
use horizon_mod_runtime::frame_bench::gpu::{GpuKey, GpuStatus, RunId};
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

/// Frames in flight at once; on Metal a slot is busy for about five frames.
const SLOTS: usize = 8;
/// Each slot's timestamps have their own queries and resolve range.
const RESOLVE_STRIDE: u64 = wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT;
/// The frame's target and its format.
pub type Target<'a> = (&'a wgpu::TextureView, wgpu::TextureFormat);
const FREE: u8 = 0;
/// Its frame is submitted; with markers, until the GPU has finished it.
const RUNNING: u8 = 1;
/// Its frame is finished: its timestamps can be resolved.
const DONE: u8 = 2;
/// Resolved and on its way back.
const PENDING: u8 = 3;
const MAPPED: u8 = 4;
/// Readback failed; stop timing rather than reuse an invalid buffer.
const FAILED: u8 = 5;

type Reply = Result<u64, GpuStatus>;

/// GPU work known to be outside the timestamp pair. Keep the route as well
/// as the classification: a changing route has no single coverage in v1.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Route {
    pub before: bool,
    pub section_copies: bool,
    pub hdr: bool,
    pub screenshot: bool,
    pub uncertain: bool,
}

#[derive(Default)]
pub(super) struct FrameGpu {
    /// The next render call, independent of the previous deferred submission.
    key: Option<GpuKey>,
    /// No slot for this encoder. It might still be abandoned before submit.
    skipped: Option<(GpuKey, GpuStatus)>,
    run: Option<RunId>,
    route: Option<Route>,
    observed: Option<Route>,
    // At most eight old slots, the deferred submission and this render call
    // can finish before the caller drains. Never grow a queue in the window.
    replies: [Option<(GpuKey, Reply)>; SLOTS + 2],
    len: usize,
}

/// Only errors scoped to finish/submit invalidate the timestamp commands.
/// Always start the other readbacks, retaining either error for screenshot retry.
pub(super) fn finish_inline<E>(
    submission_error: Option<E>,
    readbacks: impl FnOnce(bool) -> Option<E>,
) -> Option<E> {
    let later_error = readbacks(submission_error.is_some());
    submission_error.or(later_error)
}

impl FrameGpu {
    fn set_key(&mut self, key: Option<GpuKey>) {
        if let Some(old) = self.key.take() {
            self.reply(old, Err(GpuStatus::Cancelled));
        }
        if let Some(key) = key
            && self.run != Some(key.run_id)
        {
            self.run = Some(key.run_id);
            self.observed = None;
        }
        self.key = key;
    }

    pub(super) fn unsupported(&mut self) {
        self.skip(GpuStatus::Unsupported);
    }

    pub(super) fn native_draw<T>(&mut self, target: &mut T, draw: impl FnOnce(&mut T)) {
        // Each native callback can issue commands through the queue it receives.
        self.unverified_work();
        draw(target);
    }

    fn unverified_work(&mut self) {
        if let Some(route) = &mut self.route {
            route.uncertain = true;
        }
    }

    fn skip(&mut self, reason: GpuStatus) {
        self.skipped = self.key.take().map(|key| (key, reason));
    }

    fn finish_skipped(&mut self, submitted: bool) {
        if let Some((key, reason)) = self.skipped.take() {
            self.reply(
                key,
                Err(if submitted {
                    reason
                } else {
                    GpuStatus::Cancelled
                }),
            );
        }
    }

    fn submitted(&mut self, key: GpuKey) {
        if self.run != Some(key.run_id) {
            return;
        }
        let mut route = self.route.take().unwrap_or(Route {
            uncertain: true,
            ..Route::default()
        });
        route.uncertain |= self.observed.is_some_and(|previous| previous != route);
        self.observed = Some(route);
    }

    fn coverage(&self) -> &'static str {
        match self.observed {
            Some(route) if !route.uncertain => {
                if route == Route::default() {
                    "complete"
                } else {
                    "partial"
                }
            }
            _ => "unknown",
        }
    }

    fn reply(&mut self, key: GpuKey, reply: Reply) {
        self.replies[self.len] = Some((key, reply));
        self.len += 1;
    }

    fn drain(&mut self, mut accept: impl FnMut(GpuKey, Reply)) {
        for entry in &mut self.replies[..self.len] {
            let (key, reply) = entry.take().expect("queued GPU result");
            accept(key, reply);
        }
        self.len = 0;
    }
}

impl super::Renderer {
    /// Arm one render call. Clearing an unconsumed key cancels it, without
    /// touching slots submitted or handed off by earlier calls.
    pub fn set_frame_key(&mut self, key: Option<GpuKey>) {
        self.frame_gpu.set_key(key);
    }

    /// Drain after every render, including refusals and frames outside the window.
    pub fn drain_frame_gpu(&mut self, accept: impl FnMut(GpuKey, Result<u64, GpuStatus>)) {
        self.frame_gpu.drain(accept);
    }

    pub fn frame_gpu_supported(&self) -> bool {
        self.gpu_timer.is_some()
    }

    pub fn frame_gpu_coverage(&self) -> &'static str {
        self.frame_gpu.coverage()
    }

    /// Extra renderer storage per capture, including all eight slot keys.
    pub const fn frame_gpu_bytes() -> usize {
        size_of::<FrameGpu>() + SLOTS * (size_of::<Option<GpuKey>>() + size_of::<usize>())
    }

    pub(super) fn abandon_frame_gpu(&mut self) {
        if let Some(timer) = &mut self.gpu_timer {
            timer.ring.abandon(&mut self.frame_gpu);
        } else {
            self.frame_gpu.finish_skipped(false);
        }
    }

    pub(super) fn submitted_frame_gpu(&mut self, lost: bool) {
        if lost {
            self.abandon_frame_gpu();
        } else if let Some(timer) = &mut self.gpu_timer {
            timer.submitted(&self.queue, &mut self.frame_gpu);
        } else {
            self.frame_gpu.finish_skipped(true);
        }
        if let Some(timer) = &mut self.gpu_timer {
            timer.collect(&self.device, &mut self.gpu_times, &mut self.frame_gpu);
        }
    }
}

struct Slot<B> {
    buffer: B,
    state: Arc<AtomicU8>,
    /// The terrain comparison and the benchmark are independent consumers.
    tag: u32,
    key: Option<GpuKey>,
}

/// Only buffer access and callback installation need a GPU. All decisions
/// about slot ownership, submission and readback use the same ring in tests.
struct SlotRing<B> {
    slots: Vec<Slot<B>>,
    current: Option<usize>,
    next: usize,
    /// Copies encoded this frame, including older Metal slots.
    resolved: Vec<usize>,
}

impl<B> SlotRing<B> {
    fn new(buffers: impl Iterator<Item = B>) -> Self {
        let slots = buffers
            .map(|buffer| Slot {
                buffer,
                state: Arc::new(AtomicU8::new(FREE)),
                tag: 0,
                key: None,
            })
            .collect();
        Self {
            slots,
            current: None,
            next: 0,
            resolved: Vec::with_capacity(SLOTS),
        }
    }

    fn begin(
        &mut self,
        markers: bool,
        tag: u32,
        frame: &mut FrameGpu,
        route: Route,
    ) -> Option<usize> {
        debug_assert!(self.current.is_none() && self.resolved.is_empty());
        if self
            .slots
            .iter()
            .any(|slot| slot.state.load(Ordering::Acquire) == FAILED)
        {
            frame.skip(GpuStatus::ReadError);
            return None;
        }
        if markers {
            for i in 0..SLOTS {
                if self.slots[i].state.load(Ordering::Acquire) == DONE {
                    self.resolve(i);
                }
            }
        }
        let slot = &mut self.slots[self.next];
        if slot.state.load(Ordering::Acquire) != FREE {
            frame.skip(GpuStatus::Busy);
            return None;
        }
        self.current = Some(self.next);
        slot.tag = tag;
        slot.key = frame.key.take();
        frame.route = slot.key.map(|_| route);
        self.current
    }

    fn resolve(&mut self, index: usize) {
        self.slots[index].state.store(RUNNING, Ordering::Release);
        self.resolved.push(index);
    }

    fn abandon(&mut self, frame: &mut FrameGpu) {
        // A dropped encoder did not submit any resolves. Older Metal frames
        // were already complete, so retry those resolves on the next frame.
        for index in self.resolved.drain(..) {
            self.slots[index].state.store(DONE, Ordering::Release);
        }
        if let Some(index) = self.current.take() {
            let slot = &mut self.slots[index];
            slot.state.store(FREE, Ordering::Release);
            if let Some(key) = slot.key.take() {
                frame.reply(key, Err(GpuStatus::Cancelled));
            }
        }
        frame.finish_skipped(false);
        frame.route = None;
    }

    fn submitted(
        &mut self,
        markers: bool,
        frame: &mut FrameGpu,
        mut map: impl FnMut(&B, Arc<AtomicU8>),
    ) -> Option<Arc<AtomicU8>> {
        for index in self.resolved.drain(..) {
            let slot = &self.slots[index];
            slot.state.store(PENDING, Ordering::Release);
            map(&slot.buffer, slot.state.clone());
        }
        frame.finish_skipped(true);
        let index = self.current.take()?;
        let slot = &self.slots[index];
        if let Some(key) = slot.key {
            frame.submitted(key);
        }
        self.next = (index + 1) % SLOTS;
        markers.then(|| {
            slot.state.store(RUNNING, Ordering::Release);
            slot.state.clone()
        })
    }

    fn collect(
        &mut self,
        frame: &mut FrameGpu,
        period_ns: f32,
        mut read: impl FnMut(&B) -> Option<[u64; 2]>,
        mut sample: impl FnMut(u32, f32),
    ) {
        for i in 0..SLOTS {
            let slot = &mut self.slots[(self.next + i) % SLOTS];
            let stamps = match slot.state.load(Ordering::Acquire) {
                MAPPED => {
                    let stamps = read(&slot.buffer);
                    slot.state.store(
                        if stamps.is_some() { FREE } else { FAILED },
                        Ordering::Release,
                    );
                    stamps
                }
                FAILED => None,
                _ => continue,
            };
            let ticks = stamps
                .ok_or(GpuStatus::ReadError)
                .and_then(|[start, end]| end.checked_sub(start).ok_or(GpuStatus::InvalidTicks));
            // Keep the existing millisecond stream and terrain tags unchanged.
            if let Ok(ticks) = ticks {
                sample(slot.tag, (ticks as f64 * f64::from(period_ns) / 1e6) as f32);
            }
            if let Some(key) = slot.key.take() {
                frame.reply(key, ticks.and_then(|t| duration_us(t, period_ns)));
            }
        }
    }
}

fn duration_us(ticks: u64, period_ns: f32) -> Reply {
    let us = ticks as f64 * f64::from(period_ns) / 1e3;
    // u64::MAX rounds up to the exclusive upper bound in f64.
    if !period_ns.is_finite() || period_ns <= 0.0 || us >= u64::MAX as f64 {
        return Err(GpuStatus::InvalidTicks);
    }
    Ok(us as u64)
}

pub struct GpuTimer {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    ring: SlotRing<wgpu::Buffer>,
    period_ns: f32,
    /// Timestamps between commands, or else these passes' boundaries.
    markers: Option<Markers>,
    /// Set by the caller before `begin`: the frame's tag, given back with its time in
    /// `tagged` (HORIZON_TERRAIN_AB's variants); `tagged` stays empty unless `tagging`.
    pub tag: u32,
    pub tagging: bool,
    pub tagged: Vec<(u32, f32)>,
}

/// The marker passes: the start's compute pipeline, and the end's shader and
/// pipeline, for the target format it was made for.
struct Markers {
    module: wgpu::ShaderModule,
    start: wgpu::ComputePipeline,
    end: Option<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
}

/// The start's one thread; the end's triangle over the whole target (the
/// pass's scissor keeps one pixel), shading nothing it writes.
pub(super) const MARKER: &str =
    "@vertex fn cover(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}
@fragment fn nothing() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }
@compute @workgroup_size(1) fn mark() {}";

impl GpuTimer {
    /// The features timing uses that the adapter has (none: no timing).
    pub fn features(adapter: &wgpu::Adapter) -> wgpu::Features {
        adapter.features()
            & (wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS)
    }
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("Frame timestamps"),
            ty: wgpu::QueryType::Timestamp,
            count: 2 * SLOTS as u32,
        });
        let resolve = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Frame timestamp resolve"),
            size: RESOLVE_STRIDE * SLOTS as u64,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let ring = SlotRing::new((0..SLOTS).map(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Frame timestamp readback"),
                size: 16,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        }));
        Some(Self {
            queries,
            resolve,
            ring,
            period_ns: queue.get_timestamp_period(),
            markers: (!device
                .features()
                .contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS))
            .then(|| {
                let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("Frame timestamp"),
                    source: wgpu::ShaderSource::Wgsl(MARKER.into()),
                });
                Markers {
                    start: device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                        label: Some("Frame timestamp"),
                        layout: None,
                        module: &module,
                        entry_point: Some("mark"),
                        compilation_options: Default::default(),
                        cache: None,
                    }),
                    module,
                    end: None,
                }
            }),
            tag: 0,
            tagging: false,
            tagged: Vec::new(),
        })
    }
    pub(super) fn begin(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        frame: &mut FrameGpu,
        route: Route,
    ) {
        let current = self
            .ring
            .begin(self.markers.is_some(), self.tag, frame, route);
        for &slot in &self.ring.resolved {
            self.encode_resolve(encoder, slot);
        }
        let Some(slot) = current else { return };
        let index = 2 * slot as u32;
        let Some(markers) = &self.markers else {
            encoder.write_timestamp(&self.queries, index);
            return;
        };
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("Frame timestamp"),
            timestamp_writes: Some(wgpu::ComputePassTimestampWrites {
                query_set: &self.queries,
                beginning_of_pass_write_index: Some(index),
                end_of_pass_write_index: None,
            }),
        });
        pass.set_pipeline(&markers.start);
        pass.dispatch_workgroups(1, 1, 1);
    }
    /// After the frame's last pass into `target` (the frame's own, of `format`).
    pub fn end(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        (target, format): Target,
    ) {
        let Some(slot) = self.ring.current else {
            return;
        };
        let index = 2 * slot as u32 + 1;
        let Some(markers) = &mut self.markers else {
            encoder.write_timestamp(&self.queries, index);
            self.ring.resolve(slot);
            self.encode_resolve(encoder, slot);
            return;
        };
        if markers.end.as_ref().is_none_or(|(f, _)| *f != format) {
            markers.end = Some((format, end_pipeline(device, &markers.module, format)));
        }
        let (_, pipeline) = markers.end.as_ref().expect("made above");
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Frame timestamp"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            timestamp_writes: Some(wgpu::RenderPassTimestampWrites {
                query_set: &self.queries,
                beginning_of_pass_write_index: None,
                end_of_pass_write_index: Some(index),
            }),
            ..Default::default()
        });
        pass.set_pipeline(pipeline);
        pass.set_scissor_rect(0, 0, 1, 1);
        pass.draw(0..3, 0..1);
    }
    /// Copy `slot`'s timestamps to its readback buffer.
    fn encode_resolve(&self, encoder: &mut wgpu::CommandEncoder, slot: usize) {
        let (first, at) = (2 * slot as u32, RESOLVE_STRIDE * slot as u64);
        encoder.resolve_query_set(&self.queries, first..first + 2, &self.resolve, at);
        encoder.copy_buffer_to_buffer(&self.resolve, at, &self.ring.slots[slot].buffer, 0, 16);
    }
    /// After a successful submission, map the encoded resolves. Metal's
    /// timestamps become eligible for resolution on a later frame.
    fn submitted(&mut self, queue: &wgpu::Queue, frame: &mut FrameGpu) {
        let marker = self
            .ring
            .submitted(self.markers.is_some(), frame, |buffer, state| {
                buffer
                    .slice(..)
                    .map_async(wgpu::MapMode::Read, move |result| {
                        state.store(
                            if result.is_ok() { MAPPED } else { FAILED },
                            Ordering::Release,
                        );
                    });
            });
        if let Some(state) = marker {
            queue.on_submitted_work_done(move || state.store(DONE, Ordering::Release));
        }
    }

    /// GPU milliseconds of frames whose timestamps have arrived, oldest first.
    fn collect(&mut self, device: &wgpu::Device, out: &mut Vec<f32>, frame: &mut FrameGpu) {
        if device.poll(wgpu::PollType::Poll).is_err() {
            return;
        }
        self.ring.collect(
            frame,
            self.period_ns,
            |buffer| {
                // Device loss can destroy a buffer after its mapping succeeded.
                // Unmapping after a failed read would panic.
                let stamps = {
                    let data = buffer.slice(..).get_mapped_range().ok()?;
                    bytemuck::pod_read_unaligned(&data[..16])
                };
                buffer.unmap();
                Some(stamps)
            },
            |tag, ms| {
                out.push(ms);
                if self.tagging {
                    self.tagged.push((tag, ms));
                }
            },
        );
    }
}

/// The end marker's pipeline for a `format` target, every write masked.
pub(super) fn end_pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("Frame timestamp"),
        layout: None,
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("cover"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("nothing"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::empty(),
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(frame_id: u32) -> GpuKey {
        use horizon_mod_runtime::frame_bench::gpu::{Pass, RunId};
        GpuKey {
            run_id: RunId::new("farm").unwrap(),
            frame_id,
            pass: Pass::FrameTotal,
        }
    }

    #[test]
    fn early_refusal_does_not_time_the_next_frame() {
        let mut frame = FrameGpu::default();
        frame.set_key(Some(key(1)));
        frame.set_key(None);
        frame.set_key(Some(key(2)));
        let mut received = Vec::new();
        frame.drain(|k, result| received.push((k.frame_id, result)));
        assert_eq!(received, [(1, Err(GpuStatus::Cancelled))]);
    }

    fn ring() -> SlotRing<usize> {
        SlotRing::new(0..SLOTS)
    }

    fn replies(frame: &mut FrameGpu) -> Vec<(u32, Result<u64, GpuStatus>)> {
        let mut received = Vec::new();
        frame.drain(|k, result| received.push((k.frame_id, result)));
        received
    }

    #[test]
    fn frame_gpu_reversed_and_late() {
        let mut frame = FrameGpu::default();
        let mut ring = ring();
        // Force wraparound with two inquiries still in flight. Collect in
        // different polls, exactly as if the callbacks landed out of order.
        for i in 0..SLOTS {
            if i < 2 {
                frame.set_key(Some(key(i as u32)));
            }
            assert_eq!(ring.begin(false, 0, &mut frame, Route::default()), Some(i));
            ring.resolve(i);
            ring.submitted(false, &mut frame, |_, _| {});
        }
        frame.set_key(Some(key(2)));
        assert_eq!(ring.begin(false, 0, &mut frame, Route::default()), None);
        ring.submitted(false, &mut frame, |_, _| {});
        assert_eq!(replies(&mut frame), [(2, Err(GpuStatus::Busy))]);
        for i in [1, 0] {
            ring.slots[i].state.store(MAPPED, Ordering::Release);
            ring.collect(
                &mut frame,
                1.0,
                |&j| Some([500, 7_500 + j as u64 * 2_000]),
                |_, _| {},
            );
        }
        let received = replies(&mut frame);
        assert_eq!(received, [(1, Ok(9)), (0, Ok(7))]);
        frame.set_key(Some(key(3)));
        assert_eq!(ring.begin(false, 0, &mut frame, Route::default()), Some(0));
        ring.resolve(0);
        ring.abandon(&mut frame);
        assert_eq!(replies(&mut frame), [(3, Err(GpuStatus::Cancelled))]);
        frame.set_key(Some(key(4)));
        assert_eq!(ring.begin(false, 0, &mut frame, Route::default()), Some(0));
        ring.resolve(0);
        ring.submitted(false, &mut frame, |_, _| {});
        // An early return on the next frame leaves the submitted slot alone.
        frame.set_key(Some(key(5)));
        frame.set_key(None);
        assert_eq!(replies(&mut frame), [(5, Err(GpuStatus::Cancelled))]);
        ring.collect(&mut frame, 1.0, |_| unreachable!(), |_, _| unreachable!());
        assert_eq!(ring.slots[0].key, Some(key(4)));
        assert!(replies(&mut frame).is_empty());
    }

    #[test]
    fn frame_gpu_same_requests() {
        use horizon_mod_runtime::frame_bench::Mode;
        let run = |mode: Mode| {
            let mut ring = ring();
            let mut frame = FrameGpu::default();
            let mut requests = Vec::new();
            let mut tagged = Vec::new();
            for id in 0..12 {
                if id == 10 {
                    for i in [0, 1, 3, 5] {
                        ring.slots[i].state.store(MAPPED, Ordering::Release);
                    }
                    ring.collect(
                        &mut frame,
                        1.0,
                        |&i| Some([0, (i as u64 + 1) * 1_000_000]),
                        |tag, ms| tagged.push((tag, ms)),
                    );
                }
                frame.set_key((mode != Mode::Performance).then(|| key(id)));
                if let Some(i) = ring.begin(false, 40 + id, &mut frame, Route::default()) {
                    requests.push((id, i));
                    ring.resolve(i);
                }
                ring.submitted(false, &mut frame, |_, _| {});
                frame.drain(|_, _| {});
            }
            (requests, tagged)
        };
        let (requests_performance, tagged_before) = run(Mode::Performance);
        let (requests_frames, tagged_after) = run(Mode::Frames);
        let (requests_diagnostics, tagged_diagnostics) = run(Mode::Diagnostics);
        assert_eq!(requests_performance.len(), 10);
        assert_eq!(requests_performance, requests_frames);
        assert_eq!(requests_frames, requests_diagnostics);
        assert_eq!(tagged_before, [(40, 1.), (41, 2.), (43, 4.), (45, 6.)]);
        assert_eq!(tagged_before, tagged_after);
        assert_eq!(tagged_after, tagged_diagnostics);
    }

    #[test]
    fn abandoning_metal_resolves_retries_the_older_slot() {
        let mut frame = FrameGpu::default();
        let mut ring = ring();
        frame.set_key(Some(key(0)));
        assert_eq!(ring.begin(true, 23, &mut frame, Route::default()), Some(0));
        let done = ring
            .submitted(true, &mut frame, |_, _| unreachable!())
            .unwrap();
        done.store(DONE, Ordering::Release);
        frame.set_key(Some(key(1)));
        assert_eq!(ring.begin(true, 24, &mut frame, Route::default()), Some(1));
        assert_eq!(ring.resolved.as_slice(), [0]);
        ring.abandon(&mut frame);
        assert!(ring.resolved.is_empty());
        assert_eq!(done.load(Ordering::Acquire), DONE);
        assert_eq!(replies(&mut frame), [(1, Err(GpuStatus::Cancelled))]);
        assert_eq!(ring.begin(true, 25, &mut frame, Route::default()), Some(1));
        ring.submitted(true, &mut frame, |&index, state| {
            assert_eq!(index, 0);
            state.store(MAPPED, Ordering::Release);
        });
        ring.collect(
            &mut frame,
            1.0,
            |_| Some([0, 7_000]),
            |tag, _| assert_eq!(tag, 23),
        );
        assert_eq!(replies(&mut frame), [(0, Ok(7))]);
    }

    #[test]
    fn keyed_readbacks_distinguish_zero_invalid_and_failed_maps() {
        let mut ring = ring();
        let mut frame = FrameGpu::default();
        for id in 0..4 {
            frame.set_key(Some(key(id)));
            let i = ring.begin(false, id, &mut frame, Route::default()).unwrap();
            ring.resolve(i);
            ring.submitted(false, &mut frame, |_, _| {});
        }
        for i in 0..4 {
            ring.slots[i]
                .state
                .store(if i == 3 { FAILED } else { MAPPED }, Ordering::Release);
        }
        ring.collect(
            &mut frame,
            1.,
            |&i| match i {
                0 => Some([50, 50]),
                1 => Some([51, 50]),
                2 => None,
                _ => panic!("read after failed map"),
            },
            |tag, ms| assert_eq!((tag, ms), (0, 0.)),
        );
        assert_eq!(
            replies(&mut frame),
            [
                (0, Ok(0)),
                (1, Err(GpuStatus::InvalidTicks)),
                (2, Err(GpuStatus::ReadError)),
                (3, Err(GpuStatus::ReadError)),
            ]
        );
        frame.set_key(Some(key(4)));
        assert_eq!(ring.begin(false, 4, &mut frame, Route::default()), None);
        ring.submitted(false, &mut frame, |_, _| {});
        ring.collect(&mut frame, 1., |_| unreachable!(), |_, _| unreachable!());
        assert_eq!(replies(&mut frame), [(4, Err(GpuStatus::ReadError))]);
        for period in [0., -1., f32::NAN, f32::INFINITY, f32::MAX] {
            assert_eq!(duration_us(u64::MAX, period), Err(GpuStatus::InvalidTicks));
        }
        // The f32 millisecond stream rounds this up by a microsecond.
        assert_eq!(duration_us(1_000_000_999_999, 1.), Ok(1_000_000_999));
    }

    #[test]
    fn coverage_tracks_the_submitted_route_independently_of_duration() {
        let mut frame = FrameGpu::default();
        let mut ring = ring();
        for (frame_id, outside, expected) in [
            (0, true, "partial"),
            (1, false, "unknown"),
            (2, true, "unknown"),
        ] {
            frame.set_key(Some(key(frame_id)));
            let route = Route {
                section_copies: outside,
                ..Route::default()
            };
            let i = ring.begin(false, 0, &mut frame, route).unwrap();
            ring.resolve(i);
            ring.submitted(false, &mut frame, |_, state| {
                state.store(MAPPED, Ordering::Release)
            });
            ring.collect(&mut frame, 1., |_| Some([0, 7_000]), |_, _| {});
            assert_eq!(frame.coverage(), expected);
            assert_eq!(replies(&mut frame), [(frame_id, Ok(7))]);
        }
    }

    #[test]
    fn a_deferred_landing_and_inline_submit_fit_one_drain() {
        let mut frame = FrameGpu::default();
        let mut ring = ring();
        for id in 0..SLOTS as u32 {
            frame.set_key(Some(key(id)));
            let i = ring.begin(false, 0, &mut frame, Route::default()).unwrap();
            ring.resolve(i);
            ring.submitted(false, &mut frame, |_, _| {});
        }
        // While a skipped frame is on the submit thread, all eight maps finish.
        frame.set_key(Some(key(8)));
        assert_eq!(ring.begin(false, 0, &mut frame, Route::default()), None);
        for slot in &ring.slots {
            slot.state.store(MAPPED, Ordering::Release);
        }
        frame.set_key(Some(key(9)));
        ring.submitted(false, &mut frame, |_, _| unreachable!());
        ring.collect(&mut frame, 1., |_| Some([0, 7_000]), |_, _| {});
        assert_eq!(frame.coverage(), "complete");
        let i = ring.begin(false, 0, &mut frame, Route::default()).unwrap();
        frame.unverified_work();
        ring.resolve(i);
        ring.submitted(false, &mut frame, |_, state| {
            state.store(MAPPED, Ordering::Release)
        });
        ring.collect(&mut frame, 1., |_| Some([0, 9_000]), |_, _| {});
        let results = replies(&mut frame);
        assert_eq!(results.len(), SLOTS + 2);
        assert_eq!(results[0], (8, Err(GpuStatus::Busy)));
        for i in 0..SLOTS {
            assert_eq!(results[i + 1], (i as u32, Ok(7)));
        }
        assert_eq!(results[9], (9, Ok(9)));
        assert_eq!(frame.coverage(), "unknown");
        assert!(replies(&mut frame).is_empty());
        eprintln!(
            "GPU capture bytes: renderer={}, frame={}, key={}, resolve index={}",
            super::super::Renderer::frame_gpu_bytes(),
            size_of::<FrameGpu>(),
            size_of::<Option<GpuKey>>(),
            size_of::<usize>()
        );
    }

    #[test]
    fn scaled_screenshot_retry_distinguishes_submission_from_later_failure() {
        for rejected in [false, true] {
            let mut frame = FrameGpu::default();
            let mut ring = ring();
            // The previous submitted slot is still outstanding.
            frame.set_key(Some(key(0)));
            ring.begin(false, 0, &mut frame, Route::default()).unwrap();
            ring.resolve(0);
            ring.submitted(false, &mut frame, |_, _| {});
            frame.set_key(Some(key(1)));
            ring.begin(false, 0, &mut frame, Route::default()).unwrap();
            ring.resolve(1);
            let retry = finish_inline(rejected.then_some("submit"), |lost| {
                if lost {
                    ring.abandon(&mut frame);
                } else {
                    ring.submitted(false, &mut frame, |_, _| {});
                }
                Some("readback")
            });
            assert_eq!(retry, Some(if rejected { "submit" } else { "readback" }));
            let state = |index: usize| ring.slots[index].state.load(Ordering::Acquire);
            assert_eq!(state(0), PENDING);
            assert_eq!(state(1), if rejected { FREE } else { PENDING });
            assert_eq!(ring.next, if rejected { 1 } else { 2 });
            if !rejected {
                assert!(replies(&mut frame).is_empty());
                ring.slots[1].state.store(MAPPED, Ordering::Release);
            }
            ring.slots[0].state.store(MAPPED, Ordering::Release);
            ring.collect(
                &mut frame,
                1.,
                |&i| Some([0, (i as u64 + 7) * 1_000]),
                |_, _| {},
            );
            let mut results = replies(&mut frame);
            results.sort_by_key(|r| r.0);
            assert_eq!(
                results,
                [
                    (0, Ok(7)),
                    (
                        1,
                        if rejected {
                            Err(GpuStatus::Cancelled)
                        } else {
                            Ok(8)
                        }
                    )
                ]
            );
        }
    }

    #[test]
    fn a_native_draw_changes_coverage_but_keeps_both_durations() {
        let mut frame = FrameGpu::default();
        let mut ring = ring();
        let mut draws = 0;
        for id in 0..2 {
            frame.set_key(Some(key(id)));
            let route = Route {
                before: true,
                ..Route::default()
            };
            let i = ring.begin(false, 0, &mut frame, route).unwrap();
            if id == 1 {
                frame.native_draw(&mut draws, |count| *count += 1);
            }
            ring.resolve(i);
            ring.submitted(false, &mut frame, |_, state| {
                state.store(MAPPED, Ordering::Release)
            });
            ring.collect(&mut frame, 1., |_| Some([0, 7_000]), |_, _| {});
            assert_eq!(replies(&mut frame), [(id, Ok(7))]);
            assert_eq!(
                frame.coverage(),
                if id == 0 { "partial" } else { "unknown" }
            );
        }
        assert_eq!(draws, 1);
    }

    #[test]
    fn unavailable_timer_waits_for_submission_and_handles_deferred_loss() {
        let mut frame = FrameGpu::default();
        frame.set_key(Some(key(1)));
        frame.unsupported();
        frame.set_key(Some(key(2)));
        frame.finish_skipped(false);
        frame.unsupported();
        frame.finish_skipped(true);
        assert_eq!(
            replies(&mut frame),
            [
                (1, Err(GpuStatus::Cancelled)),
                (2, Err(GpuStatus::Unsupported))
            ]
        );
    }

    fn mapped_timer() -> Option<(wgpu::Device, wgpu::Queue, GpuTimer)> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        // WGL can hang while creating a test instance on Windows (#5238).
        descriptor.backends = wgpu::Backends::PRIMARY;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).ok()?;
        if !adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: GpuTimer::features(&adapter),
            ..Default::default()
        }))
        .unwrap();
        let mut timer = GpuTimer::new(&device, &queue).unwrap();
        queue.write_buffer(
            &timer.ring.slots[0].buffer,
            0,
            bytemuck::cast_slice(&[10_u64, 20]),
        );
        queue.submit([]);
        timer.tagging = true;
        timer.ring.slots[0].tag = 11;
        timer.ring.slots[0].key = Some(key(3));
        timer.ring.resolve(0);
        timer.submitted(&queue, &mut FrameGpu::default());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        assert_eq!(timer.ring.slots[0].state.load(Ordering::Acquire), MAPPED);
        Some((device, queue, timer))
    }

    #[test]
    fn successful_readback_releases_slot() {
        let _gpu = crate::gfx::test_gpu::lock();
        let Some((device, _queue, mut timer)) = mapped_timer() else {
            eprintln!("Skipping GPU timer test: no timestamp-capable adapter");
            return;
        };
        let mut samples = Vec::new();
        let mut frame = FrameGpu::default();
        timer.collect(&device, &mut samples, &mut frame);
        assert_eq!(replies(&mut frame), [(3, duration_us(10, timer.period_ns))]);
        assert_eq!(timer.tagged, [(11, samples[0])]);
        assert_eq!(
            samples,
            vec![(10.0 * f64::from(timer.period_ns) / 1e6) as f32]
        );
        assert_eq!(timer.ring.slots[0].state.load(Ordering::Acquire), FREE);
    }

    #[test]
    fn destroyed_readback_stops_timing_without_unmapping() {
        let _gpu = crate::gfx::test_gpu::lock();
        let Some((device, queue, mut timer)) = mapped_timer() else {
            eprintln!("Skipping GPU timer test: no timestamp-capable adapter");
            return;
        };
        // Reproduce a buffer destroyed after its successful map callback (#6320).
        timer.ring.slots[0].buffer.destroy();
        let mut samples = Vec::new();
        let mut frame = FrameGpu::default();
        timer.collect(&device, &mut samples, &mut frame);
        assert_eq!(replies(&mut frame), [(3, Err(GpuStatus::ReadError))]);
        assert!(samples.is_empty());
        assert_eq!(timer.ring.slots[0].state.load(Ordering::Acquire), FAILED);
        // Later frames must not resolve or copy into the failed readback buffer.
        let mut encoder = device.create_command_encoder(&Default::default());
        timer.begin(&mut encoder, &mut FrameGpu::default(), Route::default());
        assert!(timer.ring.current.is_none());
        assert!(timer.ring.resolved.is_empty());
        queue.submit([encoder.finish()]);
        timer.submitted(&queue, &mut FrameGpu::default());
        timer.collect(&device, &mut samples, &mut FrameGpu::default());
        assert!(samples.is_empty());
    }
}
