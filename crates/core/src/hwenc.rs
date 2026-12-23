//! MediaFoundation 异步硬件 H.264 编码器（事件驱动，非阻塞）。
//! 流程沿用 examples/mf_spike.rs 已验证的回环：硬件 MFT 一律异步，
//! 用 MF_EVENT_FLAG_NO_WAIT 轮询事件（阻塞 GetEvent 会挂死）；首帧输出
//! MF_E_TRANSFORM_STREAM_CHANGE 时重协商输出类型后回事件循环等下一个
//! HaveOutput（异步 MFT 不能立即重试 ProcessOutput，否则 E_UNEXPECTED）。
//! ICodecAPI 的 typed SetValue/VARIANT 被 Win32_System_Ole feature 门禁
//! （本 crate 未启用），force_keyframe/set_bitrate 按 vtable 槽位 best-effort
//! 直调（槽序已对照 windows-0.62.2 ICodecAPI_Vtbl 源码确认）。
use windows::core::{Error, GUID, HRESULT, Interface};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;

#[derive(Debug, thiserror::Error)]
pub enum HwError {
    #[error("no hardware encoder")]
    NoHardware,
    #[error("mf: {0}")]
    Mf(String),
}

impl From<Error> for HwError {
    fn from(e: Error) -> Self {
        HwError::Mf(e.to_string())
    }
}

#[derive(Debug, PartialEq)]
pub enum MfEvent {
    NeedInput,
    HaveOutput,
    NoEvent,
    Other,
}

/// 异步硬件 H.264 编码器（线程内独占，!Send）。事件驱动。
pub struct MfEncoder {
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    w: u32,
    h: u32,
    fps: u32,
    frame_index: u64,
}

impl MfEncoder {
    /// 枚举硬件→配置→START_OF_STREAM。无硬件返 NoHardware。
    pub fn new(w: u32, h: u32, fps: u32, bitrate: u32) -> Result<Self, HwError> {
        unsafe {
            // CoInitializeEx 返回 HRESULT（非 Result），需 .ok()?；S_FALSE（已初始化）也算成功
            CoInitializeEx(Some(std::ptr::null()), COINIT_MULTITHREADED).ok()?;
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            let r = Self::init(w, h, fps, bitrate);
            if r.is_err() {
                let _ = MFShutdown();
            }
            r
        }
    }

    /// spike main 的初始化段：枚举硬件 MFT、解锁异步、设输出/输入类型、开流。
    unsafe fn init(w: u32, h: u32, fps: u32, bitrate: u32) -> Result<Self, HwError> {
        // 枚举硬件编码器：MFTEnumEx 需要 MFT_REGISTER_TYPE_INFO（不是 IMFMediaType）
        let out_reg = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&out_reg),
            &mut activates,
            &mut count,
        )?;
        if count == 0 {
            return Err(HwError::NoHardware);
        }
        let activate = (*activates).clone().unwrap();
        // 释放枚举数组（spike 一次性运行未释放；编码器可重复创建，需清理）
        for i in 0..count as usize {
            *activates.add(i) = None;
        }
        CoTaskMemFree(Some(activates as *const core::ffi::c_void));
        let transform: IMFTransform = activate.ActivateObject()?;

        // 异步 MFT 必须先解锁，再设置类型
        let attrs = transform.GetAttributes()?;
        attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        let events: IMFMediaEventGenerator = transform.cast()?;

        // 输出类型 H264。windows 0.62 无 MFSetAttributeSize/Ratio，手动打包 UINT64
        // （高 32 位=宽/分子，低 32 位=高/分母）
        let out = MFCreateMediaType()?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        out.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
        out.SetUINT64(&MF_MT_FRAME_RATE, (fps as u64) << 32 | 1u64)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)?;
        transform.SetOutputType(0, &out, 0)?;

        // 输入类型 NV12
        let inp = MFCreateMediaType()?;
        inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        inp.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
        inp.SetUINT64(&MF_MT_FRAME_RATE, (fps as u64) << 32 | 1u64)?;
        inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        transform.SetInputType(0, &inp, 0)?;

        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

        Ok(Self {
            transform,
            events,
            w,
            h,
            fps,
            frame_index: 0,
        })
    }

    /// 非阻塞取一个事件；无事件（MF_E_NO_EVENTS_AVAILABLE）返 NoEvent。
    pub fn next_event(&self) -> Result<MfEvent, HwError> {
        unsafe {
            let ev = match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                Ok(ev) => ev,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(MfEvent::NoEvent),
                Err(e) => return Err(e.into()),
            };
            // GetType 返回 u32，而 METransform* 常量是 MF_EVENT_TYPE(i32)，需 as u32
            let ty = ev.GetType()?;
            Ok(if ty == METransformNeedInput.0 as u32 {
                MfEvent::NeedInput
            } else if ty == METransformHaveOutput.0 as u32 {
                MfEvent::HaveOutput
            } else {
                MfEvent::Other
            })
        }
    }

    /// NeedInput 时喂一帧 NV12（系统内存样本）。时间戳按 fps 递增。
    pub fn process_input(&mut self, nv12: &[u8]) -> Result<(), HwError> {
        let expect = (self.w * self.h * 3 / 2) as usize;
        if nv12.len() != expect {
            return Err(HwError::Mf(format!(
                "nv12 size {} != expected {expect}",
                nv12.len()
            )));
        }
        unsafe {
            let sample = MFCreateSample()?;
            let buf = MFCreateMemoryBuffer(nv12.len() as u32)?;
            // Lock 签名是 *mut *mut u8（不是 PSTR）
            let mut ptr: *mut u8 = std::ptr::null_mut();
            buf.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, nv12.len());
            buf.Unlock()?;
            buf.SetCurrentLength(nv12.len() as u32)?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime(self.frame_index as i64 * 10_000_000 / self.fps as i64)?;
            self.frame_index += 1;
            self.transform.ProcessInput(0, &sample, 0)?;
        }
        Ok(())
    }

    /// HaveOutput 时取一次码流。流变化重协商后返 Ok(None) 回事件循环（不能立即
    /// 重试 ProcessOutput）；需更多输入返 Ok(None)；成功返 Ok(Some(annexb))。
    /// pSample/pEvents 是 ManuallyDrop，take 成 owned 值随作用域释放，避免输出缓冲耗尽。
    pub fn process_output(&self) -> Result<Option<Vec<u8>>, HwError> {
        unsafe {
            let mut out_buf = MFT_OUTPUT_DATA_BUFFER::default();
            let mut status = 0u32;
            // 必须把 out_buf 本体借给 ProcessOutput（传 clone 会填到临时量，读不到样本）
            let hr = self
                .transform
                .ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status);
            let sample = std::mem::ManuallyDrop::take(&mut out_buf.pSample);
            let _events = std::mem::ManuallyDrop::take(&mut out_buf.pEvents);
            match hr {
                Ok(()) => {
                    let mut bytes = None;
                    if let Some(s) = sample.as_ref() {
                        let buf = s.ConvertToContiguousBuffer()?;
                        let mut ptr: *mut u8 = std::ptr::null_mut();
                        let mut len = 0u32;
                        buf.Lock(&mut ptr, None, Some(&mut len))?;
                        bytes = Some(std::slice::from_raw_parts(ptr, len as usize).to_vec());
                        buf.Unlock()?;
                    }
                    Ok(bytes)
                }
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    renegotiate_output(&self.transform)?;
                    Ok(None)
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
                Err(e) => Err(e.into()),
            }
        }
    }

    /// 强制下一个输出为关键帧（ICodecAPI CODECAPI_AVEncVideoForceKeyFrame，VT_UI4=1）。
    /// best-effort：QI/SetValue 失败时静默忽略。
    pub fn force_keyframe(&self) {
        unsafe {
            codec_set_ui4(&self.transform, &CODECAPI_AVEncVideoForceKeyFrame, 1);
        }
    }

    /// 动态码率（ICodecAPI CODECAPI_AVEncCommonMeanBitRate，VT_UI4=bps）。
    /// best-effort：QI/SetValue 失败时静默忽略。
    pub fn set_bitrate(&self, bps: u32) {
        unsafe {
            codec_set_ui4(&self.transform, &CODECAPI_AVEncCommonMeanBitRate, bps);
        }
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

/// 硬件 MFT 首帧输出常返回 MF_E_TRANSFORM_STREAM_CHANGE：需从 GetOutputAvailableType
/// 重新协商输出类型。枚举可用类型，取第一个 SetOutputType 成功的。
unsafe fn renegotiate_output(transform: &IMFTransform) -> windows::core::Result<()> {
    let mut i = 0u32;
    loop {
        let t = match transform.GetOutputAvailableType(0, i) {
            Ok(t) => t,
            Err(_) => break,
        };
        if transform.SetOutputType(0, &t, 0).is_ok() {
            return Ok(());
        }
        i += 1;
    }
    Err(Error::from_hresult(MF_E_TRANSFORM_STREAM_CHANGE))
}

/// VT_UI4 VARIANT 的最小 ABI 布局。windows-0.62 的 VARIANT 类型被
/// Win32_System_Ole feature 门禁（未启用），按 Win32 ABI 手工构造：
/// 8 字节头（vt + 3 个 reserved）+ 8 字节 union，VT_UI4=19，ulVal 在偏移 8。
/// 字段由 COM 侧按指针读取，Rust 侧只写。
#[repr(C, align(8))]
#[allow(dead_code)]
struct VariantUi4 {
    vt: u16,
    reserved: [u16; 3],
    ul_val: u32,
    padding: u32,
}

/// best-effort 调 ICodecAPI::SetValue(VT_UI4)。typed SetValue 被 Win32_System_Ole
/// 门禁不可用，按 vtable 槽位直调：IUnknown 3 槽 + IsSupported/IsModifiable/
/// GetParameterRange/GetParameterValues/GetDefaultValue/GetValue 6 槽，SetValue
/// 在第 9 槽（已对照 windows-0.62.2 ICodecAPI_Vtbl 源码确认）。失败返 false。
unsafe fn codec_set_ui4(transform: &IMFTransform, api: &GUID, value: u32) -> bool {
    let Ok(codec) = transform.cast::<ICodecAPI>() else {
        return false;
    };
    let this = Interface::as_raw(&codec);
    let vtbl = *(this as *const *const usize);
    let set_value: unsafe extern "system" fn(
        *mut core::ffi::c_void,
        *const GUID,
        *const VariantUi4,
    ) -> HRESULT = std::mem::transmute(*vtbl.add(9));
    let var = VariantUi4 {
        vt: 19, // VT_UI4
        reserved: [0; 3],
        ul_val: value,
        padding: 0,
    };
    set_value(this, api, &var).is_ok()
}
