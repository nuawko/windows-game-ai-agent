#[cfg(any(target_os = "windows", target_os = "macos"))]
mod imp {
    use anyhow::{anyhow, bail, Context, Result};
    use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
    use screenshots::Screen;

    use crate::model::{AgentAction, CapturedScreen, ScreenInfo};

    pub fn capture_screen() -> Result<CapturedScreen> {
        let screens = Screen::all()
            .map_err(|error| anyhow!("не удалось получить список мониторов: {error}"))?;
        let screen = screens.first().context("не найден ни один монитор")?;
        let image = screen
            .capture()
            .map_err(|error| anyhow!("не удалось захватить экран: {error}"))?;
        let info = ScreenInfo {
            x: screen.display_info.x as i32,
            y: screen.display_info.y as i32,
            width: image.width(),
            height: image.height(),
        };
        if info.width == 0 || info.height == 0 {
            bail!("монитор вернул нулевой размер экрана");
        }
        let png = image
            .to_png()
            .map_err(|error| anyhow!("не удалось кодировать снимок в PNG: {error}"))?;
        Ok(CapturedScreen { png, info })
    }

    fn absolute_coordinate(value: i64, origin: i32) -> Result<i32> {
        let result = origin as i64 + value;
        i32::try_from(result).map_err(|_| anyhow!("координата вне поддерживаемого диапазона"))
    }

    fn mouse_button(value: &str) -> Result<Button> {
        match value.to_ascii_lowercase().as_str() {
            "left" => Ok(Button::Left),
            "right" => Ok(Button::Right),
            "middle" => Ok(Button::Middle),
            _ => bail!("неизвестная кнопка мыши: {value}"),
        }
    }

    fn key_from_name(value: &str) -> Result<Key> {
        let normalized = value
            .trim()
            .to_ascii_lowercase()
            .replace('-', "_")
            .replace(' ', "_");
        let key = match normalized.as_str() {
            "ctrl" | "control" => Key::Control,
            "alt" | "option" => Key::Alt,
            "shift" => Key::Shift,
            "meta" | "cmd" | "command" | "win" | "windows" => Key::Meta,
            "enter" | "return" => Key::Return,
            "esc" | "escape" => Key::Escape,
            "space" | "spacebar" => Key::Space,
            "tab" => Key::Tab,
            "backspace" => Key::Backspace,
            "delete" | "del" => Key::Delete,
            "up" | "arrow_up" => Key::UpArrow,
            "down" | "arrow_down" => Key::DownArrow,
            "left" | "arrow_left" => Key::LeftArrow,
            "right" | "arrow_right" => Key::RightArrow,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" | "page_up" | "pgup" => Key::PageUp,
            "pagedown" | "page_down" | "pgdn" => Key::PageDown,
            "capslock" | "caps_lock" => Key::CapsLock,
            "f1" => Key::F1,
            "f2" => Key::F2,
            "f3" => Key::F3,
            "f4" => Key::F4,
            "f5" => Key::F5,
            "f6" => Key::F6,
            "f7" => Key::F7,
            "f8" => Key::F8,
            "f9" => Key::F9,
            "f10" => Key::F10,
            "f11" => Key::F11,
            "f12" => Key::F12,
            _ => {
                let mut chars = normalized.chars();
                if let (Some(character), None) = (chars.next(), chars.next()) {
                    Key::Unicode(character)
                } else {
                    bail!("неизвестная клавиша: {value}");
                }
            }
        };
        Ok(key)
    }

    pub fn perform_action(action: &AgentAction, screen: &ScreenInfo) -> Result<String> {
        let mut enigo = Enigo::new(&Settings::default())
            .map_err(|error| anyhow!("не удалось инициализировать ввод: {error}"))?;
        match action {
            AgentAction::Click { x, y, button } => {
                let x = absolute_coordinate(*x, screen.x)?;
                let y = absolute_coordinate(*y, screen.y)?;
                enigo.move_mouse(x, y, Coordinate::Abs)?;
                enigo.button(mouse_button(button)?, Direction::Click)?;
            }
            AgentAction::Move { x, y } => {
                let x = absolute_coordinate(*x, screen.x)?;
                let y = absolute_coordinate(*y, screen.y)?;
                enigo.move_mouse(x, y, Coordinate::Abs)?;
            }
            AgentAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                button,
            } => {
                let from_x = absolute_coordinate(*from_x, screen.x)?;
                let from_y = absolute_coordinate(*from_y, screen.y)?;
                let to_x = absolute_coordinate(*to_x, screen.x)?;
                let to_y = absolute_coordinate(*to_y, screen.y)?;
                let button = mouse_button(button)?;
                enigo.move_mouse(from_x, from_y, Coordinate::Abs)?;
                enigo.button(button, Direction::Press)?;
                enigo.move_mouse(to_x, to_y, Coordinate::Abs)?;
                enigo.button(button, Direction::Release)?;
            }
            AgentAction::Scroll {
                x,
                y,
                direction,
                amount,
            } => {
                let x = absolute_coordinate(*x, screen.x)?;
                let y = absolute_coordinate(*y, screen.y)?;
                enigo.move_mouse(x, y, Coordinate::Abs)?;
                let length = if direction.eq_ignore_ascii_case("up") {
                    -(*amount as i32)
                } else {
                    *amount as i32
                };
                enigo.scroll(length, Axis::Vertical)?;
            }
            AgentAction::Key { keys } => {
                let parsed = keys
                    .iter()
                    .map(|key| key_from_name(key))
                    .collect::<Result<Vec<_>>>()?;
                if parsed.is_empty() {
                    bail!("key action must contain at least one key");
                }
                if parsed.len() == 1 {
                    enigo.key(parsed[0], Direction::Click)?;
                } else {
                    let last = parsed.len() - 1;
                    for key in &parsed[..last] {
                        enigo.key(*key, Direction::Press)?;
                    }
                    enigo.key(parsed[last], Direction::Click)?;
                    for key in parsed[..last].iter().rev() {
                        enigo.key(*key, Direction::Release)?;
                    }
                }
            }
            AgentAction::Type { text } => {
                enigo.text(text)?;
            }
            // These actions are handled by the agent loop, not by the input device.
            AgentAction::Wait { .. }
            | AgentAction::Observe {}
            | AgentAction::Finish { .. }
            | AgentAction::Remember { .. } => {}
        }
        Ok(action.summary())
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
mod imp {
    use anyhow::{bail, Result};

    use crate::model::{AgentAction, CapturedScreen, ScreenInfo};

    pub fn capture_screen() -> Result<CapturedScreen> {
        bail!("захват экрана доступен в Windows-сборке; для разработки интерфейса запустите Windows или добавьте desktop backend")
    }

    pub fn perform_action(_action: &AgentAction, _screen: &ScreenInfo) -> Result<String> {
        bail!("управление компьютером доступно в Windows/macOS-сборке")
    }
}

pub use imp::{capture_screen, perform_action};
