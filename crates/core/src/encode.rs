use image::RgbaImage;
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, RateControlMode, SpsPpsStrategy, UsageType,
};
use openh264::formats::{RgbaSliceU8, YUVBuffer};
use openh264::OpenH264API;

#[derive(Debug, thiserror::Error)]
pub enum EncodeError {
    #[error("openh264: {0}")]
    OpenH264(String),
    #[error("videotoolbox: {0}")]
    VideoToolbox(String),
}

pub trait VideoEncoder {
    /// 输入 RGBA 帧，输出 Annex-B H.264（含起始码）。可能返回空 Vec（编码器跳帧）。
    fn encode(&mut self, frame: &RgbaImage) -> Result<Vec<u8>, EncodeError>;
    fn force_keyframe(&mut self);
    fn set_bitrate(&mut self, bps: u32);
    /// 统计日志中的后端标签（SW=OpenH264 软编，VT/MF=硬件编码器）。
    fn backend_label(&self) -> &'static str {
        "SW"
    }
}

/// 允许视频线程在运行期在不同后端（VideoToolbox / OpenH264）之间选择并擦除具体类型。
impl VideoEncoder for Box<dyn VideoEncoder> {
    fn encode(&mut self, frame: &RgbaImage) -> Result<Vec<u8>, EncodeError> {
        (**self).encode(frame)
    }
    fn force_keyframe(&mut self) {
        (**self).force_keyframe();
    }
    fn set_bitrate(&mut self, bps: u32) {
        (**self).set_bitrate(bps);
    }
    fn backend_label(&self) -> &'static str {
        (**self).backend_label()
    }
}

pub struct OpenH264Encoder {
    encoder: Encoder,
    yuv: YUVBuffer,
    dims: (u32, u32),
    fps: u32,
    bitrate: u32,
}

impl OpenH264Encoder {
    pub fn new(bitrate_bps: u32, fps: u32) -> Result<Self, EncodeError> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate_bps))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .rate_control_mode(RateControlMode::Bitrate)
            .usage_type(UsageType::ScreenContentRealTime)
            .sps_pps_strategy(SpsPpsStrategy::IncreasingId)
            // 开启帧跳过后 Bitrate 码控才真正生效（否则告警 bEnableFrameSkip=0,
            // bitrate can't be controlled ...）；带宽充足时不会误跳。
            .skip_frames(true);
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| EncodeError::OpenH264(e.to_string()))?;
        Ok(Self {
            encoder,
            yuv: YUVBuffer::new(2, 2),
            dims: (0, 0),
            fps,
            bitrate: bitrate_bps,
        })
    }
}

impl VideoEncoder for OpenH264Encoder {
    fn encode(&mut self, frame: &RgbaImage) -> Result<Vec<u8>, EncodeError> {
        // openh264 要求偶数宽高
        let w = frame.width() & !1;
        let h = frame.height() & !1;
        let cropped = if w != frame.width() || h != frame.height() {
            image::imageops::crop_imm(frame, 0, 0, w, h).to_image()
        } else {
            frame.clone()
        };
        if self.dims != (w, h) {
            if self.dims != (0, 0) {
                *self = Self::new(self.bitrate, self.fps)?;
            }
            self.yuv = YUVBuffer::new(w as usize, h as usize);
            self.dims = (w, h);
        }
        self.yuv
            .read_rgba8(RgbaSliceU8::new(cropped.as_raw(), (w as usize, h as usize)));
        let bs = self
            .encoder
            .encode(&self.yuv)
            .map_err(|e| EncodeError::OpenH264(e.to_string()))?;
        Ok(bs.to_vec())
    }

    fn force_keyframe(&mut self) {
        self.encoder.force_intra_frame();
    }

    fn set_bitrate(&mut self, bps: u32) {
        // openh264 安全 API 无动态 set_bitrate：重建编码器应用新码率（首帧刷新为 IDR）。
        if let Ok(enc) = OpenH264Encoder::new(bps, self.fps) {
            self.encoder = enc.encoder;
            self.bitrate = bps;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};
    use openh264::decoder::Decoder;
    use openh264::formats::YUVSource;
    use openh264::nal_units;

    fn test_frame(n: u32) -> RgbaImage {
        RgbaImage::from_fn(64, 64, |x, y| {
            Rgba([(x * 4) as u8, (y * 4) as u8, (n * 8) as u8, 255])
        })
    }

    #[test]
    fn first_frame_contains_sps_pps_idr_and_decodes() {
        let mut enc = OpenH264Encoder::new(1_000_000, 30).unwrap();
        let bitstream = enc.encode(&test_frame(0)).unwrap();
        // nal_units 保留 3 字节起始码（00 00 01），NAL 头在 n[3]
        let types: Vec<u8> = nal_units(&bitstream).map(|n| n[3] & 0x1F).collect();
        assert!(types.contains(&7), "missing SPS, got {types:?}");
        assert!(types.contains(&8), "missing PPS");
        assert!(types.contains(&5), "missing IDR");

        let mut dec = Decoder::new().unwrap();
        let mut decoded_dims = None;
        for nal in nal_units(&bitstream) {
            if let Ok(Some(yuv)) = dec.decode(nal) {
                decoded_dims = Some(yuv.dimensions());
            }
        }
        assert_eq!(decoded_dims, Some((64, 64)), "first frame should decode");
    }

    #[test]
    fn force_keyframe_produces_idr() {
        let mut enc = OpenH264Encoder::new(1_000_000, 30).unwrap();
        for i in 0..10 {
            enc.encode(&test_frame(i)).unwrap();
        }
        enc.force_keyframe();
        let bs = enc.encode(&test_frame(10)).unwrap();
        let types: Vec<u8> = nal_units(&bs).map(|n| n[3] & 0x1F).collect();
        assert!(types.contains(&5), "expected IDR after force_keyframe, got {types:?}");
    }

    #[test]
    fn odd_dimensions_are_cropped_to_even() {
        let mut enc = OpenH264Encoder::new(500_000, 30).unwrap();
        let odd = RgbaImage::from_fn(65, 65, |_, _| Rgba([10, 20, 30, 255]));
        let bs = enc.encode(&odd).unwrap();
        assert!(!bs.is_empty());
    }

    #[test]
    fn changing_dimensions_emits_new_parameter_sets() {
        let mut enc = OpenH264Encoder::new(1_000_000, 30).unwrap();
        enc.encode(&test_frame(0)).unwrap();
        let frame = RgbaImage::from_pixel(128, 96, Rgba([10, 20, 30, 255]));
        let data = enc.encode(&frame).unwrap();
        let types: Vec<u8> = nal_units(&data).map(|n| n[3] & 0x1f).collect();
        assert!(types.contains(&7) && types.contains(&8) && types.contains(&5));
    }

    #[test]
    fn set_bitrate_keeps_encoding_valid() {
        let mut enc = OpenH264Encoder::new(1_000_000, 30).unwrap();
        enc.encode(&test_frame(0)).unwrap();
        enc.set_bitrate(500_000);
        let bs = enc.encode(&test_frame(1)).unwrap();
        assert!(!bs.is_empty());
        let types: Vec<u8> = nal_units(&bs).map(|n| n[3] & 0x1F).collect();
        assert!(types.contains(&5), "rebuild should produce IDR, got {types:?}");
    }
}
