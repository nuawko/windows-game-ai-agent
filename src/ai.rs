use std::{sync::OnceLock, time::Duration};

use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use reqwest::Client;
use serde_json::{json, Map, Value};

use crate::model::{AgentAction, AppConfig, ScreenInfo};

// These are upper bounds, not a requirement to generate that many tokens.
// DeepSeek can spend part of the budget on reasoning before the final answer.
const TEST_CONNECTION_MAX_TOKENS: u32 = 256;
const SCOUT_MAX_TOKENS: u32 = 2_048;
const PROPOSE_MAX_TOKENS: u32 = 8_192;
const PLAN_MAX_TOKENS: u32 = 4_096;
const CRITIC_MAX_TOKENS: u32 = 4_096;
const ACT_MAX_TOKENS: u32 = 4_096;

#[derive(Debug, Clone)]
pub struct AiProposal {
    pub action: AgentAction,
    pub explanation: String,
}

fn excerpt(text: &str) -> String {
    text.chars().take(600).collect()
}

fn http_client() -> Result<Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let client = Client::builder()
        .pool_max_idle_per_host(8)
        .timeout(Duration::from_secs(120))
        .build()
        .context("не удалось создать HTTP-клиент")?;
    // Another thread may have initialized the pool first; either client is
    // valid, and a builder error is never cached.
    let _ = CLIENT.set(client);
    Ok(CLIENT
        .get()
        .context("HTTP client was not initialized")?
        .clone())
}

async fn request(config: &AppConfig, body: Value) -> Result<Value> {
    if config.endpoint.trim().is_empty() {
        bail!("сначала укажите AI endpoint в настройках");
    }
    let client = http_client()?;
    let mut request = client.post(config.endpoint.as_str()).json(&body);
    if !config.api_key.is_empty() {
        request = request.bearer_auth(config.api_key.as_str());
    }
    let response = request
        .send()
        .await
        .context("не удалось связаться с AI endpoint")?;
    let status = response.status();
    let text = response
        .text()
        .await
        .context("не удалось прочитать ответ AI endpoint")?;
    if !status.is_success() {
        let safe_text = if config.api_key.is_empty() {
            text.clone()
        } else {
            text.replace(config.api_key.as_str(), "[redacted]")
        };
        bail!("AI endpoint вернул {status}: {}", excerpt(&safe_text));
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => Ok(value),
        Err(_) => Ok(Value::String(text)),
    }
}

fn content_to_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => {
            let mut result = String::new();
            for part in parts {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    result.push_str(text);
                } else if let Some(text) = part.as_str() {
                    result.push_str(text);
                }
            }
            if result.is_empty() {
                None
            } else {
                Some(result)
            }
        }
        _ => None,
    }
}

fn extract_content(value: &Value) -> Option<String> {
    if let Some(content) = value.pointer("/choices/0/message/content") {
        if let Some(text) = content_to_string(content) {
            return Some(text);
        }
    }
    if let Some(content) = value.get("content") {
        if let Some(text) = content_to_string(content) {
            return Some(text);
        }
    }
    content_to_string(value)
}

pub async fn test_connection(config: &AppConfig) -> Result<String> {
    let body = json!({
        "model": config.model.clone(),
        "messages": [
            {"role": "system", "content": "You are a connection test. Reply briefly."},
            {"role": "user", "content": "Reply with: endpoint ok"}
        ],
        "max_tokens": TEST_CONNECTION_MAX_TOKENS,
        "temperature": 0
    });
    let response = request(config, body).await?;
    let content =
        extract_content(&response).unwrap_or_else(|| "Endpoint responded successfully".to_string());
    Ok(excerpt(&content))
}

async fn vision_request(
    config: &AppConfig,
    model: &str,
    system_prompt: &str,
    prompt: String,
    png: &[u8],
    max_tokens: u32,
    temperature: f32,
) -> Result<String> {
    let encoded = BASE64.encode(png);
    let body = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": system_prompt},
            {"role": "user", "content": [
                {"type": "text", "text": prompt},
                {"type": "image_url", "image_url": {
                    "url": format!("data:image/png;base64,{encoded}")
                }}
            ]}
        ],
        "temperature": temperature,
        "max_tokens": max_tokens
    });
    let response = request(config, body).await?;
    extract_content(&response)
        .context("AI endpoint не вернул text content; нужен OpenAI-compatible chat completions")
}

pub async fn propose(config: &AppConfig, prompt: String, png: &[u8]) -> Result<AiProposal> {
    let content = vision_request(
        config,
        &config.model,
        &config.system_prompt,
        prompt,
        png,
        PROPOSE_MAX_TOKENS,
        0.2,
    )
    .await?;
    parse_reply(&content)
}

pub async fn plan(config: &AppConfig, prompt: &str, png: &[u8]) -> Result<AiProposal> {
    let content = vision_request(
        config,
        &config.model,
        &config.system_prompt,
        prompt.to_string(),
        png,
        PLAN_MAX_TOKENS,
        0.1,
    )
    .await?;
    parse_reply(&content)
}

pub async fn critic(config: &AppConfig, prompt: String, png: &[u8]) -> Result<AiProposal> {
    let content = vision_request(
        config,
        &config.model,
        &config.system_prompt,
        prompt,
        png,
        CRITIC_MAX_TOKENS,
        0.1,
    )
    .await?;
    parse_reply(&content)
}

pub async fn act(config: &AppConfig, prompt: String, png: &[u8]) -> Result<AiProposal> {
    let model = if config.fast_model.trim().is_empty() {
        config.model.clone()
    } else {
        config.fast_model.trim().to_string()
    };
    let content = vision_request(
        config,
        &model,
        &config.system_prompt,
        prompt,
        png,
        ACT_MAX_TOKENS,
        0.0,
    )
    .await?;
    parse_reply(&content)
}

pub async fn reason(config: &AppConfig, prompt: String) -> Result<String> {
    let system_prompt = format!(
        "{}\nДля роли Scout верни только короткий текст без JSON и без действий ввода.",
        config.system_prompt
    );
    let body = json!({
        "model": config.model.as_str(),
        "messages": [
            {"role": "system", "content": system_prompt.as_str()},
            {"role": "user", "content": prompt}
        ],
        "temperature": 0.1,
        "max_tokens": SCOUT_MAX_TOKENS
    });
    let response = request(config, body).await?;
    extract_content(&response).context("AI endpoint не вернул text content для Scout")
}

fn explanation(value: &Value) -> Option<String> {
    for field in ["explanation", "reason", "thought", "message"] {
        if let Some(text) = value.get(field).and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return Some(text.trim().to_string());
            }
        }
    }
    None
}

fn extract_json(content: &str) -> Result<Value> {
    let mut text = content.trim();
    if text.starts_with("```") {
        if let Some(newline) = text.find('\n') {
            text = text[newline + 1..].trim();
        }
        if let Some(end) = text.rfind("```") {
            text = text[..end].trim();
        }
    }
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        return Ok(value);
    }
    if let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) {
        if start < end {
            if let Ok(value) = serde_json::from_str::<Value>(&text[start..=end]) {
                return Ok(value);
            }
        }
    }
    bail!(
        "не удалось найти JSON в ответе модели: {}",
        excerpt(content)
    )
}

fn normalize_action_object(object: &mut Map<String, Value>) {
    let kind_owned = object
        .get("type")
        .or_else(|| object.get("kind"))
        .or_else(|| object.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let normalized_kind = match kind_owned.as_str() {
        "done" | "complete" | "completed" => "finish",
        "screenshot" | "snapshot" => "observe",
        "write" => "type",
        "press" | "hotkey" => "key",
        other => other,
    }
    .to_string();
    object.insert("type".to_string(), Value::String(normalized_kind.clone()));
    let kind = normalized_kind.as_str();

    if kind == "key" && !object.contains_key("keys") {
        if let Some(key) = object.get("key").cloned() {
            let keys = if key.is_array() { key } else { json!([key]) };
            object.insert("keys".to_string(), keys);
        }
    }
    if kind == "key" {
        let keys = object
            .get("keys")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(keys) = keys {
            object.insert("keys".to_string(), json!([keys]));
        }
    }
    if kind == "type" && !object.contains_key("text") {
        if let Some(text) = object.get("value").cloned() {
            object.insert("text".to_string(), text);
        }
    }
    if kind == "wait" && !object.contains_key("milliseconds") {
        let milliseconds = object.get("ms").or_else(|| object.get("duration")).cloned();
        if let Some(milliseconds) = milliseconds {
            object.insert("milliseconds".to_string(), milliseconds);
        }
    }
    if kind == "remember" {
        if !object.contains_key("key") {
            if let Some(key) = object.get("memory_key").cloned() {
                object.insert("key".to_string(), key);
            }
        }
        if !object.contains_key("value") {
            if let Some(value) = object.get("memory_value").cloned() {
                object.insert("value".to_string(), value);
            }
        }
    }
    if kind == "click" && !object.contains_key("button") {
        if let Some(button) = object.get("mouse_button").cloned() {
            object.insert("button".to_string(), button);
        }
    }
    if kind == "scroll" && !object.contains_key("direction") {
        if let Some(up) = object.get("up").and_then(Value::as_bool) {
            object.insert(
                "direction".to_string(),
                Value::String(if up { "up" } else { "down" }.to_string()),
            );
        }
    }
    if kind == "finish" && !object.contains_key("reason") {
        if let Some(reason) = object.get("message").cloned() {
            object.insert("reason".to_string(), reason);
        }
    }

    // Accept numeric strings as a convenience for small local models.
    for field in ["x", "y", "from_x", "from_y", "to_x", "to_y"] {
        let number = object
            .get(field)
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<i64>().ok());
        if let Some(number) = number {
            object.insert(field.to_string(), json!(number));
        }
    }
}

pub fn parse_reply(content: &str) -> Result<AiProposal> {
    let root = extract_json(content)?;
    let root_object = root
        .as_object()
        .cloned()
        .context("ответ модели должен быть JSON-объектом")?;
    let mut action_value = root.get("action").cloned().unwrap_or_else(|| root.clone());
    let mut explanation_text = explanation(&root).or_else(|| explanation(&action_value));

    if let Some(kind) = action_value.as_str().map(str::to_string) {
        let mut object = root_object.clone();
        object.insert("type".to_string(), Value::String(kind));
        action_value = Value::Object(object);
    }
    let mut action_object = action_value
        .as_object()
        .cloned()
        .context("поле action должно быть JSON-объектом")?;
    normalize_action_object(&mut action_object);
    if explanation_text.is_none() {
        explanation_text = explanation(&Value::Object(action_object.clone()));
    }
    let action: AgentAction = serde_json::from_value(Value::Object(action_object))
        .context("модель вернула неизвестный или некорректный action")?;
    Ok(AiProposal {
        action,
        explanation: explanation_text.unwrap_or_else(|| "Без пояснения".to_string()),
    })
}

fn point_in_screen(x: i64, y: i64, screen: &ScreenInfo) -> bool {
    // The model sees the resized/annotated image, so its coordinates must be
    // validated in that image's coordinate system. The platform backend maps
    // them back to the original monitor immediately before input.
    x >= 0
        && y >= 0
        && (x as u128) < screen.model_width() as u128
        && (y as u128) < screen.model_height() as u128
}

fn valid_button(button: &str) -> bool {
    matches!(
        button.to_ascii_lowercase().as_str(),
        "left" | "right" | "middle"
    )
}

pub fn validate_action(action: &AgentAction, screen: &ScreenInfo) -> Result<()> {
    match action {
        AgentAction::Click { x, y, button } => {
            if !point_in_screen(*x, *y, screen) {
                bail!("координаты клика вне текущего снимка");
            }
            if !valid_button(button) {
                bail!("кнопка мыши должна быть left, right или middle");
            }
        }
        AgentAction::Move { x, y } => {
            if !point_in_screen(*x, *y, screen) {
                bail!("координаты движения вне текущего снимка");
            }
        }
        AgentAction::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            button,
        } => {
            if !point_in_screen(*from_x, *from_y, screen) || !point_in_screen(*to_x, *to_y, screen)
            {
                bail!("координаты перетаскивания вне текущего снимка");
            }
            if !valid_button(button) {
                bail!("кнопка мыши должна быть left, right или middle");
            }
        }
        AgentAction::Scroll {
            x,
            y,
            direction,
            amount,
        } => {
            if !point_in_screen(*x, *y, screen) {
                bail!("координаты прокрутки вне текущего снимка");
            }
            if !matches!(direction.to_ascii_lowercase().as_str(), "up" | "down") {
                bail!("direction должен быть up или down");
            }
            if !((1..=20).contains(amount)) {
                bail!("amount прокрутки должен быть от 1 до 20");
            }
        }
        AgentAction::Key { keys } => {
            if keys.is_empty()
                || keys.len() > 8
                || keys.iter().any(|key| key.is_empty() || key.len() > 40)
            {
                bail!("key должен содержать от 1 до 8 имён клавиш");
            }
        }
        AgentAction::Type { text } => {
            if text.is_empty() || text.len() > 2_000 {
                bail!("текст должен быть непустым и не длиннее 2000 символов");
            }
        }
        AgentAction::Wait { milliseconds } => {
            if *milliseconds == 0 || *milliseconds > 10_000 {
                bail!("wait должен быть от 1 до 10000 мс");
            }
        }
        AgentAction::Finish { reason } => {
            if reason.len() > 1_000 {
                bail!("reason слишком длинный");
            }
        }
        AgentAction::Remember { key, value } => {
            if key.trim().is_empty() || key.len() > 120 || value.is_empty() || value.len() > 4_000 {
                bail!("некорректные ключ или значение remember");
            }
        }
        AgentAction::Observe {} => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fenced_click() {
        let reply = parse_reply("```json\n{\"action\":{\"type\":\"click\",\"x\":12,\"y\":34},\"explanation\":\"test\"}\n```").unwrap();
        assert!(matches!(
            reply.action,
            AgentAction::Click { x: 12, y: 34, .. }
        ));
        assert_eq!(reply.explanation, "test");
    }

    #[test]
    fn accepts_key_alias() {
        let reply = parse_reply("{\"action\":\"key\",\"key\":\"w\"}").unwrap();
        assert!(matches!(reply.action, AgentAction::Key { .. }));
    }

    #[test]
    fn rejects_out_of_bounds_click() {
        let screen = ScreenInfo {
            x: 0,
            y: 0,
            width: 100,
            height: 100,
            image_width: 100,
            image_height: 100,
            monitor_width: 100,
            monitor_height: 100,
        };
        let action = AgentAction::Click {
            x: 100,
            y: 10,
            button: "left".into(),
        };
        assert!(validate_action(&action, &screen).is_err());
    }

    #[test]
    fn validates_coordinates_in_resized_model_frame() {
        let screen = ScreenInfo {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            image_width: 1280,
            image_height: 720,
            monitor_width: 1920,
            monitor_height: 1080,
        };
        let inside = AgentAction::Click {
            x: 1279,
            y: 719,
            button: "left".into(),
        };
        assert!(validate_action(&inside, &screen).is_ok());
        let outside = AgentAction::Click {
            x: 1280,
            y: 719,
            button: "left".into(),
        };
        assert!(validate_action(&outside, &screen).is_err());
    }
}
