//! Tauri commands for the Devices page (multi-device management, see
//! docs/devices.md). All channel IO runs on the blocking thread pool; the
//! Rust-side entry points are shared with the CLI executor.

use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;
use tauri::State;

use crate::core::audit_log::AuditDraft;
use crate::core::companion_suites;
use crate::core::device_direct;
use crate::core::device_envelope::MessageKind;
use crate::core::device_identity;
use crate::core::devices::{self, DeviceInstructionRow};
#[cfg(test)]
use crate::core::devices::{DeviceInstruction, DeviceManifest};
use crate::core::signed_channel;
use crate::core::error::AppError;
use crate::core::skill_store::SkillStore;
use crate::core::ssh_tunnel::SshTunnelManager;

const PUBLISH_ATTEMPTS: u32 = 3;
const DEFAULT_INSTRUCTION_TTL_SECS: i64 = 7 * 24 * 3600;
const MIN_INSTRUCTION_TTL_SECS: i64 = 60;
const MAX_INSTRUCTION_TTL_SECS: i64 = 30 * 24 * 3600;

#[derive(Debug, Serialize)]
pub struct ChannelStatus {
    pub configured: bool,
    pub url_redacted: Option<String>,
    pub branch: String,
    pub local_device_id: String,
    pub local_device_name: String,
    pub online_threshold_secs: i64,
}

#[derive(Debug, Serialize)]
pub struct DeviceWithStatus {
    pub id: String,
    pub name: String,
    pub platform: Option<String>,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    pub online: bool,
    /// What this device last *reported*: per-agent deployed skills. This is
    /// the device's word about reality, never a local fact.
    pub skill_records: Vec<devices::DeviceSkillRecordRow>,
    /// Independently reported central library, not an Agent deployment list.
    pub library: devices::DeviceLibraryView,
    pub authorized_agents: Vec<device_direct::RemoteAgentInfo>,
    pub direct_connection: device_direct::DirectConnectionView,
    pub skill_descriptions: std::collections::HashMap<String, String>,
    pub skill_tags: std::collections::HashMap<String, Vec<String>>,
    pub skill_notes: std::collections::HashMap<String, String>,
    pub presets: Vec<device_direct::RemotePresetInfo>,
    pub hermes_bundled:
        std::collections::HashMap<String, Vec<device_direct::HermesBundledSkillInfo>>,
    pub available_tools: Vec<device_direct::RemoteToolOption>,
    pub companion_suites: Vec<companion_suites::CompanionSuiteStatus>,
    pub unregistered_central_skills: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct RemoteInstallActionResult {
    pub page: DevicesPage,
    pub installed_names: Vec<String>,
    pub assigned: usize,
    pub assign_errors: Vec<String>,
    pub preview: Option<crate::commands::skills::GitPreviewResult>,
}

#[derive(Debug, Serialize)]
pub struct RemoteAdoptActionResult {
    pub page: DevicesPage,
    pub adopted: Vec<String>,
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct RemoteSkillMetaActionResult {
    pub page: Option<DevicesPage>,
    pub document: Option<String>,
    pub files: Vec<String>,
    pub source_type: Option<String>,
    pub source_ref: Option<String>,
    pub central_path: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RemoteCompanionSuiteActionResult {
    pub page: DevicesPage,
    pub suites: Vec<companion_suites::CompanionSuiteStatus>,
    pub upgrade_result: Option<companion_suites::CompanionSuiteUpgradeResult>,
}

#[derive(Debug, Serialize)]
pub struct RemotePresetActionResult {
    pub page: DevicesPage,
    pub preset_id: Option<String>,
    pub applied: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct DevicesPage {
    pub channel: ChannelStatus,
    pub devices: Vec<DeviceWithStatus>,
    pub instructions: Vec<DeviceInstructionRow>,
    /// None means the current page came from the local projection without a
    /// channel fetch. Some contains all validation/import warnings from the
    /// refresh, including an empty list when no warnings were reported.
    pub snapshot_warnings: Option<Vec<String>>,
}

fn input_err(err: anyhow::Error) -> AppError {
    AppError::invalid_input(err.to_string())
}

fn git_err(err: anyhow::Error) -> AppError {
    AppError::classify_git_error(err.to_string())
}

/// Channel pushes race with other writers (another manager, an executor);
/// a rejected non-fast-forward push is resolved by re-cloning, so a couple
/// of attempts ride out normal contention.
fn with_retry<T>(mut op: impl FnMut() -> anyhow::Result<T>) -> anyhow::Result<T> {
    let mut last = None;
    for attempt in 0..PUBLISH_ATTEMPTS {
        match op() {
            Ok(value) => return Ok(value),
            Err(err) => {
                last = Some(err);
                if attempt + 1 < PUBLISH_ATTEMPTS {
                    std::thread::sleep(Duration::from_millis(1500));
                }
            }
        }
    }
    Err(last.unwrap())
}

fn channel_config_status(store: &SkillStore) -> Result<ChannelStatus, AppError> {
    let local_device_id = devices::local_device_id(store).map_err(|e| AppError::db(e))?;
    Ok(ChannelStatus {
        configured: devices::channel_url(store).is_some(),
        url_redacted: devices::channel_url(store).map(|url| devices::redact_url(&url)),
        branch: devices::channel_branch(store),
        local_device_id,
        local_device_name: devices::local_device_name(store),
        online_threshold_secs: devices::online_threshold_secs(store),
    })
}

fn build_page(store: &SkillStore) -> Result<DevicesPage, AppError> {
    let now = chrono::Utc::now().timestamp();
    let threshold = devices::online_threshold_secs(store);
    let sources = store.list_repository_sources().map_err(AppError::db)?;
    let mut devices_out = Vec::new();
    for row in store.get_devices().map_err(|e| AppError::db(e))? {
        let trusted = store.has_trusted_device_state(&row.id).map_err(|e| AppError::db(e))?;
        let last_seen_at = if trusted { row.last_seen_at } else { None };
        let online = devices::is_device_online(last_seen_at, threshold, now);
        let skill_records = if trusted {
            store.get_device_skill_records(Some(&row.id)).map_err(|e| AppError::db(e))?
        } else { Vec::new() };
        let library = devices::library_view(store, &row.id).map_err(|e| AppError::db(e))?;
        let authorized_agents =
            device_direct::get_known_agents(store, &row.id).map_err(AppError::db)?;
        let direct_connection =
            device_direct::get_direct_view(store, &row.id).map_err(AppError::db)?;
        let skill_descriptions =
            device_direct::get_skill_descriptions(store, &row.id).map_err(AppError::db)?;
        let skill_tags = device_direct::get_skill_tags(store, &row.id).map_err(AppError::db)?;
        let skill_notes = device_direct::get_skill_notes(store, &row.id).map_err(AppError::db)?;
        let presets = device_direct::get_remote_presets(store, &row.id).map_err(AppError::db)?;
        let hermes_bundled =
            device_direct::get_hermes_bundled(store, &row.id).map_err(AppError::db)?;
        let available_tools =
            device_direct::get_available_tools(store, &row.id).map_err(AppError::db)?;
        let companion_suites =
            device_direct::get_companion_suites(store, &row.id).map_err(AppError::db)?;
        let unregistered_central_skills =
            device_direct::get_unregistered_central_skills(store, &row.id).map_err(AppError::db)?;
        let name = if row.name == row.id {
            sources.iter().find(|source| source.device_id.as_deref() == Some(row.id.as_str()))
                .map(|source| source.name.clone()).unwrap_or(row.name)
        } else {
            row.name
        };
        devices_out.push(DeviceWithStatus {
            id: row.id,
            name,
            platform: row.platform,
            created_at: row.created_at,
            last_seen_at,
            online,
            skill_records,
            library,
            authorized_agents,
            direct_connection,
            skill_descriptions,
            skill_tags,
            skill_notes,
            presets,
            hermes_bundled,
            available_tools,
            companion_suites,
            unregistered_central_skills,
        });
    }
    let instructions = crate::core::device_receipts::published_requests(store).map_err(AppError::db)?;
    Ok(DevicesPage {
        channel: channel_config_status(store)?,
        devices: devices_out,
        instructions,
        snapshot_warnings: None,
    })
}

pub fn get_page_internal(store: &SkillStore) -> Result<DevicesPage, AppError> {
    build_page(store)
}

/// Fetches the channel (and/or any direct-connected devices) and rebuilds the
/// DB projection, then returns the fresh page. Purely additive on the DB side:
/// a failed or partial import is repaired by the next refresh, never by the user.
pub fn refresh_channel_internal(store: &SkillStore) -> Result<DevicesPage, AppError> {
    let tunnels = SshTunnelManager::new();
    refresh_channel_with_tunnels(store, &tunnels)
}

fn refresh_channel_with_tunnels(
    store: &SkillStore,
    tunnels: &SshTunnelManager,
) -> Result<DevicesPage, AppError> {
    let direct_ids = device_direct::list_direct_device_ids(store).map_err(AppError::db)?;
    let mut warnings = Vec::new();

    if !direct_ids.is_empty() {
        let mut successes = 0usize;
        let mut last_err = None;
        for device_id in &direct_ids {
            match device_direct::refresh_device_direct(store, tunnels, device_id) {
                Ok(_) => successes += 1,
                Err(err) => {
                    warnings.push(format!("direct refresh {device_id}: {err:#}"));
                    last_err = Some(err);
                }
            }
        }
        if successes == 0 {
            if let Some(err) = last_err {
                return Err(AppError::network(err));
            }
        }
    } else if let Some(url) = devices::channel_url(store) {
        let branch = devices::channel_branch(store);
        let snapshot =
            with_retry(|| devices::fetch_channel_snapshot(&url, &branch)).map_err(git_err)?;
        let summary = devices::import_snapshot(store, &snapshot).map_err(|e| AppError::db(e))?;
        warnings.extend(summary.warnings);
    } else {
        return Err(AppError::invalid_input("No direct-connected devices configured"));
    }

    let mut page = build_page(store)?;
    page.snapshot_warnings = Some(warnings);
    Ok(page)
}

/// Preserve warnings from both snapshot parsing and import validation. This
/// does not claim that an additive local projection is a complete inventory.
#[cfg(test)]
fn page_from_snapshot(
    store: &SkillStore,
    snapshot: &devices::ChannelSnapshot,
) -> Result<DevicesPage, AppError> {
    let summary = devices::import_snapshot(store, snapshot).map_err(|e| AppError::db(e))?;
    let mut page = build_page(store)?;
    page.snapshot_warnings = Some(summary.warnings);
    Ok(page)
}

pub fn set_channel_config_internal(
    store: &SkillStore,
    url: Option<String>,
    branch: Option<String>,
) -> Result<(), AppError> {
    devices::set_channel_config(store, url.as_deref(), branch.as_deref()).map_err(input_err)
}

#[cfg(test)]
fn manifest_from_row(row: &devices::DeviceRow) -> DeviceManifest {
    DeviceManifest {
        schema: devices::DEVICE_PROTOCOL_VERSION,
        id: row.id.clone(),
        name: row.name.clone(),
        platform: row.platform.clone(),
        first_seen: row.created_at,
        executor_version: None,
    }
}

pub fn add_device_internal(
    store: &SkillStore,
    name: &str,
    platform: Option<&str>,
) -> Result<devices::DeviceRow, AppError> {
    let name = name.trim();
    devices::validate_device_name(name).map_err(input_err)?;
    // A fresh unique id; the local machine keeps its own id from
    // `local_device_id`, so the two can never collide.
    let device_id = format!("dev-{}", uuid::Uuid::new_v4().simple());
    let row = devices::DeviceRow {
        id: device_id,
        name: name.to_string(),
        platform: platform.map(|p| p.trim().to_string()).filter(|p| !p.is_empty()),
        created_at: chrono::Utc::now().timestamp(),
        last_seen_at: None,
        last_state_commit: None,
    };
    store.upsert_device(&row).map_err(|e| AppError::db(e))?;
    store.log_audit(
        AuditDraft::new("device.add")
            .ok()
            .detail(format!("device {} registered", row.id)),
    );
    Ok(row)
}

pub fn remove_device_internal(store: &SkillStore, device_id: &str) -> Result<(), AppError> {
    devices::validate_device_id(device_id).map_err(input_err)?;
    store
        .get_device(device_id)
        .map_err(|e| AppError::db(e))?
        .ok_or_else(|| AppError::not_found(format!("device {device_id} not found")))?;
    store.delete_device(device_id).map_err(|e| AppError::db(e))?;
    store.log_audit(
        AuditDraft::new("device.remove")
            .ok()
            .detail(format!("device {device_id} removed from this app's projection")),
    );
    // The channel keeps the device's files; pruning them is a separate
    // explicit action so a removal here can never destroy evidence of what a
    // device actually executed.
    Ok(())
}

/// Unsigned instructions may be consumed by older devices. Do not publish them
/// until an authenticated command protocol is available.
#[allow(clippy::too_many_arguments)]
pub fn create_instruction_internal(
    _store: &SkillStore,
    _device_id: &str,
    _action: &str,
    _skill_url: Option<&str>,
    _skill_branch: Option<&str>,
    _skill_subpath: Option<&str>,
    _skill_name: Option<&str>,
    _agent_key: &str,
    _ttl_secs: Option<i64>,
) -> Result<DeviceInstructionRow, AppError> {
    Err(AppError::invalid_input("remote instruction publication is disabled until authenticated commands are available"))
}

/// Retained only for fake-fixture coverage; never compiled into product code.
#[cfg(test)]
#[allow(dead_code, clippy::too_many_arguments)]
fn create_unsigned_instruction_fixture(
    store: &SkillStore,
    device_id: &str,
    action: &str,
    skill_url: Option<&str>,
    skill_branch: Option<&str>,
    skill_subpath: Option<&str>,
    skill_name: Option<&str>,
    agent_key: &str,
    ttl_secs: Option<i64>,
) -> Result<DeviceInstructionRow, AppError> {
    let device = store
        .get_device(device_id)
        .map_err(|e| AppError::db(e))?
        .ok_or_else(|| AppError::not_found(format!("device {device_id} not found")))?;

    let ttl = ttl_secs
        .unwrap_or(DEFAULT_INSTRUCTION_TTL_SECS)
        .clamp(MIN_INSTRUCTION_TTL_SECS, MAX_INSTRUCTION_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    let instruction = DeviceInstruction {
        schema: devices::DEVICE_PROTOCOL_VERSION,
        id: format!("inst-{}", uuid::Uuid::new_v4().simple()),
        device_id: device.id.clone(),
        action: action.to_string(),
        skill_url: skill_url.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        skill_branch: skill_branch
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        skill_subpath: skill_subpath
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        skill_name: skill_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        agent_key: agent_key.to_string(),
        created_at: now,
        expires_at: Some(now + ttl),
        created_by: Some(devices::local_device_name(store)),
    };
    devices::validate_instruction(&instruction).map_err(input_err)?;

    let url = devices::channel_url(store).ok_or_else(|| {
        AppError::invalid_input("Device channel is not configured")
    })?;
    let branch = devices::channel_branch(store);
    let manifest = manifest_from_row(&device);
    // Publishing here is the moment of record: until the push succeeds, no
    // device can see the request, so the DB row is written only afterwards.
    let head = with_retry(|| {
        devices::publish_instructions_unsigned_fixture(&url, &branch, Some(&manifest), std::slice::from_ref(&instruction))
    })
    .map_err(git_err)?;

    let row = DeviceInstructionRow {
        id: instruction.id.clone(),
        device_id: instruction.device_id.clone(),
        action: instruction.action.clone(),
        skill_url: instruction.skill_url.clone(),
        skill_branch: instruction.skill_branch.clone(),
        skill_subpath: instruction.skill_subpath.clone(),
        skill_name: instruction.skill_name.clone(),
        agent_key: instruction.agent_key.clone(),
        created_at: instruction.created_at,
        expires_at: instruction.expires_at,
        created_by: instruction.created_by.clone(),
        instruction_commit: Some(head),
        receipt_commit: None,
        state: devices::TASK_STATE_PENDING.to_string(),
        receipt_status: None,
        receipt_reason: None,
        receipt_detail: None,
        receipt_at: None,
        executor_version: None,
    };
    store.upsert_device_instruction(&row).map_err(|e| AppError::db(e))?;
    store.log_audit(
        AuditDraft::new("device.instruct")
            .ok()
            .tool(instruction.agent_key.as_str())
            .detail(format!(
                "{} requested on device {} for skill {:?} ({})",
                instruction.action, device.name, instruction.skill_name, instruction.id
            )),
    );
    Ok(row)
}

// ── Tauri commands ──

#[tauri::command]
pub async fn devices_get_page(
    store: State<'_, Arc<SkillStore>>,
) -> Result<DevicesPage, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || get_page_internal(&store)).await?
}

#[tauri::command]
pub async fn devices_refresh_channel(
    store: State<'_, Arc<SkillStore>>,
    tunnels: State<'_, Arc<SshTunnelManager>>,
) -> Result<DevicesPage, AppError> {
    let store = store.inner().clone();
    let tunnels = tunnels.inner().clone();
    tauri::async_runtime::spawn_blocking(move || refresh_channel_with_tunnels(&store, &tunnels))
        .await?
}

#[tauri::command]
pub async fn devices_set_direct_connection(
    store: State<'_, Arc<SkillStore>>,
    tunnels: State<'_, Arc<SshTunnelManager>>,
    device_id: String,
    config: device_direct::DirectConnectionConfigInput,
) -> Result<DevicesPage, AppError> {
    let store = store.inner().clone();
    let tunnels = tunnels.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        device_direct::save_direct_config(&store, &tunnels, &device_id, config).map_err(input_err)?;
        build_page(&store)
    })
    .await?
}

#[tauri::command]
pub async fn devices_test_direct_connection(
    store: State<'_, Arc<SkillStore>>,
    tunnels: State<'_, Arc<SshTunnelManager>>,
    device_id: String,
    config: device_direct::DirectConnectionConfigInput,
) -> Result<device_direct::DirectConnectionTestResult, AppError> {
    let store = store.inner().clone();
    let tunnels = tunnels.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        device_direct::test_direct_connection(&store, &tunnels, &device_id, config)
            .map_err(AppError::network)
    })
    .await?
}

#[tauri::command]
pub async fn devices_refresh_device_direct(
    store: State<'_, Arc<SkillStore>>,
    tunnels: State<'_, Arc<SshTunnelManager>>,
    device_id: String,
) -> Result<DevicesPage, AppError> {
    let store = store.inner().clone();
    let tunnels = tunnels.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        device_direct::refresh_device_direct(&store, &tunnels, &device_id)
            .map_err(AppError::network)?;
        let mut page = build_page(&store)?;
        page.snapshot_warnings = Some(Vec::new());
        Ok(page)
    })
    .await?
}

#[tauri::command]
pub async fn devices_remote_preset_action(
    store: State<'_, Arc<SkillStore>>,
    tunnels: State<'_, Arc<SshTunnelManager>>,
    device_id: String,
    op: device_direct::RemotePresetOp,
) -> Result<RemotePresetActionResult, AppError> {
    let store = store.inner().clone();
    let tunnels = tunnels.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let resp = device_direct::execute_remote_preset_op(&store, &tunnels, &device_id, op)
            .map_err(AppError::network)?;
        let page = build_page(&store)?;
        Ok(RemotePresetActionResult {
            page,
            preset_id: resp.preset_id,
            applied: resp.applied,
            skipped: resp.skipped,
            errors: resp.errors,
        })
    })
    .await?
}

#[tauri::command]
pub async fn devices_toggle_hermes_bundled_skill(
    store: State<'_, Arc<SkillStore>>,
    tunnels: State<'_, Arc<SshTunnelManager>>,
    device_id: String,
    agent_key: String,
    skill_name: String,
    enabled: bool,
) -> Result<device_direct::DirectHermesBundledResponse, AppError> {
    let store = store.inner().clone();
    let tunnels = tunnels.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        device_direct::send_direct_hermes_bundled_toggle(
            &store,
            &tunnels,
            &device_id,
            &agent_key,
            &skill_name,
            enabled,
        )
        .map_err(AppError::network)
    })
    .await?
}

#[tauri::command]
pub async fn devices_set_remote_agent_enabled(
    store: State<'_, Arc<SkillStore>>,
    tunnels: State<'_, Arc<SshTunnelManager>>,
    device_id: String,
    agent_key: String,
    enabled: bool,
) -> Result<device_direct::DirectAgentAuthResponse, AppError> {
    let store = store.inner().clone();
    let tunnels = tunnels.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        device_direct::send_direct_agent_auth_toggle(
            &store,
            &tunnels,
            &device_id,
            &agent_key,
            enabled,
        )
        .map_err(AppError::network)
    })
    .await?
}

#[tauri::command]
pub async fn devices_companion_suite_action(
    store: State<'_, Arc<SkillStore>>,
    tunnels: State<'_, Arc<SshTunnelManager>>,
    device_id: String,
    op: companion_suites::CompanionSuiteOp,
) -> Result<RemoteCompanionSuiteActionResult, AppError> {
    let store = store.inner().clone();
    let tunnels = tunnels.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let resp = device_direct::send_direct_companion_suite_op(&store, &tunnels, &device_id, op)
            .map_err(AppError::network)?;
        let page = build_page(&store)?;
        Ok(RemoteCompanionSuiteActionResult {
            page,
            suites: resp.suites,
            upgrade_result: resp.upgrade_result,
        })
    })
    .await?
}

#[tauri::command]
pub async fn devices_remote_install_action(
    store: State<'_, Arc<SkillStore>>,
    tunnels: State<'_, Arc<SshTunnelManager>>,
    device_id: String,
    op: device_direct::RemoteInstallOp,
) -> Result<RemoteInstallActionResult, AppError> {
    let store = store.inner().clone();
    let tunnels = tunnels.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let resp = device_direct::send_direct_install_op(&store, &tunnels, &device_id, op)
            .map_err(AppError::network)?;
        let page = build_page(&store)?;
        Ok(RemoteInstallActionResult {
            page,
            installed_names: resp.installed_names,
            assigned: resp.assigned,
            assign_errors: resp.assign_errors,
            preview: resp.preview,
        })
    })
    .await?
}

#[tauri::command]
pub async fn devices_remote_adopt_action(
    store: State<'_, Arc<SkillStore>>,
    tunnels: State<'_, Arc<SshTunnelManager>>,
    device_id: String,
    op: device_direct::RemoteAdoptOp,
) -> Result<RemoteAdoptActionResult, AppError> {
    let store = store.inner().clone();
    let tunnels = tunnels.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let resp = device_direct::send_direct_adopt_op(&store, &tunnels, &device_id, op)
            .map_err(AppError::network)?;
        let page = build_page(&store)?;
        Ok(RemoteAdoptActionResult {
            page,
            adopted: resp.adopted,
            skipped: resp.skipped,
            errors: resp.errors,
        })
    })
    .await?
}

#[tauri::command]
pub async fn devices_remote_skill_meta_action(
    store: State<'_, Arc<SkillStore>>,
    tunnels: State<'_, Arc<SshTunnelManager>>,
    device_id: String,
    op: device_direct::RemoteSkillMetaOp,
) -> Result<RemoteSkillMetaActionResult, AppError> {
    let store = store.inner().clone();
    let tunnels = tunnels.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let resp = device_direct::send_direct_skill_meta_op(&store, &tunnels, &device_id, op)
            .map_err(AppError::network)?;
        let page = if resp.state_snapshot.is_some() {
            Some(build_page(&store)?)
        } else {
            None
        };
        Ok(RemoteSkillMetaActionResult {
            page,
            document: resp.document,
            files: resp.files,
            source_type: resp.source_type,
            source_ref: resp.source_ref,
            central_path: resp.central_path,
        })
    })
    .await?
}

#[tauri::command]
pub async fn companion_suites_list(
    store: State<'_, Arc<SkillStore>>,
) -> Result<Vec<companion_suites::CompanionSuiteStatus>, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        companion_suites::inspect_companion_suites(&store).map_err(AppError::io)
    })
    .await?
}

#[tauri::command]
pub async fn companion_suites_check(
    store: State<'_, Arc<SkillStore>>,
    suite_id: Option<String>,
) -> Result<Vec<companion_suites::CompanionSuiteStatus>, AppError> {
    let store = store.inner().clone();
    let proxy_url = store.proxy_url();
    tauri::async_runtime::spawn_blocking(move || {
        companion_suites::check_companion_suites(&store, suite_id.as_deref(), proxy_url.as_deref())
            .map_err(AppError::network)
    })
    .await?
}

#[tauri::command]
pub async fn companion_suite_upgrade(
    store: State<'_, Arc<SkillStore>>,
    suite_id: String,
) -> Result<companion_suites::CompanionSuiteUpgradeResult, AppError> {
    let store = store.inner().clone();
    let proxy_url = store.proxy_url();
    tauri::async_runtime::spawn_blocking(move || {
        companion_suites::upgrade_companion_suite(&store, &suite_id, proxy_url.as_deref())
            .map_err(AppError::network)
    })
    .await?
}

#[tauri::command]
pub async fn devices_set_channel_config(
    store: State<'_, Arc<SkillStore>>,
    url: Option<String>,
    branch: Option<String>,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        set_channel_config_internal(&store, url, branch)
    })
    .await?
}

#[tauri::command]
pub async fn devices_add_device(
    store: State<'_, Arc<SkillStore>>,
    name: String,
    platform: Option<String>,
) -> Result<devices::DeviceRow, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        add_device_internal(&store, &name, platform.as_deref())
    })
    .await?
}

#[tauri::command]
pub async fn devices_remove_device(
    store: State<'_, Arc<SkillStore>>,
    device_id: String,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || remove_device_internal(&store, &device_id)).await?
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn devices_create_instruction(
    store: State<'_, Arc<SkillStore>>,
    device_id: String,
    action: String,
    skill_url: Option<String>,
    skill_branch: Option<String>,
    skill_subpath: Option<String>,
    skill_name: Option<String>,
    agent_key: String,
    ttl_secs: Option<i64>,
) -> Result<DeviceInstructionRow, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        create_instruction_internal(
            &store,
            &device_id,
            &action,
            skill_url.as_deref(),
            skill_branch.as_deref(),
            skill_subpath.as_deref(),
            skill_name.as_deref(),
            &agent_key,
            ttl_secs,
        )
    })
    .await?
}

// ── Signed instruction publication ──
//
// The instruction is signed with this machine's identity and published to
// the configured channel. Publication is not execution: the target device
// verifies the signature against its locally paired key, claims the message
// id against replay, and runs its own authorization before any effect. The
// legacy unsigned path above stays disabled.

#[allow(clippy::too_many_arguments)]
fn create_signed_instruction_internal(
    store: &SkillStore,
    device_id: &str,
    action: &str,
    skill_url: Option<&str>,
    skill_branch: Option<&str>,
    skill_subpath: Option<&str>,
    skill_name: Option<&str>,
    agent_key: &str,
    ttl_secs: Option<i64>,
) -> Result<DeviceInstructionRow, AppError> {
    let url = devices::channel_url(store).ok_or_else(|| {
        AppError::invalid_input("configure the device channel before publishing instructions")
    })?;
    let branch = devices::channel_branch(store);
    let identity = device_identity::ensure_identity(store).map_err(input_err)?;
    let trim = |value: Option<&str>| {
        value
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let normalized_action = match action.trim() {
        "remove" => devices::ACTION_UNDEPLOY,
        other => other,
    };
    // Pin the exact revision the operator is publishing: resolve the
    // source's current head now, and the device refuses any other commit.
    let skill_commit = match normalized_action {
        devices::ACTION_DEPLOY => {
            let url = skill_url.map(|u| u.trim()).filter(|u| !u.is_empty()).ok_or_else(|| {
                AppError::invalid_input("deploy requires a skill repository URL")
            })?;
            Some(with_retry(|| {
                devices::resolve_remote_head(url, skill_branch.as_deref())
            }).map_err(git_err)?)
        }
        _ => None,
    };
    let payload = signed_channel::SignedCommandPayload {
        schema: signed_channel::SIGNED_COMMAND_SCHEMA,
        action: normalized_action.to_string(),
        skill_url: trim(skill_url),
        skill_branch: trim(skill_branch),
        skill_subpath: trim(skill_subpath),
        skill_commit,
        skill_name: trim(skill_name),
        agent_key: agent_key.trim().to_string(),
        issued_by: identity.device_id.clone(),
        issued_by_name: Some(devices::local_device_name(store)),
        target_device: device_id.trim().to_string(),
    };
    let now = chrono::Utc::now().timestamp();
    let ttl = ttl_secs.unwrap_or(signed_channel::DEFAULT_COMMAND_TTL_SECS);
    let message = signed_channel::create_signed_command(
        &identity, device_id, &payload, now, ttl,
    )
    .map_err(input_err)?;
    publish_prepared_signed_instruction(store, &url, &branch, &payload, &message)
}

pub(crate) fn publish_prepared_signed_instruction(
    store: &SkillStore,
    url: &str,
    branch: &str,
    payload: &signed_channel::SignedCommandPayload,
    message: &signed_channel::SignedChannelMessage,
) -> Result<DeviceInstructionRow, AppError> {
    let device_id = payload.target_device.as_str();
    let id = &message.envelope.message_id;
    if let Some(existing) = store.get_device_instruction(id).map_err(AppError::db)? {
        if existing.instruction_commit.is_some() {
            return Ok(existing);
        }
    }
    // Record locally first. The request becomes eligible for receipt
    // projection only after the channel confirms the publication.
    let mut row = DeviceInstructionRow {
        id: message.envelope.message_id.clone(),
        device_id: device_id.to_string(),
        action: payload.action.clone(),
        skill_url: payload.skill_url.clone(),
        skill_branch: payload.skill_branch.clone(),
        skill_subpath: payload.skill_subpath.clone(),
        skill_name: payload.skill_name.clone(),
        agent_key: payload.agent_key.clone(),
        created_at: message.envelope.issued_at,
        expires_at: Some(message.envelope.expires_at),
        created_by: Some(payload.issued_by.clone()),
        instruction_commit: None,
        receipt_commit: None,
        state: devices::TASK_STATE_PENDING.to_string(),
        receipt_status: None,
        receipt_reason: None,
        receipt_detail: None,
        receipt_at: None,
        executor_version: None,
    };
    store.upsert_device_instruction(&row).map_err(AppError::db)?;
    let commit = with_retry(|| {
        signed_channel::publish_signed_command(store, url, branch, device_id, message)
    })
    .map_err(git_err)?;
    crate::core::device_receipts::remember_publication(store, &row.id, url, branch, &commit)
        .map_err(AppError::db)?;
    row.instruction_commit = Some(commit.clone());
    store.log_audit(
        AuditDraft::new("device.instruction.signed_publish")
            .ok()
            .detail(format!(
                "signed command {} ({}/{}) published to device {} at commit {}",
                message.envelope.message_id,
                payload.action,
                payload.agent_key,
                device_id,
                &commit[..commit.len().min(12)]
            )),
    );
    Ok(row)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn devices_create_signed_instruction(
    store: State<'_, Arc<SkillStore>>,
    tunnels: State<'_, Arc<SshTunnelManager>>,
    device_id: String,
    action: String,
    skill_url: Option<String>,
    skill_branch: Option<String>,
    skill_subpath: Option<String>,
    skill_name: Option<String>,
    agent_key: String,
    ttl_secs: Option<i64>,
) -> Result<DeviceInstructionRow, AppError> {
    let store = store.inner().clone();
    let tunnels = tunnels.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        if device_direct::has_direct_connection(&store, &device_id).map_err(AppError::db)? {
            return device_direct::execute_direct_command(
                &store,
                &tunnels,
                &device_id,
                &action,
                skill_url.as_deref(),
                skill_branch.as_deref(),
                skill_subpath.as_deref(),
                skill_name.as_deref(),
                &agent_key,
                ttl_secs,
            )
            .map_err(AppError::network);
        }
        create_signed_instruction_internal(
            &store,
            &device_id,
            &action,
            skill_url.as_deref(),
            skill_branch.as_deref(),
            skill_subpath.as_deref(),
            skill_name.as_deref(),
            &agent_key,
            ttl_secs,
        )
    })
    .await?
}

// ── Device identity and pairing ──
//
// The identity is this machine's Ed25519 signing key; pairing imports a
// peer's public key only after the user compares and approves fingerprints.
// None of these commands publish anything or authorize any execution.

#[derive(Debug, Serialize)]
pub struct IdentityStatus {
    pub device_id: String,
    pub key_id: String,
    pub fingerprint: String,
}

fn identity_status_internal(store: &SkillStore) -> Result<IdentityStatus, AppError> {
    let identity = device_identity::ensure_identity(store).map_err(input_err)?;
    Ok(IdentityStatus {
        device_id: identity.device_id.clone(),
        key_id: identity.key_id.clone(),
        fingerprint: identity.fingerprint(),
    })
}

#[tauri::command]
pub async fn devices_identity_get(
    store: State<'_, Arc<SkillStore>>,
) -> Result<IdentityStatus, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || identity_status_internal(&store)).await?
}

fn pairing_manifest_internal(
    store: &SkillStore,
    purposes: Vec<MessageKind>,
) -> Result<device_identity::PairingManifest, AppError> {
    let identity = device_identity::ensure_identity(store).map_err(input_err)?;
    identity.pairing_manifest(&purposes).map_err(input_err)
}

/// Export this machine's pairing manifest (public material only) for the
/// requested message kinds. The caller hands it to the peer device out of
/// band; nothing is sent anywhere by this command.
#[tauri::command]
pub async fn devices_pairing_export(
    store: State<'_, Arc<SkillStore>>,
    purposes: Vec<MessageKind>,
) -> Result<device_identity::PairingManifest, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || pairing_manifest_internal(&store, purposes))
        .await?
}

fn pairing_preview_internal(
    manifest_json: &str,
) -> Result<device_identity::PairingPreview, AppError> {
    device_identity::preview_pairing_manifest(manifest_json).map_err(input_err)
}

/// Parse a peer's manifest and recompute its fingerprint for display. The
/// user must compare this fingerprint with the sending device before calling
/// `devices_pairing_approve`.
#[tauri::command]
pub async fn devices_pairing_preview(
    manifest_json: String,
) -> Result<device_identity::PairingPreview, AppError> {
    tauri::async_runtime::spawn_blocking(move || pairing_preview_internal(&manifest_json)).await?
}

fn pairing_approve_internal(
    store: &SkillStore,
    manifest_json: &str,
) -> Result<device_identity::PairingPreview, AppError> {
    let preview = device_identity::approve_pairing_manifest(store, manifest_json)
        .map_err(input_err)?;
    store.log_audit(
        AuditDraft::new("device.pairing.approve")
            .ok()
            .detail(format!(
                "paired device {} key {} for {:?}",
                preview.device_id, preview.key_id, preview.purposes
            )),
    );
    Ok(preview)
}

/// Register an approved peer key in the local trust store. Idempotent for
/// the same key; refuses to replace an existing key or revive a revoked one.
#[tauri::command]
pub async fn devices_pairing_approve(
    store: State<'_, Arc<SkillStore>>,
    manifest_json: String,
) -> Result<device_identity::PairingPreview, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || pairing_approve_internal(&store, &manifest_json))
        .await?
}

/// Inspect a single local agent directory without opening the store, writing
/// agent files, publishing device state or consuming channel instructions.
#[tauri::command]
pub async fn devices_inspect_local(
    agent_dir: String,
    allowed_roots: Vec<String>,
) -> Result<crate::core::device_inventory::Inventory, String> {
    let path = agent_dir.trim().to_string();
    if path.is_empty() { return Err("agent directory is required".into()); }
    if allowed_roots.iter().any(|root| root.trim().is_empty()) {
        return Err("allowed roots must not be empty".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let roots: Vec<std::path::PathBuf> = allowed_roots.iter().map(|root| std::path::PathBuf::from(root.as_str())).collect();
        crate::core::device_inventory::inspect(std::path::Path::new(&path), &roots)
    }).await.map_err(|_| "inventory inspection failed".to_string())
}

#[cfg(test)]
mod snapshot_warning_tests {
    use super::*;
    use crate::core::devices::{ChannelSnapshot, DeviceInstruction, DeviceReceipt};

    #[test]
    fn device_unsigned_instruction_publication_is_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let store = SkillStore::new(&dir.path().join("test.db")).unwrap();
        let err = create_instruction_internal(
            &store, "dev-fixture", "deploy", Some("https://example.invalid/fixture.git"),
            None, None, Some("fixture"), "codex", None
        ).unwrap_err();
        assert!(err.message.contains("publication is disabled"));
        assert!(store.get_device("dev-fixture").unwrap().is_none());
    }

    #[test]
    fn device_page_preserves_fetch_and_import_warnings_and_unknown_cache_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = SkillStore::new(&dir.path().join("test.db")).unwrap();
        // A cached-only page has not checked the channel in this request.
        assert!(get_page_internal(&store).unwrap().snapshot_warnings.is_none());

        let instruction = DeviceInstruction {
            schema: devices::DEVICE_PROTOCOL_VERSION,
            id: "inst-fixture".into(),
            device_id: "dev-fixture".into(),
            action: "deploy".into(),
            skill_url: Some("https://example.com/fixture.git".into()),
            skill_branch: None,
            skill_subpath: None,
            skill_name: Some("fixture".into()),
            agent_key: "codex".into(),
            created_at: 1,
            expires_at: None,
            created_by: None,
        };
        // Valid receipt syntax but a wrong device: import must refuse it and
        // the page must show this warning in addition to parse warnings.
        let receipt = DeviceReceipt {
            schema: devices::DEVICE_PROTOCOL_VERSION,
            instruction_id: "inst-fixture".into(),
            device_id: "dev-other".into(),
            status: "success".into(),
            reason: None,
            instruction_commit: Some("abc".into()),
            detail: None,
            executor_version: None,
            finished_at: 2,
        };
        let snapshot = ChannelSnapshot {
            instructions: vec![(instruction, "abc".into())],
            receipts: vec![(receipt, "def".into())],
            warnings: vec!["fixtures/state.json: invalid".into()],
            ..Default::default()
        };
        let page = page_from_snapshot(&store, &snapshot).unwrap();
        let warnings = page.snapshot_warnings.unwrap();
        assert!(warnings.iter().any(|w| w.contains("fixtures/state.json")));
        assert!(warnings.iter().any(|w| w.contains("unsigned deployment")));
        assert!(page.instructions.is_empty());

        let clean = page_from_snapshot(&store, &ChannelSnapshot::default()).unwrap();
        assert_eq!(clean.snapshot_warnings, Some(Vec::new()));
    }

    #[test]
    fn device_page_hides_legacy_unverified_presence_and_records() {
        let dir = tempfile::tempdir().unwrap();
        let store = SkillStore::new(&dir.path().join("test.db")).unwrap();
        let now = chrono::Utc::now().timestamp();
        store.upsert_device(&devices::DeviceRow {
            id: "legacy-device".into(), name: "legacy".into(), platform: None,
            created_at: now, last_seen_at: Some(now), last_state_commit: Some("old".into()),
        }).unwrap();
        store.replace_device_skill_records("legacy-device", &[devices::DeviceSkillRecordRow {
            device_id: "legacy-device".into(), agent_key: "codex".into(), skill_name: "unverified".into(),
            content_hash: None, deployed_at: None, reported_commit: None,
        }]).unwrap();
        let page = get_page_internal(&store).unwrap();
        assert_eq!(page.devices.len(), 1);
        assert!(!page.devices[0].online);
        assert!(page.devices[0].last_seen_at.is_none());
        assert!(page.devices[0].skill_records.is_empty());
    }

    #[test]
    fn signed_instruction_supports_link_local_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let store = SkillStore::new(&dir.path().join("test.db")).unwrap();
        let remote = dir.path().join("channel.git");
        assert!(std::process::Command::new("git")
            .args(["init", "--bare"])
            .arg(&remote)
            .output()
            .unwrap()
            .status
            .success());
        let url = remote.to_string_lossy().to_string();
        let branch = "skills-manager-devices";
        store.set_setting(devices::SETTING_DEVICE_CHANNEL_URL, &url).unwrap();
        store.set_setting(devices::SETTING_DEVICE_CHANNEL_BRANCH, branch).unwrap();
        store.upsert_device(&devices::DeviceRow {
            id: "dev-remote".to_string(),
            name: "remote".to_string(),
            platform: None,
            created_at: 1,
            last_seen_at: None,
            last_state_commit: None,
        }).unwrap();

        let link_row = create_signed_instruction_internal(
            &store,
            "dev-remote",
            "link-local",
            None,
            None,
            None,
            Some("demo-skill"),
            "codex",
            None,
        )
        .unwrap();
        assert_eq!(link_row.action, devices::ACTION_LINK_LOCAL);
        assert!(link_row.skill_url.is_none());
        assert!(link_row.instruction_commit.is_some());

        let remove_row = create_signed_instruction_internal(
            &store,
            "dev-remote",
            "remove",
            None,
            None,
            None,
            Some("demo-skill"),
            "codex",
            None,
        )
        .unwrap();
        assert_eq!(remove_row.action, devices::ACTION_UNDEPLOY);
        assert!(remove_row.skill_url.is_none());
        assert!(remove_row.instruction_commit.is_some());

        let commands = signed_channel::fetch_signed_commands(&url, branch, "dev-remote").unwrap();
        assert_eq!(commands.len(), 2);
    }
}
