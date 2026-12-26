use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};

pub const SAMPLE_RATE: u32 = 48000;
pub const CHANNELS: usize = 2;
pub const FRAME_SAMPLES_PER_CH: usize = 960; // 20ms @48kHz
pub const FRAME_LEN: usize = FRAME_SAMPLES_PER_CH * CHANNELS; // 1920 交错

/// 将设备交错 PCM 连续转换为 48 kHz 双声道，保留跨回调的插值位置。
struct StereoResampler {
    rate: u64,
    channels: usize,
    index: u64,
    next_tick: u64,
    previous: Option<[f32; 2]>,
}

impl StereoResampler {
    fn new(rate: u32, channels: u16) -> Self {
        assert!(rate > 0 && channels > 0);
        Self { rate: rate as u64, channels: channels as usize, index: 0, next_tick: 0, previous: None }
    }

    fn convert(&mut self, samples: &[f32]) -> Vec<f32> {
        let mut out = Vec::new();
        for frame in samples.chunks_exact(self.channels) {
            let current = [frame[0], *frame.get(1).unwrap_or(&frame[0])];
            let tick = self.index * SAMPLE_RATE as u64;
            if let Some(previous) = self.previous {
                let start = tick - SAMPLE_RATE as u64;
                while self.next_tick <= tick {
                    let fraction = (self.next_tick - start) as f32 / SAMPLE_RATE as f32;
                    for ch in 0..2 {
                        out.push(previous[ch] + (current[ch] - previous[ch]) * fraction);
                    }
                    self.next_tick += self.rate;
                }
            } else {
                out.extend_from_slice(&current);
                self.next_tick = self.rate;
            }
            self.previous = Some(current);
            self.index += 1;
        }
        out
    }
}

/// 线程安全环形缓冲：捕获回调 push，音频线程 take_frame。
#[derive(Clone, Default)]
pub struct FrameBuffer {
    inner: Arc<Mutex<Vec<f32>>>,
}

impl FrameBuffer {
    pub fn push(&self, samples: &[f32]) {
        let mut buf = self.inner.lock().unwrap();
        buf.extend_from_slice(samples);
        let max = SAMPLE_RATE as usize * CHANNELS;
        if buf.len() > max {
            let drop = buf.len() - max;
            buf.drain(..drop);
        }
    }

    /// 取一帧（FRAME_LEN 交错样本）；不足补零。
    pub fn take_frame(&self) -> Vec<f32> {
        let mut buf = self.inner.lock().unwrap();
        let mut frame = vec![0f32; FRAME_LEN];
        let n = buf.len().min(FRAME_LEN);
        frame[..n].copy_from_slice(&buf[..n]);
        buf.drain(..n);
        frame
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("opus: {0}")]
    Opus(String),
    #[error("cpal: {0}")]
    Cpal(String),
    #[error("no audio device")]
    NoDevice,
}

pub struct OpusEncoder {
    enc: audiopus::coder::Encoder,
}

impl OpusEncoder {
    pub fn new() -> Result<Self, AudioError> {
        let mut enc = audiopus::coder::Encoder::new(
            audiopus::SampleRate::Hz48000,
            audiopus::Channels::Stereo,
            audiopus::Application::Audio,
        )
        .map_err(|e| AudioError::Opus(e.to_string()))?;
        enc.set_bitrate(audiopus::Bitrate::BitsPerSecond(64000))
            .map_err(|e| AudioError::Opus(e.to_string()))?;
        Ok(Self { enc })
    }

    pub fn encode(&self, pcm: &[f32]) -> Result<Vec<u8>, AudioError> {
        let mut out = [0u8; 4000];
        let n = self
            .enc
            .encode_float(pcm, &mut out)
            .map_err(|e| AudioError::Opus(e.to_string()))?;
        Ok(out[..n].to_vec())
    }
}

pub struct LoopbackCapture {
    _stream: cpal::Stream,
}

impl LoopbackCapture {
    fn stream<T>(
        device: &cpal::Device,
        config: StreamConfig,
        buffer: FrameBuffer,
    ) -> Result<cpal::Stream, AudioError>
    where
        T: SizedSample + Copy,
        f32: FromSample<T>,
    {
        let mut resampler = StereoResampler::new(config.sample_rate, config.channels);
        device.build_input_stream(
            config,
            move |data: &[T], _| {
                let samples: Vec<f32> = data.iter().map(|s| s.to_sample::<f32>()).collect();
                buffer.push(&resampler.convert(&samples));
            },
            |err| eprintln!("audio capture error: {err}"),
            None,
        ).map_err(|e| AudioError::Cpal(e.to_string()))
    }

    /// 对默认输出设备建 input stream（WASAPI 环回），回调推入 FrameBuffer。
    pub fn start(buffer: FrameBuffer) -> Result<Self, AudioError> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or(AudioError::NoDevice)?;
        let supported = device
            .default_output_config()
            .map_err(|e| AudioError::Cpal(e.to_string()))?;
        let config = supported.config();
        if config.sample_rate == 0 || config.channels == 0 {
            return Err(AudioError::Cpal("invalid device format".into()));
        }
        let stream = match supported.sample_format() {
            SampleFormat::F32 => Self::stream::<f32>(&device, config, buffer),
            SampleFormat::I16 => Self::stream::<i16>(&device, config, buffer),
            SampleFormat::U16 => Self::stream::<u16>(&device, config, buffer),
            format => Err(AudioError::Cpal(format!("unsupported sample format: {format}"))),
        }?;
        stream.play().map_err(|e| AudioError::Cpal(e.to_string()))?;
        Ok(Self { _stream: stream })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_is_continuous_across_callbacks() {
        let input: Vec<f32> = (0..4410).map(|i| i as f32 / 4410.0).collect();
        let whole = StereoResampler::new(44100, 1).convert(&input);
        let mut resampler = StereoResampler::new(44100, 1);
        let chunked: Vec<f32> = input.chunks(137).flat_map(|c| resampler.convert(c)).collect();
        assert_eq!(whole, chunked);
        assert!((whole.len() as i64 - 9600).abs() <= 2);
        assert!(whole.chunks_exact(2).all(|frame| frame[0] == frame[1]));
    }

    #[test]
    fn stereo_48k_preserves_samples() {
        let input = [0.1, -0.2, 0.3, -0.4];
        assert_eq!(StereoResampler::new(48000, 2).convert(&input), input);
    }

    #[test]
    fn frame_buffer_pads_short_frame() {
        let fb = FrameBuffer::default();
        fb.push(&[0.5f32; 100]);
        let frame = fb.take_frame();
        assert_eq!(frame.len(), FRAME_LEN);
        assert_eq!(frame[0], 0.5);
        assert_eq!(frame[100], 0.0);
        assert_eq!(fb.take_frame(), vec![0f32; FRAME_LEN]);
    }

    #[test]
    fn frame_buffer_drains_exact() {
        let fb = FrameBuffer::default();
        fb.push(&vec![0.1f32; FRAME_LEN * 2]);
        let f1 = fb.take_frame();
        let f2 = fb.take_frame();
        assert_eq!(f1.len(), FRAME_LEN);
        assert_eq!(f2.len(), FRAME_LEN);
        assert_eq!(fb.take_frame(), vec![0f32; FRAME_LEN]);
    }

    #[test]
    fn opus_sine_roundtrip_non_silent() {
        let enc = OpusEncoder::new().unwrap();
        let pcm: Vec<f32> = (0..FRAME_LEN)
            .map(|i| {
                let t = (i / CHANNELS) as f32 / SAMPLE_RATE as f32;
                (t * 440.0 * 2.0 * std::f32::consts::PI).sin() * 0.5
            })
            .collect();
        let packet = enc.encode(&pcm).unwrap();
        assert!(!packet.is_empty());

        let mut dec = audiopus::coder::Decoder::new(
            audiopus::SampleRate::Hz48000,
            audiopus::Channels::Stereo,
        )
        .unwrap();
        let mut out = vec![0f32; FRAME_LEN];
        let n = dec.decode_float(Some(&packet), &mut out, false).unwrap();
        assert!(n > 0);
        let energy: f32 = out.iter().map(|s| s * s).sum();
        assert!(energy > 0.01, "decoded audio should be non-silent, energy={energy}");
    }
}
