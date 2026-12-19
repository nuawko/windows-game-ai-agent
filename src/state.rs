use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use anyhow::{anyhow, Result};
use tokio::sync::Notify;

use crate::{model::RunState, store::Store};

pub struct AppState {
    pub store: Store,
    pub run: Mutex<RunState>,
    pub notify: Notify,
}

impl AppState {
    pub fn new(data_dir: PathBuf) -> Result<Arc<Self>> {
        let store = Store::load(&data_dir)?;
        Ok(Arc::new(Self {
            store,
            run: Mutex::new(RunState::default()),
            notify: Notify::new(),
        }))
    }

    pub fn run_snapshot(&self) -> Result<RunState> {
        self.run
            .lock()
            .map(|run| run.clone())
            .map_err(|_| anyhow!("состояние агента временно недоступно"))
    }

    pub fn platform_name() -> &'static str {
        if cfg!(target_os = "windows") {
            "Windows"
        } else if cfg!(target_os = "macos") {
            "macOS"
        } else {
            "Web UI only (desktop capture unavailable)"
        }
    }
}
