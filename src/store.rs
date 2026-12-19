use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::{AgentEvent, AppConfig, ConfigUpdate, ConfigView, MemoryEntry};

const MAX_EVENTS: usize = 250;
const MAX_MEMORIES: usize = 100;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct PersistentData {
    config: AppConfig,
    memories: Vec<MemoryEntry>,
    events: Vec<AgentEvent>,
}

impl Default for PersistentData {
    fn default() -> Self {
        Self {
            config: AppConfig::default(),
            memories: Vec::new(),
            events: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub config: AppConfig,
    pub memories: Vec<MemoryEntry>,
    pub events: Vec<AgentEvent>,
}

/// Small local JSON store. It deliberately keeps the application self-contained:
/// no database server and no data are sent anywhere except the configured AI endpoint.
pub struct Store {
    path: PathBuf,
    data: Mutex<PersistentData>,
}

impl Store {
    pub fn load(data_dir: &Path) -> Result<Self> {
        fs::create_dir_all(data_dir)
            .with_context(|| format!("не удалось создать каталог данных {}", data_dir.display()))?;
        let path = data_dir.join("state.json");
        let data: PersistentData = if path.exists() {
            let bytes = fs::read(&path)
                .with_context(|| format!("не удалось прочитать {}", path.display()))?;
            serde_json::from_slice(&bytes)
                .with_context(|| format!("повреждён файл настроек {}", path.display()))?
        } else {
            PersistentData::default()
        };
        let store = Self {
            path,
            data: Mutex::new(data),
        };
        // Create the initial file as well, so the first launch has a predictable layout.
        store.save()?;
        Ok(store)
    }

    fn lock_data(&self) -> Result<MutexGuard<'_, PersistentData>> {
        self.data
            .lock()
            .map_err(|_| anyhow!("локальное хранилище временно недоступно"))
    }

    fn save(&self) -> Result<()> {
        let data = self.lock_data()?;
        self.save_locked(&data)
    }

    fn save_locked(&self, data: &PersistentData) -> Result<()> {
        let bytes =
            serde_json::to_vec_pretty(data).context("не удалось сериализовать состояние")?;
        fs::write(&self.path, bytes)
            .with_context(|| format!("не удалось сохранить {}", self.path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600))
                .context("не удалось ограничить права на файл настроек")?;
        }
        Ok(())
    }

    pub fn config(&self) -> Result<AppConfig> {
        let data = self.lock_data()?;
        Ok(data.config.clone())
    }

    pub fn config_view(&self) -> Result<ConfigView> {
        let data = self.lock_data()?;
        Ok(ConfigView::from(&data.config))
    }

    pub fn update_config(&self, update: ConfigUpdate) -> Result<ConfigView> {
        let mut data = self.lock_data()?;
        if let Some(endpoint) = update.endpoint {
            let endpoint = endpoint.trim().to_string();
            if endpoint.is_empty() || endpoint.len() > 2048 {
                bail!("endpoint должен быть непустым и не длиннее 2048 символов");
            }
            if !(endpoint.starts_with("https://") || endpoint.starts_with("http://")) {
                bail!("endpoint должен начинаться с http:// или https://");
            }
            data.config.endpoint = endpoint;
        }
        if let Some(model) = update.model {
            let model = model.trim().to_string();
            if model.is_empty() || model.len() > 200 {
                bail!("model должен быть непустым и не длиннее 200 символов");
            }
            data.config.model = model;
        }
        if let Some(prompt) = update.system_prompt {
            if prompt.len() > 12_000 {
                bail!("system prompt не длиннее 12 000 символов");
            }
            data.config.system_prompt = prompt;
        }
        // An empty key in the settings form means "keep the saved key".
        if let Some(key) = update.api_key {
            if !key.is_empty() {
                if key.len() > 4096 {
                    bail!("API key не длиннее 4096 символов");
                }
                data.config.api_key = key;
            }
        }
        if let Some(auto_approve) = update.auto_approve {
            data.config.auto_approve = auto_approve;
        }
        if let Some(orchestrator_mode) = update.orchestrator_mode {
            data.config.orchestrator_mode = orchestrator_mode;
        }
        if let Some(fast_model) = update.fast_model {
            let fast_model = fast_model.trim().to_string();
            if fast_model.len() > 200 {
                bail!("fast model не длиннее 200 символов");
            }
            // Empty means "use the main model for every role".
            data.config.fast_model = fast_model;
        }
        if let Some(auto_update) = update.auto_update {
            data.config.auto_update = auto_update;
        }
        self.save_locked(&data)?;
        Ok(ConfigView::from(&data.config))
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let data = self.lock_data()?;
        Ok(Snapshot {
            config: data.config.clone(),
            memories: data.memories.clone(),
            events: data.events.clone(),
        })
    }

    pub fn add_event(
        &self,
        kind: impl Into<String>,
        message: impl Into<String>,
        action: Option<crate::model::AgentAction>,
    ) -> Result<AgentEvent> {
        let event = AgentEvent::new(kind, message, action);
        let mut data = self.lock_data()?;
        data.events.push(event.clone());
        if data.events.len() > MAX_EVENTS {
            let remove = data.events.len() - MAX_EVENTS;
            drop(data.events.drain(..remove));
        }
        self.save_locked(&data)?;
        Ok(event)
    }

    pub fn add_memory(&self, key: String, value: String) -> Result<MemoryEntry> {
        let key = key.trim().to_string();
        if key.is_empty() || key.len() > 120 {
            bail!("ключ памяти должен быть непустым и не длиннее 120 символов");
        }
        if value.is_empty() || value.len() > 4_000 {
            bail!("значение памяти должно быть непустым и не длиннее 4000 символов");
        }
        let mut data = self.lock_data()?;
        let entry = MemoryEntry::new(key.clone(), value);
        if let Some(existing) = data.memories.iter_mut().find(|item| item.key == key) {
            *existing = entry.clone();
        } else {
            if data.memories.len() >= MAX_MEMORIES {
                bail!("достигнут лимит в 100 записей памяти");
            }
            data.memories.push(entry.clone());
        }
        self.save_locked(&data)?;
        Ok(entry)
    }

    pub fn delete_memory(&self, key: &str) -> Result<()> {
        let mut data = self.lock_data()?;
        let old_len = data.memories.len();
        data.memories.retain(|item| item.key.as_str() != key);
        if data.memories.len() == old_len {
            bail!("запись памяти не найдена");
        }
        self.save_locked(&data)
    }
}
