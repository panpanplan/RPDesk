pub mod capture;
pub mod displayctl;
pub mod encode;
pub mod input;
pub mod keymap;
pub mod audio;
pub mod video;
pub mod color;
pub mod clipboard;
#[cfg(windows)]
pub mod hwenc;
#[cfg(target_os = "macos")]
pub mod vtenc;
