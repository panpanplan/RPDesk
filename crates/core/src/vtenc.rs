//! macOS VideoToolbox 硬件 H.264 编码器。
//!
//! 输入 RGBA8 帧 → 每帧上传到复用的 BGRA [`IOSurface`]（仅一次通道交换拷贝）→
//! 硬编同步输出 AVCC（4 字节大端长度前缀）NAL → 转换为链路统一的 Annex-B
//! （00 00 00 01 起始码），并在 IDR 前补 SPS/PPS。
//!
//! 编码器在分辨率变化或码率重建时重新创建 session；重建后首帧强制 IDR。

use std::borrow::Cow;

use apple_cf::cm::CMTime;
use apple_cf::iosurface::{IOSurface, IOSurfaceLockOptions};
use image::RgbaImage;
use videotoolbox::compression::{CompressionSession, EncodedFrame, FrameProperties};
use videotoolbox::session::Codec;

use crate::encode::{EncodeError, VideoEncoder};

/// VideoToolbox 硬编后端。所有方法只在拥有它的视频线程内调用（session 为 !Sync）。
pub struct VideoToolboxEncoder {
    session: CompressionSession,
    surface: IOSurface,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    pts: i64,
    force_key: bool,
    /// AVCC NAL 长度字段字节数（通常 4），从 format description 读取。
    nal_length_size: usize,
    /// 缓存的 Annex-B SPS/PPS（含起始码），每个 IDR 前重放。
    parameter_sets: Vec<u8>,
}

impl VideoToolboxEncoder {
    pub fn new(width: u32, height: u32, fps: u32, bitrate: u32) -> Result<Self, EncodeError> {
        let width = width.max(2) & !1;
        let height = height.max(2) & !1;
        let fps = fps.max(1);
        let surface = create_surface(width, height)?;
        let session = build_session(width, height, fps, bitrate)?;
        Ok(Self {
            session,
            surface,
            width,
            height,
            fps,
            bitrate,
            pts: 0,
            // 首帧强制 IDR，确保 WebRTC 端立刻可解码。
            force_key: true,
            nal_length_size: 4,
            parameter_sets: Vec::new(),
        })
    }

    fn reconfigure(&mut self, width: u32, height: u32) -> Result<(), EncodeError> {
        let width = width & !1;
        let height = height & !1;
        self.surface = create_surface(width, height)?;
        self.session = build_session(width, height, self.fps, self.bitrate)?;
        self.width = width;
        self.height = height;
        self.pts = 0;
        self.force_key = true;
        self.parameter_sets.clear();
        Ok(())
    }

    /// RGBA8 → BGRA IOSurface。按 surface 实际 bytes_per_row 逐行拷贝，兼容行填充。
    fn upload(&self, frame: &RgbaImage) -> Result<(), EncodeError> {
        let w = self.width as usize;
        let h = self.height as usize;
        if frame.width() as usize != w || frame.height() as usize != h {
            return Err(EncodeError::VideoToolbox(format!(
                "frame {}x{} does not match surface {}x{}",
                frame.width(),
                frame.height(),
                w,
                h
            )));
        }
        let bpr = self.surface.bytes_per_row();
        let mut guard = self
            .surface
            .lock(IOSurfaceLockOptions::NONE)
            .map_err(|code| EncodeError::VideoToolbox(format!("IOSurface lock failed: {code}")))?;
        // SAFETY: lock 期间独占 surface 分配；guard 在本函数结束时 drop 解锁。
        let dst = unsafe { guard.as_slice_mut() }.ok_or_else(|| {
            EncodeError::VideoToolbox("IOSurface mapped buffer unavailable".into())
        })?;
        let src = frame.as_raw();
        for y in 0..h {
            let src_row = &src[y * w * 4..(y + 1) * w * 4];
            let dst_row = &mut dst[y * bpr..y * bpr + w * 4];
            for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                // R/B 交换；采集帧 alpha 通常为 255，直接写不透明。
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 255;
            }
        }
        Ok(())
    }

    /// 从 format description 缓存 SPS/PPS（原始 NAL，无起始码），并把 AVCC 帧转 Annex-B。
    fn convert(&mut self, encoded: &EncodedFrame) -> Vec<u8> {
        if let Some(sample_buffer) = encoded.cm_sample_buffer() {
            if let Some(description) = sample_buffer.format_description() {
                if let Ok(sets) = description.video_parameter_sets() {
                    self.nal_length_size = sets.nal_unit_header_length.max(1) as usize;
                    let mut annex = Vec::new();
                    for parameter_set in &sets.parameter_sets {
                        annex.extend_from_slice(&[0, 0, 0, 1]);
                        annex.extend_from_slice(parameter_set);
                    }
                    if !annex.is_empty() {
                        self.parameter_sets = annex;
                    }
                }
            }
        }

        let raw = &encoded.data;
        let n = self.nal_length_size;
        let mut out = Vec::with_capacity(raw.len() + raw.len() / 16 + 32);
        let mut has_inband_parameter_sets = false;
        let mut has_idr = false;
        let mut i = 0usize;
        while n > 0 && i.checked_add(n).is_some_and(|end| end <= raw.len()) {
            let length = match n {
                1 => raw[i] as usize,
                2 => u16::from_be_bytes([raw[i], raw[i + 1]]) as usize,
                4 => u32::from_be_bytes(raw[i..i + 4].try_into().unwrap_or([0; 4])) as usize,
                _ => break,
            };
            i += n;
            if length == 0 || i + length > raw.len() {
                break;
            }
            let nal = &raw[i..i + length];
            let nal_type = nal[0] & 0x1f;
            match nal_type {
                5 => has_idr = true,
                7 | 8 => has_inband_parameter_sets = true,
                _ => {}
            }
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
            i += length;
        }

        // 仅 IDR 前补参数集；若编码器已在帧内带 SPS/PPS 则不重复。
        if has_idr && !has_inband_parameter_sets && !self.parameter_sets.is_empty() {
            let mut full = self.parameter_sets.clone();
            full.extend_from_slice(&out);
            full
        } else {
            out
        }
    }
}

impl VideoEncoder for VideoToolboxEncoder {
    fn encode(&mut self, frame: &RgbaImage) -> Result<Vec<u8>, EncodeError> {
        // 与 OpenH264 后端一致：偶数尺寸，奇数宽高裁掉最后一行/列。
        let width = frame.width() & !1;
        let height = frame.height() & !1;
        let frame: Cow<'_, RgbaImage> = if width != frame.width() || height != frame.height() {
            Cow::Owned(image::imageops::crop_imm(frame, 0, 0, width, height).to_image())
        } else {
            Cow::Borrowed(frame)
        };
        if (width, height) != (self.width, self.height) {
            self.reconfigure(width, height)?;
        }
        self.upload(frame.as_ref())?;

        let properties = if self.force_key {
            FrameProperties::new().with_force_key_frame(true)
        } else {
            FrameProperties::new()
        };
        self.force_key = false;

        let presentation_time = CMTime::new(self.pts, self.fps as i32);
        self.pts += 1;
        let encoded = self
            .session
            .encode_with_properties(&self.surface, presentation_time, properties)
            .map_err(|e| EncodeError::VideoToolbox(e.to_string()))?;
        if encoded.data.is_empty() {
            // 编码器丢帧（info_flags 含 dropped）。
            return Ok(Vec::new());
        }
        Ok(self.convert(&encoded))
    }

    fn force_keyframe(&mut self) {
        self.force_key = true;
    }

    fn backend_label(&self) -> &'static str {
        "VT"
    }

    fn set_bitrate(&mut self, bps: u32) {
        // 安全绑定未暴露运行期 AverageBitRate setter；重建 session 应用新码率，
        // 下一帧强制 IDR（与 OpenH264 后端 set_bitrate 语义一致）。
        if bps == 0 || bps == self.bitrate {
            return;
        }
        if let Ok(session) = build_session(self.width, self.height, self.fps, bps) {
            self.session = session;
            self.bitrate = bps;
            self.force_key = true;
        }
    }
}

fn create_surface(width: u32, height: u32) -> Result<IOSurface, EncodeError> {
    IOSurface::create(
        width as usize,
        height as usize,
        u32::from_be_bytes(*b"BGRA"),
        4,
    )
    .ok_or_else(|| EncodeError::VideoToolbox("IOSurface::create returned null".into()))
}

fn build_session(
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
) -> Result<CompressionSession, EncodeError> {
    CompressionSession::builder(width as i32, height as i32, Codec::H264)
        .with_real_time(true)
        .with_average_bit_rate(bitrate as i32)
        .with_expected_frame_rate(fps as f64)
        // 与软编兜底关键帧安全网对齐：10s 一个 IDR。
        .with_max_keyframe_interval((fps.max(1) * 10) as i32)
        .build()
        .map_err(|e| EncodeError::VideoToolbox(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openh264::decoder::Decoder;
    use openh264::formats::YUVSource;
    use openh264::nal_units;

    fn frame(n: u32) -> RgbaImage {
        RgbaImage::from_fn(128, 96, |x, y| {
            image::Rgba([(x * 2 + n) as u8, (y * 2) as u8, ((x + y + n) % 256) as u8, 255])
        })
    }

    #[test]
    fn vt_encodes_annexb_that_openh264_decodes() {
        let mut enc = match VideoToolboxEncoder::new(128, 96, 30, 2_000_000) {
            Ok(enc) => enc,
            Err(e) => {
                eprintln!("VideoToolbox unavailable in this environment: {e}");
                return;
            }
        };
        let bitstream = enc.encode(&frame(0)).expect("first VT frame");
        assert!(!bitstream.is_empty(), "VT produced empty first frame");

        let types: Vec<u8> = nal_units(&bitstream).map(|n| n[3] & 0x1f).collect();
        assert!(types.contains(&7), "missing SPS, got {types:?}");
        assert!(types.contains(&8), "missing PPS, got {types:?}");
        assert!(types.contains(&5), "missing IDR, got {types:?}");

        // 后续 P 帧 + 强制 IDR
        for i in 1..10 {
            let _ = enc.encode(&frame(i));
        }
        enc.force_keyframe();
        let keyframe = enc.encode(&frame(10)).expect("forced keyframe");
        let ktypes: Vec<u8> = nal_units(&keyframe).map(|n| n[3] & 0x1f).collect();
        assert!(ktypes.contains(&5), "expected IDR after force, got {ktypes:?}");

        // OpenH264 解码回环：证明 AVCC→Annex-B 转换与参数集重放正确。
        let mut decoder = Decoder::new().expect("openh264 decoder");
        let mut dims = None;
        for nal in nal_units(&bitstream).chain(nal_units(&keyframe)) {
            if let Ok(Some(yuv)) = decoder.decode(nal) {
                dims = Some(yuv.dimensions());
            }
        }
        assert_eq!(dims, Some((128, 96)), "VT stream should decode to source dims");
    }

    #[test]
    fn vt_reconfigures_on_dimension_change() {
        let mut enc = match VideoToolboxEncoder::new(128, 96, 30, 2_000_000) {
            Ok(enc) => enc,
            Err(e) => {
                eprintln!("VideoToolbox unavailable in this environment: {e}");
                return;
            }
        };
        let first = enc.encode(&frame(0)).unwrap();
        assert!(!first.is_empty());
        let bigger = RgbaImage::from_pixel(160, 120, image::Rgba([10, 20, 30, 255]));
        let changed = enc.encode(&bigger).expect("reconfigured frame");
        let types: Vec<u8> = nal_units(&changed).map(|n| n[3] & 0x1f).collect();
        assert!(types.contains(&5), "reconfigure should emit IDR, got {types:?}");

        let mut decoder = Decoder::new().unwrap();
        let mut dims = None;
        for nal in nal_units(&changed) {
            if let Ok(Some(yuv)) = decoder.decode(nal) {
                dims = Some(yuv.dimensions());
            }
        }
        assert_eq!(dims, Some((160, 120)));
    }
}
