use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use anyhow::{anyhow, bail, Result};
use tokio::sync::Notify;

use crate::{
    model::{RunState, RunStatus, UpdateStatus},
    store::Store,
};

pub struct AppState {
    pub store: Store,
    pub run: Mutex<RunState>,
    pub notify: Notify,
    update: Mutex<UpdateStatus>,
    // A running check/download does not block a new agent session. This flag is
    // set only at the final restart boundary, where a new input action must not
    // slip in between the safety check and process exit.
    update_restart_pending: AtomicBool,
    update_operation_running: AtomicBool,
    input_busy: AtomicBool,
}

impl AppState {
    pub fn new(data_dir: PathBuf) -> Result<Arc<Self>> {
        let store = Store::load(&data_dir)?;
        let auto_update = store.config()?.auto_update;
        Ok(Arc::new(Self {
            store,
            run: Mutex::new(RunState::default()),
            notify: Notify::new(),
            update: Mutex::new(UpdateStatus::new(auto_update)),
            update_restart_pending: AtomicBool::new(false),
            update_operation_running: AtomicBool::new(false),
            input_busy: AtomicBool::new(false),
        }))
    }

    pub fn run_snapshot(&self) -> Result<RunState> {
        self.run
            .lock()
            .map(|run| run.clone())
            .map_err(|_| anyhow!("состояние агента временно недоступно"))
    }

    pub fn update_snapshot(&self) -> Result<UpdateStatus> {
        self.update
            .lock()
            .map(|status| status.clone())
            .map_err(|_| anyhow!("состояние обновления временно недоступно"))
    }

    pub fn set_update_status(&self, status: UpdateStatus) -> Result<()> {
        let mut current = self
            .update
            .lock()
            .map_err(|_| anyhow!("состояние обновления временно недоступно"))?;
        *current = status;
        Ok(())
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

    pub fn begin_update_operation(&self) -> bool {
        self.update_operation_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn end_update_operation(&self) {
        self.update_operation_running
            .store(false, Ordering::Release);
    }

    pub fn update_operation_running(&self) -> bool {
        self.update_operation_running.load(Ordering::Acquire)
    }

    pub fn update_restart_pending(&self) -> bool {
        self.update_restart_pending.load(Ordering::Acquire)
    }

    pub fn update_blocked(&self) -> Result<bool> {
        if self.input_busy.load(Ordering::Acquire) {
            return Ok(true);
        }
        let run = self
            .run
            .lock()
            .map_err(|_| anyhow!("состояние агента временно недоступно"))?;
        Ok(matches!(
            run.status,
            RunStatus::Running | RunStatus::AwaitingApproval
        ))
    }

    /// Reserve the restart boundary and verify that no agent or input action is
    /// active. The reservation remains set until the old process exits, so
    /// agent::start cannot race with the final check.
    pub fn begin_update_restart(&self) -> Result<()> {
        if self
            .update_restart_pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            bail!("обновление уже готовится к перезапуску");
        }
        match self.update_blocked() {
            Ok(false) => Ok(()),
            Ok(true) => {
                self.update_restart_pending.store(false, Ordering::Release);
                bail!("агент или действие ввода ещё активны; обновление отложено")
            }
            Err(error) => {
                self.update_restart_pending.store(false, Ordering::Release);
                Err(error)
            }
        }
    }

    pub fn cancel_update_restart(&self) {
        self.update_restart_pending.store(false, Ordering::Release);
    }

    pub fn set_input_busy(&self, busy: bool) {
        self.input_busy.store(busy, Ordering::Release);
    }
}
