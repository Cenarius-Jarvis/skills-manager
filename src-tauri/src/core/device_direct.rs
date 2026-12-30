//! Direct remote device management over an HTTP(S) control plane
//! (either directly or forwarded through a managed SSH tunnel).
//!
//! Remote side (`serve_daemon`):
//! - `GET /v1/health` -> device identity, platform, version, timestamp
//! - `GET /v1/state` -> real-time authorized agents, agent deployments, and central library
//! - `POST /v1/commands` -> verifies & executes a `SignedChannelMessage` synchronously
//!   and returns the signed receipt plus a fresh `DirectStateSnapshot`
//!
//! Manager side:
//! - Stores per-device `DirectConnectionConfig` under `device.direct.<device_id>`
//! - Stores cached `Vec<RemoteAgentInfo>` under `device.known_agents.<device_id>`
//! - Tests health, pulls live state snapshots into the local SQLite projection,
//!   and dispatches signed commands synchronously without waiting for Git polling.

use anyhow::{bail, Context, Result};
use reqwest::blocking::Client;
use ring::constant_time::verify_slices_are_equal;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::commands::skills as skill_commands;

use super::audit_log::AuditDraft;
use super::central_repo;
use super::companion_suites::{
    self, CompanionSuiteOp, CompanionSuiteStatus, CompanionSuiteUpgradeResult,
};
use super::content_hash;
use super::device_envelope::{self, MessageKind};
use super::device_executor;
use super::device_identity;
use super::device_pairing;
use super::device_signed_executor::{
    self, SignedReceiptPayload, RECEIPT_STATUS_SUCCESS, RECEIPT_STATUS_UNKNOWN,
};
use super::devices::{
    self, AgentStateReport, DeviceInstructionRow, DeviceLibraryView, DeviceRow,
    DeviceSkillRecordRow, DeviceStateReport, LibraryReport,
};
use super::installer;
use super::signed_channel::{self, SignedChannelMessage, SignedCommandPayload};
use super::skill_metadata;
use super::skill_store::{ScenarioRecord, SkillRecord, SkillStore, SkillTargetRecord};
use super::ssh_tunnel::{self, SshTunnelManager};
use super::sync_engine::{self, ReplacePolicy, SyncMode, TargetState};
use super::sync_metadata;
use super::tool_adapters;

pub const DIRECT_PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_DIRECT_PORT: u16 = 17420;
/// Bounded clock-skew tolerance (seconds) between manager and remote device
/// for synchronous direct control requests, matching `verify_direct_receipt`.
pub(crate) const DIRECT_CLOCK_SKEW_SECS: i64 = 30;
const MAX_COMMAND_BODY_BYTES: usize = 1024 * 1024;
const DAEMON_TOKEN_SETTING: &str = "device.daemon_token";
const AGENT_AUTH_PREFIX: &str = "device.agent_auth.";
const DIRECT_CONFIG_PREFIX: &str = "device.direct.";
const KNOWN_AGENTS_PREFIX: &str = "device.known_agents.";
const SKILL_DESCRIPTIONS_PREFIX: &str = "device.skill_descriptions.";
const PRESETS_PREFIX: &str = "device.presets.";
const HERMES_BUNDLED_PREFIX: &str = "device.hermes_bundled.";
const AVAILABLE_TOOLS_PREFIX: &str = "device.available_tools.";
const COMPANION_SUITES_PREFIX: &str = "device.companion_suites.";
const UNREGISTERED_CENTRAL_PREFIX: &str = "device.unregistered_central.";
const SKILL_TAGS_PREFIX: &str = "device.skill_tags.";
const SKILL_NOTES_PREFIX: &str = "device.skill_notes.";
const MAX_REMOTE_DOC_BYTES: usize = 1024 * 1024;
const HERMES_DISCOVERY_DISABLED_SETTING: &str = "device.hermes_discovery_disabled";
const DIRECT_STATE_TRUSTED_PREFIX: &str = "device.direct_state_trusted.";
const DIRECT_REQUEST_PREFIX: &str = "device.direct-request.v1.";

const HTTP_CONNECT_TIMEOUT_SECS: u64 = 10;
const HTTP_COMMAND_TIMEOUT_SECS: u64 = 120;
const HTTP_COMPANION_TIMEOUT_SECS: u64 = 300;

fn default_remote_port() -> u16 {
    DEFAULT_DIRECT_PORT
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectTransportMode {
    #[default]
    Disabled,
    SshTunnel,
    Http,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectConnectionConfig {
    #[serde(default)]
    pub mode: DirectTransportMode,
    #[serde(default)]
    pub ssh_host: Option<String>,
    #[serde(default)]
    pub ssh_port: Option<u16>,
    #[serde(default = "default_remote_port")]
    pub remote_port: u16,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub insecure_skip_tls_verify: bool,
}

impl Default for DirectConnectionConfig {
    fn default() -> Self {
        Self {
            mode: DirectTransportMode::Disabled,
            ssh_host: None,
            ssh_port: None,
            remote_port: DEFAULT_DIRECT_PORT,
            base_url: None,
            bearer_token: None,
            insecure_skip_tls_verify: false,
        }
    }
}

/// Frontend input payload for saving or testing a direct connection.
/// When `bearer_token` is `None` and `clear_token` is `false`, the existing
/// stored token is preserved.
#[derive(Debug, Clone, Deserialize)]
pub struct DirectConnectionConfigInput {
    pub mode: DirectTransportMode,
    #[serde(default)]
    pub ssh_host: Option<String>,
    #[serde(default)]
    pub ssh_port: Option<u16>,
    #[serde(default = "default_remote_port")]
    pub remote_port: u16,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub clear_token: bool,
    #[serde(default)]
    pub insecure_skip_tls_verify: bool,
}

/// Redacted view safe to send to the frontend (never includes raw bearer token).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectConnectionView {
    pub mode: DirectTransportMode,
    pub ssh_host: Option<String>,
    pub ssh_port: Option<u16>,
    pub remote_port: u16,
    pub base_url: Option<String>,
    pub has_token: bool,
    pub insecure_skip_tls_verify: bool,
}

impl Default for DirectConnectionView {
    fn default() -> Self {
        Self {
            mode: DirectTransportMode::Disabled,
            ssh_host: None,
            ssh_port: None,
            remote_port: DEFAULT_DIRECT_PORT,
            base_url: None,
            has_token: false,
            insecure_skip_tls_verify: false,
        }
    }
}

impl From<&DirectConnectionConfig> for DirectConnectionView {
    fn from(config: &DirectConnectionConfig) -> Self {
        Self {
            mode: config.mode,
            ssh_host: config.ssh_host.clone(),
            ssh_port: config.ssh_port,
            remote_port: config.remote_port,
            base_url: config.base_url.clone(),
            has_token: config
                .bearer_token
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty()),
            insecure_skip_tls_verify: config.insecure_skip_tls_verify,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAgentInfo {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectHealthResponse {
    pub schema: u32,
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub executor_version: String,
    pub timestamp: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectConnectionTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub executor_version: String,
    pub device_id_matches: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemotePresetInfo {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub sort_order: i32,
    #[serde(default)]
    pub skill_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RemotePresetOp {
    Create {
        name: String,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        icon: Option<String>,
    },
    Update {
        preset_id: String,
        name: String,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        icon: Option<String>,
    },
    Delete {
        preset_id: String,
    },
    SetSkill {
        preset_id: String,
        skill_name: String,
        included: bool,
    },
    DeployToAgents {
        preset_id: String,
        agent_keys: Vec<String>,
    },
    UndeployFromAgents {
        preset_id: String,
        agent_keys: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedPresetCommandPayload {
    pub schema: u32,
    pub target_device: String,
    pub issued_by: String,
    pub op: RemotePresetOp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectPresetResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    pub applied: usize,
    pub skipped: usize,
    #[serde(default)]
    pub errors: Vec<String>,
    pub state_snapshot: DirectStateSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HermesBundledSkillInfo {
    pub name: String,
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub enabled: bool,
    #[serde(default)]
    pub essential: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedHermesBundledCommandPayload {
    pub schema: u32,
    pub target_device: String,
    pub issued_by: String,
    pub agent_key: String,
    pub skill_name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectHermesBundledResponse {
    pub ok: bool,
    pub agent_key: String,
    pub skill_name: String,
    pub enabled: bool,
    pub state_snapshot: DirectStateSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteToolOption {
    pub key: String,
    pub name: String,
    pub skills_dir: String,
    pub detected: bool,
    pub authorized: bool,
    #[serde(default)]
    pub managed_by_hermes_discovery: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedAgentAuthCommandPayload {
    pub schema: u32,
    pub target_device: String,
    pub issued_by: String,
    pub agent_key: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectAgentAuthResponse {
    pub ok: bool,
    pub agent_key: String,
    pub enabled: bool,
    pub state_snapshot: DirectStateSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedCompanionSuiteCommandPayload {
    pub schema: u32,
    pub target_device: String,
    pub issued_by: String,
    pub op: CompanionSuiteOp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectCompanionSuiteResponse {
    pub ok: bool,
    #[serde(default)]
    pub suites: Vec<CompanionSuiteStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_result: Option<CompanionSuiteUpgradeResult>,
    pub state_snapshot: DirectStateSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RemoteInstallOp {
    InstallSkillsSh {
        source: String,
        skill_id: String,
        #[serde(default)]
        assign_agent_keys: Vec<String>,
    },
    PreviewGit {
        repo_url: String,
    },
    ConfirmGit {
        repo_url: String,
        temp_dir: String,
        items: Vec<skill_commands::SkillInstallItem>,
        #[serde(default)]
        assign_agent_keys: Vec<String>,
    },
    CancelGitPreview {
        temp_dir: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedInstallCommandPayload {
    pub schema: u32,
    pub target_device: String,
    pub issued_by: String,
    pub op: RemoteInstallOp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectInstallResponse {
    pub ok: bool,
    #[serde(default)]
    pub installed_names: Vec<String>,
    #[serde(default)]
    pub assigned: usize,
    #[serde(default)]
    pub assign_errors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<skill_commands::GitPreviewResult>,
    pub state_snapshot: DirectStateSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RemoteAdoptOp {
    AdoptAgentSkill {
        agent_key: String,
        skill_name: String,
        #[serde(default)]
        new_name: Option<String>,
        #[serde(default)]
        overwrite: bool,
    },
    AdoptCentralSkill {
        skill_name: String,
    },
    AdoptAllUnmanaged,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedAdoptCommandPayload {
    pub schema: u32,
    pub target_device: String,
    pub issued_by: String,
    pub op: RemoteAdoptOp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectAdoptResponse {
    pub ok: bool,
    #[serde(default)]
    pub adopted: Vec<String>,
    #[serde(default)]
    pub skipped: Vec<String>,
    #[serde(default)]
    pub errors: Vec<String>,
    pub state_snapshot: DirectStateSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RemoteSkillMetaOp {
    SetTags {
        skill_name: String,
        tags: Vec<String>,
    },
    SetNote {
        skill_name: String,
        note: String,
    },
    RenameTag {
        old_name: String,
        new_name: String,
    },
    DeleteTag {
        name: String,
    },
    GetDocument {
        skill_name: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedSkillMetaCommandPayload {
    pub schema: u32,
    pub target_device: String,
    pub issued_by: String,
    pub op: RemoteSkillMetaOp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectSkillMetaResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub central_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_snapshot: Option<DirectStateSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectStateSnapshot {
    pub schema: u32,
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub executor_version: String,
    pub reported_at: i64,
    #[serde(default)]
    pub authorized_agents: Vec<RemoteAgentInfo>,
    pub state: DeviceStateReport,
    pub library: LibraryReport,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub skill_descriptions: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub skill_tags: HashMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub skill_notes: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<RemotePresetInfo>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub hermes_bundled: HashMap<String, Vec<HermesBundledSkillInfo>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_tools: Vec<RemoteToolOption>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub companion_suites: Vec<CompanionSuiteStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unregistered_central_skills: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectCommandResponse {
    pub receipt: SignedChannelMessage,
    pub receipt_payload: SignedReceiptPayload,
    pub state_snapshot: DirectStateSnapshot,
}

// ── Settings keys & validation ──

fn direct_config_key(device_id: &str) -> Result<String> {
    devices::validate_device_id(device_id)?;
    Ok(format!("{DIRECT_CONFIG_PREFIX}{device_id}"))
}

fn known_agents_key(device_id: &str) -> Result<String> {
    devices::validate_device_id(device_id)?;
    Ok(format!("{KNOWN_AGENTS_PREFIX}{device_id}"))
}

fn skill_descriptions_key(device_id: &str) -> Result<String> {
    devices::validate_device_id(device_id)?;
    Ok(format!("{SKILL_DESCRIPTIONS_PREFIX}{device_id}"))
}

fn presets_key(device_id: &str) -> Result<String> {
    devices::validate_device_id(device_id)?;
    Ok(format!("{PRESETS_PREFIX}{device_id}"))
}

fn hermes_bundled_key(device_id: &str) -> Result<String> {
    devices::validate_device_id(device_id)?;
    Ok(format!("{HERMES_BUNDLED_PREFIX}{device_id}"))
}

fn available_tools_key(device_id: &str) -> Result<String> {
    devices::validate_device_id(device_id)?;
    Ok(format!("{AVAILABLE_TOOLS_PREFIX}{device_id}"))
}

fn companion_suites_key(device_id: &str) -> Result<String> {
    devices::validate_device_id(device_id)?;
    Ok(format!("{COMPANION_SUITES_PREFIX}{device_id}"))
}

fn unregistered_central_key(device_id: &str) -> Result<String> {
    devices::validate_device_id(device_id)?;
    Ok(format!("{UNREGISTERED_CENTRAL_PREFIX}{device_id}"))
}

fn skill_tags_key(device_id: &str) -> Result<String> {
    devices::validate_device_id(device_id)?;
    Ok(format!("{SKILL_TAGS_PREFIX}{device_id}"))
}

fn skill_notes_key(device_id: &str) -> Result<String> {
    devices::validate_device_id(device_id)?;
    Ok(format!("{SKILL_NOTES_PREFIX}{device_id}"))
}

fn direct_trusted_key(device_id: &str) -> Result<String> {
    devices::validate_device_id(device_id)?;
    Ok(format!("{DIRECT_STATE_TRUSTED_PREFIX}{device_id}"))
}

fn direct_request_key(instruction_id: &str) -> String {
    format!("{DIRECT_REQUEST_PREFIX}{instruction_id}")
}

fn normalize_base_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        bail!("base_url is required for HTTP direct mode");
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\0')
    {
        bail!("base_url must not contain whitespace or control characters");
    }
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .ok_or_else(|| anyhow::anyhow!("base_url must start with http:// or https://"))?;
    let host_part = rest.split('/').next().unwrap_or("");
    if host_part.is_empty() {
        bail!("base_url must include a host");
    }
    Ok(trimmed.to_string())
}

fn validate_bearer_token(token: &str) -> Result<()> {
    if token.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
        bail!("bearer token must not contain control or newline characters");
    }
    Ok(())
}

pub fn validate_direct_config(config: &DirectConnectionConfig) -> Result<()> {
    if config.remote_port == 0 {
        bail!("remote_port must be non-zero");
    }
    if config.ssh_port == Some(0) {
        bail!("ssh_port must be non-zero");
    }
    if let Some(token) = &config.bearer_token {
        validate_bearer_token(token)?;
    }
    match config.mode {
        DirectTransportMode::Disabled => {}
        DirectTransportMode::SshTunnel => {
            let host = config
                .ssh_host
                .as_deref()
                .context("ssh_host is required for SSH tunnel mode")?;
            ssh_tunnel::validate_ssh_host(host)?;
        }
        DirectTransportMode::Http => {
            let url = config
                .base_url
                .as_deref()
                .context("base_url is required for HTTP direct mode")?;
            normalize_base_url(url)?;
        }
    }
    Ok(())
}

pub fn merge_config_input(
    existing: Option<&DirectConnectionConfig>,
    input: DirectConnectionConfigInput,
) -> Result<DirectConnectionConfig> {
    let bearer_token = if input.clear_token {
        None
    } else {
        match input.bearer_token {
            None => existing.and_then(|cfg| cfg.bearer_token.clone()),
            Some(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
        }
    };
    let ssh_host = input
        .ssh_host
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let base_url = match input
        .base_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(url) if input.mode == DirectTransportMode::Http => Some(normalize_base_url(&url)?),
        Some(url) => Some(url.trim_end_matches('/').to_string()),
        None => None,
    };

    let merged = DirectConnectionConfig {
        mode: input.mode,
        ssh_host,
        ssh_port: input.ssh_port,
        remote_port: input.remote_port,
        base_url,
        bearer_token,
        insecure_skip_tls_verify: input.insecure_skip_tls_verify,
    };
    validate_direct_config(&merged)?;
    Ok(merged)
}

pub fn get_direct_config(store: &SkillStore, device_id: &str) -> Result<DirectConnectionConfig> {
    let key = direct_config_key(device_id)?;
    let Some(raw) = store.get_setting(&key)? else {
        return Ok(DirectConnectionConfig::default());
    };
    if raw.trim().is_empty() {
        return Ok(DirectConnectionConfig::default());
    }
    serde_json::from_str(&raw).context("saved direct connection config is invalid JSON")
}

pub fn get_direct_view(store: &SkillStore, device_id: &str) -> Result<DirectConnectionView> {
    let cfg = get_direct_config(store, device_id)?;
    Ok(DirectConnectionView::from(&cfg))
}

pub fn has_direct_connection(store: &SkillStore, device_id: &str) -> Result<bool> {
    let cfg = get_direct_config(store, device_id)?;
    Ok(cfg.mode != DirectTransportMode::Disabled)
}

pub fn list_direct_device_ids(store: &SkillStore) -> Result<Vec<String>> {
    let devices = store.get_devices()?;
    let mut out = Vec::new();
    for dev in devices {
        if has_direct_connection(store, &dev.id)? {
            out.push(dev.id);
        }
    }
    Ok(out)
}

pub fn save_direct_config(
    store: &SkillStore,
    tunnels: &SshTunnelManager,
    device_id: &str,
    input: DirectConnectionConfigInput,
) -> Result<DirectConnectionConfig> {
    devices::validate_device_id(device_id)?;
    store
        .get_device(device_id)?
        .with_context(|| format!("device {device_id} not found"))?;
    let existing = get_direct_config(store, device_id).ok();
    let merged = merge_config_input(existing.as_ref(), input)?;
    let key = direct_config_key(device_id)?;
    store.set_setting(&key, &serde_json::to_string(&merged)?)?;
    if merged.mode == DirectTransportMode::Disabled {
        store.set_setting(&direct_trusted_key(device_id)?, "")?;
    }
    tunnels.invalidate(device_id);
    Ok(merged)
}

pub fn get_known_agents(store: &SkillStore, device_id: &str) -> Result<Vec<RemoteAgentInfo>> {
    let key = known_agents_key(device_id)?;
    let Some(raw) = store.get_setting(&key)? else {
        return Ok(Vec::new());
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(&raw).context("saved known agents list is invalid JSON")
}

pub fn get_skill_descriptions(
    store: &SkillStore,
    device_id: &str,
) -> Result<HashMap<String, String>> {
    let key = skill_descriptions_key(device_id)?;
    let Some(raw) = store.get_setting(&key)? else {
        return Ok(HashMap::new());
    };
    if raw.trim().is_empty() {
        return Ok(HashMap::new());
    }
    serde_json::from_str(&raw).context("saved skill descriptions map is invalid JSON")
}

pub fn get_remote_presets(store: &SkillStore, device_id: &str) -> Result<Vec<RemotePresetInfo>> {
    let key = presets_key(device_id)?;
    let Some(raw) = store.get_setting(&key)? else {
        return Ok(Vec::new());
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(&raw).context("saved remote presets list is invalid JSON")
}

pub fn get_hermes_bundled(
    store: &SkillStore,
    device_id: &str,
) -> Result<HashMap<String, Vec<HermesBundledSkillInfo>>> {
    let key = hermes_bundled_key(device_id)?;
    let Some(raw) = store.get_setting(&key)? else {
        return Ok(HashMap::new());
    };
    if raw.trim().is_empty() {
        return Ok(HashMap::new());
    }
    serde_json::from_str(&raw).context("saved hermes bundled skills map is invalid JSON")
}

pub fn get_available_tools(
    store: &SkillStore,
    device_id: &str,
) -> Result<Vec<RemoteToolOption>> {
    let key = available_tools_key(device_id)?;
    let Some(raw) = store.get_setting(&key)? else {
        return Ok(Vec::new());
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(&raw).context("saved available remote tools list is invalid JSON")
}

pub fn get_companion_suites(
    store: &SkillStore,
    device_id: &str,
) -> Result<Vec<CompanionSuiteStatus>> {
    let key = companion_suites_key(device_id)?;
    let Some(raw) = store.get_setting(&key)? else {
        return Ok(Vec::new());
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(&raw).context("saved companion suites list is invalid JSON")
}

pub fn get_unregistered_central_skills(
    store: &SkillStore,
    device_id: &str,
) -> Result<Vec<String>> {
    let key = unregistered_central_key(device_id)?;
    let Some(raw) = store.get_setting(&key)? else {
        return Ok(Vec::new());
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(&raw).context("saved unregistered central skills list is invalid JSON")
}

pub fn get_skill_tags(
    store: &SkillStore,
    device_id: &str,
) -> Result<HashMap<String, Vec<String>>> {
    let key = skill_tags_key(device_id)?;
    let Some(raw) = store.get_setting(&key)? else {
        return Ok(HashMap::new());
    };
    if raw.trim().is_empty() {
        return Ok(HashMap::new());
    }
    serde_json::from_str(&raw).context("saved remote skill tags map is invalid JSON")
}

pub fn get_skill_notes(
    store: &SkillStore,
    device_id: &str,
) -> Result<HashMap<String, String>> {
    let key = skill_notes_key(device_id)?;
    let Some(raw) = store.get_setting(&key)? else {
        return Ok(HashMap::new());
    };
    if raw.trim().is_empty() {
        return Ok(HashMap::new());
    }
    serde_json::from_str(&raw).context("saved remote skill notes map is invalid JSON")
}

// ── Remote-side state collection & HTTP daemon ──

pub fn is_loopback_bind(bind_addr: &str) -> bool {
    let trimmed = bind_addr.trim();
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        return sock.ip().is_loopback();
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':') {
        if port_str.parse::<u16>().is_ok()
            && (host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]")
        {
            return true;
        }
    }
    false
}

pub fn resolve_daemon_token(
    store: &SkillStore,
    cli_token: Option<&str>,
    cli_token_file: Option<&Path>,
) -> Result<Option<String>> {
    if let Some(tok) = cli_token {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            validate_bearer_token(trimmed)?;
            return Ok(Some(trimmed.to_string()));
        }
    }
    if let Some(path) = cli_token_file {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read token file {}", path.display()))?;
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            validate_bearer_token(trimmed)?;
            return Ok(Some(trimmed.to_string()));
        }
    }
    if let Ok(env_tok) = std::env::var("SKILLS_MANAGER_DAEMON_TOKEN") {
        let trimmed = env_tok.trim();
        if !trimmed.is_empty() {
            validate_bearer_token(trimmed)?;
            return Ok(Some(trimmed.to_string()));
        }
    }
    if let Some(db_tok) = store.get_setting(DAEMON_TOKEN_SETTING)? {
        let trimmed = db_tok.trim();
        if !trimmed.is_empty() {
            validate_bearer_token(trimmed)?;
            return Ok(Some(trimmed.to_string()));
        }
    }
    Ok(None)
}

#[derive(Debug, Clone, Default)]
pub struct DaemonOptions {
    pub allowed_roots: Vec<PathBuf>,
    pub token: Option<String>,
    pub hermes_discovery_home: Option<PathBuf>,
}

fn discover_hermes_remote_agents_in(hermes_home: &Path) -> Vec<(RemoteAgentInfo, PathBuf)> {
    let mut agents = Vec::new();

    let main_skills = hermes_home.join("skills");
    let main_is_real_dir = std::fs::symlink_metadata(&main_skills)
        .map(|meta| meta.is_dir() && !meta.file_type().is_symlink())
        .unwrap_or(false);
    if main_is_real_dir {
        agents.push((
            RemoteAgentInfo {
                key: "hermes".into(),
                name: Some("Hermes Agent".into()),
                root_path: Some(main_skills.to_string_lossy().into_owned()),
            },
            main_skills,
        ));
    }

    for adapter in tool_adapters::discover_hermes_profile_adapters_in(hermes_home) {
        if agents.iter().any(|(info, _)| info.key == adapter.key) {
            continue;
        }
        let root_path = PathBuf::from(
            adapter
                .override_skills_dir
                .as_deref()
                .unwrap_or(&adapter.relative_skills_dir),
        );
        agents.push((
            RemoteAgentInfo {
                key: adapter.key,
                name: Some(adapter.display_name),
                root_path: Some(root_path.to_string_lossy().into_owned()),
            },
            root_path,
        ));
    }

    agents
}

fn is_hermes_discovery_disabled(store: &SkillStore) -> Result<bool> {
    Ok(store
        .get_setting(HERMES_DISCOVERY_DISABLED_SETTING)?
        .as_deref()
        .map(str::trim)
        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1"))
}

fn collect_authorized_agents(
    store: &SkillStore,
    hermes_discovery_home: Option<&Path>,
) -> Result<Vec<(RemoteAgentInfo, PathBuf)>> {
    let rows: Vec<(String, String)> = store.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT key, value FROM settings WHERE key LIKE 'device.agent_auth.%' AND length(value) > 0 ORDER BY key",
        )?;
        let mapped = stmt
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(mapped)
    })?;

    let adapters = tool_adapters::all_tool_adapters(store);
    let mut out = Vec::new();
    for (setting_key, root_value) in rows {
        let Some(agent_key) = setting_key.strip_prefix(AGENT_AUTH_PREFIX) else {
            continue;
        };
        if devices::validate_agent_key(agent_key).is_err() {
            continue;
        }
        let root_path = PathBuf::from(root_value.trim());
        if !root_path.is_absolute() {
            continue;
        }
        let display_name = adapters
            .iter()
            .find(|a| a.key == agent_key)
            .map(|a| a.display_name.clone());
        out.push((
            RemoteAgentInfo {
                key: agent_key.to_string(),
                name: display_name,
                root_path: Some(root_path.to_string_lossy().to_string()),
            },
            root_path,
        ));
    }

    if let Some(hermes_home) = hermes_discovery_home {
        if !is_hermes_discovery_disabled(store)? {
            for (info, root_path) in discover_hermes_remote_agents_in(hermes_home) {
                if !root_path.is_absolute() {
                    continue;
                }
                if out.iter().any(|(existing, _)| existing.key == info.key) {
                    continue;
                }
                out.push((info, root_path));
            }
        }
    }

    out.sort_by(|(a, _), (b, _)| a.key.cmp(&b.key));
    Ok(out)
}

fn strip_yaml_comment(s: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut prev_ws = true;
    for (idx, ch) in s.char_indices() {
        if in_double {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_double = false;
            }
            prev_ws = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            prev_ws = false;
            continue;
        }
        if ch == '\'' {
            in_single = true;
        } else if ch == '"' {
            in_double = true;
        } else if ch == '#' && prev_ws {
            return s[..idx].trim_end();
        }
        prev_ws = ch.is_whitespace();
    }
    s.trim_end()
}

fn split_yaml_comment(s: &str) -> (&str, &str) {
    let code = strip_yaml_comment(s);
    let comment = &s[code.len()..];
    (code, comment)
}

fn unquote_yaml_scalar(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        return inner.replace("\\\"", "\"").replace("\\\\", "\\");
    }
    if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        let inner = &trimmed[1..trimmed.len() - 1];
        return inner.replace("''", "'");
    }
    trimmed.to_string()
}

fn format_yaml_scalar(s: &str) -> String {
    let needs_quotes = s.is_empty()
        || s.trim() != s
        || s.starts_with([
            '-', '?', ':', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@',
            '`',
        ])
        || s.contains(": ")
        || s.contains(" #")
        || s.chars().any(char::is_whitespace);
    if needs_quotes {
        format!("'{}'", s.replace('\'', "''"))
    } else {
        s.to_string()
    }
}

fn parse_inline_yaml_list(inner: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    for ch in inner.chars() {
        if in_double {
            if escape {
                current.push(ch);
                escape = false;
            } else if ch == '\\' {
                current.push(ch);
                escape = true;
            } else {
                if ch == '"' {
                    in_double = false;
                }
                current.push(ch);
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            current.push(ch);
            continue;
        }
        match ch {
            '\'' => {
                in_single = true;
                current.push(ch);
            }
            '"' => {
                in_double = true;
                current.push(ch);
            }
            ',' => {
                let item = unquote_yaml_scalar(&current);
                if !item.is_empty() {
                    out.push(item);
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    let item = unquote_yaml_scalar(&current);
    if !item.is_empty() {
        out.push(item);
    }
    out
}

pub(crate) fn read_hermes_skills_disabled_from_yaml(content: &str) -> HashSet<String> {
    let mut disabled = HashSet::new();
    let mut in_skills = false;
    let mut skills_child_indent: Option<usize> = None;
    let mut in_disabled = false;
    let mut disabled_indent: usize = 0;

    for raw in content.lines() {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let indent = raw.bytes().take_while(|b| *b == b' ').count();
        let trimmed = strip_yaml_comment(raw.trim_start());
        if trimmed.is_empty() {
            continue;
        }
        if indent == 0 {
            in_disabled = false;
            skills_child_indent = None;
            if let Some(after) = trimmed.strip_prefix("skills:") {
                in_skills = after.trim().is_empty();
            } else {
                in_skills = false;
            }
            continue;
        }
        if !in_skills {
            continue;
        }
        let expected_child_indent = *skills_child_indent.get_or_insert(indent);
        if in_disabled {
            if indent < disabled_indent {
                in_disabled = false;
            } else if trimmed == "-" || trimmed.starts_with("- ") {
                let val = unquote_yaml_scalar(trimmed.strip_prefix('-').unwrap_or("").trim());
                if !val.is_empty() {
                    disabled.insert(val);
                }
                continue;
            } else if indent == disabled_indent {
                in_disabled = false;
            } else {
                continue;
            }
        }
        if indent == expected_child_indent {
            if let Some(after) = trimmed.strip_prefix("disabled:") {
                let val = after.trim();
                if val.is_empty() {
                    in_disabled = true;
                    disabled_indent = indent;
                } else if val == "[]" {
                    in_disabled = false;
                } else if let Some(inner) = val.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
                {
                    for item in parse_inline_yaml_list(inner) {
                        disabled.insert(item);
                    }
                    in_disabled = false;
                }
            }
        }
    }

    disabled
}

fn validate_hermes_bundled_skill_name(skill_name: &str) -> Result<()> {
    if skill_name.is_empty()
        || skill_name.len() > 128
        || skill_name == "."
        || skill_name == ".."
        || skill_name.contains(['/', '\\', '\0'])
        || skill_name.chars().any(char::is_control)
    {
        bail!("invalid bundled skill name {skill_name:?}");
    }
    Ok(())
}

pub(crate) fn set_hermes_bundled_skill_enabled(
    config_path: &Path,
    skill_name: &str,
    enabled: bool,
) -> Result<()> {
    validate_hermes_bundled_skill_name(skill_name)?;

    let existing_content = match std::fs::read_to_string(config_path) {
        Ok(c) => Some(c),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            return Err(err).with_context(|| format!("failed to read {}", config_path.display()))
        }
    };
    let line_ending = existing_content
        .as_deref()
        .filter(|c| c.contains("\r\n"))
        .map(|_| "\r\n")
        .unwrap_or("\n");
    let mut lines: Vec<String> = existing_content
        .as_deref()
        .map(|c| {
            c.lines()
                .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
                .collect()
        })
        .unwrap_or_default();

    let mut skills_start: Option<usize> = None;
    let mut skills_end: Option<usize> = None;
    let mut skills_child_indent: Option<usize> = None;
    let mut last_skills_content_line: Option<usize> = None;
    let mut disabled_line: Option<usize> = None;

    for (i, raw) in lines.iter().enumerate() {
        let indent = raw.bytes().take_while(|b| *b == b' ').count();
        let no_comment = strip_yaml_comment(raw.trim_start());
        if no_comment.is_empty() {
            continue;
        }
        if indent == 0 {
            if skills_start.is_some() && skills_end.is_none() {
                skills_end = Some(i);
                break;
            }
            if let Some(after) = no_comment.strip_prefix("skills:") {
                let after = after.trim();
                if after.is_empty() || after == "{}" || after == "null" || after == "~" {
                    skills_start = Some(i);
                    last_skills_content_line = Some(i);
                }
            }
        } else if skills_start.is_some() && skills_end.is_none() {
            last_skills_content_line = Some(i);
            let expected_indent = *skills_child_indent.get_or_insert(indent);
            if indent == expected_indent && disabled_line.is_none() && no_comment.starts_with("disabled:") {
                disabled_line = Some(i);
            }
        }
    }

    match (skills_start, disabled_line) {
        (None, _) => {
            if enabled {
                lines.push("skills:".to_string());
                lines.push("  disabled: []".to_string());
            } else {
                lines.push("skills:".to_string());
                lines.push("  disabled:".to_string());
                lines.push(format!("  - {}", format_yaml_scalar(skill_name)));
            }
        }
        (Some(s_idx), None) => {
            let (s_code, s_comment) = split_yaml_comment(&lines[s_idx]);
            let s_after = s_code.trim_start().strip_prefix("skills:").unwrap_or("").trim();
            if !s_after.is_empty() {
                lines[s_idx] = format!("skills:{s_comment}");
            }
            let child_indent = skills_child_indent.unwrap_or(2);
            let pad = " ".repeat(child_indent);
            let insert_at = last_skills_content_line.unwrap_or(s_idx) + 1;
            if enabled {
                lines.insert(insert_at, format!("{pad}disabled: []"));
            } else {
                lines.splice(
                    insert_at..insert_at,
                    [
                        format!("{pad}disabled:"),
                        format!("{pad}- {}", format_yaml_scalar(skill_name)),
                    ],
                );
            }
        }
        (Some(_), Some(d_idx)) => {
            let (d_code, d_comment) = split_yaml_comment(&lines[d_idx]);
            let d_comment = d_comment.to_string();
            let d_indent = lines[d_idx].bytes().take_while(|b| *b == b' ').count();
            let d_pad = " ".repeat(d_indent);
            let val_part = d_code
                .trim_start()
                .strip_prefix("disabled:")
                .unwrap_or("")
                .trim()
                .to_string();

            let section_end = skills_end.unwrap_or(lines.len());
            let mut item_lines: Vec<(usize, usize, String)> = Vec::new();
            let mut scan_end = d_idx + 1;
            for j in (d_idx + 1)..section_end {
                let raw = &lines[j];
                let ind = raw.bytes().take_while(|b| *b == b' ').count();
                let t = strip_yaml_comment(raw.trim_start());
                if t.is_empty() {
                    continue;
                }
                if ind < d_indent {
                    break;
                }
                if t == "-" || t.starts_with("- ") {
                    let val = unquote_yaml_scalar(t.strip_prefix('-').unwrap_or("").trim());
                    item_lines.push((j, ind, val));
                    scan_end = j + 1;
                } else {
                    break;
                }
            }

            if item_lines.is_empty() && val_part == "[]" {
                if !enabled {
                    lines[d_idx] = format!("{d_pad}disabled:{d_comment}");
                    lines.insert(d_idx + 1, format!("{d_pad}- {}", format_yaml_scalar(skill_name)));
                }
            } else if item_lines.is_empty()
                && val_part.starts_with('[')
                && val_part.ends_with(']')
            {
                let inner = &val_part[1..val_part.len() - 1];
                let mut next_items: Vec<String> = Vec::new();
                for item in parse_inline_yaml_list(inner) {
                    if !next_items.contains(&item) {
                        next_items.push(item);
                    }
                }
                if enabled {
                    next_items.retain(|item| item != skill_name);
                } else if !next_items.iter().any(|item| item == skill_name) {
                    next_items.push(skill_name.to_string());
                }
                if next_items.is_empty() {
                    lines[d_idx] = format!("{d_pad}disabled: []{d_comment}");
                } else {
                    lines[d_idx] = format!("{d_pad}disabled:{d_comment}");
                    let formatted: Vec<String> = next_items
                        .into_iter()
                        .map(|item| format!("{d_pad}- {}", format_yaml_scalar(&item)))
                        .collect();
                    lines.splice((d_idx + 1)..(d_idx + 1), formatted);
                }
            } else {
                let item_indent = item_lines
                    .first()
                    .map(|(_, ind, _)| *ind)
                    .unwrap_or(d_indent);
                let item_pad = " ".repeat(item_indent);
                if enabled {
                    let mut seen = HashSet::new();
                    let mut remove_indices = Vec::new();
                    let mut remaining = 0usize;
                    for (idx, _, val) in &item_lines {
                        if val == skill_name || val.is_empty() || !seen.insert(val.clone()) {
                            remove_indices.push(*idx);
                        } else {
                            remaining += 1;
                        }
                    }
                    for idx in remove_indices.into_iter().rev() {
                        lines.remove(idx);
                    }
                    if remaining == 0 {
                        lines[d_idx] = format!("{d_pad}disabled: []{d_comment}");
                    } else if !val_part.is_empty() {
                        lines[d_idx] = format!("{d_pad}disabled:{d_comment}");
                    }
                } else {
                    if !val_part.is_empty() {
                        lines[d_idx] = format!("{d_pad}disabled:{d_comment}");
                    }
                    if !item_lines.iter().any(|(_, _, v)| v == skill_name) {
                        lines.insert(
                            scan_end,
                            format!("{item_pad}- {}", format_yaml_scalar(skill_name)),
                        );
                    }
                }
            }
        }
    }

    let mut new_content = lines.join(line_ending);
    if !new_content.is_empty() {
        new_content.push_str(line_ending);
    }

    let parent = config_path
        .parent()
        .context("config.yaml path has no parent directory")?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory {}", parent.display()))?;

    #[cfg(unix)]
    let existing_perms = std::fs::metadata(config_path)
        .ok()
        .map(|m| m.permissions());

    let tmp_path = parent.join(format!(".config.yaml.sm.tmp.{}", uuid::Uuid::new_v4().simple()));
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .with_context(|| format!("failed to create temp file {}", tmp_path.display()))?;
        file.write_all(new_content.as_bytes())?;
        file.sync_all()?;
    }
    #[cfg(unix)]
    if let Some(perms) = existing_perms {
        let _ = std::fs::set_permissions(&tmp_path, perms);
    }
    if let Err(err) = std::fs::rename(&tmp_path, config_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!(
                "failed to atomically replace {}",
                config_path.display()
            )
        });
    }

    Ok(())
}

fn current_hermes_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macos",
        "windows" => "windows",
        other => other,
    }
}

fn platform_matches_current_os(platforms: &[String]) -> bool {
    if platforms.is_empty() {
        return true;
    }
    let current = current_hermes_os();
    platforms.iter().any(|raw| {
        let norm = raw.trim().to_ascii_lowercase();
        norm == current || (current == "macos" && norm == "darwin")
    })
}

fn truncate_description(raw: &str) -> Option<String> {
    let collapsed = raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() > 240 {
        let truncated: String = collapsed.chars().take(237).collect();
        Some(format!("{truncated}..."))
    } else {
        Some(collapsed)
    }
}

fn extract_frontmatter_block(content: &str) -> Option<String> {
    let stripped = content.trim_start_matches('\u{feff}').trim_start();
    let mut lines = stripped.lines();
    let first = lines.next()?.trim_end_matches('\r').trim();
    if first != "---" {
        return None;
    }
    let mut buf = Vec::new();
    for line in lines {
        let clean = line.trim_end_matches('\r');
        let trimmed = clean.trim();
        if trimmed == "---" || trimmed == "..." {
            return Some(buf.join("\n"));
        }
        buf.push(clean);
    }
    None
}

fn parse_bundled_skill_frontmatter(content: &str) -> (Option<String>, bool) {
    let Some(yaml_str) = extract_frontmatter_block(content) else {
        return (None, true);
    };
    if let Ok(yaml) = serde_yaml::from_str::<serde_yaml::Value>(&yaml_str) {
        let description = yaml
            .get("description")
            .and_then(|v| v.as_str())
            .and_then(truncate_description);
        let mut platforms = Vec::new();
        if let Some(val) = yaml.get("platforms") {
            match val {
                serde_yaml::Value::Sequence(seq) => {
                    for item in seq {
                        if let Some(s) = item.as_str() {
                            platforms.push(s.to_string());
                        }
                    }
                }
                serde_yaml::Value::String(s) => {
                    platforms.push(s.to_string());
                }
                _ => {}
            }
        }
        return (description, platform_matches_current_os(&platforms));
    }

    // Fallback line-based extraction for loosely formatted frontmatter.
    let mut description = None;
    let mut platforms = Vec::new();
    let mut in_platforms = false;
    for raw in yaml_str.lines() {
        let indent = raw.bytes().take_while(|b| *b == b' ').count();
        let trimmed = strip_yaml_comment(raw.trim_start());
        if trimmed.is_empty() {
            continue;
        }
        if indent == 0 {
            in_platforms = false;
            if let Some(after) = trimmed.strip_prefix("description:") {
                let val = unquote_yaml_scalar(after);
                if val != ">" && val != "|" && val != ">-" && val != "|-" {
                    description = truncate_description(&val);
                }
            } else if let Some(after) = trimmed.strip_prefix("platforms:") {
                let val = after.trim();
                if val.is_empty() {
                    in_platforms = true;
                } else if let Some(inner) = val.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
                {
                    platforms.extend(parse_inline_yaml_list(inner));
                } else {
                    let single = unquote_yaml_scalar(val);
                    if !single.is_empty() {
                        platforms.push(single);
                    }
                }
            }
        } else if in_platforms {
            if trimmed == "-" || trimmed.starts_with("- ") {
                let item = unquote_yaml_scalar(trimmed.strip_prefix('-').unwrap_or("").trim());
                if !item.is_empty() {
                    platforms.push(item);
                }
            } else {
                in_platforms = false;
            }
        }
    }
    (description, platform_matches_current_os(&platforms))
}

fn format_bundled_category(skills_dir: &Path, skill_dir: &Path) -> String {
    match skill_dir.parent().and_then(|p| p.strip_prefix(skills_dir).ok()) {
        Some(rel) if !rel.as_os_str().is_empty() => {
            let parts: Vec<String> = rel
                .components()
                .filter_map(|c| match c {
                    std::path::Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect();
            if parts.is_empty() {
                "uncategorized".to_string()
            } else {
                parts.join("/")
            }
        }
        _ => "uncategorized".to_string(),
    }
}

fn collect_hermes_bundled_recursive(
    skills_dir: &Path,
    dir: &Path,
    depth: usize,
    bundled_names: &HashSet<String>,
    disabled_set: &HashSet<String>,
    found: &mut HashMap<String, (usize, HermesBundledSkillInfo)>,
) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err).context("failed to read Hermes skills directory"),
    };
    let mut sorted = entries.collect::<std::io::Result<Vec<_>>>()?;
    sorted.sort_by_key(|e| e.file_name());

    for entry in sorted {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if device_executor::is_inventory_link(&meta) || !meta.file_type().is_dir() {
            continue;
        }
        let skill_md = path.join("SKILL.md");
        let is_skill_leaf = std::fs::symlink_metadata(&skill_md)
            .map(|m| !device_executor::is_inventory_link(&m) && m.file_type().is_file())
            .unwrap_or(false);
        if is_skill_leaf {
            if bundled_names.contains(&name) {
                let (description, os_supported) = std::fs::read_to_string(&skill_md)
                    .map(|c| parse_bundled_skill_frontmatter(&c))
                    .unwrap_or((None, true));
                if !os_supported {
                    continue;
                }
                let category = format_bundled_category(skills_dir, &path);
                let essential = name == "hermes-agent";
                let enabled = essential || !disabled_set.contains(&name);
                let info = HermesBundledSkillInfo {
                    name: name.clone(),
                    category,
                    description,
                    enabled,
                    essential,
                };
                match found.get(&name) {
                    Some((existing_depth, _)) if *existing_depth <= depth => {}
                    _ => {
                        found.insert(name, (depth, info));
                    }
                }
            }
            // Never recurse into a skill leaf.
            continue;
        }
        if depth < 3 {
            collect_hermes_bundled_recursive(
                skills_dir,
                &path,
                depth + 1,
                bundled_names,
                disabled_set,
                found,
            )?;
        }
    }
    Ok(())
}

pub(crate) fn collect_hermes_bundled_for_agent(
    skills_dir: &Path,
) -> Result<Vec<HermesBundledSkillInfo>> {
    let bundled_names = device_executor::read_hermes_bundled_manifest(skills_dir)?;
    if bundled_names.is_empty() {
        return Ok(Vec::new());
    }
    let disabled_set = skills_dir
        .parent()
        .map(|home| home.join("config.yaml"))
        .and_then(|cfg| std::fs::read_to_string(cfg).ok())
        .map(|content| read_hermes_skills_disabled_from_yaml(&content))
        .unwrap_or_default();

    let mut found = HashMap::new();
    collect_hermes_bundled_recursive(
        skills_dir,
        skills_dir,
        0,
        &bundled_names,
        &disabled_set,
        &mut found,
    )?;
    let mut out: Vec<HermesBundledSkillInfo> = found.into_values().map(|(_, info)| info).collect();
    out.sort_by(|a, b| a.category.cmp(&b.category).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

fn collect_available_tools(
    store: &SkillStore,
    hermes_discovery_home: Option<&Path>,
    authorized: &[(RemoteAgentInfo, PathBuf)],
) -> Result<Vec<RemoteToolOption>> {
    let authorized_keys: HashSet<&str> = authorized
        .iter()
        .map(|(info, _)| info.key.as_str())
        .collect();
    let mut out = Vec::new();

    if let Some(hermes_home) = hermes_discovery_home {
        let disabled = is_hermes_discovery_disabled(store)?;
        let shared = hermes_home.join("shared-skills");
        let skills_dir = if shared.is_dir() {
            shared
        } else {
            hermes_home.join("skills")
        };
        let detected = hermes_home.is_dir();
        out.push(RemoteToolOption {
            key: "hermes".to_string(),
            name: "Hermes".to_string(),
            skills_dir: skills_dir.to_string_lossy().into_owned(),
            detected,
            authorized: !disabled,
            managed_by_hermes_discovery: true,
        });
    }

    for adapter in tool_adapters::configured_builtin_and_custom_adapters(store) {
        if hermes_discovery_home.is_some()
            && (adapter.key == "hermes" || adapter.key.starts_with("hermes-"))
        {
            continue;
        }
        let detected = adapter.is_installed();
        let is_authorized = authorized_keys.contains(adapter.key.as_str());
        if detected || is_authorized {
            out.push(RemoteToolOption {
                key: adapter.key.clone(),
                name: adapter.display_name.clone(),
                skills_dir: adapter.skills_dir().to_string_lossy().into_owned(),
                detected,
                authorized: is_authorized,
                managed_by_hermes_discovery: false,
            });
        }
    }

    out.sort_by(|a, b| {
        b.detected
            .cmp(&a.detected)
            .then_with(|| b.authorized.cmp(&a.authorized))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.key.cmp(&b.key))
    });
    Ok(out)
}

pub fn collect_direct_state_snapshot(
    store: &SkillStore,
    extra_allowed_roots: &[PathBuf],
) -> Result<DirectStateSnapshot> {
    collect_direct_state_snapshot_with_hermes(store, extra_allowed_roots, None)
}

pub fn collect_direct_state_snapshot_with_hermes(
    store: &SkillStore,
    extra_allowed_roots: &[PathBuf],
    hermes_discovery_home: Option<&Path>,
) -> Result<DirectStateSnapshot> {
    let device_id = devices::local_device_id(store)?;
    let device_name = devices::local_device_name(store);
    let platform = std::env::consts::OS.to_string();
    let executor_version = env!("CARGO_PKG_VERSION").to_string();
    let now = chrono::Utc::now().timestamp();

    let authorized = collect_authorized_agents(store, hermes_discovery_home)?;
    let authorized_agents: Vec<RemoteAgentInfo> =
        authorized.iter().map(|(info, _)| info.clone()).collect();

    let mut effective_roots: Vec<PathBuf> = Vec::new();
    let central_skills = central_repo::skills_dir();
    if central_skills.is_dir() {
        effective_roots.push(central_skills);
    }
    // Standard cross-agent shared skills folder (~/.agents/skills, used by
    // Claude Code, Antigravity, ZCode, OpenClaw, npx skills, etc.) and
    // Hermes's shared-skills folder are safe read-only inventory roots.
    if let Some(home) = dirs::home_dir() {
        let shared_agents_skills = home.join(".agents").join("skills");
        if shared_agents_skills.is_dir() && !effective_roots.contains(&shared_agents_skills) {
            effective_roots.push(shared_agents_skills);
        }
    }
    if let Some(hermes_home) = hermes_discovery_home {
        let hermes_shared = hermes_home.join("shared-skills");
        if hermes_shared.is_dir() && !effective_roots.contains(&hermes_shared) {
            effective_roots.push(hermes_shared);
        }
    }
    for root in extra_allowed_roots {
        if !effective_roots.contains(root) {
            effective_roots.push(root.clone());
        }
    }

    let mut existing_mappings = Vec::new();
    let mut missing_agents = Vec::new();
    for (info, root_path) in &authorized {
        match std::fs::symlink_metadata(root_path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                missing_agents.push(AgentStateReport {
                    key: info.key.clone(),
                    skills: Vec::new(),
                });
            }
            _ => {
                existing_mappings.push(device_executor::AgentMapping {
                    key: info.key.clone(),
                    dir: root_path.clone(),
                });
            }
        }
    }

    let mut state = if existing_mappings.is_empty() {
        DeviceStateReport {
            schema: devices::DEVICE_PROTOCOL_VERSION,
            device_id: device_id.clone(),
            reported_at: now,
            executing: Vec::new(),
            agents: missing_agents,
        }
    } else {
        let mut report = device_executor::build_state_report(
            &device_id,
            &existing_mappings,
            &effective_roots,
            now,
        )?;
        report.agents.extend(missing_agents);
        report
    };
    state.agents.sort_by(|a, b| a.key.cmp(&b.key));

    let library = devices::library_report_from_store(store, &device_id, now)?;

    let mut skill_descriptions = HashMap::new();
    let mut skill_tags = HashMap::new();
    let mut skill_notes = HashMap::new();
    let tags_by_id = store.get_tags_map().unwrap_or_default();
    let notes_by_id = store.get_notes_map().unwrap_or_default();
    if let Ok(skills) = store.get_all_skills() {
        for skill in skills {
            if let Some(desc) = skill.description.filter(|d| !d.trim().is_empty()) {
                skill_descriptions.insert(skill.name.clone(), desc);
            }
            if let Some(tags) = tags_by_id.get(&skill.id) {
                if !tags.is_empty() {
                    skill_tags.insert(skill.name.clone(), tags.clone());
                }
            }
            if let Some(note) = notes_by_id.get(&skill.id) {
                if !note.trim().is_empty() {
                    skill_notes.insert(skill.name.clone(), note.clone());
                }
            }
        }
    }

    let mut presets = Vec::new();
    if let Ok(scenarios) = store.get_all_scenarios() {
        for scenario in scenarios {
            let mut skill_names: Vec<String> = store
                .get_skills_for_scenario(&scenario.id)
                .unwrap_or_default()
                .into_iter()
                .map(|skill| skill.name)
                .collect();
            skill_names.sort();
            skill_names.dedup();
            presets.push(RemotePresetInfo {
                id: scenario.id,
                name: scenario.name,
                description: scenario.description,
                icon: scenario.icon,
                sort_order: scenario.sort_order,
                skill_names,
            });
        }
    }

    let mut hermes_bundled = HashMap::new();
    for (info, root_path) in &authorized {
        if device_executor::is_hermes_instance_key(&info.key) {
            let bundled = collect_hermes_bundled_for_agent(root_path)?;
            if !bundled.is_empty() {
                hermes_bundled.insert(info.key.clone(), bundled);
            }
        }
    }

    let available_tools = collect_available_tools(store, hermes_discovery_home, &authorized)?;
    let companion_suites = companion_suites::inspect_companion_suites(store).unwrap_or_default();
    let unregistered_central_skills = collect_unregistered_central_skills(store);

    Ok(DirectStateSnapshot {
        schema: DIRECT_PROTOCOL_VERSION,
        device_id,
        device_name,
        platform,
        executor_version,
        reported_at: now,
        authorized_agents,
        state,
        library,
        skill_descriptions,
        skill_tags,
        skill_notes,
        presets,
        hermes_bundled,
        available_tools,
        companion_suites,
        unregistered_central_skills,
    })
}

fn read_skill_document_and_files(central_path: &Path) -> Result<(Option<String>, Vec<String>)> {
    let doc_path = if central_path.join("SKILL.md").is_file() {
        Some(central_path.join("SKILL.md"))
    } else if central_path.join("skill.md").is_file() {
        Some(central_path.join("skill.md"))
    } else {
        None
    };

    let document = match doc_path {
        Some(path) => {
            let meta = std::fs::metadata(&path)?;
            if meta.len() as usize > MAX_REMOTE_DOC_BYTES {
                bail!(
                    "SKILL.md exceeds {} bytes limit ({} bytes)",
                    MAX_REMOTE_DOC_BYTES,
                    meta.len()
                );
            }
            Some(std::fs::read_to_string(&path)?)
        }
        None => None,
    };

    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(central_path)
        .max_depth(3)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            e.depth() == 0 || (name != ".git" && name != "node_modules" && !name.starts_with('.'))
        })
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        if let Ok(rel) = entry.path().strip_prefix(central_path) {
            files.push(rel.to_string_lossy().replace('\\', "/"));
            if files.len() >= 100 {
                break;
            }
        }
    }
    files.sort();
    Ok((document, files))
}

struct SkillMetaOutcome {
    document: Option<String>,
    files: Vec<String>,
    source_type: Option<String>,
    source_ref: Option<String>,
    central_path: Option<String>,
    mutated: bool,
}

fn execute_skill_meta_op_on_daemon(
    store: &SkillStore,
    op: RemoteSkillMetaOp,
) -> Result<SkillMetaOutcome> {
    match op {
        RemoteSkillMetaOp::SetTags { skill_name, tags } => {
            devices::validate_skill_name(&skill_name)?;
            let skill = store
                .get_all_skills()?
                .into_iter()
                .find(|s| s.name == skill_name)
                .with_context(|| format!("skill {skill_name:?} not found on this device"))?;
            let mut cleaned = Vec::new();
            for tag in tags {
                let trimmed = tag.trim().to_string();
                if !trimmed.is_empty() && trimmed.len() <= 64 && !cleaned.contains(&trimmed) {
                    cleaned.push(trimmed);
                }
            }
            sync_metadata::with_repo_lock("remote set skill tags", || {
                store.set_tags_for_skill(&skill.id, &cleaned)?;
                sync_metadata::write_all_from_db_unlocked(store)
            })?;
            Ok(SkillMetaOutcome {
                document: None,
                files: Vec::new(),
                source_type: None,
                source_ref: None,
                central_path: None,
                mutated: true,
            })
        }
        RemoteSkillMetaOp::SetNote { skill_name, note } => {
            devices::validate_skill_name(&skill_name)?;
            let skill = store
                .get_all_skills()?
                .into_iter()
                .find(|s| s.name == skill_name)
                .with_context(|| format!("skill {skill_name:?} not found on this device"))?;
            if note.len() > 2000 {
                bail!("skill note exceeds maximum length (2000 bytes)");
            }
            store.set_note_for_skill(&skill.id, &note)?;
            Ok(SkillMetaOutcome {
                document: None,
                files: Vec::new(),
                source_type: None,
                source_ref: None,
                central_path: None,
                mutated: true,
            })
        }
        RemoteSkillMetaOp::RenameTag { old_name, new_name } => {
            let old_trimmed = old_name.trim();
            let new_trimmed = new_name.trim();
            if old_trimmed.is_empty() || new_trimmed.is_empty() || new_trimmed.len() > 64 {
                bail!("invalid tag rename parameters");
            }
            sync_metadata::with_repo_lock("remote rename tag", || {
                let affected = store.rename_tag(old_trimmed, new_trimmed)?;
                if !affected.is_empty() {
                    sync_metadata::write_all_from_db_unlocked(store)?;
                }
                Ok(())
            })?;
            Ok(SkillMetaOutcome {
                document: None,
                files: Vec::new(),
                source_type: None,
                source_ref: None,
                central_path: None,
                mutated: true,
            })
        }
        RemoteSkillMetaOp::DeleteTag { name } => {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                bail!("tag name is required");
            }
            sync_metadata::with_repo_lock("remote delete tag", || {
                let affected = store.delete_tag(trimmed)?;
                if !affected.is_empty() {
                    sync_metadata::write_all_from_db_unlocked(store)?;
                }
                Ok(())
            })?;
            Ok(SkillMetaOutcome {
                document: None,
                files: Vec::new(),
                source_type: None,
                source_ref: None,
                central_path: None,
                mutated: true,
            })
        }
        RemoteSkillMetaOp::GetDocument { skill_name } => {
            devices::validate_skill_name(&skill_name)?;
            let skill = store
                .get_all_skills()?
                .into_iter()
                .find(|s| s.name == skill_name)
                .with_context(|| format!("skill {skill_name:?} not found on this device"))?;
            let central_dir = PathBuf::from(&skill.central_path);
            let (document, files) = read_skill_document_and_files(&central_dir)?;
            Ok(SkillMetaOutcome {
                document,
                files,
                source_type: Some(skill.source_type),
                source_ref: skill.source_ref,
                central_path: Some(skill.central_path),
                mutated: false,
            })
        }
    }
}

fn has_skill_md(dir: &Path) -> bool {
    dir.join("SKILL.md").is_file() || dir.join("skill.md").is_file()
}

fn collect_unregistered_central_skills(store: &SkillStore) -> Vec<String> {
    let central_dir = central_repo::skills_dir();
    let Ok(entries) = std::fs::read_dir(&central_dir) else {
        return Vec::new();
    };
    let registered = store.get_all_skills().unwrap_or_default();
    let registered_names: HashSet<String> = registered.iter().map(|s| s.name.clone()).collect();
    let registered_paths: HashSet<PathBuf> = registered
        .iter()
        .filter_map(|s| std::fs::canonicalize(&s.central_path).ok())
        .collect();

    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || registered_names.contains(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_dir() {
            continue;
        }
        if !has_skill_md(&path) {
            continue;
        }
        if let Ok(canon) = std::fs::canonicalize(&path) {
            if registered_paths.contains(&canon) {
                continue;
            }
        }
        out.push(name);
    }
    out.sort();
    out
}

fn validate_safe_skill_dir_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('.')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.contains("..")
    {
        bail!("invalid skill directory name {raw:?}");
    }
    Ok(trimmed.to_string())
}

fn find_hermes_nested_skill_entry(
    dir: &Path,
    depth: usize,
    bundled_names: &HashSet<String>,
    skill_name: &str,
) -> Result<Option<PathBuf>> {
    const MAX_DEPTH: usize = 3;
    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => return Ok(None),
    };
    let mut sorted: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    sorted.sort();
    for path in sorted {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let is_link = meta.file_type().is_symlink();
        let is_dir = if is_link {
            std::fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false)
        } else {
            meta.file_type().is_dir()
        };
        if !is_dir {
            continue;
        }
        if has_skill_md(&path) {
            if bundled_names.contains(name) {
                continue;
            }
            if name == skill_name {
                return Ok(Some(path));
            }
            continue;
        }
        if !is_link && depth < MAX_DEPTH {
            if let Some(found) =
                find_hermes_nested_skill_entry(&path, depth + 1, bundled_names, skill_name)?
            {
                return Ok(Some(found));
            }
        }
    }
    Ok(None)
}

fn locate_agent_skill_entry(
    agent_key: &str,
    agent_root: &Path,
    skill_name: &str,
) -> Result<PathBuf> {
    let direct = agent_root.join(skill_name);
    if std::fs::symlink_metadata(&direct).is_ok() && has_skill_md(&direct) {
        return Ok(direct);
    }
    if device_executor::is_hermes_instance_key(agent_key) {
        let bundled = device_executor::read_hermes_bundled_manifest(agent_root)?;
        if let Some(found) = find_hermes_nested_skill_entry(agent_root, 0, &bundled, skill_name)? {
            return Ok(found);
        }
    }
    bail!(
        "skill {:?} not found under agent {:?} ({})",
        skill_name,
        agent_key,
        agent_root.display()
    )
}

fn adopt_agent_skill_on_daemon(
    store: &SkillStore,
    agent_key: &str,
    agent_root: &Path,
    skill_name: &str,
    new_name: Option<&str>,
    overwrite: bool,
) -> Result<String> {
    let valid_name = validate_safe_skill_dir_name(skill_name)?;
    let entry_path = locate_agent_skill_entry(agent_key, agent_root, &valid_name)?;
    let entry_meta = std::fs::symlink_metadata(&entry_path)
        .with_context(|| format!("failed to inspect {}", entry_path.display()))?;
    let central_skills_dir = central_repo::skills_dir();
    std::fs::create_dir_all(&central_skills_dir).with_context(|| {
        format!(
            "failed to create central skills directory {}",
            central_skills_dir.display()
        )
    })?;
    let central_skills_canon = std::fs::canonicalize(&central_skills_dir)?;
    let resolved_source = std::fs::canonicalize(&entry_path)
        .with_context(|| format!("failed to resolve {}", entry_path.display()))?;
    if !resolved_source.is_dir() || !has_skill_md(&resolved_source) {
        bail!("{} does not contain a valid SKILL.md", entry_path.display());
    }

    let already_links_central = entry_meta.file_type().is_symlink()
        && resolved_source.starts_with(&central_skills_canon);

    if already_links_central {
        let central_dest = resolved_source.clone();
        let final_name = central_dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| valid_name.clone());
        let meta = skill_metadata::parse_skill_md(&central_dest);
        let hash = content_hash::hash_directory(&central_dest)?;
        let central_path_str = central_dest.to_string_lossy().to_string();
        let now_ms = chrono::Utc::now().timestamp_millis();

        sync_metadata::with_repo_lock("adopt agent skill", || {
            let skill_id = if let Some(existing) =
                store.get_skill_by_central_path(&central_path_str)?
            {
                existing.id
            } else {
                let id = uuid::Uuid::new_v4().to_string();
                store.insert_skill(&SkillRecord {
                    id: id.clone(),
                    name: final_name.clone(),
                    description: meta.description.clone(),
                    source_type: "local".to_string(),
                    source_ref: Some(entry_path.to_string_lossy().to_string()),
                    source_ref_resolved: None,
                    source_subpath: None,
                    source_branch: None,
                    source_revision: None,
                    remote_revision: None,
                    central_path: central_path_str.clone(),
                    content_hash: Some(hash.clone()),
                    enabled: true,
                    created_at: now_ms,
                    updated_at: now_ms,
                    status: "ok".to_string(),
                    update_status: "local_only".to_string(),
                    last_checked_at: Some(now_ms),
                    last_check_error: None,
                })?;
                id
            };
            store.replace_skill_target(&SkillTargetRecord {
                id: uuid::Uuid::new_v4().to_string(),
                skill_id: skill_id.clone(),
                tool: agent_key.to_string(),
                target_path: entry_path.to_string_lossy().to_string(),
                mode: SyncMode::Symlink.as_str().to_string(),
                status: "ok".to_string(),
                synced_at: Some(now_ms),
                last_error: None,
                source_hash: Some(hash.clone()),
            })?;
            sync_metadata::write_all_from_db_unlocked(store)?;
            store.log_audit(
                AuditDraft::new("adopt_remote")
                    .skill(skill_id, final_name.clone())
                    .tool(agent_key.to_string())
                    .ok(),
            );
            Ok(())
        })?;
        return Ok(final_name);
    }

    let raw_target = new_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(valid_name.as_str());
    let target_name = skill_metadata::sanitize_skill_name(raw_target)
        .ok_or_else(|| anyhow::anyhow!("invalid target skill name {raw_target:?}"))?;
    let central_dest = central_skills_dir.join(&target_name);
    let source_hash = content_hash::hash_directory(&resolved_source)?;
    let link_path = agent_root.join(&target_name);

    sync_metadata::with_repo_lock("adopt agent skill", || {
        if central_dest.exists() {
            let existing_hash = content_hash::hash_directory(&central_dest)?;
            if existing_hash != source_hash {
                if !overwrite {
                    bail!(
                        "central library already contains skill {:?} with different content",
                        target_name
                    );
                }
                installer::install_skill_dir_to_destination(
                    &resolved_source,
                    &target_name,
                    &central_dest,
                )?;
            }
        } else {
            installer::install_skill_dir_to_destination(
                &resolved_source,
                &target_name,
                &central_dest,
            )?;
        }

        let meta = skill_metadata::parse_skill_md(&central_dest);
        let final_hash = content_hash::hash_directory(&central_dest)?;
        let central_path_str = central_dest.to_string_lossy().to_string();
        let now_ms = chrono::Utc::now().timestamp_millis();

        let skill_id = if let Some(mut existing) =
            store.get_skill_by_central_path(&central_path_str)?
        {
            existing.name = target_name.clone();
            if meta.description.is_some() {
                existing.description = meta.description.clone();
            }
            existing.content_hash = Some(final_hash.clone());
            existing.updated_at = now_ms;
            store.upsert_skill(&existing)?;
            existing.id
        } else {
            let id = uuid::Uuid::new_v4().to_string();
            store.insert_skill(&SkillRecord {
                id: id.clone(),
                name: target_name.clone(),
                description: meta.description.clone(),
                source_type: "import".to_string(),
                source_ref: Some(entry_path.to_string_lossy().to_string()),
                source_ref_resolved: None,
                source_subpath: None,
                source_branch: None,
                source_revision: None,
                remote_revision: None,
                central_path: central_path_str.clone(),
                content_hash: Some(final_hash.clone()),
                enabled: true,
                created_at: now_ms,
                updated_at: now_ms,
                status: "ok".to_string(),
                update_status: "local_only".to_string(),
                last_checked_at: Some(now_ms),
                last_check_error: None,
            })?;
            id
        };

        // Atomically replace the agent directory/link with a symlink pointing to central.
        let actual_mode = if entry_path == link_path {
            if entry_meta.file_type().is_symlink() {
                sync_engine::sync_skill(
                    &central_dest,
                    &link_path,
                    SyncMode::Symlink,
                    ReplacePolicy::UserConfirmed,
                )?
            } else {
                let parent = entry_path
                    .parent()
                    .context("skill entry path has no parent directory")?;
                let backup_path =
                    parent.join(format!(".sm-adopt-bak-{}", uuid::Uuid::new_v4().simple()));
                std::fs::rename(&entry_path, &backup_path).with_context(|| {
                    format!(
                        "failed to stage {} before symlink swap",
                        entry_path.display()
                    )
                })?;
                match sync_engine::sync_skill(
                    &central_dest,
                    &link_path,
                    SyncMode::Symlink,
                    ReplacePolicy::NoClobber,
                ) {
                    Ok(mode) => {
                        let _ = std::fs::remove_dir_all(&backup_path);
                        mode
                    }
                    Err(err) => {
                        let _ = std::fs::rename(&backup_path, &entry_path);
                        return Err(err);
                    }
                }
            }
        } else {
            // Nested Hermes subfolder or renamed target: create canonical top-level symlink,
            // then remove the old entry only after the symlink is in place.
            let mode = sync_engine::sync_skill(
                &central_dest,
                &link_path,
                SyncMode::Symlink,
                ReplacePolicy::NoClobber,
            )?;
            if entry_meta.file_type().is_symlink() {
                let _ = std::fs::remove_file(&entry_path)
                    .or_else(|_| std::fs::remove_dir(&entry_path));
            } else {
                let _ = std::fs::remove_dir_all(&entry_path);
            }
            mode
        };

        store.replace_skill_target(&SkillTargetRecord {
            id: uuid::Uuid::new_v4().to_string(),
            skill_id: skill_id.clone(),
            tool: agent_key.to_string(),
            target_path: link_path.to_string_lossy().to_string(),
            mode: actual_mode.as_str().to_string(),
            status: "ok".to_string(),
            synced_at: Some(now_ms),
            last_error: None,
            source_hash: Some(final_hash.clone()),
        })?;
        sync_metadata::write_all_from_db_unlocked(store)?;
        store.log_audit(
            AuditDraft::new("adopt_remote")
                .skill(skill_id, target_name.clone())
                .tool(agent_key.to_string())
                .ok(),
        );
        Ok(())
    })?;

    Ok(target_name)
}

fn adopt_central_skill_on_daemon(store: &SkillStore, skill_name: &str) -> Result<String> {
    let valid_name = validate_safe_skill_dir_name(skill_name)?;
    let central_dest = central_repo::skills_dir().join(&valid_name);
    if !central_dest.is_dir() || !has_skill_md(&central_dest) {
        bail!(
            "central skill directory {} is missing or has no SKILL.md",
            central_dest.display()
        );
    }
    let meta = skill_metadata::parse_skill_md(&central_dest);
    let hash = content_hash::hash_directory(&central_dest)?;
    let central_path_str = central_dest.to_string_lossy().to_string();
    let now_ms = chrono::Utc::now().timestamp_millis();

    sync_metadata::with_repo_lock("adopt central skill", || {
        if store
            .get_skill_by_central_path(&central_path_str)?
            .is_some()
        {
            return Ok(());
        }
        let id = uuid::Uuid::new_v4().to_string();
        store.insert_skill(&SkillRecord {
            id: id.clone(),
            name: valid_name.clone(),
            description: meta.description.clone(),
            source_type: "local".to_string(),
            source_ref: Some(central_path_str.clone()),
            source_ref_resolved: None,
            source_subpath: None,
            source_branch: None,
            source_revision: None,
            remote_revision: None,
            central_path: central_path_str.clone(),
            content_hash: Some(hash.clone()),
            enabled: true,
            created_at: now_ms,
            updated_at: now_ms,
            status: "ok".to_string(),
            update_status: "local_only".to_string(),
            last_checked_at: Some(now_ms),
            last_check_error: None,
        })?;
        sync_metadata::write_all_from_db_unlocked(store)?;
        store.log_audit(
            AuditDraft::new("adopt_central")
                .skill(id, valid_name.clone())
                .ok(),
        );
        Ok(())
    })?;

    Ok(valid_name)
}

struct AdoptOutcome {
    adopted: Vec<String>,
    skipped: Vec<String>,
    errors: Vec<String>,
}

fn execute_adopt_op_on_daemon(
    store: &SkillStore,
    allowed_roots: &[PathBuf],
    hermes_discovery_home: Option<&Path>,
    op: RemoteAdoptOp,
) -> Result<AdoptOutcome> {
    match op {
        RemoteAdoptOp::AdoptAgentSkill {
            agent_key,
            skill_name,
            new_name,
            overwrite,
        } => {
            devices::validate_agent_key(&agent_key)?;
            let extra_agent_roots = collect_hermes_extra_roots(store, hermes_discovery_home);
            let root = device_signed_executor::resolve_authorized_agent_root(
                store,
                &agent_key,
                &extra_agent_roots,
            )?
            .with_context(|| format!("agent {agent_key:?} is not authorized on this device"))?;
            let adopted_name = adopt_agent_skill_on_daemon(
                store,
                &agent_key,
                &root,
                &skill_name,
                new_name.as_deref(),
                overwrite,
            )?;
            Ok(AdoptOutcome {
                adopted: vec![adopted_name],
                skipped: Vec::new(),
                errors: Vec::new(),
            })
        }
        RemoteAdoptOp::AdoptCentralSkill { skill_name } => {
            let adopted_name = adopt_central_skill_on_daemon(store, &skill_name)?;
            Ok(AdoptOutcome {
                adopted: vec![adopted_name],
                skipped: Vec::new(),
                errors: Vec::new(),
            })
        }
        RemoteAdoptOp::AdoptAllUnmanaged => {
            let snapshot = collect_direct_state_snapshot_with_hermes(
                store,
                allowed_roots,
                hermes_discovery_home,
            )?;
            let library_names: HashSet<String> = snapshot
                .library
                .skills
                .iter()
                .map(|s| s.name.clone())
                .collect();
            let extra_agent_roots = collect_hermes_extra_roots(store, hermes_discovery_home);
            let mut adopted = Vec::new();
            let mut skipped = Vec::new();
            let mut errors = Vec::new();

            for central_name in &snapshot.unregistered_central_skills {
                match adopt_central_skill_on_daemon(store, central_name) {
                    Ok(name) => adopted.push(name),
                    Err(err) => errors.push(format!("central/{central_name}: {err:#}")),
                }
            }

            for agent in &snapshot.state.agents {
                let Some(root) = device_signed_executor::resolve_authorized_agent_root(
                    store,
                    &agent.key,
                    &extra_agent_roots,
                )?
                else {
                    continue;
                };
                for skill in &agent.skills {
                    if library_names.contains(&skill.name) {
                        continue;
                    }
                    match adopt_agent_skill_on_daemon(
                        store,
                        &agent.key,
                        &root,
                        &skill.name,
                        None,
                        false,
                    ) {
                        Ok(name) => {
                            if !adopted.contains(&name) {
                                adopted.push(name);
                            }
                        }
                        Err(err) => {
                            let msg = format!("{err:#}");
                            if msg.contains("different content") {
                                skipped.push(format!("{}/{}", agent.key, skill.name));
                            }
                            errors.push(format!("{}/{}: {msg}", agent.key, skill.name));
                        }
                    }
                }
            }

            Ok(AdoptOutcome {
                adopted,
                skipped,
                errors,
            })
        }
    }
}

struct InstallOutcome {
    installed_names: Vec<String>,
    assigned: usize,
    assign_errors: Vec<String>,
    preview: Option<skill_commands::GitPreviewResult>,
}

fn assign_installed_skills_to_agents(
    store: &SkillStore,
    hermes_discovery_home: Option<&Path>,
    skill_names: &[String],
    assign_agent_keys: &[String],
) -> Result<(usize, Vec<String>)> {
    if assign_agent_keys.is_empty() || skill_names.is_empty() {
        return Ok((0, Vec::new()));
    }
    let agents = dedup_agent_keys(assign_agent_keys)?;
    let extra_agent_roots = collect_hermes_extra_roots(store, hermes_discovery_home);
    let mut assigned = 0usize;
    let mut errors = Vec::new();
    for agent_key in &agents {
        for skill_name in skill_names {
            match device_signed_executor::link_local_skill_for_agent(
                store,
                agent_key,
                skill_name,
                &extra_agent_roots,
            ) {
                Ok(_) => assigned += 1,
                Err(err) => errors.push(format!("{agent_key}/{skill_name}: {err:#}")),
            }
        }
    }
    Ok((assigned, errors))
}

fn execute_install_op_on_daemon(
    store: &SkillStore,
    hermes_discovery_home: Option<&Path>,
    op: RemoteInstallOp,
) -> Result<InstallOutcome> {
    match op {
        RemoteInstallOp::InstallSkillsSh {
            source,
            skill_id,
            assign_agent_keys,
        } => {
            let (_id, skill_name) =
                skill_commands::install_from_skillssh_headless(store, &source, &skill_id)
                    .map_err(|e| anyhow::anyhow!("{}", e.message))?;
            let installed_names = vec![skill_name];
            let (assigned, assign_errors) = assign_installed_skills_to_agents(
                store,
                hermes_discovery_home,
                &installed_names,
                &assign_agent_keys,
            )?;
            Ok(InstallOutcome {
                installed_names,
                assigned,
                assign_errors,
                preview: None,
            })
        }
        RemoteInstallOp::PreviewGit { repo_url } => {
            let preview = skill_commands::preview_git_install_headless(store, &repo_url)
                .map_err(|e| anyhow::anyhow!("{}", e.message))?;
            Ok(InstallOutcome {
                installed_names: Vec::new(),
                assigned: 0,
                assign_errors: Vec::new(),
                preview: Some(preview),
            })
        }
        RemoteInstallOp::ConfirmGit {
            repo_url,
            temp_dir,
            items,
            assign_agent_keys,
        } => {
            let installed_names =
                skill_commands::confirm_git_install_headless(store, &repo_url, &temp_dir, &items)
                    .map_err(|e| anyhow::anyhow!("{}", e.message))?;
            let (assigned, assign_errors) = assign_installed_skills_to_agents(
                store,
                hermes_discovery_home,
                &installed_names,
                &assign_agent_keys,
            )?;
            Ok(InstallOutcome {
                installed_names,
                assigned,
                assign_errors,
                preview: None,
            })
        }
        RemoteInstallOp::CancelGitPreview { temp_dir } => {
            skill_commands::cancel_git_preview_headless(&temp_dir);
            Ok(InstallOutcome {
                installed_names: Vec::new(),
                assigned: 0,
                assign_errors: Vec::new(),
                preview: None,
            })
        }
    }
}

fn collect_health_response(store: &SkillStore) -> Result<DirectHealthResponse> {
    let device_id = devices::local_device_id(store)?;
    let device_name = devices::local_device_name(store);
    Ok(DirectHealthResponse {
        schema: DIRECT_PROTOCOL_VERSION,
        device_id,
        device_name,
        platform: std::env::consts::OS.to_string(),
        executor_version: env!("CARGO_PKG_VERSION").to_string(),
        timestamp: chrono::Utc::now().timestamp(),
    })
}

const MAX_HEADER_LINE_BYTES: usize = 8192;
const MAX_HEADER_COUNT: usize = 64;

fn write_raw_json_response(stream: &mut TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        411 => "Length Required",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        _ => "Error",
    };
    let bytes = body.as_bytes();
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(bytes);
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
}

fn write_json_response<T: Serialize>(stream: &mut TcpStream, status: u16, value: &T) {
    let body = serde_json::to_string(value)
        .unwrap_or_else(|_| r#"{"error":"serialization failed"}"#.to_string());
    write_raw_json_response(stream, status, &body);
}

fn write_error_response(stream: &mut TcpStream, status: u16, message: impl Into<String>) {
    write_json_response(
        stream,
        status,
        &serde_json::json!({
            "error": message.into(),
        }),
    );
}

fn read_bounded_line(reader: &mut BufReader<TcpStream>, max_bytes: usize) -> Result<Option<String>> {
    let mut line = String::new();
    let n = reader.by_ref().take((max_bytes + 1) as u64).read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    if line.len() > max_bytes {
        bail!("HTTP header line exceeds {max_bytes} bytes");
    }
    Ok(Some(line))
}

fn request_authorized(auth_header: Option<&str>, expected_token: Option<&str>) -> bool {
    let Some(expected) = expected_token else {
        return true;
    };
    let Some(raw) = auth_header.map(str::trim) else {
        return false;
    };
    let Some(provided) = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
    else {
        return false;
    };
    verify_slices_are_equal(provided.trim().as_bytes(), expected.as_bytes()).is_ok()
}

fn collect_hermes_extra_roots(
    store: &SkillStore,
    hermes_discovery_home: Option<&Path>,
) -> HashMap<String, PathBuf> {
    if is_hermes_discovery_disabled(store).unwrap_or(false) {
        return HashMap::new();
    }
    hermes_discovery_home
        .map(|home| {
            discover_hermes_remote_agents_in(home)
                .into_iter()
                .filter(|(_, root)| root.is_absolute())
                .map(|(info, root)| (info.key, root))
                .collect()
        })
        .unwrap_or_default()
}

fn read_json_body<T: for<'de> Deserialize<'de>>(
    stream: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    headers: &HashMap<String, String>,
    invalid_json_prefix: &str,
) -> std::result::Result<T, (u16, String)> {
    if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        return Err((
            411,
            "chunked transfer encoding is not supported".to_string(),
        ));
    }
    let Some(content_len) = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    else {
        return Err((411, "Content-Length header is required".to_string()));
    };
    if content_len > MAX_COMMAND_BODY_BYTES {
        return Err((413, "command payload exceeds 1 MiB".to_string()));
    }
    if headers
        .get("expect")
        .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
    {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        let _ = stream.flush();
    }
    let mut body = vec![0u8; content_len];
    if let Err(err) = reader.read_exact(&mut body) {
        return Err((400, format!("failed to read body: {err}")));
    }
    serde_json::from_slice(&body).map_err(|err| (400, format!("{invalid_json_prefix}: {err}")))
}

fn validate_preset_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 100 {
        bail!("preset name must be 1-100 characters");
    }
    if trimmed.chars().any(|c| c.is_control()) {
        bail!("preset name must not contain control characters");
    }
    Ok(trimmed.to_string())
}

fn ensure_preset_exists(store: &SkillStore, preset_id: &str) -> Result<()> {
    let id = preset_id.trim();
    if id.is_empty() {
        bail!("preset_id is required");
    }
    let exists = store.get_all_scenarios()?.into_iter().any(|s| s.id == id);
    if !exists {
        bail!("preset {id:?} not found");
    }
    Ok(())
}

fn dedup_agent_keys(agent_keys: &[String]) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in agent_keys {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        devices::validate_agent_key(trimmed)?;
        if seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    if out.is_empty() {
        bail!("agent_keys must not be empty");
    }
    Ok(out)
}

fn is_skill_already_deployed_to_agent(
    store: &SkillStore,
    agent_key: &str,
    root: &Path,
    skill: &SkillRecord,
) -> bool {
    let target = root.join(&skill.name);
    let central_path = PathBuf::from(&skill.central_path);
    let fallback_central = central_repo::skills_dir().join(&skill.name);
    for candidate in [&central_path, &fallback_central] {
        if let Ok(TargetState::LinkToSource) =
            sync_engine::classify_target(&target, Some(candidate))
        {
            return true;
        }
    }
    if target.is_dir() {
        let target_canonical = std::fs::canonicalize(&target).ok();
        if let Ok(rows) = store.get_all_targets() {
            if rows.iter().any(|row| {
                row.skill_id == skill.id
                    && row.tool == agent_key
                    && row.status == "ok"
                    && (Path::new(&row.target_path) == target
                        || target_canonical.as_ref().is_some_and(|c| {
                            std::fs::canonicalize(&row.target_path)
                                .ok()
                                .as_ref()
                                == Some(c)
                        }))
            }) {
                return true;
            }
        }
    }
    false
}

struct PresetExecutionOutcome {
    preset_id: Option<String>,
    applied: usize,
    skipped: usize,
    errors: Vec<String>,
}

fn execute_preset_op_on_daemon(
    store: &SkillStore,
    hermes_discovery_home: Option<&Path>,
    op: RemotePresetOp,
) -> Result<PresetExecutionOutcome> {
    match op {
        RemotePresetOp::Create {
            name,
            description,
            icon,
        } => {
            let trimmed_name = validate_preset_name(&name)?;
            let now = chrono::Utc::now().timestamp_millis();
            let record = ScenarioRecord {
                id: uuid::Uuid::new_v4().to_string(),
                name: trimmed_name,
                description: description
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                icon: icon
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                sort_order: 999,
                created_at: now,
                updated_at: now,
            };
            let id = record.id.clone();
            sync_metadata::with_repo_lock("remote create preset", || {
                store.insert_scenario(&record)?;
                sync_metadata::write_all_from_db_unlocked(store)
            })?;
            Ok(PresetExecutionOutcome {
                preset_id: Some(id),
                applied: 1,
                skipped: 0,
                errors: Vec::new(),
            })
        }
        RemotePresetOp::Update {
            preset_id,
            name,
            description,
            icon,
        } => {
            ensure_preset_exists(store, &preset_id)?;
            let trimmed_name = validate_preset_name(&name)?;
            let desc = description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let ic = icon.as_deref().map(str::trim).filter(|s| !s.is_empty());
            sync_metadata::with_repo_lock("remote update preset", || {
                store.update_scenario(&preset_id, &trimmed_name, desc, ic)?;
                sync_metadata::write_all_from_db_unlocked(store)
            })?;
            Ok(PresetExecutionOutcome {
                preset_id: Some(preset_id),
                applied: 1,
                skipped: 0,
                errors: Vec::new(),
            })
        }
        RemotePresetOp::Delete { preset_id } => {
            ensure_preset_exists(store, &preset_id)?;
            let was_active = store.get_active_scenario_id()?.as_deref() == Some(preset_id.as_str());
            sync_metadata::with_repo_lock("remote delete preset", || {
                if was_active {
                    store.clear_active_scenario()?;
                }
                store.delete_scenario(&preset_id)?;
                sync_metadata::write_all_from_db_unlocked(store)
            })?;
            Ok(PresetExecutionOutcome {
                preset_id: Some(preset_id),
                applied: 1,
                skipped: 0,
                errors: Vec::new(),
            })
        }
        RemotePresetOp::SetSkill {
            preset_id,
            skill_name,
            included,
        } => {
            ensure_preset_exists(store, &preset_id)?;
            devices::validate_skill_name(&skill_name)?;
            let skill = store
                .get_all_skills()?
                .into_iter()
                .find(|s| s.name == skill_name)
                .with_context(|| format!("skill {skill_name:?} not found on this device"))?;
            sync_metadata::with_repo_lock("remote set preset skill", || {
                if included {
                    store.add_skill_to_scenario(&preset_id, &skill.id)?;
                } else {
                    store.remove_skill_from_scenario(&preset_id, &skill.id)?;
                }
                sync_metadata::write_all_from_db_unlocked(store)
            })?;
            Ok(PresetExecutionOutcome {
                preset_id: Some(preset_id),
                applied: 1,
                skipped: 0,
                errors: Vec::new(),
            })
        }
        RemotePresetOp::DeployToAgents {
            preset_id,
            agent_keys,
        } => {
            ensure_preset_exists(store, &preset_id)?;
            let agents = dedup_agent_keys(&agent_keys)?;
            let extra_agent_roots = collect_hermes_extra_roots(store, hermes_discovery_home);
            let skills = store.get_skills_for_scenario(&preset_id)?;
            let mut applied = 0usize;
            let mut skipped = 0usize;
            let mut errors = Vec::new();
            for agent_key in &agents {
                let Some(root) = device_signed_executor::resolve_authorized_agent_root(
                    store,
                    agent_key,
                    &extra_agent_roots,
                )?
                else {
                    errors.push(format!("{agent_key}: agent is not authorized on this device"));
                    continue;
                };
                for skill in &skills {
                    if is_skill_already_deployed_to_agent(store, agent_key, &root, skill) {
                        skipped += 1;
                        continue;
                    }
                    match device_signed_executor::link_local_skill_for_agent(
                        store,
                        agent_key,
                        &skill.name,
                        &extra_agent_roots,
                    ) {
                        Ok(_) => applied += 1,
                        Err(err) => errors.push(format!("{agent_key}/{}: {err:#}", skill.name)),
                    }
                }
            }
            Ok(PresetExecutionOutcome {
                preset_id: Some(preset_id),
                applied,
                skipped,
                errors,
            })
        }
        RemotePresetOp::UndeployFromAgents {
            preset_id,
            agent_keys,
        } => {
            ensure_preset_exists(store, &preset_id)?;
            let agents = dedup_agent_keys(&agent_keys)?;
            let extra_agent_roots = collect_hermes_extra_roots(store, hermes_discovery_home);
            let skills = store.get_skills_for_scenario(&preset_id)?;
            let mut applied = 0usize;
            let mut skipped = 0usize;
            let mut errors = Vec::new();
            for agent_key in &agents {
                let Some(root) = device_signed_executor::resolve_authorized_agent_root(
                    store,
                    agent_key,
                    &extra_agent_roots,
                )?
                else {
                    errors.push(format!("{agent_key}: agent is not authorized on this device"));
                    continue;
                };
                for skill in &skills {
                    let target = root.join(&skill.name);
                    match std::fs::symlink_metadata(&target) {
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            skipped += 1;
                            continue;
                        }
                        _ => {}
                    }
                    match device_signed_executor::undeploy_skill_for_agent(
                        store,
                        agent_key,
                        &skill.name,
                        &extra_agent_roots,
                    ) {
                        Ok(_) => applied += 1,
                        Err(err) => errors.push(format!("{agent_key}/{}: {err:#}", skill.name)),
                    }
                }
            }
            Ok(PresetExecutionOutcome {
                preset_id: Some(preset_id),
                applied,
                skipped,
                errors,
            })
        }
    }
}

/// Tolerate bounded clock skew where the sender's clock is slightly ahead of
/// this device's clock (up to `DIRECT_CLOCK_SKEW_SECS`) without weakening
/// expiry checks or replay protection.
pub(crate) fn effective_verification_now(
    envelope: &device_envelope::DeviceEnvelope,
    now: i64,
) -> i64 {
    if envelope.issued_at > now
        && envelope.issued_at <= now.saturating_add(DIRECT_CLOCK_SKEW_SECS)
        && now < envelope.expires_at
    {
        envelope.issued_at
    } else {
        now
    }
}

fn restore_settings_best_effort(store: &SkillStore, previous: &[(String, Option<String>)]) {
    for (key, value) in previous {
        match value {
            Some(v) => {
                let _ = store.set_setting(key, v);
            }
            None => {
                let _ = store.delete_setting(key);
            }
        }
    }
}

fn verify_signed_control_request<T: for<'de> Deserialize<'de>>(
    stream: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    headers: &HashMap<String, String>,
    store: &SkillStore,
    label: &str,
    extract_meta: impl FnOnce(&T) -> (u32, &str, &str),
) -> Option<T> {
    let message: SignedChannelMessage = match read_json_body(
        stream,
        reader,
        headers,
        &format!("invalid signed {label} JSON"),
    ) {
        Ok(msg) => msg,
        Err((status, msg)) => {
            write_error_response(stream, status, msg);
            return None;
        }
    };
    let signature = match hex::decode(&message.signature) {
        Ok(bytes) if bytes.len() == 64 => bytes,
        _ => {
            write_error_response(stream, 400, "invalid signature encoding");
            return None;
        }
    };
    let manager_id = message.envelope.device_id.clone();
    let now = chrono::Utc::now().timestamp();
    let effective_now = effective_verification_now(&message.envelope, now);
    let claim_res = store.with_conn_mut(|conn| {
        device_pairing::verify_and_claim_paired(
            conn,
            &message.envelope,
            &signature,
            message.payload_json.as_bytes(),
            &manager_id,
            MessageKind::Command,
            effective_now,
        )
    });
    match claim_res {
        Ok(Some(_)) => {}
        Ok(None) => {
            write_error_response(stream, 400, format!("signed {label} is a replay"));
            return None;
        }
        Err(err) => {
            write_error_response(stream, 400, format!("{err:#}"));
            return None;
        }
    }
    let payload: T = match serde_json::from_str(&message.payload_json) {
        Ok(p) => p,
        Err(err) => {
            write_error_response(
                stream,
                400,
                format!("invalid signed {label} payload JSON: {err}"),
            );
            return None;
        }
    };
    let (schema, issued_by, target_device) = extract_meta(&payload);
    if schema != DIRECT_PROTOCOL_VERSION {
        write_error_response(stream, 400, format!("unsupported {label} schema {schema}"));
        return None;
    }
    if issued_by != manager_id {
        write_error_response(
            stream,
            400,
            format!("{label} issuer does not match envelope signer"),
        );
        return None;
    }
    let local_device_id = match devices::local_device_id(store) {
        Ok(id) => id,
        Err(err) => {
            write_error_response(stream, 500, format!("{err:#}"));
            return None;
        }
    };
    if target_device != local_device_id {
        write_error_response(
            stream,
            400,
            format!(
                "{label} target_device {target_device:?} does not match this device {local_device_id:?}"
            ),
        );
        return None;
    }
    Some(payload)
}

fn handle_daemon_connection(
    mut stream: TcpStream,
    store: &SkillStore,
    options: &DaemonOptions,
    expected_token: Option<&str>,
) {
    let allowed_roots = &options.allowed_roots;
    let hermes_discovery_home = options.hermes_discovery_home.as_deref();
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));

    let read_stream = match stream.try_clone() {
        Ok(cloned) => cloned,
        Err(_) => return,
    };
    let mut reader = BufReader::new(read_stream);

    let request_line = match read_bounded_line(&mut reader, MAX_HEADER_LINE_BYTES) {
        Ok(Some(line)) => line,
        Ok(None) => return,
        Err(err) => {
            write_error_response(&mut stream, 400, format!("{err}"));
            return;
        }
    };

    let mut parts = request_line
        .trim_end_matches(&['\r', '\n'][..])
        .split_whitespace();
    let (Some(method), Some(raw_target), Some(_version)) =
        (parts.next(), parts.next(), parts.next())
    else {
        write_error_response(&mut stream, 400, "malformed HTTP request line");
        return;
    };

    let mut headers: HashMap<String, String> = HashMap::new();
    for _ in 0..MAX_HEADER_COUNT {
        let line = match read_bounded_line(&mut reader, MAX_HEADER_LINE_BYTES) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(err) => {
                write_error_response(&mut stream, 400, format!("{err}"));
                return;
            }
        };
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    if !request_authorized(headers.get("authorization").map(String::as_str), expected_token) {
        write_error_response(&mut stream, 401, "unauthorized");
        return;
    }

    let path = raw_target.split('?').next().unwrap_or(raw_target);

    match (method, path) {
        ("GET", "/v1/health") => match collect_health_response(store) {
            Ok(health) => write_json_response(&mut stream, 200, &health),
            Err(err) => write_error_response(&mut stream, 500, format!("{err:#}")),
        },
        ("GET", "/v1/state") => {
            match collect_direct_state_snapshot_with_hermes(
                store,
                allowed_roots,
                hermes_discovery_home,
            ) {
                Ok(snapshot) => write_json_response(&mut stream, 200, &snapshot),
                Err(err) => write_error_response(&mut stream, 500, format!("{err:#}")),
            }
        }
        ("POST", "/v1/commands") => {
            let message: SignedChannelMessage = match read_json_body(
                &mut stream,
                &mut reader,
                &headers,
                "invalid signed command JSON",
            ) {
                Ok(msg) => msg,
                Err((status, msg)) => {
                    write_error_response(&mut stream, status, msg);
                    return;
                }
            };
            let extra_agent_roots = collect_hermes_extra_roots(store, hermes_discovery_home);
            let (receipt, receipt_payload) =
                match device_signed_executor::execute_single_signed_command_with_roots(
                    store,
                    &message,
                    env!("CARGO_PKG_VERSION"),
                    &extra_agent_roots,
                ) {
                    Ok(res) => res,
                    Err(err) => {
                        write_error_response(&mut stream, 400, format!("{err:#}"));
                        return;
                    }
                };
            let state_snapshot = match collect_direct_state_snapshot_with_hermes(
                store,
                allowed_roots,
                hermes_discovery_home,
            ) {
                Ok(snap) => snap,
                Err(err) => {
                    write_error_response(
                        &mut stream,
                        500,
                        format!("command executed, but collecting updated state failed: {err:#}"),
                    );
                    return;
                }
            };
            let resp = DirectCommandResponse {
                receipt,
                receipt_payload,
                state_snapshot,
            };
            write_json_response(&mut stream, 200, &resp);
        }
        ("POST", "/v1/presets") => {
            let Some(payload) = verify_signed_control_request::<SignedPresetCommandPayload>(
                &mut stream,
                &mut reader,
                &headers,
                store,
                "preset command",
                |p| (p.schema, &p.issued_by, &p.target_device),
            ) else {
                return;
            };
            let outcome = match execute_preset_op_on_daemon(store, hermes_discovery_home, payload.op) {
                Ok(outcome) => outcome,
                Err(err) => {
                    write_error_response(&mut stream, 400, format!("{err:#}"));
                    return;
                }
            };
            let state_snapshot = match collect_direct_state_snapshot_with_hermes(
                store,
                allowed_roots,
                hermes_discovery_home,
            ) {
                Ok(snap) => snap,
                Err(err) => {
                    write_error_response(
                        &mut stream,
                        500,
                        format!("preset op executed, but collecting updated state failed: {err:#}"),
                    );
                    return;
                }
            };
            let resp = DirectPresetResponse {
                ok: outcome.errors.is_empty(),
                preset_id: outcome.preset_id,
                applied: outcome.applied,
                skipped: outcome.skipped,
                errors: outcome.errors,
                state_snapshot,
            };
            write_json_response(&mut stream, 200, &resp);
        }
        ("POST", "/v1/hermes-bundled") => {
            let Some(payload) = verify_signed_control_request::<SignedHermesBundledCommandPayload>(
                &mut stream,
                &mut reader,
                &headers,
                store,
                "hermes bundled command",
                |p| (p.schema, &p.issued_by, &p.target_device),
            ) else {
                return;
            };
            if let Err(err) = devices::validate_agent_key(&payload.agent_key) {
                write_error_response(&mut stream, 400, format!("{err:#}"));
                return;
            }
            if !device_executor::is_hermes_instance_key(&payload.agent_key) {
                write_error_response(
                    &mut stream,
                    400,
                    format!(
                        "agent {:?} does not support Hermes bundled skills",
                        payload.agent_key
                    ),
                );
                return;
            }
            if let Err(err) = validate_hermes_bundled_skill_name(&payload.skill_name) {
                write_error_response(&mut stream, 400, format!("{err:#}"));
                return;
            }
            let authorized = match collect_authorized_agents(store, hermes_discovery_home) {
                Ok(list) => list,
                Err(err) => {
                    write_error_response(&mut stream, 500, format!("{err:#}"));
                    return;
                }
            };
            let Some((_, skills_dir)) = authorized
                .into_iter()
                .find(|(info, _)| info.key == payload.agent_key)
            else {
                write_error_response(
                    &mut stream,
                    400,
                    format!("Hermes agent {:?} is not authorized on this device", payload.agent_key),
                );
                return;
            };
            let bundled_names = match device_executor::read_hermes_bundled_manifest(&skills_dir) {
                Ok(names) => names,
                Err(err) => {
                    write_error_response(&mut stream, 500, format!("{err:#}"));
                    return;
                }
            };
            if !bundled_names.contains(&payload.skill_name) {
                write_error_response(
                    &mut stream,
                    400,
                    format!(
                        "skill {:?} is not in {}'s bundled manifest",
                        payload.skill_name, payload.agent_key
                    ),
                );
                return;
            }
            if payload.skill_name == "hermes-agent" && !payload.enabled {
                write_error_response(
                    &mut stream,
                    400,
                    "essential skill hermes-agent cannot be disabled",
                );
                return;
            }
            let Some(profile_home) = skills_dir.parent() else {
                write_error_response(&mut stream, 500, "Hermes skills directory has no parent");
                return;
            };
            if let Err(err) = set_hermes_bundled_skill_enabled(
                &profile_home.join("config.yaml"),
                &payload.skill_name,
                payload.enabled,
            ) {
                write_error_response(&mut stream, 500, format!("{err:#}"));
                return;
            }
            let state_snapshot = match collect_direct_state_snapshot_with_hermes(
                store,
                allowed_roots,
                hermes_discovery_home,
            ) {
                Ok(snap) => snap,
                Err(err) => {
                    write_error_response(
                        &mut stream,
                        500,
                        format!(
                            "hermes bundled skill updated, but collecting updated state failed: {err:#}"
                        ),
                    );
                    return;
                }
            };
            let resp = DirectHermesBundledResponse {
                ok: true,
                agent_key: payload.agent_key,
                skill_name: payload.skill_name,
                enabled: payload.enabled,
                state_snapshot,
            };
            write_json_response(&mut stream, 200, &resp);
        }
        ("POST", "/v1/agents") => {
            let Some(payload) = verify_signed_control_request::<SignedAgentAuthCommandPayload>(
                &mut stream,
                &mut reader,
                &headers,
                store,
                "agent auth command",
                |p| (p.schema, &p.issued_by, &p.target_device),
            ) else {
                return;
            };
            if let Err(err) = devices::validate_agent_key(&payload.agent_key) {
                write_error_response(&mut stream, 400, format!("{err:#}"));
                return;
            }
            let mut rollback_entries: Vec<(String, Option<String>)> = Vec::new();
            if payload.agent_key == "hermes" && hermes_discovery_home.is_some() {
                let hermes_auth_key = format!("{AGENT_AUTH_PREFIX}hermes");
                let prev_disabled = match store.get_setting(HERMES_DISCOVERY_DISABLED_SETTING) {
                    Ok(v) => v,
                    Err(err) => {
                        write_error_response(&mut stream, 500, format!("{err:#}"));
                        return;
                    }
                };
                let prev_auth = match store.get_setting(&hermes_auth_key) {
                    Ok(v) => v,
                    Err(err) => {
                        write_error_response(&mut stream, 500, format!("{err:#}"));
                        return;
                    }
                };
                rollback_entries.push((
                    HERMES_DISCOVERY_DISABLED_SETTING.to_string(),
                    prev_disabled,
                ));
                rollback_entries.push((hermes_auth_key.clone(), prev_auth));

                let res = if payload.enabled {
                    store.delete_setting(HERMES_DISCOVERY_DISABLED_SETTING)
                } else {
                    store
                        .set_setting(HERMES_DISCOVERY_DISABLED_SETTING, "true")
                        .and_then(|()| store.delete_setting(&hermes_auth_key))
                };
                if let Err(err) = res {
                    restore_settings_best_effort(store, &rollback_entries);
                    write_error_response(&mut stream, 500, format!("{err:#}"));
                    return;
                }
            } else {
                let adapter = tool_adapters::all_tool_adapters(store)
                    .into_iter()
                    .find(|a| a.key == payload.agent_key);
                let Some(adapter) = adapter else {
                    write_error_response(
                        &mut stream,
                        400,
                        format!("unknown agent key {:?}", payload.agent_key),
                    );
                    return;
                };
                let skills_dir = adapter.skills_dir();
                if !skills_dir.is_absolute() {
                    write_error_response(
                        &mut stream,
                        400,
                        format!("resolved skills_dir for {:?} is not absolute", payload.agent_key),
                    );
                    return;
                }
                let auth_key = format!("{AGENT_AUTH_PREFIX}{}", payload.agent_key);
                let prev_auth = match store.get_setting(&auth_key) {
                    Ok(v) => v,
                    Err(err) => {
                        write_error_response(&mut stream, 500, format!("{err:#}"));
                        return;
                    }
                };
                rollback_entries.push((auth_key.clone(), prev_auth));

                let res = if payload.enabled {
                    store.set_setting(&auth_key, &skills_dir.to_string_lossy())
                } else {
                    store.delete_setting(&auth_key)
                };
                if let Err(err) = res {
                    restore_settings_best_effort(store, &rollback_entries);
                    write_error_response(&mut stream, 500, format!("{err:#}"));
                    return;
                }
            }
            let state_snapshot = match collect_direct_state_snapshot_with_hermes(
                store,
                allowed_roots,
                hermes_discovery_home,
            ) {
                Ok(snap) => snap,
                Err(err) => {
                    restore_settings_best_effort(store, &rollback_entries);
                    write_error_response(
                        &mut stream,
                        400,
                        format!(
                            "cannot update agent {:?} (change reverted): {err:#}",
                            payload.agent_key
                        ),
                    );
                    return;
                }
            };
            let resp = DirectAgentAuthResponse {
                ok: true,
                agent_key: payload.agent_key,
                enabled: payload.enabled,
                state_snapshot,
            };
            write_json_response(&mut stream, 200, &resp);
        }
        ("POST", "/v1/companion-suites") => {
            let _ = stream.set_write_timeout(Some(Duration::from_secs(HTTP_COMPANION_TIMEOUT_SECS)));
            let Some(payload) = verify_signed_control_request::<SignedCompanionSuiteCommandPayload>(
                &mut stream,
                &mut reader,
                &headers,
                store,
                "companion suite command",
                |p| (p.schema, &p.issued_by, &p.target_device),
            ) else {
                return;
            };
            match &payload.op {
                CompanionSuiteOp::Check { suite_id } => {
                    if let Some(id) = suite_id.as_deref() {
                        if let Err(err) = companion_suites::validate_suite_id(id) {
                            write_error_response(&mut stream, 400, format!("{err:#}"));
                            return;
                        }
                    }
                }
                CompanionSuiteOp::Upgrade { suite_id } => {
                    if let Err(err) = companion_suites::validate_suite_id(suite_id) {
                        write_error_response(&mut stream, 400, format!("{err:#}"));
                        return;
                    }
                }
            }
            let proxy_url = store.proxy_url();
            let (suites, upgrade_result) = match payload.op {
                CompanionSuiteOp::Check { suite_id } => {
                    match companion_suites::check_companion_suites(
                        store,
                        suite_id.as_deref(),
                        proxy_url.as_deref(),
                    ) {
                        Ok(suites) => (suites, None),
                        Err(err) => {
                            write_error_response(&mut stream, 500, format!("{err:#}"));
                            return;
                        }
                    }
                }
                CompanionSuiteOp::Upgrade { suite_id } => {
                    match companion_suites::upgrade_companion_suite(
                        store,
                        &suite_id,
                        proxy_url.as_deref(),
                    ) {
                        Ok(result) => {
                            let suites = companion_suites::inspect_companion_suites(store)
                                .unwrap_or_else(|_| vec![result.status.clone()]);
                            (suites, Some(result))
                        }
                        Err(err) => {
                            write_error_response(&mut stream, 500, format!("{err:#}"));
                            return;
                        }
                    }
                }
            };
            let state_snapshot = match collect_direct_state_snapshot_with_hermes(
                store,
                allowed_roots,
                hermes_discovery_home,
            ) {
                Ok(snap) => snap,
                Err(err) => {
                    write_error_response(
                        &mut stream,
                        500,
                        format!(
                            "companion suite action succeeded, but collecting updated state failed: {err:#}"
                        ),
                    );
                    return;
                }
            };
            let resp = DirectCompanionSuiteResponse {
                ok: true,
                suites,
                upgrade_result,
                state_snapshot,
            };
            write_json_response(&mut stream, 200, &resp);
        }
        ("POST", "/v1/install") => {
            let _ = stream.set_write_timeout(Some(Duration::from_secs(HTTP_COMPANION_TIMEOUT_SECS)));
            let Some(payload) = verify_signed_control_request::<SignedInstallCommandPayload>(
                &mut stream,
                &mut reader,
                &headers,
                store,
                "remote install command",
                |p| (p.schema, &p.issued_by, &p.target_device),
            ) else {
                return;
            };
            let outcome = match execute_install_op_on_daemon(
                store,
                hermes_discovery_home,
                payload.op,
            ) {
                Ok(outcome) => outcome,
                Err(err) => {
                    write_error_response(&mut stream, 400, format!("{err:#}"));
                    return;
                }
            };
            let state_snapshot = match collect_direct_state_snapshot_with_hermes(
                store,
                allowed_roots,
                hermes_discovery_home,
            ) {
                Ok(snap) => snap,
                Err(err) => {
                    write_error_response(
                        &mut stream,
                        500,
                        format!(
                            "remote install succeeded, but collecting updated state failed: {err:#}"
                        ),
                    );
                    return;
                }
            };
            let resp = DirectInstallResponse {
                ok: true,
                installed_names: outcome.installed_names,
                assigned: outcome.assigned,
                assign_errors: outcome.assign_errors,
                preview: outcome.preview,
                state_snapshot,
            };
            write_json_response(&mut stream, 200, &resp);
        }
        ("POST", "/v1/adopt") => {
            let _ = stream.set_write_timeout(Some(Duration::from_secs(HTTP_COMMAND_TIMEOUT_SECS)));
            let Some(payload) = verify_signed_control_request::<SignedAdoptCommandPayload>(
                &mut stream,
                &mut reader,
                &headers,
                store,
                "remote adopt command",
                |p| (p.schema, &p.issued_by, &p.target_device),
            ) else {
                return;
            };
            let outcome = match execute_adopt_op_on_daemon(
                store,
                allowed_roots,
                hermes_discovery_home,
                payload.op,
            ) {
                Ok(outcome) => outcome,
                Err(err) => {
                    write_error_response(&mut stream, 400, format!("{err:#}"));
                    return;
                }
            };
            let state_snapshot = match collect_direct_state_snapshot_with_hermes(
                store,
                allowed_roots,
                hermes_discovery_home,
            ) {
                Ok(snap) => snap,
                Err(err) => {
                    write_error_response(
                        &mut stream,
                        500,
                        format!(
                            "remote adopt succeeded, but collecting updated state failed: {err:#}"
                        ),
                    );
                    return;
                }
            };
            let resp = DirectAdoptResponse {
                ok: true,
                adopted: outcome.adopted,
                skipped: outcome.skipped,
                errors: outcome.errors,
                state_snapshot,
            };
            write_json_response(&mut stream, 200, &resp);
        }
        ("POST", "/v1/skill-meta") => {
            let Some(payload) = verify_signed_control_request::<SignedSkillMetaCommandPayload>(
                &mut stream,
                &mut reader,
                &headers,
                store,
                "remote skill metadata command",
                |p| (p.schema, &p.issued_by, &p.target_device),
            ) else {
                return;
            };
            let outcome = match execute_skill_meta_op_on_daemon(store, payload.op) {
                Ok(outcome) => outcome,
                Err(err) => {
                    write_error_response(&mut stream, 400, format!("{err:#}"));
                    return;
                }
            };
            let state_snapshot = if outcome.mutated {
                match collect_direct_state_snapshot_with_hermes(
                    store,
                    allowed_roots,
                    hermes_discovery_home,
                ) {
                    Ok(snap) => Some(snap),
                    Err(err) => {
                        write_error_response(
                            &mut stream,
                            500,
                            format!(
                                "remote skill metadata updated, but collecting updated state failed: {err:#}"
                            ),
                        );
                        return;
                    }
                }
            } else {
                None
            };
            let resp = DirectSkillMetaResponse {
                ok: true,
                document: outcome.document,
                files: outcome.files,
                source_type: outcome.source_type,
                source_ref: outcome.source_ref,
                central_path: outcome.central_path,
                state_snapshot,
            };
            write_json_response(&mut stream, 200, &resp);
        }
        _ => write_error_response(&mut stream, 404, "not found"),
    }
}

pub fn validate_daemon_bind(bind_addr: &str, token: Option<&str>) -> Result<()> {
    let non_empty_token = token.map(str::trim).filter(|t| !t.is_empty());
    if let Some(tok) = non_empty_token {
        validate_bearer_token(tok)?;
    }
    if !is_loopback_bind(bind_addr) && non_empty_token.is_none() {
        bail!(
            "refusing to start daemon on non-loopback address {bind_addr:?} without a bearer token; \
             pass --token, --token-file, or set SKILLS_MANAGER_DAEMON_TOKEN"
        );
    }
    Ok(())
}

/// Start the blocking HTTP daemon until `stop` becomes `true` (or forever if `None`).
pub fn serve_daemon_with_stop_and_options(
    store: &SkillStore,
    bind_addr: &str,
    options: &DaemonOptions,
    stop: Option<&AtomicBool>,
    ready_addr_tx: Option<std::sync::mpsc::Sender<SocketAddr>>,
) -> Result<()> {
    validate_daemon_bind(bind_addr, options.token.as_deref())?;
    let _ = devices::local_device_id(store)?;
    let _ = device_identity::ensure_identity(store)?;

    let listener = TcpListener::bind(bind_addr)
        .with_context(|| format!("failed to bind direct daemon on {bind_addr}"))?;
    listener
        .set_nonblocking(true)
        .context("failed to configure nonblocking listener")?;
    if let Some(tx) = ready_addr_tx {
        if let Ok(addr) = listener.local_addr() {
            let _ = tx.send(addr);
        }
    }

    let expected_token = options
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    loop {
        if stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            break;
        }
        match listener.accept() {
            Ok((stream, _peer)) => {
                handle_daemon_connection(stream, store, options, expected_token);
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                log::warn!("direct daemon accept error: {err}");
                break;
            }
        }
    }
    Ok(())
}

/// Start the blocking HTTP daemon until `stop` becomes `true` (or forever if `None`).
pub fn serve_daemon_with_stop(
    store: &SkillStore,
    bind_addr: &str,
    allowed_roots: &[PathBuf],
    token: Option<&str>,
    stop: Option<&AtomicBool>,
    ready_addr_tx: Option<std::sync::mpsc::Sender<SocketAddr>>,
) -> Result<()> {
    let options = DaemonOptions {
        allowed_roots: allowed_roots.to_vec(),
        token: token.map(str::to_string),
        hermes_discovery_home: None,
    };
    serve_daemon_with_stop_and_options(store, bind_addr, &options, stop, ready_addr_tx)
}

pub fn serve_daemon_with_options(
    store: &SkillStore,
    bind_addr: &str,
    options: &DaemonOptions,
) -> Result<()> {
    validate_daemon_bind(bind_addr, options.token.as_deref())?;
    eprintln!(
        "skills-manager direct daemon listening on http://{bind_addr} (auth={}, hermes_discovery={})",
        if options
            .token
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
        {
            "bearer"
        } else {
            "none/loopback"
        },
        if options.hermes_discovery_home.is_some() {
            "on"
        } else {
            "off"
        }
    );
    serve_daemon_with_stop_and_options(store, bind_addr, options, None, None)
}

pub fn serve_daemon(
    store: &SkillStore,
    bind_addr: &str,
    allowed_roots: &[PathBuf],
    token: Option<&str>,
) -> Result<()> {
    let options = DaemonOptions {
        allowed_roots: allowed_roots.to_vec(),
        token: token.map(str::to_string),
        hermes_discovery_home: None,
    };
    serve_daemon_with_options(store, bind_addr, &options)
}

// ── Manager-side HTTP client & DB snapshot projection ──

fn build_http_client(insecure_skip_tls_verify: bool, timeout_secs: u64) -> Result<Client> {
    Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .danger_accept_invalid_certs(insecure_skip_tls_verify)
        .build()
        .context("failed to initialize HTTP client")
}

fn resolve_endpoint_base(
    tunnels: &SshTunnelManager,
    device_id: &str,
    config: &DirectConnectionConfig,
) -> Result<String> {
    validate_direct_config(config)?;
    match config.mode {
        DirectTransportMode::Disabled => bail!("direct connection is disabled for {device_id}"),
        DirectTransportMode::SshTunnel => {
            let host = config
                .ssh_host
                .as_deref()
                .context("ssh_host is required for SSH tunnel mode")?;
            let local_port =
                tunnels.ensure_tunnel(device_id, host, config.ssh_port, config.remote_port)?;
            Ok(format!("http://127.0.0.1:{local_port}"))
        }
        DirectTransportMode::Http => {
            let url = config
                .base_url
                .as_deref()
                .context("base_url is required for HTTP direct mode")?;
            normalize_base_url(url)
        }
    }
}

fn send_json_get<T: for<'de> Deserialize<'de>>(
    tunnels: &SshTunnelManager,
    device_id: &str,
    config: &DirectConnectionConfig,
    path: &str,
) -> Result<T> {
    let base = resolve_endpoint_base(tunnels, device_id, config)?;
    let url = format!("{base}{path}");
    let client = build_http_client(config.insecure_skip_tls_verify, HTTP_CONNECT_TIMEOUT_SECS)?;
    let mut req = client.get(&url);
    if let Some(tok) = config.bearer_token.as_deref().filter(|t| !t.is_empty()) {
        req = req.bearer_auth(tok);
    }
    let resp = match req.send() {
        Ok(resp) => resp,
        Err(err) => {
            if config.mode == DirectTransportMode::SshTunnel {
                tunnels.invalidate(device_id);
            }
            return Err(err).with_context(|| format!("failed to reach {url}"));
        }
    };
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().unwrap_or_default();
        bail!("remote device returned HTTP {status}: {body}");
    }
    resp.json::<T>()
        .with_context(|| format!("invalid JSON response from {url}"))
}

fn send_json_post<B: Serialize, T: for<'de> Deserialize<'de>>(
    tunnels: &SshTunnelManager,
    device_id: &str,
    config: &DirectConnectionConfig,
    path: &str,
    payload: &B,
) -> Result<T> {
    send_json_post_with_timeout(
        tunnels,
        device_id,
        config,
        path,
        payload,
        HTTP_COMMAND_TIMEOUT_SECS,
    )
}

fn send_json_post_with_timeout<B: Serialize, T: for<'de> Deserialize<'de>>(
    tunnels: &SshTunnelManager,
    device_id: &str,
    config: &DirectConnectionConfig,
    path: &str,
    payload: &B,
    timeout_secs: u64,
) -> Result<T> {
    let max_attempts = if config.mode == DirectTransportMode::SshTunnel {
        2
    } else {
        1
    };
    let mut last_err = None;
    let mut resp_opt = None;
    for attempt in 0..max_attempts {
        let base = resolve_endpoint_base(tunnels, device_id, config)?;
        let url = format!("{base}{path}");
        let client = build_http_client(config.insecure_skip_tls_verify, timeout_secs)?;
        let mut req = client.post(&url).json(payload);
        if let Some(tok) = config.bearer_token.as_deref().filter(|t| !t.is_empty()) {
            req = req.bearer_auth(tok);
        }
        match req.send() {
            Ok(resp) => {
                resp_opt = Some((url, resp));
                break;
            }
            Err(err) => {
                if config.mode == DirectTransportMode::SshTunnel {
                    tunnels.invalidate(device_id);
                }
                last_err = Some((url, err));
                if attempt + 1 < max_attempts {
                    continue;
                }
            }
        }
    }
    let (url, resp) = match resp_opt {
        Some(pair) => pair,
        None => {
            let (url, err) = last_err.expect("at least one attempt ran");
            return Err(err).with_context(|| format!("failed to send command to {url}"));
        }
    };
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().unwrap_or_default();
        bail!("remote device returned HTTP {status}: {body}");
    }
    resp.json::<T>()
        .with_context(|| format!("invalid JSON response from {url}"))
}

pub fn test_direct_connection(
    store: &SkillStore,
    tunnels: &SshTunnelManager,
    device_id: &str,
    input: DirectConnectionConfigInput,
) -> Result<DirectConnectionTestResult> {
    devices::validate_device_id(device_id)?;
    let existing = get_direct_config(store, device_id).ok();
    let config = merge_config_input(existing.as_ref(), input)?;
    if config.mode == DirectTransportMode::Disabled {
        bail!("choose SSH tunnel or HTTP/HTTPS mode to test the connection");
    }
    let start = Instant::now();
    let health: DirectHealthResponse = send_json_get(tunnels, device_id, &config, "/v1/health")?;
    let latency_ms = start.elapsed().as_millis() as u64;
    Ok(DirectConnectionTestResult {
        ok: true,
        latency_ms,
        device_id_matches: health.device_id == device_id,
        device_id: health.device_id,
        device_name: health.device_name,
        platform: health.platform,
        executor_version: health.executor_version,
    })
}

pub fn fetch_direct_snapshot(
    store: &SkillStore,
    tunnels: &SshTunnelManager,
    device_id: &str,
) -> Result<DirectStateSnapshot> {
    let config = get_direct_config(store, device_id)?;
    send_json_get(tunnels, device_id, &config, "/v1/state")
}

pub fn import_direct_snapshot(store: &SkillStore, snapshot: &DirectStateSnapshot) -> Result<()> {
    devices::validate_device_id(&snapshot.device_id)?;
    devices::validate_state_report(&snapshot.state)?;
    devices::validate_library_report(&snapshot.library, &snapshot.device_id)?;
    if snapshot.state.device_id != snapshot.device_id {
        bail!("direct snapshot state device_id mismatch");
    }
    let mut seen_agents = HashSet::new();
    for agent in &snapshot.authorized_agents {
        devices::validate_agent_key(&agent.key)?;
        if !seen_agents.insert(&agent.key) {
            bail!("duplicate authorized agent key {:?}", agent.key);
        }
    }

    let device_name = if snapshot.device_name.trim().is_empty() {
        snapshot.device_id.clone()
    } else {
        snapshot.device_name.clone()
    };
    let platform = (!snapshot.platform.trim().is_empty()).then(|| snapshot.platform.clone());

    store.upsert_device(&DeviceRow {
        id: snapshot.device_id.clone(),
        name: device_name,
        platform,
        created_at: snapshot.reported_at.max(1),
        last_seen_at: Some(snapshot.reported_at),
        last_state_commit: Some("direct".to_string()),
    })?;
    store.update_device_last_seen(&snapshot.device_id, snapshot.reported_at, "direct")?;
    store.set_setting(&direct_trusted_key(&snapshot.device_id)?, "1")?;

    let mut skill_rows = Vec::new();
    for agent in &snapshot.state.agents {
        for skill in &agent.skills {
            skill_rows.push(DeviceSkillRecordRow {
                device_id: snapshot.device_id.clone(),
                agent_key: agent.key.clone(),
                skill_name: skill.name.clone(),
                content_hash: skill.content_hash.clone(),
                deployed_at: skill.deployed_at,
                reported_commit: Some("direct".to_string()),
            });
        }
    }
    store.replace_device_skill_records(&snapshot.device_id, &skill_rows)?;

    let lib = snapshot.library.clone();
    store.update_device_library_projection(&snapshot.device_id, |current| {
        let prev_ts = current
            .as_deref()
            .and_then(|s| serde_json::from_str::<DeviceLibraryView>(s).ok())
            .and_then(|v| v.reported_at);
        if prev_ts.is_some_and(|old| lib.reported_at < old) {
            if let Some(existing) = current {
                return Ok(existing);
            }
        }
        let view = DeviceLibraryView {
            state: "complete".to_string(),
            reported_at: Some(lib.reported_at),
            skills: lib.skills,
        };
        Ok(serde_json::to_string(&view)?)
    })?;

    store.set_setting(
        &known_agents_key(&snapshot.device_id)?,
        &serde_json::to_string(&snapshot.authorized_agents)?,
    )?;
    store.set_setting(
        &skill_descriptions_key(&snapshot.device_id)?,
        &serde_json::to_string(&snapshot.skill_descriptions)?,
    )?;
    store.set_setting(
        &presets_key(&snapshot.device_id)?,
        &serde_json::to_string(&snapshot.presets)?,
    )?;
    store.set_setting(
        &hermes_bundled_key(&snapshot.device_id)?,
        &serde_json::to_string(&snapshot.hermes_bundled)?,
    )?;
    store.set_setting(
        &available_tools_key(&snapshot.device_id)?,
        &serde_json::to_string(&snapshot.available_tools)?,
    )?;
    store.set_setting(
        &companion_suites_key(&snapshot.device_id)?,
        &serde_json::to_string(&snapshot.companion_suites)?,
    )?;
    store.set_setting(
        &unregistered_central_key(&snapshot.device_id)?,
        &serde_json::to_string(&snapshot.unregistered_central_skills)?,
    )?;
    store.set_setting(
        &skill_tags_key(&snapshot.device_id)?,
        &serde_json::to_string(&snapshot.skill_tags)?,
    )?;
    store.set_setting(
        &skill_notes_key(&snapshot.device_id)?,
        &serde_json::to_string(&snapshot.skill_notes)?,
    )?;
    Ok(())
}

pub fn refresh_device_direct(
    store: &SkillStore,
    tunnels: &SshTunnelManager,
    device_id: &str,
) -> Result<DirectStateSnapshot> {
    let snapshot = fetch_direct_snapshot(store, tunnels, device_id)?;
    if snapshot.device_id != device_id {
        bail!(
            "remote device reported id {:?}, expected {:?}",
            snapshot.device_id,
            device_id
        );
    }
    import_direct_snapshot(store, &snapshot)?;
    Ok(snapshot)
}

fn verify_direct_receipt(
    store: &SkillStore,
    device_id: &str,
    expected_command_id: &str,
    response: &DirectCommandResponse,
) -> Result<()> {
    let parsed_payload: SignedReceiptPayload =
        serde_json::from_str(&response.receipt.payload_json)
            .context("direct receipt payload_json is invalid")?;
    if parsed_payload != response.receipt_payload {
        bail!("direct receipt payload mismatch");
    }
    if parsed_payload.instruction_id != expected_command_id {
        bail!("direct receipt does not match sent command id");
    }
    let key_id = &response.receipt.envelope.key_id;
    let paired = store.with_conn(|conn| {
        device_pairing::trusted_public_key(conn, device_id, key_id, MessageKind::Receipt)
    })?;
    if let Some((public_key, active)) = paired {
        if !active {
            bail!("receipt signing key for {device_id} is revoked");
        }
        let signature = hex::decode(&response.receipt.signature)
            .context("direct receipt signature is invalid hex")?;
        let now = chrono::Utc::now().timestamp();
        if response.receipt.envelope.issued_at > now + 30
            || response.receipt.envelope.expires_at <= now - 30
        {
            bail!("direct receipt envelope timestamp is outside acceptable window");
        }
        device_envelope::verify_envelope(
            &response.receipt.envelope,
            &signature,
            response.receipt.payload_json.as_bytes(),
            &public_key,
            device_id,
            key_id,
            MessageKind::Receipt,
            response.receipt.envelope.issued_at,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn execute_direct_command(
    store: &SkillStore,
    tunnels: &SshTunnelManager,
    device_id: &str,
    action: &str,
    skill_url: Option<&str>,
    skill_branch: Option<&str>,
    skill_subpath: Option<&str>,
    skill_name: Option<&str>,
    agent_key: &str,
    ttl_secs: Option<i64>,
) -> Result<DeviceInstructionRow> {
    let config = get_direct_config(store, device_id)?;
    if config.mode == DirectTransportMode::Disabled {
        bail!("direct connection is disabled for {device_id}");
    }
    let identity = device_identity::ensure_identity(store)?;
    let trim = |value: Option<&str>| {
        value
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let normalized_action = match action.trim() {
        "remove" => devices::ACTION_UNDEPLOY,
        other => other,
    };
    let skill_commit = match normalized_action {
        devices::ACTION_DEPLOY => {
            let url = skill_url
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .context("deploy requires a skill repository URL")?;
            Some(devices::resolve_remote_head(url, trim(skill_branch).as_deref())?)
        }
        _ => None,
    };
    let payload = SignedCommandPayload {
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
    let issued_at = (now - DIRECT_CLOCK_SKEW_SECS).max(1);
    let max_ttl = device_envelope::max_lifetime(MessageKind::Command);
    let ttl = ttl_secs
        .unwrap_or(signed_channel::DEFAULT_COMMAND_TTL_SECS)
        .saturating_add(DIRECT_CLOCK_SKEW_SECS)
        .min(max_ttl);
    let message =
        signed_channel::create_signed_command(&identity, device_id, &payload, issued_at, ttl)?;

    let response: DirectCommandResponse =
        send_json_post(tunnels, device_id, &config, "/v1/commands", &message)?;
    verify_direct_receipt(store, device_id, &message.envelope.message_id, &response)?;

    let state = match response.receipt_payload.status.as_str() {
        RECEIPT_STATUS_SUCCESS => devices::TASK_STATE_SUCCESS,
        RECEIPT_STATUS_UNKNOWN => devices::TASK_STATE_UNKNOWN,
        _ => devices::TASK_STATE_FAILED,
    };
    let detail = response
        .receipt_payload
        .reason
        .as_ref()
        .map(|r| r.chars().take(500).collect::<String>());
    let row = DeviceInstructionRow {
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
        instruction_commit: Some("direct".to_string()),
        receipt_commit: Some("direct".to_string()),
        state: state.to_string(),
        receipt_status: Some(response.receipt_payload.status.clone()),
        receipt_reason: None,
        receipt_detail: detail.clone(),
        receipt_at: Some(response.receipt_payload.finished_at),
        executor_version: Some(response.receipt_payload.executor_version.clone()),
    };

    store.with_conn_mut(|conn| {
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO device_instructions (
                id, device_id, action, skill_url, skill_branch, skill_subpath, skill_name,
                agent_key, created_at, expires_at, created_by, instruction_commit,
                receipt_commit, state, receipt_status, receipt_reason, receipt_detail,
                receipt_at, executor_version
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
             ON CONFLICT(id) DO UPDATE SET
                receipt_commit = excluded.receipt_commit,
                state = excluded.state,
                receipt_status = excluded.receipt_status,
                receipt_reason = excluded.receipt_reason,
                receipt_detail = excluded.receipt_detail,
                receipt_at = excluded.receipt_at,
                executor_version = excluded.executor_version",
            rusqlite::params![
                row.id,
                row.device_id,
                row.action,
                row.skill_url,
                row.skill_branch,
                row.skill_subpath,
                row.skill_name,
                row.agent_key,
                row.created_at,
                row.expires_at,
                row.created_by,
                row.instruction_commit,
                row.receipt_commit,
                row.state,
                row.receipt_status,
                row.receipt_reason,
                row.receipt_detail,
                row.receipt_at,
                row.executor_version,
            ],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, '1')",
            rusqlite::params![direct_request_key(&row.id)],
        )?;
        tx.commit()?;
        Ok(())
    })?;

    if response.state_snapshot.device_id == device_id {
        import_direct_snapshot(store, &response.state_snapshot)?;
    }

    store.log_audit(
        AuditDraft::new("device.instruction.direct_execute")
            .ok()
            .tool(payload.agent_key.as_str())
            .detail(format!(
                "direct command {} ({}/{}) on device {} -> {}",
                row.id, payload.action, payload.agent_key, device_id, row.state
            )),
    );

    if response.receipt_payload.status != RECEIPT_STATUS_SUCCESS {
        bail!(
            "{}",
            response
                .receipt_payload
                .reason
                .unwrap_or_else(|| "remote command failed".to_string())
        );
    }

    Ok(row)
}

fn sign_control_message<P: Serialize>(
    identity: &device_identity::DeviceIdentity,
    payload: &P,
) -> Result<SignedChannelMessage> {
    let payload_json = serde_json::to_string(payload)?;
    let now = chrono::Utc::now().timestamp();
    let issued_at = (now - DIRECT_CLOCK_SKEW_SECS).max(1);
    let signed = identity.sign_message(
        MessageKind::Command,
        payload_json.clone().into_bytes(),
        issued_at,
        300 + DIRECT_CLOCK_SKEW_SECS,
    )?;
    Ok(SignedChannelMessage {
        envelope: signed.envelope,
        signature: hex::encode(signed.signature),
        payload_json,
    })
}

pub fn execute_remote_preset_op(
    store: &SkillStore,
    tunnels: &SshTunnelManager,
    device_id: &str,
    op: RemotePresetOp,
) -> Result<DirectPresetResponse> {
    devices::validate_device_id(device_id)?;
    let config = get_direct_config(store, device_id)?;
    if config.mode == DirectTransportMode::Disabled {
        bail!("direct connection is disabled for {device_id}");
    }
    let identity = device_identity::ensure_identity(store)?;
    let payload = SignedPresetCommandPayload {
        schema: DIRECT_PROTOCOL_VERSION,
        target_device: device_id.trim().to_string(),
        issued_by: identity.device_id.clone(),
        op,
    };
    let message = sign_control_message(&identity, &payload)?;

    let response: DirectPresetResponse =
        send_json_post(tunnels, device_id, &config, "/v1/presets", &message)?;
    if response.state_snapshot.device_id != device_id {
        bail!(
            "remote device reported id {:?}, expected {:?}",
            response.state_snapshot.device_id,
            device_id
        );
    }
    import_direct_snapshot(store, &response.state_snapshot)?;
    Ok(response)
}

pub fn send_direct_hermes_bundled_toggle(
    store: &SkillStore,
    tunnels: &SshTunnelManager,
    device_id: &str,
    agent_key: &str,
    skill_name: &str,
    enabled: bool,
) -> Result<DirectHermesBundledResponse> {
    devices::validate_device_id(device_id)?;
    devices::validate_agent_key(agent_key)?;
    validate_hermes_bundled_skill_name(skill_name)?;
    let config = get_direct_config(store, device_id)?;
    if config.mode == DirectTransportMode::Disabled {
        bail!("direct connection is disabled for {device_id}");
    }
    let identity = device_identity::ensure_identity(store)?;
    let payload = SignedHermesBundledCommandPayload {
        schema: DIRECT_PROTOCOL_VERSION,
        target_device: device_id.trim().to_string(),
        issued_by: identity.device_id.clone(),
        agent_key: agent_key.trim().to_string(),
        skill_name: skill_name.trim().to_string(),
        enabled,
    };
    let message = sign_control_message(&identity, &payload)?;

    let response: DirectHermesBundledResponse =
        send_json_post(tunnels, device_id, &config, "/v1/hermes-bundled", &message)?;
    if response.state_snapshot.device_id != device_id {
        bail!(
            "remote device reported id {:?}, expected {:?}",
            response.state_snapshot.device_id,
            device_id
        );
    }
    import_direct_snapshot(store, &response.state_snapshot)?;
    Ok(response)
}

pub fn send_direct_agent_auth_toggle(
    store: &SkillStore,
    tunnels: &SshTunnelManager,
    device_id: &str,
    agent_key: &str,
    enabled: bool,
) -> Result<DirectAgentAuthResponse> {
    devices::validate_device_id(device_id)?;
    devices::validate_agent_key(agent_key)?;
    let config = get_direct_config(store, device_id)?;
    if config.mode == DirectTransportMode::Disabled {
        bail!("direct connection is disabled for {device_id}");
    }
    let identity = device_identity::ensure_identity(store)?;
    let payload = SignedAgentAuthCommandPayload {
        schema: DIRECT_PROTOCOL_VERSION,
        target_device: device_id.trim().to_string(),
        issued_by: identity.device_id.clone(),
        agent_key: agent_key.trim().to_string(),
        enabled,
    };
    let message = sign_control_message(&identity, &payload)?;

    let response: DirectAgentAuthResponse =
        send_json_post(tunnels, device_id, &config, "/v1/agents", &message)?;
    if response.state_snapshot.device_id != device_id {
        bail!(
            "remote device reported id {:?}, expected {:?}",
            response.state_snapshot.device_id,
            device_id
        );
    }
    import_direct_snapshot(store, &response.state_snapshot)?;
    Ok(response)
}

pub fn send_direct_companion_suite_op(
    store: &SkillStore,
    tunnels: &SshTunnelManager,
    device_id: &str,
    op: CompanionSuiteOp,
) -> Result<DirectCompanionSuiteResponse> {
    devices::validate_device_id(device_id)?;
    match &op {
        CompanionSuiteOp::Check { suite_id } => {
            if let Some(id) = suite_id.as_deref() {
                companion_suites::validate_suite_id(id)?;
            }
        }
        CompanionSuiteOp::Upgrade { suite_id } => {
            companion_suites::validate_suite_id(suite_id)?;
        }
    }
    let config = get_direct_config(store, device_id)?;
    if config.mode == DirectTransportMode::Disabled {
        bail!("direct connection is disabled for {device_id}");
    }
    let identity = device_identity::ensure_identity(store)?;
    let payload = SignedCompanionSuiteCommandPayload {
        schema: DIRECT_PROTOCOL_VERSION,
        target_device: device_id.trim().to_string(),
        issued_by: identity.device_id.clone(),
        op,
    };
    let message = sign_control_message(&identity, &payload)?;

    let response: DirectCompanionSuiteResponse = send_json_post_with_timeout(
        tunnels,
        device_id,
        &config,
        "/v1/companion-suites",
        &message,
        HTTP_COMPANION_TIMEOUT_SECS,
    )?;
    if response.state_snapshot.device_id != device_id {
        bail!(
            "remote device reported id {:?}, expected {:?}",
            response.state_snapshot.device_id,
            device_id
        );
    }
    import_direct_snapshot(store, &response.state_snapshot)?;
    Ok(response)
}

pub fn send_direct_install_op(
    store: &SkillStore,
    tunnels: &SshTunnelManager,
    device_id: &str,
    op: RemoteInstallOp,
) -> Result<DirectInstallResponse> {
    devices::validate_device_id(device_id)?;
    let config = get_direct_config(store, device_id)?;
    if config.mode == DirectTransportMode::Disabled {
        bail!("direct connection is disabled for {device_id}");
    }
    let identity = device_identity::ensure_identity(store)?;
    let payload = SignedInstallCommandPayload {
        schema: DIRECT_PROTOCOL_VERSION,
        target_device: device_id.trim().to_string(),
        issued_by: identity.device_id.clone(),
        op,
    };
    let message = sign_control_message(&identity, &payload)?;

    let response: DirectInstallResponse = send_json_post_with_timeout(
        tunnels,
        device_id,
        &config,
        "/v1/install",
        &message,
        HTTP_COMPANION_TIMEOUT_SECS,
    )?;
    if response.state_snapshot.device_id != device_id {
        bail!(
            "remote device reported id {:?}, expected {:?}",
            response.state_snapshot.device_id,
            device_id
        );
    }
    import_direct_snapshot(store, &response.state_snapshot)?;
    Ok(response)
}

pub fn send_direct_adopt_op(
    store: &SkillStore,
    tunnels: &SshTunnelManager,
    device_id: &str,
    op: RemoteAdoptOp,
) -> Result<DirectAdoptResponse> {
    devices::validate_device_id(device_id)?;
    if let RemoteAdoptOp::AdoptAgentSkill {
        ref agent_key,
        ref skill_name,
        ..
    } = op
    {
        devices::validate_agent_key(agent_key)?;
        validate_safe_skill_dir_name(skill_name)?;
    } else if let RemoteAdoptOp::AdoptCentralSkill { ref skill_name } = op {
        validate_safe_skill_dir_name(skill_name)?;
    }
    let config = get_direct_config(store, device_id)?;
    if config.mode == DirectTransportMode::Disabled {
        bail!("direct connection is disabled for {device_id}");
    }
    let identity = device_identity::ensure_identity(store)?;
    let payload = SignedAdoptCommandPayload {
        schema: DIRECT_PROTOCOL_VERSION,
        target_device: device_id.trim().to_string(),
        issued_by: identity.device_id.clone(),
        op,
    };
    let message = sign_control_message(&identity, &payload)?;

    let response: DirectAdoptResponse = send_json_post_with_timeout(
        tunnels,
        device_id,
        &config,
        "/v1/adopt",
        &message,
        HTTP_COMMAND_TIMEOUT_SECS,
    )?;
    if response.state_snapshot.device_id != device_id {
        bail!(
            "remote device reported id {:?}, expected {:?}",
            response.state_snapshot.device_id,
            device_id
        );
    }
    import_direct_snapshot(store, &response.state_snapshot)?;
    Ok(response)
}

pub fn send_direct_skill_meta_op(
    store: &SkillStore,
    tunnels: &SshTunnelManager,
    device_id: &str,
    op: RemoteSkillMetaOp,
) -> Result<DirectSkillMetaResponse> {
    devices::validate_device_id(device_id)?;
    let config = get_direct_config(store, device_id)?;
    if config.mode == DirectTransportMode::Disabled {
        bail!("direct connection is disabled for {device_id}");
    }
    let identity = device_identity::ensure_identity(store)?;
    let payload = SignedSkillMetaCommandPayload {
        schema: DIRECT_PROTOCOL_VERSION,
        target_device: device_id.trim().to_string(),
        issued_by: identity.device_id.clone(),
        op,
    };
    let message = sign_control_message(&identity, &payload)?;

    let response: DirectSkillMetaResponse = send_json_post(
        tunnels,
        device_id,
        &config,
        "/v1/skill-meta",
        &message,
    )?;
    if let Some(ref snap) = response.state_snapshot {
        if snap.device_id != device_id {
            bail!(
                "remote device reported id {:?}, expected {:?}",
                snap.device_id,
                device_id
            );
        }
        import_direct_snapshot(store, snap)?;
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct OverrideGuard;
    impl OverrideGuard {
        fn set(base: &Path) -> Self {
            central_repo::set_test_base_dir_override(Some(base.to_path_buf()));
            OverrideGuard
        }
    }
    impl Drop for OverrideGuard {
        fn drop(&mut self) {
            central_repo::set_test_base_dir_override(None);
        }
    }

    #[test]
    fn config_validation_rejects_ssh_injection_invalid_urls_and_requires_token_for_non_loopback() {
        let bad_ssh = DirectConnectionConfig {
            mode: DirectTransportMode::SshTunnel,
            ssh_host: Some("-oProxyCommand=id".to_string()),
            ..Default::default()
        };
        assert!(validate_direct_config(&bad_ssh).is_err());

        let bad_url = DirectConnectionConfig {
            mode: DirectTransportMode::Http,
            base_url: Some("ftp://192.168.1.10:17420".to_string()),
            ..Default::default()
        };
        assert!(validate_direct_config(&bad_url).is_err());

        let good_url = DirectConnectionConfig {
            mode: DirectTransportMode::Http,
            base_url: Some("https://192.168.1.10:17420/".to_string()),
            bearer_token: Some("secret-token".to_string()),
            ..Default::default()
        };
        assert!(validate_direct_config(&good_url).is_ok());

        // Loopback bind works without token; non-loopback requires token.
        assert!(validate_daemon_bind("127.0.0.1:17420", None).is_ok());
        assert!(validate_daemon_bind("localhost:17420", None).is_ok());
        assert!(validate_daemon_bind("0.0.0.0:17420", None).is_err());
        assert!(validate_daemon_bind("0.0.0.0:17420", Some("  ")).is_err());
        assert!(validate_daemon_bind("0.0.0.0:17420", Some("top-secret")).is_ok());
    }

    #[test]
    fn merge_config_preserves_existing_token_unless_cleared_or_replaced() {
        let existing = DirectConnectionConfig {
            mode: DirectTransportMode::Http,
            base_url: Some("http://127.0.0.1:17420".to_string()),
            bearer_token: Some("keep-me".to_string()),
            ..Default::default()
        };

        let kept = merge_config_input(
            Some(&existing),
            DirectConnectionConfigInput {
                mode: DirectTransportMode::Http,
                ssh_host: None,
                ssh_port: None,
                remote_port: 17420,
                base_url: Some("http://127.0.0.1:17420/".to_string()),
                bearer_token: None,
                clear_token: false,
                insecure_skip_tls_verify: true,
            },
        )
        .unwrap();
        assert_eq!(kept.bearer_token.as_deref(), Some("keep-me"));
        assert_eq!(kept.base_url.as_deref(), Some("http://127.0.0.1:17420"));
        assert!(DirectConnectionView::from(&kept).has_token);

        let cleared = merge_config_input(
            Some(&existing),
            DirectConnectionConfigInput {
                mode: DirectTransportMode::Http,
                ssh_host: None,
                ssh_port: None,
                remote_port: 17420,
                base_url: Some("http://127.0.0.1:17420".to_string()),
                bearer_token: None,
                clear_token: true,
                insecure_skip_tls_verify: false,
            },
        )
        .unwrap();
        assert!(cleared.bearer_token.is_none());
        assert!(!DirectConnectionView::from(&cleared).has_token);
    }

    #[test]
    fn end_to_end_loopback_daemon_health_state_and_signed_commands() {
        let _guard = central_repo::test_base_dir_lock();
        let remote_dir = tempfile::tempdir().unwrap();
        let remote_base = remote_dir.path().join("sm-base");
        let remote_skills_dir = remote_base.join("skills");
        let demo_skill_dir = remote_skills_dir.join("demo-skill");
        std::fs::create_dir_all(&demo_skill_dir).unwrap();
        std::fs::write(
            demo_skill_dir.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: Demo description\n---\n# Demo\n",
        )
        .unwrap();
        let _override = OverrideGuard::set(&remote_base);

        let remote_store = Arc::new(SkillStore::new(&remote_dir.path().join("remote.db")).unwrap());
        remote_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_ID, "dev-remote-e470c")
            .unwrap();
        remote_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_NAME, "E470C")
            .unwrap();
        let remote_identity = device_identity::ensure_identity(&remote_store).unwrap();
        remote_store
            .insert_skill(&SkillRecord {
                id: "skill-demo".to_string(),
                name: "demo-skill".to_string(),
                description: Some("Demo description".to_string()),
                source_type: "local".to_string(),
                source_ref: None,
                source_ref_resolved: None,
                source_subpath: None,
                source_branch: None,
                source_revision: None,
                remote_revision: None,
                central_path: demo_skill_dir.to_string_lossy().to_string(),
                content_hash: None,
                enabled: true,
                created_at: 100,
                updated_at: 100,
                status: "ok".to_string(),
                update_status: "local_only".to_string(),
                last_checked_at: None,
                last_check_error: None,
            })
            .unwrap();

        let codex_root = remote_dir.path().join("agent-codex");
        let empty_hermes_root = remote_dir.path().join("agent-hermes-empty");
        std::fs::create_dir_all(&codex_root).unwrap();
        std::fs::create_dir_all(&empty_hermes_root).unwrap();
        device_signed_executor::authorize_agent(&remote_store, "codex", &codex_root).unwrap();
        device_signed_executor::authorize_agent(&remote_store, "hermes", &empty_hermes_root)
            .unwrap();

        let manager_dir = tempfile::tempdir().unwrap();
        let manager_store = SkillStore::new(&manager_dir.path().join("manager.db")).unwrap();
        manager_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_ID, "dev-manager-win")
            .unwrap();
        let manager_identity = device_identity::ensure_identity(&manager_store).unwrap();

        // Pair both directions: remote trusts manager commands; manager trusts remote receipts.
        let manager_manifest = manager_identity
            .pairing_manifest(&[MessageKind::Command])
            .unwrap();
        device_identity::approve_pairing_manifest(
            &remote_store,
            &serde_json::to_string(&manager_manifest).unwrap(),
        )
        .unwrap();

        let remote_manifest = remote_identity
            .pairing_manifest(&[MessageKind::Receipt])
            .unwrap();
        device_identity::approve_pairing_manifest(
            &manager_store,
            &serde_json::to_string(&remote_manifest).unwrap(),
        )
        .unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let stop_thread = stop.clone();
        let store_thread = remote_store.clone();
        let token = "test-bearer-secret";
        let server_thread = std::thread::spawn(move || {
            serve_daemon_with_stop(
                &store_thread,
                "127.0.0.1:0",
                &[],
                Some(token),
                Some(&stop_thread),
                Some(tx),
            )
            .unwrap();
        });
        struct StopGuard(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);
        impl Drop for StopGuard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
                if let Some(h) = self.1.take() {
                    let _ = h.join();
                }
            }
        }
        let _stop_guard = StopGuard(stop, Some(server_thread));

        let addr = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let base_url = format!("http://127.0.0.1:{}", addr.port());

        // Verify bearer auth rejection (401) and acceptance (200).
        let raw_client = Client::builder().build().unwrap();
        let unauth_resp = raw_client
            .get(format!("{base_url}/v1/health"))
            .send()
            .unwrap();
        assert_eq!(unauth_resp.status().as_u16(), 401);
        let wrong_resp = raw_client
            .get(format!("{base_url}/v1/health"))
            .bearer_auth("wrong-token")
            .send()
            .unwrap();
        assert_eq!(wrong_resp.status().as_u16(), 401);

        // Register remote device on manager and configure direct HTTP transport.
        manager_store
            .upsert_device(&DeviceRow {
                id: "dev-remote-e470c".to_string(),
                name: "E470C".to_string(),
                platform: Some("linux".to_string()),
                created_at: 1,
                last_seen_at: None,
                last_state_commit: None,
            })
            .unwrap();
        let tunnels = SshTunnelManager::new();
        save_direct_config(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            DirectConnectionConfigInput {
                mode: DirectTransportMode::Http,
                ssh_host: None,
                ssh_port: None,
                remote_port: addr.port(),
                base_url: Some(base_url.clone()),
                bearer_token: Some(token.to_string()),
                clear_token: false,
                insecure_skip_tls_verify: false,
            },
        )
        .unwrap();

        let health_test = test_direct_connection(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            DirectConnectionConfigInput {
                mode: DirectTransportMode::Http,
                ssh_host: None,
                ssh_port: None,
                remote_port: addr.port(),
                base_url: Some(base_url),
                bearer_token: None, // preserves saved token
                clear_token: false,
                insecure_skip_tls_verify: false,
            },
        )
        .unwrap();
        assert!(health_test.ok);
        assert!(health_test.device_id_matches);
        assert_eq!(health_test.device_name, "E470C");

        // Initial GET /v1/state: includes both codex and 0-skill hermes + central library.
        let snapshot = refresh_device_direct(&manager_store, &tunnels, "dev-remote-e470c").unwrap();
        assert_eq!(snapshot.authorized_agents.len(), 2);
        assert!(snapshot.authorized_agents.iter().any(|a| a.key == "hermes"));
        assert_eq!(snapshot.library.skills.len(), 1);
        assert_eq!(snapshot.library.skills[0].name, "demo-skill");
        assert!(manager_store.has_trusted_device_state("dev-remote-e470c").unwrap());
        assert_eq!(get_known_agents(&manager_store, "dev-remote-e470c").unwrap().len(), 2);

        // Execute link-local -> codex via POST /v1/commands.
        let link_row = execute_direct_command(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            "link-local",
            None,
            None,
            None,
            Some("demo-skill"),
            "codex",
            None,
        )
        .unwrap();
        assert_eq!(link_row.state, devices::TASK_STATE_SUCCESS);
        assert!(codex_root.join("demo-skill").join("SKILL.md").exists());
        let records = manager_store
            .get_device_skill_records(Some("dev-remote-e470c"))
            .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].agent_key, "codex");
        assert_eq!(records[0].skill_name, "demo-skill");

        // Execute remove -> undeploy from codex via POST /v1/commands.
        let remove_row = execute_direct_command(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            "remove",
            None,
            None,
            None,
            Some("demo-skill"),
            "codex",
            None,
        )
        .unwrap();
        assert_eq!(remove_row.state, devices::TASK_STATE_SUCCESS);
        assert!(!codex_root.join("demo-skill").exists());
        assert!(manager_store
            .get_device_skill_records(Some("dev-remote-e470c"))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn direct_daemon_discovers_new_hermes_profiles_live_and_executes_signed_link_local() {
        let _guard = central_repo::test_base_dir_lock();
        let remote_dir = tempfile::tempdir().unwrap();
        let remote_base = remote_dir.path().join("sm-base");
        let remote_skills_dir = remote_base.join("skills");
        let demo_skill_dir = remote_skills_dir.join("demo-skill");
        std::fs::create_dir_all(&demo_skill_dir).unwrap();
        std::fs::write(
            demo_skill_dir.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: Demo description\n---\n# Demo\n",
        )
        .unwrap();
        let _override = OverrideGuard::set(&remote_base);

        let hermes_home = remote_dir.path().join("hermes-home");
        std::fs::create_dir_all(hermes_home.join("skills")).unwrap();
        std::fs::create_dir_all(hermes_home.join("shared-skills")).unwrap();
        std::fs::create_dir_all(hermes_home.join("profiles").join(".deleted").join("skills"))
            .unwrap();

        let remote_store = Arc::new(SkillStore::new(&remote_dir.path().join("remote.db")).unwrap());
        remote_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_ID, "dev-remote-e470c")
            .unwrap();
        remote_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_NAME, "E470C")
            .unwrap();
        let remote_identity = device_identity::ensure_identity(&remote_store).unwrap();
        remote_store
            .insert_skill(&SkillRecord {
                id: "skill-demo".to_string(),
                name: "demo-skill".to_string(),
                description: Some("Demo description".to_string()),
                source_type: "local".to_string(),
                source_ref: None,
                source_ref_resolved: None,
                source_subpath: None,
                source_branch: None,
                source_revision: None,
                remote_revision: None,
                central_path: demo_skill_dir.to_string_lossy().to_string(),
                content_hash: None,
                enabled: true,
                created_at: 100,
                updated_at: 100,
                status: "ok".to_string(),
                update_status: "local_only".to_string(),
                last_checked_at: None,
                last_check_error: None,
            })
            .unwrap();

        let manager_dir = tempfile::tempdir().unwrap();
        let manager_store = SkillStore::new(&manager_dir.path().join("manager.db")).unwrap();
        manager_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_ID, "dev-manager-win")
            .unwrap();
        let manager_identity = device_identity::ensure_identity(&manager_store).unwrap();

        let manager_manifest = manager_identity
            .pairing_manifest(&[MessageKind::Command])
            .unwrap();
        device_identity::approve_pairing_manifest(
            &remote_store,
            &serde_json::to_string(&manager_manifest).unwrap(),
        )
        .unwrap();

        let remote_manifest = remote_identity
            .pairing_manifest(&[MessageKind::Receipt])
            .unwrap();
        device_identity::approve_pairing_manifest(
            &manager_store,
            &serde_json::to_string(&remote_manifest).unwrap(),
        )
        .unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let stop_thread = stop.clone();
        let store_thread = remote_store.clone();
        let token = "test-hermes-live-token";
        let options = DaemonOptions {
            allowed_roots: Vec::new(),
            token: Some(token.to_string()),
            hermes_discovery_home: Some(hermes_home.clone()),
        };
        let server_thread = std::thread::spawn(move || {
            serve_daemon_with_stop_and_options(
                &store_thread,
                "127.0.0.1:0",
                &options,
                Some(&stop_thread),
                Some(tx),
            )
            .unwrap();
        });
        struct StopGuard(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);
        impl Drop for StopGuard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
                if let Some(h) = self.1.take() {
                    let _ = h.join();
                }
            }
        }
        let _stop_guard = StopGuard(stop, Some(server_thread));

        let addr = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let base_url = format!("http://127.0.0.1:{}", addr.port());

        manager_store
            .upsert_device(&DeviceRow {
                id: "dev-remote-e470c".to_string(),
                name: "E470C".to_string(),
                platform: Some("linux".to_string()),
                created_at: 1,
                last_seen_at: None,
                last_state_commit: None,
            })
            .unwrap();
        let tunnels = SshTunnelManager::new();
        save_direct_config(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            DirectConnectionConfigInput {
                mode: DirectTransportMode::Http,
                ssh_host: None,
                ssh_port: None,
                remote_port: addr.port(),
                base_url: Some(base_url),
                bearer_token: Some(token.to_string()),
                clear_token: false,
                insecure_skip_tls_verify: false,
            },
        )
        .unwrap();

        let snap1 = refresh_device_direct(&manager_store, &tunnels, "dev-remote-e470c").unwrap();
        assert!(snap1.authorized_agents.iter().any(|a| a.key == "hermes"));
        assert!(snap1
            .authorized_agents
            .iter()
            .any(|a| a.key == "hermes-shared"));
        assert!(!snap1
            .authorized_agents
            .iter()
            .any(|a| a.key.contains("deleted")));
        assert!(snap1
            .state
            .agents
            .iter()
            .any(|a| a.key == "hermes" && a.skills.is_empty()));
        assert!(snap1
            .state
            .agents
            .iter()
            .any(|a| a.key == "hermes-shared" && a.skills.is_empty()));

        // Create a brand new profile on disk while the daemon is still running.
        let fresh_skills = hermes_home.join("profiles").join("fresh-bot").join("skills");
        std::fs::create_dir_all(&fresh_skills).unwrap();

        let snap2 = refresh_device_direct(&manager_store, &tunnels, "dev-remote-e470c").unwrap();
        let fresh_agent = snap2
            .authorized_agents
            .iter()
            .find(|a| a.key == "hermes-fresh-bot")
            .expect("fresh-bot profile should be discovered live");
        assert_eq!(fresh_agent.name.as_deref(), Some("Hermes fresh-bot"));
        assert!(snap2
            .state
            .agents
            .iter()
            .any(|a| a.key == "hermes-fresh-bot" && a.skills.is_empty()));

        // Signed link-local works against the newly discovered profile with no daemon restart.
        let link_row = execute_direct_command(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            "link-local",
            None,
            None,
            None,
            Some("demo-skill"),
            "hermes-fresh-bot",
            None,
        )
        .unwrap();
        assert_eq!(link_row.state, devices::TASK_STATE_SUCCESS);
        assert!(fresh_skills.join("demo-skill").join("SKILL.md").exists());
        let records = manager_store
            .get_device_skill_records(Some("dev-remote-e470c"))
            .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].agent_key, "hermes-fresh-bot");
        assert_eq!(records[0].skill_name, "demo-skill");

        // Signed remove (undeploy) also works against the dynamically discovered profile.
        let remove_row = execute_direct_command(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            "remove",
            None,
            None,
            None,
            Some("demo-skill"),
            "hermes-fresh-bot",
            None,
        )
        .unwrap();
        assert_eq!(remove_row.state, devices::TASK_STATE_SUCCESS);
        assert!(!fresh_skills.join("demo-skill").exists());

        // Targeting an unauthorized key must be rejected.
        let err = execute_direct_command(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            "link-local",
            None,
            None,
            None,
            Some("demo-skill"),
            "hermes-nonexistent",
            None,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("not authorized on this device"),
            "unexpected error: {err:#}"
        );
        let instructions = manager_store
            .get_device_instructions(Some("dev-remote-e470c"))
            .unwrap();
        let rejected_row = instructions
            .iter()
            .find(|row| row.agent_key == "hermes-nonexistent")
            .expect("rejected instruction should be recorded");
        assert_eq!(rejected_row.receipt_status.as_deref(), Some("rejected"));
    }

    #[test]
    fn direct_daemon_remote_preset_crud_and_batch_deploy_undeploy() {
        let _guard = central_repo::test_base_dir_lock();
        let remote_dir = tempfile::tempdir().unwrap();
        let remote_base = remote_dir.path().join("sm-base");
        let remote_skills_dir = remote_base.join("skills");
        let demo_skill_dir = remote_skills_dir.join("demo-skill");
        let second_skill_dir = remote_skills_dir.join("second-skill");
        std::fs::create_dir_all(&demo_skill_dir).unwrap();
        std::fs::create_dir_all(&second_skill_dir).unwrap();
        std::fs::write(
            demo_skill_dir.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: Demo description\n---\n# Demo\n",
        )
        .unwrap();
        std::fs::write(
            second_skill_dir.join("SKILL.md"),
            "---\nname: second-skill\ndescription: Second description\n---\n# Second\n",
        )
        .unwrap();
        let _override = OverrideGuard::set(&remote_base);

        let codex_root = remote_dir.path().join("agent-codex");
        std::fs::create_dir_all(&codex_root).unwrap();

        let hermes_home = remote_dir.path().join("hermes-home");
        let fresh_skills = hermes_home.join("profiles").join("fresh-bot").join("skills");
        std::fs::create_dir_all(hermes_home.join("skills")).unwrap();
        std::fs::create_dir_all(hermes_home.join("shared-skills")).unwrap();
        std::fs::create_dir_all(&fresh_skills).unwrap();

        let remote_store = Arc::new(SkillStore::new(&remote_dir.path().join("remote.db")).unwrap());
        remote_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_ID, "dev-remote-e470c")
            .unwrap();
        remote_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_NAME, "E470C")
            .unwrap();
        let remote_identity = device_identity::ensure_identity(&remote_store).unwrap();
        device_signed_executor::authorize_agent(&remote_store, "codex", &codex_root).unwrap();

        for (id, name, path) in [
            ("skill-demo", "demo-skill", &demo_skill_dir),
            ("skill-second", "second-skill", &second_skill_dir),
        ] {
            remote_store
                .insert_skill(&SkillRecord {
                    id: id.to_string(),
                    name: name.to_string(),
                    description: Some(format!("{name} description")),
                    source_type: "local".to_string(),
                    source_ref: None,
                    source_ref_resolved: None,
                    source_subpath: None,
                    source_branch: None,
                    source_revision: None,
                    remote_revision: None,
                    central_path: path.to_string_lossy().to_string(),
                    content_hash: None,
                    enabled: true,
                    created_at: 100,
                    updated_at: 100,
                    status: "ok".to_string(),
                    update_status: "local_only".to_string(),
                    last_checked_at: None,
                    last_check_error: None,
                })
                .unwrap();
        }

        let manager_dir = tempfile::tempdir().unwrap();
        let manager_store = SkillStore::new(&manager_dir.path().join("manager.db")).unwrap();
        manager_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_ID, "dev-manager-win")
            .unwrap();
        let manager_identity = device_identity::ensure_identity(&manager_store).unwrap();

        let manager_manifest = manager_identity
            .pairing_manifest(&[MessageKind::Command])
            .unwrap();
        device_identity::approve_pairing_manifest(
            &remote_store,
            &serde_json::to_string(&manager_manifest).unwrap(),
        )
        .unwrap();

        let remote_manifest = remote_identity
            .pairing_manifest(&[MessageKind::Receipt])
            .unwrap();
        device_identity::approve_pairing_manifest(
            &manager_store,
            &serde_json::to_string(&remote_manifest).unwrap(),
        )
        .unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let stop_thread = stop.clone();
        let store_thread = remote_store.clone();
        let token = "test-remote-presets-token";
        let options = DaemonOptions {
            allowed_roots: Vec::new(),
            token: Some(token.to_string()),
            hermes_discovery_home: Some(hermes_home.clone()),
        };
        let server_thread = std::thread::spawn(move || {
            serve_daemon_with_stop_and_options(
                &store_thread,
                "127.0.0.1:0",
                &options,
                Some(&stop_thread),
                Some(tx),
            )
            .unwrap();
        });
        struct StopGuard(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);
        impl Drop for StopGuard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
                if let Some(h) = self.1.take() {
                    let _ = h.join();
                }
            }
        }
        let _stop_guard = StopGuard(stop, Some(server_thread));

        let addr = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let base_url = format!("http://127.0.0.1:{}", addr.port());

        manager_store
            .upsert_device(&DeviceRow {
                id: "dev-remote-e470c".to_string(),
                name: "E470C".to_string(),
                platform: Some("linux".to_string()),
                created_at: 1,
                last_seen_at: None,
                last_state_commit: None,
            })
            .unwrap();
        let tunnels = SshTunnelManager::new();
        save_direct_config(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            DirectConnectionConfigInput {
                mode: DirectTransportMode::Http,
                ssh_host: None,
                ssh_port: None,
                remote_port: addr.port(),
                base_url: Some(base_url),
                bearer_token: Some(token.to_string()),
                clear_token: false,
                insecure_skip_tls_verify: false,
            },
        )
        .unwrap();

        // 1. Create preset
        let created = execute_remote_preset_op(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            RemotePresetOp::Create {
                name: "Work Flow".to_string(),
                description: Some("Daily preset".to_string()),
                icon: Some("briefcase".to_string()),
            },
        )
        .unwrap();
        assert!(created.ok);
        let preset_id = created.preset_id.clone().expect("preset_id should be returned");
        assert_eq!(created.state_snapshot.presets.len(), 1);
        assert_eq!(created.state_snapshot.presets[0].name, "Work Flow");
        assert!(created.state_snapshot.presets[0].skill_names.is_empty());
        assert_eq!(
            get_remote_presets(&manager_store, "dev-remote-e470c").unwrap().len(),
            1
        );

        // 2. Update preset
        let updated = execute_remote_preset_op(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            RemotePresetOp::Update {
                preset_id: preset_id.clone(),
                name: "Dev Flow".to_string(),
                description: Some("Updated desc".to_string()),
                icon: Some("rocket".to_string()),
            },
        )
        .unwrap();
        assert!(updated.ok);
        assert_eq!(updated.state_snapshot.presets[0].name, "Dev Flow");
        assert_eq!(
            updated.state_snapshot.presets[0].description.as_deref(),
            Some("Updated desc")
        );
        assert_eq!(
            updated.state_snapshot.presets[0].icon.as_deref(),
            Some("rocket")
        );

        // 3. SetSkill (add demo-skill & second-skill, then remove second-skill)
        let added1 = execute_remote_preset_op(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            RemotePresetOp::SetSkill {
                preset_id: preset_id.clone(),
                skill_name: "demo-skill".to_string(),
                included: true,
            },
        )
        .unwrap();
        assert_eq!(added1.state_snapshot.presets[0].skill_names, vec!["demo-skill"]);

        let added2 = execute_remote_preset_op(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            RemotePresetOp::SetSkill {
                preset_id: preset_id.clone(),
                skill_name: "second-skill".to_string(),
                included: true,
            },
        )
        .unwrap();
        assert_eq!(
            added2.state_snapshot.presets[0].skill_names,
            vec!["demo-skill", "second-skill"]
        );

        let removed_skill = execute_remote_preset_op(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            RemotePresetOp::SetSkill {
                preset_id: preset_id.clone(),
                skill_name: "second-skill".to_string(),
                included: false,
            },
        )
        .unwrap();
        assert_eq!(
            removed_skill.state_snapshot.presets[0].skill_names,
            vec!["demo-skill"]
        );

        // 4. DeployToAgents (explicit codex + auto-discovered hermes-fresh-bot, plus dedup)
        let deployed = execute_remote_preset_op(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            RemotePresetOp::DeployToAgents {
                preset_id: preset_id.clone(),
                agent_keys: vec![
                    "codex".to_string(),
                    "hermes-fresh-bot".to_string(),
                    "hermes-fresh-bot".to_string(),
                ],
            },
        )
        .unwrap();
        assert!(deployed.ok, "unexpected errors: {:?}", deployed.errors);
        assert_eq!(deployed.applied, 2);
        assert_eq!(deployed.skipped, 0);
        assert!(codex_root.join("demo-skill").join("SKILL.md").exists());
        assert!(fresh_skills.join("demo-skill").join("SKILL.md").exists());
        assert!(deployed
            .state_snapshot
            .state
            .agents
            .iter()
            .any(|a| a.key == "hermes-fresh-bot"
                && a.skills.iter().any(|s| s.name == "demo-skill")));

        // 5. Idempotent re-deploy counts skipped
        let redeployed = execute_remote_preset_op(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            RemotePresetOp::DeployToAgents {
                preset_id: preset_id.clone(),
                agent_keys: vec!["codex".to_string(), "hermes-fresh-bot".to_string()],
            },
        )
        .unwrap();
        assert!(redeployed.ok);
        assert_eq!(redeployed.applied, 0);
        assert_eq!(redeployed.skipped, 2);

        // 6. UndeployFromAgents (also handles missing/already-undeployed gracefully)
        let undeployed = execute_remote_preset_op(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            RemotePresetOp::UndeployFromAgents {
                preset_id: preset_id.clone(),
                agent_keys: vec!["codex".to_string(), "hermes-fresh-bot".to_string()],
            },
        )
        .unwrap();
        assert!(undeployed.ok, "unexpected errors: {:?}", undeployed.errors);
        assert_eq!(undeployed.applied, 2);
        assert_eq!(undeployed.skipped, 0);
        assert!(!codex_root.join("demo-skill").exists());
        assert!(!fresh_skills.join("demo-skill").exists());

        // 7. Delete preset
        let deleted = execute_remote_preset_op(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            RemotePresetOp::Delete {
                preset_id: preset_id.clone(),
            },
        )
        .unwrap();
        assert!(deleted.ok);
        assert!(deleted.state_snapshot.presets.is_empty());
        assert!(get_remote_presets(&manager_store, "dev-remote-e470c")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn hermes_config_yaml_updater_preserves_comments_and_ignores_plugins_disabled() {
        let temp = tempfile::tempdir().unwrap();

        // Case 1: 0 extra indent on `-` relative to `disabled:`, plus `plugins:\n  disabled: []`
        // and `platform_disabled:` and comments everywhere.
        let case1 = temp.path().join("case1.yaml");
        let case1_raw = "\
# Top comment
plugins:
  disabled: [] # must stay untouched
skills:
  # Skills comment
  external_dirs:
  - /opt/custom
  disabled:
  - alpha # keep inline comment
  - beta
  platform_disabled:
  - gamma
";
        std::fs::write(&case1, case1_raw).unwrap();
        set_hermes_bundled_skill_enabled(&case1, "delta", false).unwrap();
        let after1 = std::fs::read_to_string(&case1).unwrap();
        assert!(after1.contains("# Top comment"));
        assert!(after1.contains("plugins:\n  disabled: [] # must stay untouched"));
        assert!(after1.contains("  # Skills comment"));
        assert!(after1.contains("  - alpha # keep inline comment\n  - beta\n  - delta\n"));
        assert!(after1.contains("  platform_disabled:\n  - gamma\n"));

        // Re-enabling all disabled items collapses `skills.disabled` back to `[]`
        set_hermes_bundled_skill_enabled(&case1, "alpha", true).unwrap();
        set_hermes_bundled_skill_enabled(&case1, "beta", true).unwrap();
        set_hermes_bundled_skill_enabled(&case1, "delta", true).unwrap();
        let collapsed1 = std::fs::read_to_string(&case1).unwrap();
        assert!(collapsed1.contains("skills:\n  # Skills comment\n  external_dirs:\n  - /opt/custom\n  disabled: []\n  platform_disabled:\n  - gamma\n"));
        assert!(read_hermes_skills_disabled_from_yaml(&collapsed1).is_empty());

        // Case 2: +2 extra indent on `-` relative to `disabled:` (ppt-maker style)
        let case2 = temp.path().join("case2.yaml");
        let case2_raw = "\
plugins:\r
  disabled: []\r
skills:\r
  disabled:\r
    - one\r
    - two\r
";
        std::fs::write(&case2, case2_raw).unwrap();
        set_hermes_bundled_skill_enabled(&case2, "three", false).unwrap();
        let after2 = std::fs::read_to_string(&case2).unwrap();
        assert!(after2.contains("\r\n"), "CRLF line endings should be preserved");
        assert!(after2.contains("  disabled:\r\n    - one\r\n    - two\r\n    - three\r\n"));
        set_hermes_bundled_skill_enabled(&case2, "two", true).unwrap();
        let after2_del = std::fs::read_to_string(&case2).unwrap();
        let disabled2 = read_hermes_skills_disabled_from_yaml(&after2_del);
        assert_eq!(
            disabled2,
            ["one".to_string(), "three".to_string()].into_iter().collect()
        );

        // Case 3: inline empty `disabled: []` -> multiline -> back to `disabled: []`
        let case3 = temp.path().join("case3.yaml");
        std::fs::write(&case3, "plugins:\n  disabled: []\nskills:\n  disabled: []\n").unwrap();
        set_hermes_bundled_skill_enabled(&case3, "apple-notes", false).unwrap();
        let after3 = std::fs::read_to_string(&case3).unwrap();
        assert_eq!(
            after3,
            "plugins:\n  disabled: []\nskills:\n  disabled:\n  - apple-notes\n"
        );
        set_hermes_bundled_skill_enabled(&case3, "apple-notes", true).unwrap();
        let after3_back = std::fs::read_to_string(&case3).unwrap();
        assert_eq!(
            after3_back,
            "plugins:\n  disabled: []\nskills:\n  disabled: []\n"
        );

        // Case 4: `skills:` exists without a `disabled:` key
        let case4 = temp.path().join("case4.yaml");
        std::fs::write(&case4, "skills:\n  external_dirs:\n  - /tmp/x\nplugins:\n  disabled: []\n").unwrap();
        set_hermes_bundled_skill_enabled(&case4, "coding-agent", false).unwrap();
        let after4 = std::fs::read_to_string(&case4).unwrap();
        assert_eq!(
            after4,
            "skills:\n  external_dirs:\n  - /tmp/x\n  disabled:\n  - coding-agent\nplugins:\n  disabled: []\n"
        );

        // Case 5: missing file and file without `skills:` section
        let case5_missing = temp.path().join("nested").join("config.yaml");
        set_hermes_bundled_skill_enabled(&case5_missing, "gh-pr", false).unwrap();
        assert_eq!(
            std::fs::read_to_string(&case5_missing).unwrap(),
            "skills:\n  disabled:\n  - gh-pr\n"
        );

        let case5_no_skills = temp.path().join("no_skills.yaml");
        std::fs::write(&case5_no_skills, "# header\nplugins:\n  disabled: []\n").unwrap();
        set_hermes_bundled_skill_enabled(&case5_no_skills, "gh-pr", false).unwrap();
        assert_eq!(
            std::fs::read_to_string(&case5_no_skills).unwrap(),
            "# header\nplugins:\n  disabled: []\nskills:\n  disabled:\n  - gh-pr\n"
        );
    }

    #[test]
    fn direct_daemon_hermes_bundled_toggle_and_agent_auth_e2e() {
        let _guard = central_repo::test_base_dir_lock();
        let remote_dir = tempfile::tempdir().unwrap();
        let remote_base = remote_dir.path().join("sm-base");
        std::fs::create_dir_all(remote_base.join("skills")).unwrap();
        let _override = OverrideGuard::set(&remote_base);

        let hermes_home = remote_dir.path().join(".hermes");
        let main_skills = hermes_home.join("skills");
        let shared_skills = hermes_home.join("shared-skills");
        let ppt_skills = hermes_home.join("profiles").join("ppt-maker").join("skills");
        std::fs::create_dir_all(&main_skills).unwrap();
        std::fs::create_dir_all(&shared_skills).unwrap();
        std::fs::create_dir_all(&ppt_skills).unwrap();

        std::fs::write(
            main_skills.join(".bundled_manifest"),
            "hermes-agent:111\ngithub-pr:222\nother-os-skill:333\napple-notes:444\n",
        )
        .unwrap();
        let write_bundled = |root: &Path, cat: &str, name: &str, body: &str| {
            let dir = if cat.is_empty() {
                root.join(name)
            } else {
                root.join(cat).join(name)
            };
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), body).unwrap();
        };
        write_bundled(
            &main_skills,
            "software-development",
            "hermes-agent",
            "---\nname: hermes-agent\ndescription: Core agent skill\n---\n",
        );
        write_bundled(
            &main_skills,
            "productivity",
            "github-pr",
            "---\nname: github-pr\ndescription: Manage PRs\n---\n",
        );
        write_bundled(
            &main_skills,
            "os-specific",
            "other-os-skill",
            "---\nname: other-os-skill\ndescription: Foreign OS\nplatforms: [plan9]\n---\n",
        );
        write_bundled(
            &main_skills,
            "apple",
            "apple-notes",
            "---\nname: apple-notes\ndescription: Apple Notes\nplatforms: [macos]\n---\n",
        );

        std::fs::write(
            hermes_home.join("config.yaml"),
            "plugins:\n  disabled: []\nskills:\n  disabled: []\n",
        )
        .unwrap();

        let remote_store = Arc::new(SkillStore::new(&remote_dir.path().join("remote.db")).unwrap());
        remote_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_ID, "dev-remote-e470c")
            .unwrap();
        remote_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_NAME, "E470C")
            .unwrap();
        let remote_identity = device_identity::ensure_identity(&remote_store).unwrap();

        let manager_dir = tempfile::tempdir().unwrap();
        let manager_store = SkillStore::new(&manager_dir.path().join("manager.db")).unwrap();
        manager_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_ID, "dev-manager-win")
            .unwrap();
        let manager_identity = device_identity::ensure_identity(&manager_store).unwrap();

        let manager_manifest = manager_identity
            .pairing_manifest(&[MessageKind::Command])
            .unwrap();
        device_identity::approve_pairing_manifest(
            &remote_store,
            &serde_json::to_string(&manager_manifest).unwrap(),
        )
        .unwrap();

        let remote_manifest = remote_identity
            .pairing_manifest(&[MessageKind::Receipt])
            .unwrap();
        device_identity::approve_pairing_manifest(
            &manager_store,
            &serde_json::to_string(&remote_manifest).unwrap(),
        )
        .unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let stop_thread = stop.clone();
        let store_thread = remote_store.clone();
        let token = "test-bundled-and-agents-token";
        let options = DaemonOptions {
            allowed_roots: Vec::new(),
            token: Some(token.to_string()),
            hermes_discovery_home: Some(hermes_home.clone()),
        };
        let server_thread = std::thread::spawn(move || {
            serve_daemon_with_stop_and_options(
                &store_thread,
                "127.0.0.1:0",
                &options,
                Some(&stop_thread),
                Some(tx),
            )
            .unwrap();
        });
        struct StopGuard(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);
        impl Drop for StopGuard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
                if let Some(h) = self.1.take() {
                    let _ = h.join();
                }
            }
        }
        let _stop_guard = StopGuard(stop, Some(server_thread));

        let addr = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let base_url = format!("http://127.0.0.1:{}", addr.port());

        manager_store
            .upsert_device(&DeviceRow {
                id: "dev-remote-e470c".to_string(),
                name: "E470C".to_string(),
                platform: Some("linux".to_string()),
                created_at: 1,
                last_seen_at: None,
                last_state_commit: None,
            })
            .unwrap();
        let tunnels = SshTunnelManager::new();
        save_direct_config(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            DirectConnectionConfigInput {
                mode: DirectTransportMode::Http,
                ssh_host: None,
                ssh_port: None,
                remote_port: addr.port(),
                base_url: Some(base_url),
                bearer_token: Some(token.to_string()),
                clear_token: false,
                insecure_skip_tls_verify: false,
            },
        )
        .unwrap();

        // 1. /v1/state returns hermes_bundled (filtering OS-mismatched skills, marking hermes-agent essential)
        // and available_tools.
        let snap = refresh_device_direct(&manager_store, &tunnels, "dev-remote-e470c").unwrap();
        let bundled = snap
            .hermes_bundled
            .get("hermes")
            .expect("hermes bundled skills should be present");
        assert!(!bundled.iter().any(|s| s.name == "other-os-skill"));
        if cfg!(not(target_os = "macos")) {
            assert!(!bundled.iter().any(|s| s.name == "apple-notes"));
        }
        let essential = bundled
            .iter()
            .find(|s| s.name == "hermes-agent")
            .expect("hermes-agent should be listed");
        assert!(essential.essential);
        assert!(essential.enabled);
        assert_eq!(essential.category, "software-development");

        let gh = bundled
            .iter()
            .find(|s| s.name == "github-pr")
            .expect("github-pr should be listed");
        assert!(!gh.essential);
        assert!(gh.enabled);
        assert_eq!(gh.category, "productivity");

        let hermes_opt = snap
            .available_tools
            .iter()
            .find(|t| t.key == "hermes")
            .expect("hermes aggregate tool option should be present");
        assert!(hermes_opt.managed_by_hermes_discovery);
        assert!(hermes_opt.detected);
        assert!(hermes_opt.authorized);

        // Cached in manager SQLite settings
        assert_eq!(
            get_hermes_bundled(&manager_store, "dev-remote-e470c")
                .unwrap()
                .get("hermes")
                .unwrap()
                .len(),
            bundled.len()
        );
        assert!(!get_available_tools(&manager_store, "dev-remote-e470c")
            .unwrap()
            .is_empty());

        // 2. POST /v1/hermes-bundled toggles github-pr off and back on, rejects disabling hermes-agent,
        // and rejects replay.
        let disabled_resp = send_direct_hermes_bundled_toggle(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            "hermes",
            "github-pr",
            false,
        )
        .unwrap();
        assert!(disabled_resp.ok);
        assert!(!disabled_resp.enabled);
        assert!(
            !disabled_resp
                .state_snapshot
                .hermes_bundled
                .get("hermes")
                .unwrap()
                .iter()
                .find(|s| s.name == "github-pr")
                .unwrap()
                .enabled
        );
        let cfg_text = std::fs::read_to_string(hermes_home.join("config.yaml")).unwrap();
        assert!(cfg_text.contains("plugins:\n  disabled: []"));
        assert!(cfg_text.contains("skills:\n  disabled:\n  - github-pr"));

        let enabled_resp = send_direct_hermes_bundled_toggle(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            "hermes",
            "github-pr",
            true,
        )
        .unwrap();
        assert!(enabled_resp
            .state_snapshot
            .hermes_bundled
            .get("hermes")
            .unwrap()
            .iter()
            .find(|s| s.name == "github-pr")
            .unwrap()
            .enabled);
        let cfg_text2 = std::fs::read_to_string(hermes_home.join("config.yaml")).unwrap();
        assert!(cfg_text2.contains("skills:\n  disabled: []"));

        let essential_err = send_direct_hermes_bundled_toggle(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            "hermes",
            "hermes-agent",
            false,
        )
        .unwrap_err();
        assert!(essential_err.to_string().contains("essential"));

        // Replay test on /v1/hermes-bundled
        let replay_payload = SignedHermesBundledCommandPayload {
            schema: DIRECT_PROTOCOL_VERSION,
            target_device: "dev-remote-e470c".to_string(),
            issued_by: manager_identity.device_id.clone(),
            agent_key: "hermes".to_string(),
            skill_name: "github-pr".to_string(),
            enabled: false,
        };
        let replay_msg = sign_control_message(&manager_identity, &replay_payload).unwrap();
        let cfg = get_direct_config(&manager_store, "dev-remote-e470c").unwrap();
        let first_ok: DirectHermesBundledResponse =
            send_json_post(&tunnels, "dev-remote-e470c", &cfg, "/v1/hermes-bundled", &replay_msg)
                .unwrap();
        assert!(first_ok.ok);
        let replay_err = send_json_post::<_, DirectHermesBundledResponse>(
            &tunnels,
            "dev-remote-e470c",
            &cfg,
            "/v1/hermes-bundled",
            &replay_msg,
        )
        .unwrap_err();
        assert!(replay_err.to_string().contains("replay"));

        // 3. POST /v1/agents authorizes claude_code, disables it, and toggles hermes discovery off/on.
        let auth_claude = send_direct_agent_auth_toggle(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            "claude_code",
            true,
        )
        .unwrap();
        assert!(auth_claude
            .state_snapshot
            .authorized_agents
            .iter()
            .any(|a| a.key == "claude_code"));
        assert!(auth_claude
            .state_snapshot
            .available_tools
            .iter()
            .find(|t| t.key == "claude_code")
            .unwrap()
            .authorized);

        let unauth_claude = send_direct_agent_auth_toggle(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            "claude_code",
            false,
        )
        .unwrap();
        assert!(!unauth_claude
            .state_snapshot
            .authorized_agents
            .iter()
            .any(|a| a.key == "claude_code"));
        assert!(unauth_claude
            .state_snapshot
            .available_tools
            .iter()
            .find(|t| t.key == "claude_code")
            .map_or(true, |t| !t.authorized));

        let hermes_off = send_direct_agent_auth_toggle(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            "hermes",
            false,
        )
        .unwrap();
        assert!(!hermes_off
            .state_snapshot
            .authorized_agents
            .iter()
            .any(|a| a.key == "hermes" || a.key.starts_with("hermes-")));
        assert!(!hermes_off
            .state_snapshot
            .available_tools
            .iter()
            .find(|t| t.key == "hermes")
            .unwrap()
            .authorized);

        let hermes_on = send_direct_agent_auth_toggle(
            &manager_store,
            &tunnels,
            "dev-remote-e470c",
            "hermes",
            true,
        )
        .unwrap();
        assert!(hermes_on
            .state_snapshot
            .authorized_agents
            .iter()
            .any(|a| a.key == "hermes"));
        assert!(hermes_on
            .state_snapshot
            .authorized_agents
            .iter()
            .any(|a| a.key == "hermes-ppt-maker"));
        assert!(hermes_on
            .state_snapshot
            .available_tools
            .iter()
            .find(|t| t.key == "hermes")
            .unwrap()
            .authorized);

        // 4. Receiver tolerates bounded sender-ahead clock skew (<= 30s) and rejects larger skew.
        let skew_payload = SignedHermesBundledCommandPayload {
            schema: DIRECT_PROTOCOL_VERSION,
            target_device: "dev-remote-e470c".to_string(),
            issued_by: manager_identity.device_id.clone(),
            agent_key: "hermes".to_string(),
            skill_name: "github-pr".to_string(),
            enabled: true,
        };
        let skew_json = serde_json::to_string(&skew_payload).unwrap();
        let future_within = manager_identity
            .sign_message(
                MessageKind::Command,
                skew_json.as_bytes().to_vec(),
                chrono::Utc::now().timestamp() + 15,
                300,
            )
            .unwrap();
        let future_within_msg = SignedChannelMessage {
            envelope: future_within.envelope,
            signature: hex::encode(future_within.signature),
            payload_json: skew_json.clone(),
        };
        let skew_ok: DirectHermesBundledResponse = send_json_post(
            &tunnels,
            "dev-remote-e470c",
            &cfg,
            "/v1/hermes-bundled",
            &future_within_msg,
        )
        .unwrap();
        assert!(skew_ok.ok);

        let future_too_far = manager_identity
            .sign_message(
                MessageKind::Command,
                skew_json.as_bytes().to_vec(),
                chrono::Utc::now().timestamp() + DIRECT_CLOCK_SKEW_SECS + 30,
                300,
            )
            .unwrap();
        let future_too_far_msg = SignedChannelMessage {
            envelope: future_too_far.envelope,
            signature: hex::encode(future_too_far.signature),
            payload_json: skew_json,
        };
        let skew_err = send_json_post::<_, DirectHermesBundledResponse>(
            &tunnels,
            "dev-remote-e470c",
            &cfg,
            "/v1/hermes-bundled",
            &future_too_far_msg,
        )
        .unwrap_err();
        assert!(skew_err.to_string().contains("outside its validity window"));

        // 5. POST /v1/agents rolls back if enabling an agent fails inventory validation,
        // keeping subsequent GET /v1/state healthy.
        #[cfg(unix)]
        {
            let bad_agent_root = remote_dir.path().join("bad-custom-agent-skills");
            let foreign_skill = remote_dir.path().join("foreign-unallowed").join("rogue");
            std::fs::create_dir_all(&bad_agent_root).unwrap();
            std::fs::create_dir_all(&foreign_skill).unwrap();
            std::fs::write(foreign_skill.join("SKILL.md"), "---\nname: rogue\n---\n").unwrap();
            std::os::unix::fs::symlink(&foreign_skill, bad_agent_root.join("rogue")).unwrap();

            let custom_tools = serde_json::json!([{
                "key": "custom_bad_harness",
                "display_name": "Bad Harness",
                "skills_dir": bad_agent_root.to_string_lossy(),
            }]);
            remote_store
                .set_setting("custom_tools", &custom_tools.to_string())
                .unwrap();

            let bad_enable = send_direct_agent_auth_toggle(
                &manager_store,
                &tunnels,
                "dev-remote-e470c",
                "custom_bad_harness",
                true,
            );
            assert!(bad_enable.is_err());
            assert!(bad_enable.unwrap_err().to_string().contains("reverted"));
            assert!(remote_store
                .get_setting("device.agent_auth.custom_bad_harness")
                .unwrap()
                .is_none());

            // Subsequent /v1/state remains healthy!
            let healthy = fetch_direct_snapshot(&manager_store, &tunnels, "dev-remote-e470c")
                .unwrap();
            assert_eq!(healthy.device_id, "dev-remote-e470c");
        }
    }

    #[test]
    fn effective_verification_now_bounds_clock_skew() {
        let env = device_envelope::DeviceEnvelope {
            version: 1,
            kind: MessageKind::Command,
            message_id: "cmd-skew".into(),
            device_id: "dev-a".into(),
            key_id: "key-a".into(),
            issued_at: 1015,
            expires_at: 1315,
            payload_sha256: "0".repeat(64),
        };
        assert_eq!(effective_verification_now(&env, 1000), 1015);
        assert_eq!(effective_verification_now(&env, 985), 1015);
        assert_eq!(effective_verification_now(&env, 984), 984);
        assert_eq!(effective_verification_now(&env, 1020), 1020);
        assert_eq!(effective_verification_now(&env, 1315), 1315);
    }

    #[test]
    fn direct_companion_suites_reports_detected_suites_and_rejects_unknown_ids() {
        let remote_dir = tempfile::tempdir().unwrap();
        let manager_dir = tempfile::tempdir().unwrap();
        let remote_store = SkillStore::new(&remote_dir.path().join("remote.db")).unwrap();
        let manager_store = SkillStore::new(&manager_dir.path().join("manager.db")).unwrap();

        let zhihu_dir = remote_dir.path().join("skills").join("zhihu");
        std::fs::create_dir_all(&zhihu_dir).unwrap();
        std::fs::write(
            zhihu_dir.join("SKILL.md"),
            "---\nname: zhihu\ndescription: Zhihu skill\n---\n",
        )
        .unwrap();
        std::fs::write(
            zhihu_dir.join("manifest.json"),
            r#"{"version":"0.7.1","cli":{"min_version":"0.6.0","update_manifest_url":"https://developer-cdn.zhihu.com/zhihu-cli/releases/stable/manifest.json"}}"#,
        )
        .unwrap();
        remote_store
            .insert_skill(&SkillRecord {
                id: "sk-zhihu".into(),
                name: "zhihu".into(),
                description: Some("Zhihu skill".into()),
                source_type: "local".into(),
                source_ref: None,
                source_ref_resolved: None,
                source_subpath: None,
                source_branch: None,
                source_revision: None,
                remote_revision: None,
                central_path: zhihu_dir.to_string_lossy().to_string(),
                content_hash: Some("h-zhihu".into()),
                enabled: true,
                created_at: 1,
                updated_at: 1,
                status: "ok".into(),
                update_status: "local_only".into(),
                last_checked_at: None,
                last_check_error: None,
            })
            .unwrap();

        remote_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_ID, "dev-remote-cs")
            .unwrap();
        remote_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_NAME, "Remote-CS")
            .unwrap();
        manager_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_ID, "dev-mgr-cs")
            .unwrap();
        let manager_identity = device_identity::ensure_identity(&manager_store).unwrap();
        let _remote_identity = device_identity::ensure_identity(&remote_store).unwrap();
        let manager_manifest = manager_identity
            .pairing_manifest(&[MessageKind::Command])
            .unwrap();
        device_identity::approve_pairing_manifest(
            &remote_store,
            &serde_json::to_string(&manager_manifest).unwrap(),
        )
        .unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let (tx, rx) = std::sync::mpsc::channel();
        let remote_store_srv = SkillStore::new(&remote_dir.path().join("remote.db")).unwrap();
        let srv_handle = std::thread::spawn(move || {
            serve_daemon_with_stop_and_options(
                &remote_store_srv,
                "127.0.0.1:0",
                &DaemonOptions::default(),
                Some(&stop_srv),
                Some(tx),
            )
            .unwrap();
        });
        let addr = rx.recv().unwrap();

        let tunnels = SshTunnelManager::new();
        manager_store
            .upsert_device(&DeviceRow {
                id: "dev-remote-cs".into(),
                name: "Remote-CS".into(),
                platform: Some("linux".into()),
                created_at: 1,
                last_seen_at: None,
                last_state_commit: None,
            })
            .unwrap();
        save_direct_config(
            &manager_store,
            &tunnels,
            "dev-remote-cs",
            DirectConnectionConfigInput {
                mode: DirectTransportMode::Http,
                ssh_host: None,
                ssh_port: None,
                remote_port: addr.port(),
                base_url: Some(format!("http://127.0.0.1:{}", addr.port())),
                bearer_token: None,
                clear_token: false,
                insecure_skip_tls_verify: false,
            },
        )
        .unwrap();

        // 1. Snapshot includes detected zhihu companion suite and caches it on manager.
        let snap = refresh_device_direct(&manager_store, &tunnels, "dev-remote-cs").unwrap();
        let zhihu_suite = snap
            .companion_suites
            .iter()
            .find(|s| s.id == companion_suites::SUITE_ZHIHU)
            .expect("zhihu suite should be reported");
        assert_eq!(zhihu_suite.skill_names, vec!["zhihu".to_string()]);
        assert_eq!(zhihu_suite.skill_version.as_deref(), Some("0.7.1"));
        assert!(get_companion_suites(&manager_store, "dev-remote-cs")
            .unwrap()
            .iter()
            .any(|s| s.id == companion_suites::SUITE_ZHIHU));

        // 2. Client-side rejects non-allowlisted suite_id before sending.
        assert!(send_direct_companion_suite_op(
            &manager_store,
            &tunnels,
            "dev-remote-cs",
            CompanionSuiteOp::Upgrade {
                suite_id: "evil_cmd".into(),
            },
        )
        .is_err());

        // 3. Daemon also rejects non-allowlisted suite_id on raw signed POST /v1/companion-suites.
        let cfg = get_direct_config(&manager_store, "dev-remote-cs").unwrap();
        let bad_payload = SignedCompanionSuiteCommandPayload {
            schema: DIRECT_PROTOCOL_VERSION,
            target_device: "dev-remote-cs".into(),
            issued_by: manager_identity.device_id.clone(),
            op: CompanionSuiteOp::Upgrade {
                suite_id: "evil_cmd".into(),
            },
        };
        let bad_msg = sign_control_message(&manager_identity, &bad_payload).unwrap();
        let err = send_json_post::<_, DirectCompanionSuiteResponse>(
            &tunnels,
            "dev-remote-cs",
            &cfg,
            "/v1/companion-suites",
            &bad_msg,
        )
        .unwrap_err();
        assert!(err.to_string().contains("400"));

        stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(addr);
        srv_handle.join().unwrap();
    }

    #[test]
    fn direct_adopt_agent_created_skill_converts_to_symlink_and_registers_central() {
        let remote_dir = tempfile::tempdir().unwrap();
        let manager_dir = tempfile::tempdir().unwrap();
        let _guard = OverrideGuard::set(remote_dir.path());
        let remote_store = SkillStore::new(&remote_dir.path().join("remote.db")).unwrap();
        let manager_store = SkillStore::new(&manager_dir.path().join("manager.db")).unwrap();

        let hermes_home = remote_dir.path().join("hermes-home");
        let ppt_skills = hermes_home.join("profiles").join("ppt-maker").join("skills");
        let codex_root = remote_dir.path().join("codex-skills");
        std::fs::create_dir_all(&ppt_skills).unwrap();
        std::fs::create_dir_all(&codex_root).unwrap();

        // 1. Agent creates a brand-new real skill folder inside its own skills directory.
        let agent_skill = ppt_skills.join("agent-made-skill");
        std::fs::create_dir_all(&agent_skill).unwrap();
        std::fs::write(
            agent_skill.join("SKILL.md"),
            "---\nname: agent-made-skill\ndescription: Created by ppt-maker agent\n---\n# Body\n",
        )
        .unwrap();

        // 2. Another skill folder placed directly inside central library without a DB row.
        let central_orphan = central_repo::skills_dir().join("central-orphan");
        std::fs::create_dir_all(&central_orphan).unwrap();
        std::fs::write(
            central_orphan.join("SKILL.md"),
            "---\nname: central-orphan\ndescription: Dropped directly into central\n---\n",
        )
        .unwrap();

        remote_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_ID, "dev-remote-adopt")
            .unwrap();
        remote_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_NAME, "Remote-Adopt")
            .unwrap();
        remote_store
            .set_setting(
                &format!("{AGENT_AUTH_PREFIX}codex"),
                &codex_root.to_string_lossy(),
            )
            .unwrap();
        manager_store
            .set_setting(devices::SETTING_DEVICE_LOCAL_ID, "dev-mgr-adopt")
            .unwrap();
        manager_store
            .upsert_device(&DeviceRow {
                id: "dev-remote-adopt".into(),
                name: "Remote-Adopt".into(),
                platform: Some("linux".into()),
                created_at: 1,
                last_seen_at: None,
                last_state_commit: None,
            })
            .unwrap();

        let manager_identity = device_identity::ensure_identity(&manager_store).unwrap();
        let _remote_identity = device_identity::ensure_identity(&remote_store).unwrap();
        let manager_manifest = manager_identity
            .pairing_manifest(&[MessageKind::Command])
            .unwrap();
        device_identity::approve_pairing_manifest(
            &remote_store,
            &serde_json::to_string(&manager_manifest).unwrap(),
        )
        .unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let (tx, rx) = std::sync::mpsc::channel();
        let remote_store_srv = SkillStore::new(&remote_dir.path().join("remote.db")).unwrap();
        let hermes_home_srv = hermes_home.clone();
        let srv_handle = std::thread::spawn(move || {
            serve_daemon_with_stop_and_options(
                &remote_store_srv,
                "127.0.0.1:0",
                &DaemonOptions {
                    hermes_discovery_home: Some(hermes_home_srv),
                    ..DaemonOptions::default()
                },
                Some(&stop_srv),
                Some(tx),
            )
            .unwrap();
        });
        let addr = rx.recv().unwrap();

        let tunnels = SshTunnelManager::new();
        save_direct_config(
            &manager_store,
            &tunnels,
            "dev-remote-adopt",
            DirectConnectionConfigInput {
                mode: DirectTransportMode::Http,
                ssh_host: None,
                ssh_port: None,
                remote_port: addr.port(),
                base_url: Some(format!("http://127.0.0.1:{}", addr.port())),
                bearer_token: None,
                clear_token: false,
                insecure_skip_tls_verify: false,
            },
        )
        .unwrap();

        // Initial snapshot detects the unmanaged agent skill and the unregistered central skill.
        let snap = refresh_device_direct(&manager_store, &tunnels, "dev-remote-adopt").unwrap();
        assert!(snap.library.skills.is_empty());
        assert_eq!(snap.unregistered_central_skills, vec!["central-orphan".to_string()]);
        let ppt_state = snap
            .state
            .agents
            .iter()
            .find(|a| a.key == "hermes-ppt-maker")
            .expect("hermes-ppt-maker discovered");
        assert!(ppt_state.skills.iter().any(|s| s.name == "agent-made-skill"));

        // Adopt agent-created skill into central library.
        let adopt_res = send_direct_adopt_op(
            &manager_store,
            &tunnels,
            "dev-remote-adopt",
            RemoteAdoptOp::AdoptAgentSkill {
                agent_key: "hermes-ppt-maker".into(),
                skill_name: "agent-made-skill".into(),
                new_name: None,
                overwrite: false,
            },
        )
        .unwrap();
        assert!(adopt_res.ok);
        assert_eq!(adopt_res.adopted, vec!["agent-made-skill".to_string()]);
        assert!(central_repo::skills_dir()
            .join("agent-made-skill")
            .join("SKILL.md")
            .is_file());
        assert!(adopt_res
            .state_snapshot
            .library
            .skills
            .iter()
            .any(|s| s.name == "agent-made-skill"));
        #[cfg(unix)]
        assert!(std::fs::symlink_metadata(&agent_skill)
            .unwrap()
            .file_type()
            .is_symlink());

        // Now the adopted skill can immediately be assigned to another agent (codex).
        let link_row = execute_direct_command(
            &manager_store,
            &tunnels,
            "dev-remote-adopt",
            "link-local",
            None,
            None,
            None,
            Some("agent-made-skill"),
            "codex",
            None,
        )
        .unwrap();
        assert_eq!(link_row.state, devices::TASK_STATE_SUCCESS);
        assert!(codex_root.join("agent-made-skill").join("SKILL.md").exists());

        // Adopt the unregistered central folder as well.
        let central_res = send_direct_adopt_op(
            &manager_store,
            &tunnels,
            "dev-remote-adopt",
            RemoteAdoptOp::AdoptCentralSkill {
                skill_name: "central-orphan".into(),
            },
        )
        .unwrap();
        assert!(central_res.ok);
        assert!(central_res.state_snapshot.unregistered_central_skills.is_empty());
        assert!(central_res
            .state_snapshot
            .library
            .skills
            .iter()
            .any(|s| s.name == "central-orphan"));

        // Invalid skills.sh input on POST /v1/install is rejected with 400.
        let install_err = send_direct_install_op(
            &manager_store,
            &tunnels,
            "dev-remote-adopt",
            RemoteInstallOp::InstallSkillsSh {
                source: "../escape".into(),
                skill_id: "bad".into(),
                assign_agent_keys: Vec::new(),
            },
        )
        .unwrap_err();
        assert!(install_err.to_string().contains("400"));

        // Remote tags, notes, and SKILL.md document fetch over POST /v1/skill-meta.
        let tag_res = send_direct_skill_meta_op(
            &manager_store,
            &tunnels,
            "dev-remote-adopt",
            RemoteSkillMetaOp::SetTags {
                skill_name: "agent-made-skill".into(),
                tags: vec!["ppt".into(), "custom".into()],
            },
        )
        .unwrap();
        assert!(tag_res.ok);
        assert_eq!(
            get_skill_tags(&manager_store, "dev-remote-adopt")
                .unwrap()
                .get("agent-made-skill")
                .cloned(),
            Some(vec!["custom".to_string(), "ppt".to_string()])
        );

        let note_res = send_direct_skill_meta_op(
            &manager_store,
            &tunnels,
            "dev-remote-adopt",
            RemoteSkillMetaOp::SetNote {
                skill_name: "agent-made-skill".into(),
                note: "  Made by ppt-maker \n daily use  ".into(),
            },
        )
        .unwrap();
        assert!(note_res.ok);
        assert_eq!(
            get_skill_notes(&manager_store, "dev-remote-adopt")
                .unwrap()
                .get("agent-made-skill")
                .map(String::as_str),
            Some("Made by ppt-maker   daily use")
        );

        let doc_res = send_direct_skill_meta_op(
            &manager_store,
            &tunnels,
            "dev-remote-adopt",
            RemoteSkillMetaOp::GetDocument {
                skill_name: "agent-made-skill".into(),
            },
        )
        .unwrap();
        assert!(doc_res.ok);
        assert!(doc_res.document.as_deref().unwrap_or("").contains("# Body"));
        assert!(doc_res.files.iter().any(|f| f == "SKILL.md"));

        stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(addr);
        srv_handle.join().unwrap();
    }
}
