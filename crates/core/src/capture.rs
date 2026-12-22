use image::RgbaImage;
use xcap::Monitor;

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("no monitor found")]
    NoMonitor,
    #[error("xcap: {0}")]
    Xcap(String),
}

/// 注意：xcap 的 Monitor 含平台句柄，不是 Send——捕获器必须在使用它的线程内创建。
pub trait Capture {
    fn size(&self) -> Result<(u32, u32), CaptureError>;
    fn capture(&mut self) -> Result<RgbaImage, CaptureError>;
}

pub struct XcapCapture {
    monitor: Monitor,
}

impl XcapCapture {
    pub fn primary() -> Result<Self, CaptureError> {
        let monitors = Monitor::all().map_err(|e| CaptureError::Xcap(e.to_string()))?;
        let monitor = monitors.into_iter().next().ok_or(CaptureError::NoMonitor)?;
        Ok(Self { monitor })
    }
}

impl Capture for XcapCapture {
    fn size(&self) -> Result<(u32, u32), CaptureError> {
        let w = self.monitor.width().map_err(|e| CaptureError::Xcap(e.to_string()))?;
        let h = self.monitor.height().map_err(|e| CaptureError::Xcap(e.to_string()))?;
        Ok((w, h))
    }

    fn capture(&mut self) -> Result<RgbaImage, CaptureError> {
        self.monitor
            .capture_image()
            .map_err(|e| CaptureError::Xcap(e.to_string()))
    }
}

/// 只查询主屏尺寸（创建后即丢弃 Monitor，可跨线程调用）。
pub fn primary_size() -> Result<(u32, u32), CaptureError> {
    XcapCapture::primary()?.size()
}

/// 把任意捕获源缩放到目标分辨率（画质档位用）。输入坐标映射仍按真实屏幕尺寸。
pub struct ScaledCapture<C: Capture> {
    inner: C,
    target: (u32, u32),
}

impl<C: Capture> ScaledCapture<C> {
    pub fn new(inner: C, target: (u32, u32)) -> Self {
        Self { inner, target }
    }
}

impl<C: Capture> Capture for ScaledCapture<C> {
    fn size(&self) -> Result<(u32, u32), CaptureError> {
        Ok(self.target)
    }

    fn capture(&mut self) -> Result<RgbaImage, CaptureError> {
        let img = self.inner.capture()?;
        if (img.width(), img.height()) == self.target {
            return Ok(img);
        }
        Ok(image::imageops::resize(
            &img,
            self.target.0,
            self.target.1,
            image::imageops::FilterType::Triangle,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_primary_returns_nonempty_image() {
        let mut cap = XcapCapture::primary().unwrap();
        let (w, h) = cap.size().unwrap();
        assert!(w > 0 && h > 0);
        let img = cap.capture().unwrap();
        assert_eq!(img.width(), w);
        assert_eq!(img.height(), h);
    }

    struct FixedCapture;
    impl Capture for FixedCapture {
        fn size(&self) -> Result<(u32, u32), CaptureError> {
            Ok((100, 100))
        }
        fn capture(&mut self) -> Result<RgbaImage, CaptureError> {
            Ok(RgbaImage::from_pixel(100, 100, image::Rgba([1, 2, 3, 255])))
        }
    }

    #[test]
    fn scaled_capture_resizes_to_target() {
        let mut cap = ScaledCapture::new(FixedCapture, (50, 40));
        assert_eq!(cap.size().unwrap(), (50, 40));
        let img = cap.capture().unwrap();
        assert_eq!((img.width(), img.height()), (50, 40));
    }
}