use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rd_core::capture::{ScaledCapture, XcapCapture};
use rd_core::encode::OpenH264Encoder;
use rd_core::input::EnigoInjector;
use rd_host::HostSession;
use tauri::State;

#[derive(Default)]
struct SessionState(Mutex<Option<Arc<AtomicBool>>>);

#[tauri::command]
fn loopback_connect(sdp: String, state: State<SessionState>) -> Result<String, String> {
    let mut guard = state.0.lock().unwrap();
    if guard.is_some() {
        return Err("已有会话在运行".into());
    }
    let screen = rd_core::capture::primary_size().map_err(|e| e.to_string())?;
    let injector = Arc::new(Mutex::new(
        EnigoInjector::new(screen).map_err(|e| e.to_string())?,
    ));
    let (session, answer) = HostSession::accept(&sdp).map_err(|e| e.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    std::thread::spawn(move || {
        // xcap Monitor 非 Send，必须在工作线程内创建。
        // M1 默认 720p：本机 1080p 软编约 55ms/帧（无 nasm），720p 约 25ms 可达 30fps。
        let capture = match XcapCapture::primary() {
            Ok(c) => ScaledCapture::new(c, (1280, 720)),
            Err(e) => {
                eprintln!("capture init failed: {e}");
                return;
            }
        };
        let encoder = match OpenH264Encoder::new(2_000_000, 30) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("encoder init failed: {e}");
                return;
            }
        };
        if let Err(e) = session.run(capture, encoder, injector, stop2, 30) {
            eprintln!("host session ended: {e}");
        }
    });
    *guard = Some(stop);
    Ok(answer)
}

#[tauri::command]
fn loopback_stop(state: State<SessionState>) {
    if let Some(stop) = state.0.lock().unwrap().take() {
        stop.store(true, Ordering::Relaxed);
    }
}

pub fn run() {
    tauri::Builder::default()
        .manage(SessionState::default())
        .invoke_handler(tauri::generate_handler![loopback_connect, loopback_stop])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}