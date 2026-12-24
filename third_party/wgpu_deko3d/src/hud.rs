//! Single-sample native HUD draws. wgpu-core 30 defers regular commands to
//! finish and forbids mixing EncodingApi::Raw and EncodingApi::Wgpu. A draw
//! therefore owns a fresh raw encoder in the same submission as its neighbours.
use super::{Api, Context, Handle, TextureView, dk, ffi};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

const VERTEX: &str = r#"#version 450
layout(location=0) out vec2 uv;
void main() {
    uv = vec2(gl_VertexID & 1, (gl_VertexID >> 1) & 1);
    gl_Position = vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}
"#;
const FRAGMENT: &str = r#"#version 450
layout(binding=0) uniform sampler2D pixels;
layout(location=0) in vec2 uv;
layout(location=0) out vec4 color;
#ifdef COVERAGE
layout(location=1) out float mask;
#endif
void main() {
    ivec2 size = textureSize(pixels, 0);
    color = texelFetch(pixels, clamp(ivec2(uv * vec2(size)), ivec2(0), size - 1), 0);
#ifdef COVERAGE
    mask = color.a;
#endif
}
"#;

#[derive(Debug)]
pub enum HudError {
    Unavailable,
    Lost,
    Target,
    Missing,
    Shader(String),
    Capacity,
}

pub struct HudDraw<'a> {
    pub session: u64,
    pub revision: u64,
    pub rect: [f32; 4],
    pub size: [u32; 2],
    pub pitch: u32,
    pub rgba: Option<&'a [u8]>,
}

struct Image {
    handle: Handle,
    ctx: Context,
    session: u64,
    revision: u64,
    size: [u32; 2],
    coverage: bool,
    ready: std::sync::atomic::AtomicBool,
}

impl Drop for Image {
    fn drop(&mut self) {
        unsafe { ffi::dkp_hud_free(self.handle.ptr()) };
    }
}

#[derive(Default)]
pub struct Cache(Option<Arc<Image>>);

#[derive(Default, Debug)]
pub(super) struct Trace {
    count: AtomicU64,
    pending: AtomicU64,
}
impl Trace {
    pub(super) fn presented(&self) {
        if let n @ 1.. = self.pending.swap(0, Ordering::Relaxed) {
            log::info!(target: "horizon::native_hud", "native HUD present following submit={n}");
        }
    }
}

pub(super) struct Recording {
    _color: TextureView,
    _mask: Option<TextureView>,
    image: Arc<Image>,
    signal: Arc<AtomicU64>,
    trace: bool,
}
impl Recording {
    pub(super) fn submitted(&self, value: u64) {
        let image = &self.image;
        image.ready.store(true, Ordering::Release);
        self.signal.store(value, Ordering::Release);
        if self.trace {
            log::info!(target: "horizon::native_hud",
                "native HUD session={} revision={} submit={value}",
                image.session,
                image.revision
            );
            image
                .ctx
                .raw
                .hud_trace
                .pending
                .store(value, Ordering::Relaxed);
        }
    }
}

// Clone the underlying image and make an attachment-only view. Release
// wgpu-core's snatch lock before looking up another view or the encoder.
fn attachment(
    view: &wgpu::TextureView,
    format: wgpu::TextureFormat,
    size: [u32; 2],
) -> Result<TextureView, HudError> {
    if !view
        .texture()
        .usage()
        .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
    {
        return Err(HudError::Target);
    }
    let raw = unsafe { view.as_hal::<Api>() }.ok_or(HudError::Unavailable)?;
    let image = &raw._texture.0;
    if raw.format != format
        || image.samples != 1
        || image.mips != 1
        || image.dimension != wgpu::TextureDimension::D2
        || image.size.depth_or_array_layers != 1
        || [image.size.width, image.size.height] != size
    {
        return Err(HudError::Target);
    }
    let desc = ffi::ViewDesc {
        ty: dk::DkImageType_2D,
        format: super::conv::texture_format(format)
            .ok_or(HudError::Target)?
            .0,
        ds_source: dk::DkDsSource_Depth,
        layer_offset: 0,
        layer_count: 1,
        mip_offset: 0,
        mip_count: 1,
        swizzle: [
            dk::DkImageSwizzle_Red,
            dk::DkImageSwizzle_Green,
            dk::DkImageSwizzle_Blue,
            dk::DkImageSwizzle_Alpha,
        ],
        descriptor: 0,
    };
    let handle = Handle::new(unsafe { ffi::dkp_view(raw._texture.ptr(), &desc) })
        .ok_or(HudError::Capacity)?;
    Ok(TextureView {
        handle,
        slot: -1,
        storage_slot: -1,
        format,
        _texture: raw._texture.clone(),
    })
}

impl Cache {
    fn prepare(
        &self,
        ctx: &Context,
        draw: &HudDraw<'_>,
        coverage: bool,
    ) -> Result<(Arc<Image>, bool), HudError> {
        if let Some(img) = &self.0
            && Arc::ptr_eq(&ctx.raw, &img.ctx.raw)
            && img.session == draw.session
            && img.revision == draw.revision
            && img.size == draw.size
            && img.coverage == coverage
            && img.ready.load(Ordering::Acquire)
        {
            return Ok((img.clone(), false));
        }
        let bytes = draw.rgba.ok_or(HudError::Missing)?;
        let shaders = &ctx.raw.shaders;
        let vert = shaders
            .compile(ffi::UAM_VERTEX, VERTEX)
            .map_err(HudError::Shader)?;
        let fragment = if coverage {
            FRAGMENT.replace("#version 450", "#version 450\n#define COVERAGE")
        } else {
            FRAGMENT.to_owned()
        };
        let frag = shaders
            .compile(ffi::UAM_FRAGMENT, &fragment)
            .map_err(HudError::Shader)?;
        let handle = Handle::new(unsafe {
            ffi::dkp_hud_image(
                ctx.ptr(),
                vert.as_ptr(),
                vert.len(),
                frag.as_ptr(),
                frag.len(),
                coverage,
                draw.size[0],
                draw.size[1],
                draw.pitch,
                bytes.as_ptr(),
                bytes.len(),
            )
        })
        .ok_or(HudError::Capacity)?;
        Ok((
            Arc::new(Image {
                handle,
                ctx: ctx.clone(),
                session: draw.session,
                revision: draw.revision,
                size: draw.size,
                coverage,
                ready: Default::default(),
            }),
            true,
        ))
    }

    pub fn record_hud(
        &mut self,
        device: &wgpu::Device,
        color: &wgpu::TextureView,
        mask: Option<&wgpu::TextureView>,
        size: [u32; 2],
        draw: HudDraw<'_>,
        signal: Arc<AtomicU64>,
    ) -> Result<wgpu::CommandBuffer, HudError> {
        let [x, y, w, h] = draw.rect;
        if !draw.rect.iter().all(|n| n.is_finite())
            || x < 0.
            || y < 0.
            || w <= 0.
            || h <= 0.
            || x + w > size[0] as f32
            || y + h > size[1] as f32
        {
            return Err(HudError::Target);
        }
        let color = attachment(color, wgpu::TextureFormat::Rgba8Unorm, size)?;
        let mask = mask
            .map(|v| attachment(v, wgpu::TextureFormat::R8Unorm, size))
            .transpose()?;
        let mut encoder = device.create_command_encoder(&Default::default());
        // SAFETY: fresh raw-only encoder. No wgpu calls inside the callback.
        // Every referenced resource moves onto the HAL command buffer before
        // returning. A failed list is discarded along with this encoder.
        unsafe {
            encoder.as_hal_mut::<Api, _, _>(|hal| {
                let hal = hal.ok_or(HudError::Unavailable)?;
                hal.ctx.check_alive().map_err(|_| HudError::Lost)?;
                let cmd = hal.recording.as_mut().ok_or(HudError::Unavailable)?;
                let (image, upload) = self.prepare(&hal.ctx, &draw, mask.is_some())?;
                if !ffi::dkp_hud_record(
                    cmd.ptr(),
                    image.handle.ptr(),
                    color.ptr(),
                    mask.as_ref().map_or(std::ptr::null_mut(), TextureView::ptr),
                    size[0],
                    size[1],
                    draw.rect.as_ptr(),
                    upload,
                ) {
                    return Err(HudError::Capacity);
                }
                let trace = hal.ctx.raw.hud_trace.count.fetch_add(1, Ordering::Relaxed) < 8;
                if trace {
                    log::info!(target: "horizon::native_hud",
                        "native HUD deko3d record session={} revision={} upload={upload} coverage={}",
                        draw.session, draw.revision, mask.is_some()
                    );
                }
                self.0 = Some(image.clone());
                cmd.hud = Some(Recording {
                    _color: color,
                    _mask: mask,
                    image,
                    signal,
                    trace,
                });
                Ok(())
            })?;
        }
        Ok(encoder.finish())
    }
}
