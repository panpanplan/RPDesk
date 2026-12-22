use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use rd_protocol::{map_to_screen, InputEvent, MouseButton};

#[derive(Debug, thiserror::Error)]
pub enum InputError {
    #[error("enigo init: {0}")]
    Init(String),
    #[error("enigo inject: {0}")]
    Inject(String),
    #[error("unknown key code: {0}")]
    UnknownKey(String),
}

pub trait InputInjector: Send {
    fn apply(&mut self, event: &InputEvent) -> Result<(), InputError>;
}

fn to_button(b: MouseButton) -> Button {
    match b {
        MouseButton::Left => Button::Left,
        MouseButton::Middle => Button::Middle,
        MouseButton::Right => Button::Right,
    }
}

fn to_direction(pressed: bool) -> Direction {
    if pressed { Direction::Press } else { Direction::Release }
}

pub struct EnigoInjector {
    enigo: Enigo,
    screen: (u32, u32),
}

impl EnigoInjector {
    pub fn new(screen: (u32, u32)) -> Result<Self, InputError> {
        let enigo = Enigo::new(&Settings::default()).map_err(|e| InputError::Init(e.to_string()))?;
        Ok(Self { enigo, screen })
    }

    fn platform_keycode(&self, code: &str) -> Option<u32> {
        #[cfg(target_os = "macos")]
        { crate::keymap::browser_code_to_macos_keycode(code) }
        #[cfg(not(target_os = "macos"))]
        { crate::keymap::browser_code_to_vk(code) }
    }
}

impl InputInjector for EnigoInjector {
    fn apply(&mut self, event: &InputEvent) -> Result<(), InputError> {
        let inject = |r: enigo::InputResult<()>| r.map_err(|e| InputError::Inject(e.to_string()));
        match event {
            InputEvent::MouseMove { x, y } => {
                let (px, py) = map_to_screen(*x, *y, self.screen.0, self.screen.1);
                inject(self.enigo.move_mouse(px, py, Coordinate::Abs))
            }
            InputEvent::MouseButton { button, pressed } => {
                inject(self.enigo.button(to_button(*button), to_direction(*pressed)))
            }
            InputEvent::MouseWheel { dx, dy } => {
                // 浏览器 deltaY>0 = 向下滚；enigo/Windows 正值为向上，故取负。
                // macOS 方向在 M4 真机验证，若反了按平台取反。
                let vy = -(*dy / 100.0).round() as i32;
                let hx = (*dx / 100.0).round() as i32;
                if vy != 0 { inject(self.enigo.scroll(vy, Axis::Vertical))?; }
                if hx != 0 { inject(self.enigo.scroll(hx, Axis::Horizontal))?; }
                Ok(())
            }
            InputEvent::Key { code, pressed } => {
                let kc = self.platform_keycode(code).ok_or_else(|| InputError::UnknownKey(code.clone()))?;
                inject(self.enigo.key(Key::Other(kc), to_direction(*pressed)))
            }
        }
    }
}

/// 测试/调试用：只记录事件，不注入系统。
#[derive(Default)]
pub struct RecordingInjector {
    pub events: Vec<InputEvent>,
}

impl InputInjector for RecordingInjector {
    fn apply(&mut self, event: &InputEvent) -> Result<(), InputError> {
        self.events.push(event.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_injector_records_events() {
        let mut inj = RecordingInjector::default();
        let ev = InputEvent::MouseMove { x: 0.5, y: 0.5 };
        inj.apply(&ev).unwrap();
        assert_eq!(inj.events, vec![ev]);
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore)]
    fn unknown_key_is_error_not_panic() {
        let mut inj = EnigoInjector::new((1920, 1080)).unwrap();
        let err = inj.apply(&InputEvent::Key { code: "Bogus".into(), pressed: true });
        assert!(matches!(err, Err(InputError::UnknownKey(_))));
    }
}