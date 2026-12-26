//! GPU colour conversion and scaling for hardware-decoded video: the D3D11 video processor turns
//! the decoder's NV12 texture (MSE; padded, e.g. 1920x1088) or the source reader's BGRA texture
//! (files) into a BGRA texture of the displayed size,
//! which is copied to a staging texture and read back for the renderer. Runs on the player
//! thread, outside arenas; every object is created from the decoder's own device.
//! A frame the renderer composites itself is converted straight into a shared texture
//! (share.rs, `blit`); `convert` reads it back for everything else.

use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_RATIONAL, DXGI_SAMPLE_DESC};

pub struct Vp {
    ctx: ID3D11DeviceContext,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    en: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    out: ID3D11Texture2D,
    staging: ID3D11Texture2D,
    /// Decoder frame size (input), the picture inside it (crop) and the converted size (output).
    input: (u32, u32),
    crop: (u32, u32),
    output: (u32, u32),
}

/// D3D11_VIDEO_PROCESSOR_COLOR_SPACE bits: YCbCr_Matrix (bit 2: 1 = BT.709) and
/// Nominal_Range (bits 4-5: 1 = 16-235). RGB output is full range (all bits 0).
const YCBCR_709_LIMITED: u32 = 1 << 2 | 1 << 4;
const YCBCR_601_LIMITED: u32 = 1 << 4;

impl Vp {
    /// A converter from the `crop` picture of `input` frames on `dev` (NV12, or BGRA when `rgb`)
    /// to BGRA frames of `output` size (scaled on the GPU).
    pub fn new(dev: &ID3D11Device, input: (u32, u32), crop: (u32, u32), output: (u32, u32), rgb: bool) -> Option<Vp> {
        // SAFETY: plain D3D11 object creation on a live device; descriptors are fully initialised.
        unsafe {
            let ctx = dev.GetImmediateContext().ok()?;
            let vdev: ID3D11VideoDevice = dev.cast().ok()?;
            let vctx: ID3D11VideoContext = ctx.cast().ok()?;
            let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: input.0,
                InputHeight: input.1,
                OutputFrameRate: rate,
                OutputWidth: output.0,
                OutputHeight: output.1,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let en = vdev.CreateVideoProcessorEnumerator(&desc).ok()?;
            let vp = vdev.CreateVideoProcessor(&en, 0).ok()?;
            let tex = |usage, bind: u32, cpu: u32| -> Option<ID3D11Texture2D> {
                let d = D3D11_TEXTURE2D_DESC {
                    Width: output.0,
                    Height: output.1,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: usage,
                    BindFlags: bind,
                    CPUAccessFlags: cpu,
                    MiscFlags: 0,
                };
                let mut t = None;
                dev.CreateTexture2D(&d, None, Some(&mut t)).ok()?;
                t
            };
            let out = tex(D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET.0 as u32, 0)?;
            let staging = tex(D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32)?;
            let matrix = if rgb { 0 } else if crop.1 >= 720 { YCBCR_709_LIMITED } else { YCBCR_601_LIMITED };
            vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: matrix });
            vctx.VideoProcessorSetOutputColorSpace(&vp, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 });
            vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            // The decoder pads its surfaces (1080 -> 1088): only the displayed area is the picture.
            let src = RECT { left: 0, top: 0, right: crop.0 as i32, bottom: crop.1 as i32 };
            vctx.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&src));
            let dst = RECT { left: 0, top: 0, right: output.0 as i32, bottom: output.1 as i32 };
            vctx.VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&dst));
            Some(Vp { ctx, vdev, vctx, en, vp, out, staging, input, crop, output })
        }
    }

    pub fn fits(&self, input: (u32, u32), crop: (u32, u32), output: (u32, u32)) -> bool {
        self.input == input && self.crop == crop && self.output == output
    }

    pub fn output(&self) -> (u32, u32) {
        self.output
    }

    /// Convert subresource `sub` of the decoder texture `tex` into `into` (BGRA, `output` size,
    /// render target), on the GPU.
    pub fn blit(&mut self, tex: &ID3D11Texture2D, sub: u32, into: &ID3D11Texture2D) -> Option<()> {
        // SAFETY: `tex` and `into` are live textures on our device; both views only live for
        // this call and the stream struct's COM pointer is released below.
        unsafe {
            let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut ov = None;
            self.vdev.CreateVideoProcessorOutputView(into, &self.en, &ovd, Some(&mut ov)).ok()?;
            let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: sub } },
            };
            let mut iv = None;
            self.vdev.CreateVideoProcessorInputView(tex, &self.en, &ivd, Some(&mut iv)).ok()?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: std::mem::ManuallyDrop::new(iv), ..Default::default() };
            let r = self.vctx.VideoProcessorBlt(&self.vp, ov.as_ref()?, 0, std::slice::from_ref(&stream));
            std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
            r.ok()
        }
    }

    /// Convert to top-down BGRA rows (a CPU copy: only when the frame cannot be shared).
    pub fn convert(&mut self, tex: &ID3D11Texture2D, sub: u32) -> Option<Vec<u8>> {
        let (w, h) = (self.output.0 as usize, self.output.1 as usize);
        let out = self.out.clone();
        self.blit(tex, sub, &out)?;
        // SAFETY: the mapped staging texture has `h` rows of RowPitch >= w * 4 bytes.
        unsafe {
            self.ctx.CopyResource(&self.staging, &self.out);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut m)).ok()?;
            // Rows appended straight from the mapping: one write pass, no zero-fill.
            let mut px = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                px.extend_from_slice(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), w * 4));
            }
            self.ctx.Unmap(&self.staging, 0);
            Some(px)
        }
    }
}
