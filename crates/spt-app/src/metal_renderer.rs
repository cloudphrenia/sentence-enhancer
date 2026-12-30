//! Native macOS Metal GPU renderer with real-time image-quality upscaling shaders:
//! - Mode 0: Cartoon HD (16-tap Catmull-Rom bicubic + Contrast-Adaptive Sharpening / CAS)
//! - Mode 1: Smooth Bicubic (16-tap Catmull-Rom)
//! - Mode 2: Sharp Pixel (anti-shimmering subpixel area filter)
//! Renders into a `CAMetalLayer` attached directly to `winit`'s `NSView` with exact 4:3
//! aspect-ratio letterboxing for Retina and Fullscreen displays.

use std::ffi::c_void;
use std::ptr::NonNull;

use carbon_shim::{SCREEN_HEIGHT, SCREEN_WIDTH};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::NSView;
use objc2_foundation::{CGSize, NSString};
use objc2_metal::{
    MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat,
    MTLPrimitiveType, MTLRegion, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
    MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLSize, MTLStoreAction, MTLTexture,
    MTLTextureDescriptor, MTLTextureUsage, MTLViewport,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum UpscaleMode {
    CartoonHd = 0,
    Bicubic = 1,
    SharpPixel = 2,
}

impl UpscaleMode {
    pub fn next(self) -> Self {
        match self {
            UpscaleMode::CartoonHd => UpscaleMode::Bicubic,
            UpscaleMode::Bicubic => UpscaleMode::SharpPixel,
            UpscaleMode::SharpPixel => UpscaleMode::CartoonHd,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            UpscaleMode::CartoonHd => "Metal Cartoon HD (Bicubic + CAS)",
            UpscaleMode::Bicubic => "Metal Smooth Bicubic",
            UpscaleMode::SharpPixel => "Metal Sharp Pixel",
        }
    }

    pub fn as_pref_str(self) -> &'static str {
        match self {
            UpscaleMode::CartoonHd => "cartoon_hd",
            UpscaleMode::Bicubic => "bicubic",
            UpscaleMode::SharpPixel => "sharp_pixel",
        }
    }

    pub fn from_pref_str(s: &str) -> Option<Self> {
        match s.trim() {
            "cartoon_hd" => Some(UpscaleMode::CartoonHd),
            "bicubic" => Some(UpscaleMode::Bicubic),
            "sharp_pixel" => Some(UpscaleMode::SharpPixel),
            _ => None,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ShaderParams {
    src_size: [f32; 2],
    dst_size: [f32; 2],
    mode: u32,
    sharpness: f32,
}

const METAL_SHADERS: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct VertexOut {
    float4 position [[position]];
    float2 uv;
};

struct Params {
    float2 src_size;
    float2 dst_size;
    uint mode;
    float sharpness;
};

vertex VertexOut vs_fullscreen(uint vid [[vertex_id]]) {
    // Fullscreen triangle covering clip space (-1..1) with UVs (0..1, top-down)
    float2 pos[3] = {
        float2(-1.0, -1.0),
        float2( 3.0, -1.0),
        float2(-1.0,  3.0)
    };
    float2 uv[3] = {
        float2(0.0, 1.0),
        float2(2.0, 1.0),
        float2(0.0, -1.0)
    };
    VertexOut out;
    out.position = float4(pos[vid], 0.0, 1.0);
    out.uv = uv[vid];
    return out;
}

inline float4 cubic_weights(float x) {
    // Catmull-Rom spline weights (a = -0.5)
    float x2 = x * x;
    float x3 = x2 * x;
    return float4(
        -0.5 * x3 + x2 - 0.5 * x,
         1.5 * x3 - 2.5 * x2 + 1.0,
        -1.5 * x3 + 2.0 * x2 + 0.5 * x,
         0.5 * x3 - 0.5 * x2
    );
}

inline float3 fetch_clamped(texture2d<float> tex, int2 p, int2 max_p) {
    return tex.read(uint2(clamp(p, int2(0), max_p))).rgb;
}

inline float3 sample_catmull_rom(texture2d<float> tex, float2 uv, float2 src_size) {
    float2 coord = uv * src_size - 0.5;
    int2 base = int2(floor(coord));
    float2 f = fract(coord);
    float4 wx = cubic_weights(f.x);
    float4 wy = cubic_weights(f.y);
    int2 max_p = int2(src_size) - int2(1);

    float3 sum = float3(0.0);
    float3 min_c = float3(1.0);
    float3 max_c = float3(0.0);
    for (int j = -1; j <= 2; ++j) {
        float3 row = float3(0.0);
        for (int i = -1; i <= 2; ++i) {
            float3 c = fetch_clamped(tex, base + int2(i, j), max_p);
            if (i >= 0 && i <= 1 && j >= 0 && j <= 1) {
                min_c = min(min_c, c);
                max_c = max(max_c, c);
            }
            row += c * wx[i + 1];
        }
        sum += row * wy[j + 1];
    }
    // Anti-ringing clamp to local 2x2 neighborhood keeps cel-art outlines artifact-free
    return clamp(sum, min_c, max_c);
}

inline float3 sample_sharp_pixel(texture2d<float> tex, float2 uv, float2 src_size, float2 dst_size) {
    // Subpixel area-filtered sharp pixel scaling (crisp pixels, zero shimmer on Retina)
    float2 texel = uv * src_size;
    float2 texel_floor = floor(texel);
    float2 f = texel - texel_floor;
    float2 scale = max(dst_size / src_size, float2(1.0));
    float2 smooth_f = clamp((f - 0.5) * scale + 0.5, 0.0, 1.0);
    float2 final_uv = (texel_floor + smooth_f) / src_size;
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    return tex.sample(s, final_uv).rgb;
}

fragment float4 fs_upscale(
    VertexOut in [[stage_in]],
    texture2d<float> src_tex [[texture(0)]],
    constant Params &p [[buffer(0)]]
) {
    if (p.mode == 2u) {
        float3 c = sample_sharp_pixel(src_tex, in.uv, p.src_size, p.dst_size);
        return float4(c, 1.0);
    }

    // Modes 0 & 1 both start from anti-ringed 16-tap Catmull-Rom bicubic
    float3 center = sample_catmull_rom(src_tex, in.uv, p.src_size);
    if (p.mode == 1u) {
        return float4(center, 1.0);
    }

    // Mode 0: Cartoon HD — Contrast-Adaptive Sharpening (CAS) on top of bicubic
    // Recovers crisp black ink outlines and sharp typing text while keeping gradients smooth.
    float2 inv = 1.0 / p.src_size;
    float3 n = sample_catmull_rom(src_tex, in.uv + float2(0.0, -inv.y * 0.65), p.src_size);
    float3 s = sample_catmull_rom(src_tex, in.uv + float2(0.0,  inv.y * 0.65), p.src_size);
    float3 w = sample_catmull_rom(src_tex, in.uv + float2(-inv.x * 0.65, 0.0), p.src_size);
    float3 e = sample_catmull_rom(src_tex, in.uv + float2( inv.x * 0.65, 0.0), p.src_size);

    float3 mn = min(center, min(min(n, s), min(w, e)));
    float3 mx = max(center, max(max(n, s), max(w, e)));

    // Adaptive sharpening weight (reduces sharpening in already high-contrast edges to avoid halos)
    float3 amp = sqrt(clamp(min(mn, 1.0 - mx) / max(mx, float3(1e-4)), 0.0, 1.0));
    float3 weight = amp * (-0.18 * p.sharpness);
    float3 sharp = (center + (n + s + w + e) * weight) / (1.0 + 4.0 * weight);

    return float4(clamp(sharp, 0.0, 1.0), 1.0);
}
"#;

pub struct MetalRenderer {
    layer: Retained<CAMetalLayer>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    last_drawable_size: (u32, u32),
    pub mode: UpscaleMode,
}

impl MetalRenderer {
    pub fn new(window: &Window) -> Option<Self> {
        let device_ptr = unsafe { MTLCreateSystemDefaultDevice() };
        let device: Retained<ProtocolObject<dyn MTLDevice>> =
            unsafe { Retained::from_raw(device_ptr)? };

        let queue = device.newCommandQueue()?;

        let raw_handle = window.window_handle().ok()?.as_raw();
        let RawWindowHandle::AppKit(appkit) = raw_handle else {
            return None;
        };
        let ns_view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };

        let layer = unsafe { CAMetalLayer::new() };
        unsafe {
            layer.setDevice(Some(&device));
            layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            layer.setFramebufferOnly(true);
            layer.setMaximumDrawableCount(3);
            layer.setDisplaySyncEnabled(true);
            ns_view.setWantsLayer(true);
            ns_view.setLayer(Some(&layer));
        }

        // Compile MSL upscaling shaders
        let src = NSString::from_str(METAL_SHADERS);
        let library = device
            .newLibraryWithSource_options_error(&src, None)
            .map_err(|e| eprintln!("[Metal] shader compile error: {e:?}"))
            .ok()?;

        let vs_name = NSString::from_str("vs_fullscreen");
        let fs_name = NSString::from_str("fs_upscale");
        let vs_fn = library.newFunctionWithName(&vs_name)?;
        let fs_fn = library.newFunctionWithName(&fs_name)?;

        let pdesc = MTLRenderPipelineDescriptor::new();
        pdesc.setVertexFunction(Some(&vs_fn));
        pdesc.setFragmentFunction(Some(&fs_fn));
        unsafe {
            pdesc
                .colorAttachments()
                .objectAtIndexedSubscript(0)
                .setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        }
        let pipeline = device
            .newRenderPipelineStateWithDescriptor_error(&pdesc)
            .map_err(|e| eprintln!("[Metal] pipeline error: {e:?}"))
            .ok()?;

        // Create 800x600 BGRA8Unorm source texture (matches 0x00RRGGBB u32 layout on little-endian!)
        let tdesc = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                SCREEN_WIDTH as usize,
                SCREEN_HEIGHT as usize,
                false,
            )
        };
        tdesc.setUsage(MTLTextureUsage::ShaderRead);
        let texture = device.newTextureWithDescriptor(&tdesc)?;

        let dev_name = device.name();
        eprintln!(
            "[Metal] Initialized GPU renderer on {} — mode: {}",
            dev_name,
            UpscaleMode::CartoonHd.label()
        );

        Some(Self {
            layer,
            queue,
            pipeline,
            texture,
            last_drawable_size: (0, 0),
            mode: UpscaleMode::CartoonHd,
        })
    }

    /// Compute the 4:3 letterboxed viewport rectangle `(x, y, w, h)` inside a `(pw, ph)` drawable.
    pub fn aspect_viewport(pw: f64, ph: f64) -> (f64, f64, f64, f64) {
        let target_aspect = (SCREEN_WIDTH as f64) / (SCREEN_HEIGHT as f64);
        let cur_aspect = pw / ph.max(1.0);
        if cur_aspect > target_aspect {
            let vw = ph * target_aspect;
            let vx = (pw - vw) * 0.5;
            (vx, 0.0, vw, ph)
        } else {
            let vh = pw / target_aspect;
            let vy = (ph - vh) * 0.5;
            (0.0, vy, pw, vh)
        }
    }

    pub fn draw(&mut self, pixels_xrgb: &[u32], phys_w: u32, phys_h: u32) -> bool {
        if phys_w == 0 || phys_h == 0 {
            return false;
        }
        autoreleasepool(|_| {
            if self.last_drawable_size != (phys_w, phys_h) {
                unsafe {
                    self.layer.setDrawableSize(CGSize::new(phys_w as f64, phys_h as f64));
                }
                self.last_drawable_size = (phys_w, phys_h);
            }
            let Some(drawable) = (unsafe { self.layer.nextDrawable() }) else {
                return false;
            };

            // Upload 800x600 XRGB8888 (little-endian BGRA8) directly into GPU texture
            let region = MTLRegion {
                origin: MTLOrigin { x: 0, y: 0, z: 0 },
                size: MTLSize {
                    width: SCREEN_WIDTH as usize,
                    height: SCREEN_HEIGHT as usize,
                    depth: 1,
                },
            };
            unsafe {
                if let Some(ptr) = NonNull::new(pixels_xrgb.as_ptr() as *mut c_void) {
                    self.texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                        region,
                        0,
                        ptr,
                        (SCREEN_WIDTH as usize) * 4,
                    );
                }
            }

            let Some(cmd_buf) = self.queue.commandBuffer() else {
                return false;
            };

            let pass_desc = MTLRenderPassDescriptor::renderPassDescriptor();
            unsafe {
                let att = pass_desc.colorAttachments().objectAtIndexedSubscript(0);
                let dst_tex = drawable.texture();
                att.setTexture(Some(&dst_tex));
                att.setLoadAction(MTLLoadAction::Clear);
                att.setStoreAction(MTLStoreAction::Store);
                att.setClearColor(MTLClearColor {
                    red: 0.0,
                    green: 0.0,
                    blue: 0.0,
                    alpha: 1.0,
                });
            }

            let Some(enc) = cmd_buf.renderCommandEncoderWithDescriptor(&pass_desc) else {
                return false;
            };

            let (vx, vy, vw, vh) = Self::aspect_viewport(phys_w as f64, phys_h as f64);
            enc.setViewport(MTLViewport {
                originX: vx,
                originY: vy,
                width: vw,
                height: vh,
                znear: 0.0,
                zfar: 1.0,
            });
            enc.setRenderPipelineState(&self.pipeline);
            unsafe {
                enc.setFragmentTexture_atIndex(Some(&self.texture), 0);
            }
            let params = ShaderParams {
                src_size: [SCREEN_WIDTH as f32, SCREEN_HEIGHT as f32],
                dst_size: [vw as f32, vh as f32],
                mode: self.mode as u32,
                sharpness: 1.0,
            };
            unsafe {
                if let Some(pptr) = NonNull::new(&params as *const ShaderParams as *mut c_void) {
                    enc.setFragmentBytes_length_atIndex(
                        pptr,
                        std::mem::size_of::<ShaderParams>(),
                        0,
                    );
                }
                enc.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
            }
            enc.endEncoding();

            let drawable_obj: &ProtocolObject<dyn objc2_metal::MTLDrawable> =
                ProtocolObject::from_ref(&*drawable);
            cmd_buf.presentDrawable(drawable_obj);
            cmd_buf.commit();
            true
        })
    }
}
