#[cfg(any(target_os = "windows", target_os = "macos"))]
mod imp {
    use std::io::Cursor;

    use anyhow::{anyhow, bail, Context, Result};
    use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
    use image::{DynamicImage, ImageOutputFormat, Rgba, RgbaImage};
    use screenshots::Screen;

    use crate::model::{AgentAction, CapturedScreen, ScreenInfo};

    const MAX_MODEL_DIMENSION: u32 = 1280;
    const GRID_STEP: u32 = 100;

    fn draw_grid(image: &mut RgbaImage) {
        let width = image.width();
        let height = image.height();
        for x in (0..width).step_by(GRID_STEP as usize) {
            let color = if x % 500 == 0 {
                Rgba([54, 145, 130, 255])
            } else {
                Rgba([30, 75, 75, 255])
            };
            for y in 0..height {
                image.put_pixel(x, y, color);
            }
        }
        for y in (0..height).step_by(GRID_STEP as usize) {
            let color = if y % 500 == 0 {
                Rgba([54, 145, 130, 255])
            } else {
                Rgba([30, 75, 75, 255])
            };
            for x in 0..width {
                image.put_pixel(x, y, color);
            }
        }
    }

    pub fn capture_screen() -> Result<CapturedScreen> {
        let screens = Screen::all()
            .map_err(|error| anyhow!("не удалось получить список мониторов: {error}"))?;
        let screen = screens.first().context("не найден ни один монитор")?;
        let captured = screen
            .capture()
            .map_err(|error| anyhow!("не удалось захватить экран: {error}"))?;
        let original_width = captured.width();
        let original_height = captured.height();
        if original_width == 0 || original_height == 0 {
            bail!("монитор вернул нулевой размер экрана");
        }
        let rgba_bytes: Vec<u8> = captured.into();
        let rgba = RgbaImage::from_raw(original_width, original_height, rgba_bytes)
            .context("снимок экрана имеет некорректный RGBA buffer")?;
        let original = DynamicImage::ImageRgba8(rgba);
        let resized =
            if original_width > MAX_MODEL_DIMENSION || original_height > MAX_MODEL_DIMENSION {
                original.resize(
                    MAX_MODEL_DIMENSION,
                    MAX_MODEL_DIMENSION,
                    image::imageops::FilterType::Triangle,
                )
            } else {
                original
            };
        let mut model_image = resized.to_rgba8();
        draw_grid(&mut model_image);
        let info = ScreenInfo {
            x: screen.display_info.x as i32,
            y: screen.display_info.y as i32,
            width: original_width,
            height: original_height,
            image_width: model_image.width(),
            image_height: model_image.height(),
            monitor_width: screen.display_info.width,
            monitor_height: screen.display_info.height,
        };
        let mut output = Cursor::new(Vec::<u8>::new());
        DynamicImage::ImageRgba8(model_image)
            .write_to(&mut output, ImageOutputFormat::Png)
            .map_err(|error| anyhow!("не удалось кодировать снимок в PNG: {error}"))?;
        Ok(CapturedScreen {
            png: output.into_inner(),
            info,
        })
    }

    fn absolute_coordinate(
        value: i64,
        origin: i32,
        model_size: u32,
        screen_size: u32,
    ) -> Result<i32> {
        crate::geometry::scale_coordinate(value, origin, model_size, screen_size)
            .context("некорректный размер экрана или координата вне диапазона")
    }

    #[cfg(target_os = "macos")]
    fn absolute_x(value: i64, screen: &ScreenInfo) -> Result<i32> {
        absolute_coordinate(value, screen.x, screen.model_width(), screen.width)
    }

    #[cfg(target_os = "macos")]
    fn absolute_y(value: i64, screen: &ScreenInfo) -> Result<i32> {
        absolute_coordinate(value, screen.y, screen.model_height(), screen.height)
    }

    #[cfg(target_os = "windows")]
    fn move_to(enigo: &mut Enigo, x: i64, y: i64, screen: &ScreenInfo) -> Result<()> {
        // Enigo 0.2.x implements Absolute against the primary display. Use
        // relative motion so secondary monitors and their origins work too.
        let monitor_width = if screen.monitor_width == 0 {
            screen.width
        } else {
            screen.monitor_width
        };
        let monitor_height = if screen.monitor_height == 0 {
            screen.height
        } else {
            screen.monitor_height
        };
        let target_x = absolute_coordinate(x, screen.x, screen.model_width(), monitor_width)?;
        let target_y = absolute_coordinate(y, screen.y, screen.model_height(), monitor_height)?;
        let (current_x, current_y) = enigo.location()?;
        let delta_x = i32::try_from(target_x as i64 - current_x as i64)
            .map_err(|_| anyhow!("слишком большое смещение курсора по X"))?;
        let delta_y = i32::try_from(target_y as i64 - current_y as i64)
            .map_err(|_| anyhow!("слишком большое смещение курсора по Y"))?;
        enigo.move_mouse(delta_x, delta_y, Coordinate::Rel)?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn move_to(enigo: &mut Enigo, x: i64, y: i64, screen: &ScreenInfo) -> Result<()> {
        let x = absolute_x(x, screen)?;
        let y = absolute_y(y, screen)?;
        enigo.move_mouse(x, y, Coordinate::Abs)?;
        Ok(())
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
                move_to(&mut enigo, *x, *y, screen)?;
                enigo.button(mouse_button(button)?, Direction::Click)?;
            }
            AgentAction::Move { x, y } => {
                move_to(&mut enigo, *x, *y, screen)?;
            }
            AgentAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                button,
            } => {
                move_to(&mut enigo, *from_x, *from_y, screen)?;
                let button = mouse_button(button)?;
                enigo.button(button, Direction::Press)?;
                move_to(&mut enigo, *to_x, *to_y, screen)?;
                enigo.button(button, Direction::Release)?;
            }
            AgentAction::Scroll {
                x,
                y,
                direction,
                amount,
            } => {
                move_to(&mut enigo, *x, *y, screen)?;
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
