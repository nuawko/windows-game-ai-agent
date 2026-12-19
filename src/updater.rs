use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[cfg(target_os = "windows")]
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{model::UpdateState, state::AppState};

const RELEASES_URL: &str =
    "https://api.github.com/repos/nuawko/windows-game-ai-agent/releases?per_page=100";
const RELEASE_URL_PREFIX: &str =
    "https://github.com/nuawko/windows-game-ai-agent/releases/download/";
const APP_ASSET: &str = "windows-game-ai-agent.exe";
const HELPER_ASSET: &str = "update_helper.exe";
const APP_CHECKSUM_ASSET: &str = "windows-game-ai-agent.exe.sha256";
const HELPER_CHECKSUM_ASSET: &str = "update_helper.exe.sha256";
const MAX_DOWNLOAD_BYTES: usize = 128 * 1024 * 1024;
const CHECK_INTERVAL: Duration = Duration::from_secs(15 * 60);
const DEFERRED_RETRY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Deserialize)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone)]
struct Candidate {
    version: Version,
    app: ReleaseAsset,
    helper: ReleaseAsset,
    app_checksum: ReleaseAsset,
    helper_checksum: ReleaseAsset,
}

#[derive(Debug)]
struct StagedUpdate {
    directory: PathBuf,
    current_exe: PathBuf,
    executable: PathBuf,
    helper: PathBuf,
}

struct OperationGuard<'a> {
    state: &'a AppState,
}

impl Drop for OperationGuard<'_> {
    fn drop(&mut self) {
        self.state.end_update_operation();
    }
}

struct StagedCleanup<'a> {
    staged: &'a StagedUpdate,
    armed: bool,
}

impl Drop for StagedCleanup<'_> {
    fn drop(&mut self) {
        if self.armed {
            cleanup_staged(self.staged);
        }
    }
}

impl StagedCleanup<'_> {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

struct RestartReservation<'a> {
    state: &'a AppState,
}

impl Drop for RestartReservation<'_> {
    fn drop(&mut self) {
        // On the successful path process::exit never runs this destructor. On
        // every error path the restart reservation is released immediately.
        self.state.cancel_update_restart();
    }
}

pub fn supported() -> bool {
    cfg!(all(target_os = "windows", not(debug_assertions)))
}

fn set_status(
    state: &AppState,
    update_state: UpdateState,
    message: impl Into<String>,
) -> Result<()> {
    let enabled = state.store.config()?.auto_update;
    let mut status = state.update_snapshot()?;
    status.enabled = enabled;
    status.state = update_state;
    status.message = message.into();
    status.checked_at = Some(chrono::Utc::now().to_rfc3339());
    state.set_update_status(status)
}

fn record_event(state: &AppState, message: String) {
    if let Err(error) = state.store.add_event("update", message, None) {
        tracing::warn!(%error, "could not persist update event");
    }
}

/// Start the periodic official-release check. Debug and non-Windows builds do
/// not start a updater task at all.
pub fn spawn_background(state: Arc<AppState>) {
    if !supported() {
        return;
    }
    tokio::spawn(async move {
        loop {
            let enabled = state
                .store
                .config()
                .map(|config| config.auto_update)
                .unwrap_or(false);
            if enabled {
                run_check(state.clone()).await;
            } else if let Ok(mut status) = state.update_snapshot() {
                if !matches!(
                    status.state,
                    UpdateState::Checking | UpdateState::Downloading | UpdateState::Restarting
                ) {
                    status.enabled = false;
                    status.state = UpdateState::Disabled;
                    status.message = "Автообновление выключено.".to_string();
                    let _ = state.set_update_status(status);
                }
            }
            let deferred = state
                .update_snapshot()
                .map(|status| status.state == UpdateState::Deferred)
                .unwrap_or(false);
            tokio::time::sleep(if deferred {
                DEFERRED_RETRY
            } else {
                CHECK_INTERVAL
            })
            .await;
        }
    });
}

/// A manual check uses the same path as the automatic check. If automatic
/// updates are enabled it can therefore finish with an actual update; if they
/// are disabled it only reports that an update is available.
pub fn request_check(state: Arc<AppState>) {
    if !supported() {
        let _ = set_status(
            &state,
            UpdateState::Unsupported,
            "Автообновление доступно только в release-сборке для Windows.",
        );
        return;
    }
    if state.update_operation_running() {
        return;
    }
    tokio::spawn(run_check(state));
}

async fn run_check(state: Arc<AppState>) {
    if let Err(error) = check_and_maybe_update(state.clone()).await {
        let message = format!("{error:#}");
        tracing::warn!(%message, "update check failed");
        if let Ok(mut status) = state.update_snapshot() {
            status.state = UpdateState::Error;
            status.message = message.clone();
            status.checked_at = Some(chrono::Utc::now().to_rfc3339());
            let _ = state.set_update_status(status);
        }
        record_event(state.as_ref(), format!("Ошибка обновления: {message}"));
    }
}

async fn check_and_maybe_update(state: Arc<AppState>) -> Result<()> {
    if !supported() {
        return set_status(
            &state,
            UpdateState::Unsupported,
            "Автообновление доступно только в release-сборке для Windows.",
        );
    }
    if !state.begin_update_operation() {
        return Ok(());
    }
    let _operation = OperationGuard {
        state: state.as_ref(),
    };

    let config = state.store.config()?;
    if config.auto_update && state.update_blocked()? {
        return set_status(
            &state,
            UpdateState::Deferred,
            "Обновление отложено: агент или действие ввода ещё активны.",
        );
    }
    set_status(
        &state,
        UpdateState::Checking,
        "Проверяем официальные релизы…",
    )?;

    let client = reqwest::Client::builder()
        .user_agent(format!(
            "windows-game-ai-agent/{}",
            env!("CARGO_PKG_VERSION")
        ))
        .timeout(Duration::from_secs(30))
        .build()
        .context("не удалось создать HTTP client для обновления")?;
    let releases = fetch_releases(&client).await?;
    let candidate = select_latest(releases);
    let Some(candidate) = candidate else {
        let mut status = state.update_snapshot()?;
        status.latest_version = None;
        state.set_update_status(status)?;
        return set_status(
            &state,
            UpdateState::Idle,
            "Подходящих официальных релизов пока не найдено.",
        );
    };

    let mut status = state.update_snapshot()?;
    status.latest_version = Some(candidate.version.to_string());
    state.set_update_status(status)?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))
        .context("текущая версия приложения имеет некорректный semver")?;
    if candidate.version <= current {
        return set_status(
            &state,
            UpdateState::Idle,
            format!("Установлена актуальная версия {}; обновлений нет.", current),
        );
    }
    if !config.auto_update {
        return set_status(
            &state,
            UpdateState::Available,
            format!(
                "Доступна версия {}. Включите автообновление в настройках.",
                candidate.version
            ),
        );
    }
    if state.update_blocked()? {
        return set_status(
            &state,
            UpdateState::Deferred,
            "Новая версия найдена, но перезапуск отложен до завершения агента.",
        );
    }

    set_status(
        &state,
        UpdateState::Downloading,
        format!("Загружаем и проверяем версию {}…", candidate.version),
    )?;
    let current_exe =
        std::env::current_exe().context("не удалось определить путь к текущему exe")?;
    let app_bytes = download_asset(&client, &candidate.app).await?;
    let helper_bytes = download_asset(&client, &candidate.helper).await?;
    let app_checksum = download_checksum(&client, &candidate.app_checksum).await?;
    let helper_checksum = download_checksum(&client, &candidate.helper_checksum).await?;
    verify_checksum(&app_bytes, &app_checksum, APP_ASSET)?;
    verify_checksum(&helper_bytes, &helper_checksum, HELPER_ASSET)?;
    let staged = stage_update(&current_exe, &app_bytes, &helper_bytes).with_context(|| {
        format!(
            "не удалось подготовить обновление в {}",
            current_exe.display()
        )
    })?;
    let mut staged_cleanup = StagedCleanup {
        staged: &staged,
        armed: true,
    };

    // The setting can be changed while a download is in progress. Never cross
    // the restart boundary after the user has turned automatic updates off.
    if !state.store.config()?.auto_update {
        return set_status(
            &state,
            UpdateState::Available,
            "Автообновление выключено; замена приложения отменена.",
        );
    }

    if let Err(error) = state.begin_update_restart() {
        record_event(state.as_ref(), format!("Обновление отложено: {error}"));
        return set_status(&state, UpdateState::Deferred, error.to_string());
    }
    // If this guard is dropped for any reason before process exit, new agent
    // sessions are allowed again. The successful path exits without dropping it.
    let _restart_reservation = RestartReservation {
        state: state.as_ref(),
    };
    if !state.store.config()?.auto_update {
        return set_status(
            &state,
            UpdateState::Available,
            "Автообновление выключено; перезапуск отменён.",
        );
    }
    set_status(
        &state,
        UpdateState::Restarting,
        format!(
            "Версия {} готова; приложение перезапустится.",
            candidate.version
        ),
    )?;
    if let Err(error) = launch_helper(&staged) {
        return Err(error);
    }
    // The helper now owns the staged files. Do not remove them if this task is
    // cancelled while the old process is shutting down.
    staged_cleanup.disarm();
    record_event(
        state.as_ref(),
        format!(
            "Установлена версия {}; выполняется перезапуск.",
            candidate.version
        ),
    );
    // The helper waits for this PID, replaces the old executable, and starts the
    // new one. Exiting here is what allows the helper to replace the .exe on
    // Windows, where a running image cannot be overwritten safely.
    std::process::exit(0);
}

async fn fetch_releases(client: &reqwest::Client) -> Result<Vec<Release>> {
    let releases = client
        .get(RELEASES_URL)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .context("не удалось связаться с GitHub Releases")?
        .error_for_status()
        .context("GitHub Releases вернул ошибку")?
        .json::<Vec<Release>>()
        .await
        .context("GitHub Releases вернул неожиданный JSON")?;
    Ok(releases)
}

fn find_asset(release: &Release, name: &str) -> Option<ReleaseAsset> {
    release
        .assets
        .iter()
        .find(|asset| asset.name == name)
        .cloned()
}

fn candidate_from_release(release: Release) -> Option<Candidate> {
    // Drafts and prereleases are not considered safe hotfix channels. The
    // release workflow creates ordinary, immutable releases for main commits.
    if release.draft || release.prerelease {
        return None;
    }
    let version = Version::parse(
        release
            .tag_name
            .strip_prefix('v')
            .unwrap_or(&release.tag_name),
    )
    .ok()?;
    Some(Candidate {
        version,
        app: find_asset(&release, APP_ASSET)?,
        helper: find_asset(&release, HELPER_ASSET)?,
        app_checksum: find_asset(&release, APP_CHECKSUM_ASSET)?,
        helper_checksum: find_asset(&release, HELPER_CHECKSUM_ASSET)?,
    })
}

fn select_latest(releases: Vec<Release>) -> Option<Candidate> {
    let mut candidates: Vec<Candidate> = releases
        .into_iter()
        .filter_map(candidate_from_release)
        .collect();
    candidates.sort_by(|left, right| right.version.cmp(&left.version));
    candidates.into_iter().next()
}

fn official_asset_url(asset: &ReleaseAsset) -> bool {
    asset
        .browser_download_url
        .strip_prefix(RELEASE_URL_PREFIX)
        .is_some_and(|suffix| suffix.ends_with(&format!("/{}", asset.name)))
}

async fn download_asset(client: &reqwest::Client, asset: &ReleaseAsset) -> Result<Vec<u8>> {
    if !official_asset_url(asset) {
        bail!("отклонён неофициальный URL ассета {}", asset.name);
    }
    download_bytes(client, &asset.browser_download_url).await
}

async fn download_checksum(client: &reqwest::Client, asset: &ReleaseAsset) -> Result<String> {
    if !official_asset_url(asset) {
        bail!(
            "отклонён неофициальный URL контрольной суммы {}",
            asset.name
        );
    }
    let bytes = download_bytes(client, &asset.browser_download_url).await?;
    let text = String::from_utf8(bytes).context("контрольная сумма не является текстом UTF-8")?;
    parse_checksum(&text)
}

async fn download_bytes(client: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("не удалось скачать {url}"))?
        .error_for_status()
        .with_context(|| format!("сервер вернул ошибку для {url}"))?;
    if response
        .content_length()
        .is_some_and(|length| length > MAX_DOWNLOAD_BYTES as u64)
    {
        bail!("ассет обновления слишком большой");
    }
    let bytes = response
        .bytes()
        .await
        .context("не удалось прочитать загруженный ассет")?;
    if bytes.len() > MAX_DOWNLOAD_BYTES {
        bail!("ассет обновления слишком большой");
    }
    Ok(bytes.to_vec())
}

fn parse_checksum(text: &str) -> Result<String> {
    let checksum = text
        .split_whitespace()
        .next()
        .context("файл контрольной суммы пуст")?
        .to_ascii_lowercase();
    if checksum.len() != 64 || !checksum.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("контрольная сумма должна содержать ровно 64 hex-символа");
    }
    Ok(checksum)
}

fn verify_checksum(bytes: &[u8], expected: &str, asset_name: &str) -> Result<()> {
    let digest = Sha256::digest(bytes);
    let actual = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if actual != expected {
        bail!("SHA-256 не совпал для {asset_name}; загрузка отменена");
    }
    Ok(())
}

fn stage_update(current_exe: &Path, app_bytes: &[u8], helper_bytes: &[u8]) -> Result<StagedUpdate> {
    let parent = current_exe
        .parent()
        .context("текущий executable не имеет родительского каталога")?;
    let directory = parent.join(format!(".nexus-update-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&directory)
        .with_context(|| format!("не удалось создать каталог {}", directory.display()))?;
    let result: Result<StagedUpdate> = (|| {
        let executable = directory.join(APP_ASSET);
        let helper = directory.join(HELPER_ASSET);
        fs::write(&executable, app_bytes)
            .with_context(|| format!("не удалось записать {}", executable.display()))?;
        fs::write(&helper, helper_bytes)
            .with_context(|| format!("не удалось записать {}", helper.display()))?;
        Ok(StagedUpdate {
            directory: directory.clone(),
            current_exe: current_exe.to_path_buf(),
            executable,
            helper,
        })
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&directory);
    }
    result
}

fn cleanup_staged(staged: &StagedUpdate) {
    if let Err(error) = fs::remove_dir_all(&staged.directory) {
        tracing::warn!(path = %staged.directory.display(), %error, "could not clean update staging directory");
    }
}

#[cfg(target_os = "windows")]
fn launch_helper(staged: &StagedUpdate) -> Result<()> {
    Command::new(&staged.helper)
        .arg(std::process::id().to_string())
        .arg(&staged.current_exe)
        .arg(&staged.executable)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("не удалось запустить helper обновления")?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn launch_helper(_staged: &StagedUpdate) -> Result<()> {
    bail!("автообновление поддерживается только в Windows-sборке")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> ReleaseAsset {
        ReleaseAsset {
            name: name.to_string(),
            browser_download_url: format!("{RELEASE_URL_PREFIX}test/{name}"),
        }
    }

    fn release(tag: &str) -> Release {
        Release {
            tag_name: tag.to_string(),
            draft: false,
            prerelease: false,
            assets: vec![
                asset(APP_ASSET),
                asset(HELPER_ASSET),
                asset(APP_CHECKSUM_ASSET),
                asset(HELPER_CHECKSUM_ASSET),
            ],
        }
    }

    #[test]
    fn checksum_parser_accepts_standard_sha256sum_output() {
        let checksum = "a".repeat(64);
        assert_eq!(
            parse_checksum(&format!("{checksum}  app.exe\n")).unwrap(),
            checksum
        );
        assert!(parse_checksum("not-a-checksum").is_err());
    }

    #[test]
    fn release_selection_uses_version_not_tag_order() {
        let selected = select_latest(vec![release("v0.1.2+new"), release("v0.1.10+new")]);
        assert_eq!(selected.unwrap().version.to_string(), "0.1.10+new");
    }

    #[test]
    fn only_official_release_urls_are_accepted() {
        assert!(official_asset_url(&asset(APP_ASSET)));
        let mut external = asset(APP_ASSET);
        external.browser_download_url = "https://example.com/windows-game-ai-agent.exe".to_string();
        assert!(!official_asset_url(&external));
    }
}
