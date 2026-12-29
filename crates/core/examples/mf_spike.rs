//! Task 0 spike：MediaFoundation 异步硬件 H.264 编码回环验证（门禁）。
//! 硬件 MFT 一律异步（事件驱动 IMFMediaEventGenerator）；同步 CLSID_CMSH264EncoderMFT 是软编。
//! windows crate 0.62 的 COM 签名以编译/运行迭代为准（本文件已按实际签名修正）。
//! 关键运行时修正：硬件 MFT 首帧 ProcessOutput 返回 MF_E_TRANSFORM_STREAM_CHANGE，
//! 需从 GetOutputAvailableType 重新协商输出类型，然后回事件循环等下一个 HaveOutput
//! （异步 MFT 不能立即重试 ProcessOutput，否则 E_UNEXPECTED）。

// Windows 专用示例：整体放入门控模块，非 Windows 平台由文件末尾的桩 main 接管。
#[cfg(target_os = "windows")]
mod windows_only {
use windows::core::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;

const W: u32 = 1920;
const H: u32 = 1080;

pub fn main() -> Result<()> {
    unsafe {
        // CoInitializeEx 返回 HRESULT（非 Result），需 .ok()?；S_FALSE（已初始化）也算成功
        CoInitializeEx(Some(std::ptr::null()), COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;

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
            println!("NO_HARDWARE_ENCODER");
            MFShutdown()?;
            return Ok(());
        }
        let activate = (*activates).clone().unwrap();
        let transform: IMFTransform = activate.ActivateObject()?;
        println!("hardware encoder activated, count={count}");

        // 异步 MFT 必须先解锁，再设置类型
        let attrs = transform.GetAttributes()?;
        attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        let events: IMFMediaEventGenerator = transform.cast()?;

        // 输出类型 H264。windows 0.62 无 MFSetAttributeSize/Ratio，手动打包 UINT64
        // （高 32 位=宽/分子，低 32 位=高/分母）
        let out = MFCreateMediaType()?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        out.SetUINT64(&MF_MT_FRAME_SIZE, ((W as u64) << 32) | H as u64)?;
        out.SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1u64)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, 4_000_000)?;
        out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)?;
        transform.SetOutputType(0, &out, 0)?;

        // 输入类型 NV12
        let inp = MFCreateMediaType()?;
        inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        inp.SetUINT64(&MF_MT_FRAME_SIZE, ((W as u64) << 32) | H as u64)?;
        inp.SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1u64)?;
        inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        transform.SetInputType(0, &inp, 0)?;

        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

        let nv12 = make_nv12(W, H);
        let mut annexb: Vec<u8> = Vec::new();
        let mut fed = 0u32;
        let mut got = 0u32;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while got < 5 && std::time::Instant::now() < deadline {
            // 非阻塞轮询 + deadline，避免 GetEvent 阻塞导致死等
            let ev = match poll_event(&events)? {
                Some(ev) => ev,
                None => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                    continue;
                }
            };
            // GetType 返回 u32，而 METransform* 常量是 MF_EVENT_TYPE(i32)，需 as u32
            let ty = ev.GetType()?;
            if ty == METransformNeedInput.0 as u32 {
                feed_frame(&transform, &nv12, fed)?;
                fed += 1;
            } else if ty == METransformHaveOutput.0 as u32 {
                if let Some(bytes) = drain_output(&transform)? {
                    annexb.extend_from_slice(&bytes);
                    got += 1;
                }
            }
        }
        println!("fed={fed} got={got} annexb_bytes={}", annexb.len());

        // 软解回环：MF 输出应能被 openh264 解码
        let mut dec = openh264::decoder::Decoder::new().unwrap();
        let mut decoded = 0;
        for nal in openh264::nal_units(&annexb) {
            if let Ok(Some(_)) = dec.decode(nal) {
                decoded += 1;
            }
        }
        println!("decoded_frames={decoded}");
        assert!(decoded > 0, "MF output should decode");

        // 计时吞吐：再喂 N 帧，量化 ms/frame（门禁 ≤33ms/帧）
        let n = 90u32;
        let mut tfed = 0u32;
        let mut tgot = 0u32;
        let start = std::time::Instant::now();
        let tdeadline = start + std::time::Duration::from_secs(30);
        while tgot < n && std::time::Instant::now() < tdeadline {
            let ev = match poll_event(&events)? {
                Some(ev) => ev,
                None => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
            };
            let ty = ev.GetType()?;
            if ty == METransformNeedInput.0 as u32 {
                feed_frame(&transform, &nv12, fed + tfed)?;
                tfed += 1;
            } else if ty == METransformHaveOutput.0 as u32 {
                if drain_output(&transform)?.is_some() {
                    tgot += 1;
                }
            }
        }
        let elapsed = start.elapsed();
        if tgot > 0 {
            println!(
                "timing: {tgot} frames in {:?} => {:.2} ms/frame, {:.1} fps",
                elapsed,
                elapsed.as_secs_f64() * 1000.0 / tgot as f64,
                tgot as f64 / elapsed.as_secs_f64()
            );
        }

        MFShutdown()?;
        Ok(())
    }
}

/// 非阻塞取一个事件；无事件（MF_E_NO_EVENTS_AVAILABLE）返回 None。
unsafe fn poll_event(events: &IMFMediaEventGenerator) -> Result<Option<IMFMediaEvent>> {
    match events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
        Ok(ev) => Ok(Some(ev)),
        Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => Ok(None),
        Err(e) => Err(e),
    }
}

/// 喂一帧 NV12（系统内存样本）。index 用于递增样本时间戳（30fps）。
unsafe fn feed_frame(transform: &IMFTransform, nv12: &[u8], index: u32) -> Result<()> {
    let sample = MFCreateSample()?;
    let buf = MFCreateMemoryBuffer(nv12.len() as u32)?;
    // Lock 签名是 *mut *mut u8（不是 PSTR）
    let mut ptr: *mut u8 = std::ptr::null_mut();
    buf.Lock(&mut ptr, None, None)?;
    std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, nv12.len());
    buf.Unlock()?;
    buf.SetCurrentLength(nv12.len() as u32)?;
    sample.AddBuffer(&buf)?;
    sample.SetSampleTime(index as i64 * 333_333)?;
    transform.ProcessInput(0, &sample, 0)
}

/// 硬件 MFT 首帧输出常返回 MF_E_TRANSFORM_STREAM_CHANGE：需从 GetOutputAvailableType
/// 重新协商输出类型。枚举可用类型，取第一个 SetOutputType 成功的。
unsafe fn renegotiate_output(transform: &IMFTransform) -> Result<()> {
    let mut i = 0u32;
    loop {
        let t = match transform.GetOutputAvailableType(0, i) {
            Ok(t) => t,
            Err(_) => break,
        };
        if transform.SetOutputType(0, &t, 0).is_ok() {
            println!("output stream change: renegotiated type[{i}]");
            return Ok(());
        }
        i += 1;
    }
    Err(Error::from_hresult(MF_E_TRANSFORM_STREAM_CHANGE))
}

/// 取一次输出字节。流变化则重新协商后回事件循环（返回 None，等下一个 HaveOutput）；
/// 需要更多输入返回 None。pSample/pEvents 是 ManuallyDrop，take 成 owned 值随作用域
/// 释放，避免输出缓冲耗尽。
unsafe fn drain_output(transform: &IMFTransform) -> Result<Option<Vec<u8>>> {
    let mut out_buf = MFT_OUTPUT_DATA_BUFFER::default();
    let mut status = 0u32;
    // 必须把 out_buf 本体借给 ProcessOutput（传 clone 会填到临时量，读不到样本）
    let hr = transform.ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status);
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
        // 异步 MFT：流变化后重新协商输出类型，然后回事件循环等下一个 HaveOutput，
        // 不能立即重试 ProcessOutput（否则 E_UNEXPECTED）。
        Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
            renegotiate_output(transform)?;
            Ok(None)
        }
        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
        Err(e) => Err(e),
    }
}

fn make_nv12(w: u32, h: u32) -> Vec<u8> {
    let mut v = vec![0u8; (w * h * 3 / 2) as usize];
    for y in 0..h {
        for x in 0..w {
            v[(y * w + x) as usize] = ((x + y) % 256) as u8;
        }
    }
    let uv_off = (w * h) as usize;
    for i in 0..(w * h / 2) as usize {
        v[uv_off + i] = 128;
    }
    v
}
} // mod windows_only

#[cfg(target_os = "windows")]
fn main() {
    windows_only::main().expect("mf_spike failed");
}

#[cfg(not(target_os = "windows"))]
fn main() {
    eprintln!("mf_spike 仅支持 Windows（MediaFoundation）");
}