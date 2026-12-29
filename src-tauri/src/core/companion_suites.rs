//! Companion CLI + upstream skill suite synchronization.
//!
//! Manages a fixed, locally allowlisted set of skill suites whose upstream
//! skills are paired with external CLI tools or non-Git distribution feeds
//! (`well-known` indices, embedded CLI skills, or official release manifests):
//! - `agently_mail`: Tencent QQ Mail (`@tencent-qqmail/agently-cli` + `agent.qq.com/.well-known`)
//! - `lark_cli`: Feishu/Lark suite (`@larksuite/cli` + embedded `lark-cli skills` / `open.feishu.cn/.well-known`)
//! - `playwright_cli`: Playwright CLI (`@playwright/cli` + Git skill `playwright-cli`)
//! - `zhihu`: Zhihu Open Platform (`zhihu-cli` + official HTTPS release manifest)
//!
//! Security & integrity guarantees:
//! - Strict allowlist of suite IDs — no arbitrary commands or shell strings are accepted.
//! - Every skill update lands inside the central library (`~/.skills-manager/skills/<name>`)
//!   via staging + atomic directory swap, preserving all symlinks in Agent directories
//!   (never invokes `npx skills` or overwrites Agent folders).

use anyhow::{bail, Context, Result};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::commands::skills::{
    self, resync_copy_targets, staged_path_for, store_installed_skill_unlocked,
    swap_skill_directory, unedited_copies, InstallSourceMetadata,
};

use super::audit_log::AuditDraft;
use super::central_repo;
use super::content_hash;
use super::installer;
use super::repo_lock::RepoLock;
use super::skill_store::{SkillRecord, SkillStore};
use super::sync_metadata;
use super::well_known;

pub const SUITE_AGENTLY_MAIL: &str = "agently_mail";
pub const SUITE_LARK_CLI: &str = "lark_cli";
pub const SUITE_PLAYWRIGHT_CLI: &str = "playwright_cli";
pub const SUITE_ZHIHU: &str = "zhihu";

pub const ALL_SUITE_IDS: &[&str] = &[
    SUITE_AGENTLY_MAIL,
    SUITE_LARK_CLI,
    SUITE_PLAYWRIGHT_CLI,
    SUITE_ZHIHU,
];

const CHECK_CACHE_SETTING: &str = "companion_suites.check_cache.v1";
const LOCAL_PROBE_TTL: Duration = Duration::from_secs(60);
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_LARK_SKILL_FILES: usize = 512;
const MAX_LARK_WALK_DEPTH: usize = 6;

const AGENTLY_MAIL_SITE_URL: &str = "https://skills.sh/site/agent.qq.com/agently-mail";
const AGENTLY_MAIL_NPM_PKG: &str = "@tencent-qqmail/agently-cli";
const LARK_CLI_NPM_PKG: &str = "@larksuite/cli";
const PLAYWRIGHT_CLI_NPM_PKG: &str = "@playwright/cli";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanionSuiteStatus {
    pub id: String,
    pub display_name: String,
    pub cli_name: String,
    pub cli_installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_cli_version: Option<String>,
    #[serde(default)]
    pub cli_update_available: bool,
    #[serde(default)]
    pub skill_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_skill_version: Option<String>,
    #[serde(default)]
    pub skill_update_available: bool,
    pub source_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanionSuiteUpgradeResult {
    pub suite_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_after: Option<String>,
    pub cli_upgraded: bool,
    #[serde(default)]
    pub skills_updated: Vec<String>,
    #[serde(default)]
    pub skills_unchanged: Vec<String>,
    #[serde(default)]
    pub skills_added: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    pub status: CompanionSuiteStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CompanionSuiteOp {
    Check {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suite_id: Option<String>,
    },
    Upgrade {
        suite_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct CachedCheckEntry {
    latest_cli_version: Option<String>,
    cli_update_available: bool,
    skill_version: Option<String>,
    latest_skill_version: Option<String>,
    skill_update_available: bool,
    observed_cli_version: Option<String>,
    checked_at: i64,
    check_error: Option<String>,
}

#[derive(Debug, Clone)]
struct LocalCliProbe {
    installed: bool,
    path: Option<String>,
    version: Option<String>,
    probed_at: Instant,
}

static LOCAL_PROBE_CACHE: OnceLock<Mutex<HashMap<String, LocalCliProbe>>> = OnceLock::new();

fn probe_cache() -> &'static Mutex<HashMap<String, LocalCliProbe>> {
    LOCAL_PROBE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn invalidate_probe_cache(suite_id: &str) {
    if let Ok(mut cache) = probe_cache().lock() {
        cache.remove(suite_id);
    }
}

pub fn validate_suite_id(suite_id: &str) -> Result<&'static str> {
    match suite_id.trim() {
        SUITE_AGENTLY_MAIL => Ok(SUITE_AGENTLY_MAIL),
        SUITE_LARK_CLI => Ok(SUITE_LARK_CLI),
        SUITE_PLAYWRIGHT_CLI => Ok(SUITE_PLAYWRIGHT_CLI),
        SUITE_ZHIHU => Ok(SUITE_ZHIHU),
        other => bail!("unsupported companion suite {:?}", other),
    }
}

fn suite_display_name(suite_id: &str) -> &'static str {
    match suite_id {
        SUITE_AGENTLY_MAIL => "QQ Agent 邮箱",
        SUITE_LARK_CLI => "飞书 lark-cli",
        SUITE_PLAYWRIGHT_CLI => "Playwright CLI",
        SUITE_ZHIHU => "知乎开放平台",
        _ => "Unknown Suite",
    }
}

fn suite_cli_name(suite_id: &str) -> &'static str {
    match suite_id {
        SUITE_AGENTLY_MAIL => "agently-cli",
        SUITE_LARK_CLI => "lark-cli",
        SUITE_PLAYWRIGHT_CLI => "playwright-cli",
        SUITE_ZHIHU => "zhihu-cli",
        _ => "",
    }
}

fn suite_source_summary(suite_id: &str) -> &'static str {
    match suite_id {
        SUITE_AGENTLY_MAIL => "agent.qq.com (.well-known) + @tencent-qqmail/agently-cli",
        SUITE_LARK_CLI => "lark-cli 内置技能 + @larksuite/cli",
        SUITE_PLAYWRIGHT_CLI => "GitHub microsoft/playwright-cli + @playwright/cli",
        SUITE_ZHIHU => "developer-cdn.zhihu.com 官方 Manifest + zhihu-cli",
        _ => "",
    }
}

fn skill_matches_suite(suite_id: &str, skill: &SkillRecord) -> bool {
    let lower = skill.name.to_ascii_lowercase();
    match suite_id {
        SUITE_AGENTLY_MAIL => lower == "agently-mail",
        SUITE_LARK_CLI => lower.starts_with("lark-"),
        SUITE_PLAYWRIGHT_CLI => lower == "playwright-cli",
        SUITE_ZHIHU => lower == "zhihu",
        _ => false,
    }
}

// ── PATH / executable discovery & command execution ──

fn augmented_path_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    #[cfg(unix)]
    {
        if let Ok(zhihu_home) = std::env::var("ZHIHU_CLI_HOME") {
            let trimmed = zhihu_home.trim();
            if !trimmed.is_empty() {
                dirs.push(PathBuf::from(trimmed).join("current"));
            }
        }
        if let Some(home) = dirs::home_dir() {
            dirs.push(home.join(".local").join("bin"));
            #[cfg(target_os = "macos")]
            {
                dirs.push(
                    home.join("Library")
                        .join("Application Support")
                        .join("zhihu-cli")
                        .join("current"),
                );
                dirs.push(PathBuf::from("/opt/homebrew/bin"));
            }
            #[cfg(not(target_os = "macos"))]
            {
                let data_home = std::env::var("XDG_DATA_HOME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".local").join("share"));
                dirs.push(data_home.join("zhihu-cli").join("current"));
            }
            dirs.push(home.join(".npm-global").join("bin"));

            // Sort nvm node versions descending by semver so the newest installed
            // runtime is preferred when running inside a systemd service with minimal PATH.
            let nvm_versions = home.join(".nvm").join("versions").join("node");
            if let Ok(entries) = std::fs::read_dir(&nvm_versions) {
                let mut versioned: Vec<(Option<semver::Version>, String, PathBuf)> = entries
                    .flatten()
                    .filter_map(|entry| {
                        let bin = entry.path().join("bin");
                        if !bin.is_dir() {
                            return None;
                        }
                        let name = entry.file_name().to_string_lossy().to_string();
                        let parsed = semver::Version::parse(name.trim_start_matches('v')).ok();
                        Some((parsed, name, bin))
                    })
                    .collect();
                versioned.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
                for (_, _, bin) in versioned {
                    dirs.push(bin);
                }
            }
        }
    }

    #[cfg(windows)]
    {
        if let Ok(zhihu_home) = std::env::var("ZHIHU_CLI_HOME") {
            let trimmed = zhihu_home.trim();
            if !trimmed.is_empty() {
                dirs.push(PathBuf::from(trimmed).join("current"));
            }
        }
        if let Ok(appdata) = std::env::var("APPDATA") {
            dirs.push(PathBuf::from(&appdata).join("npm"));
        }
        if let Ok(local_appdata) = std::env::var("LOCALAPPDATA") {
            dirs.push(PathBuf::from(&local_appdata).join("zhihu-cli").join("current"));
        }
    }

    if let Some(existing) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&existing));
    }

    #[cfg(unix)]
    {
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/bin"));
    }

    let mut seen = HashSet::new();
    dirs.into_iter()
        .filter(|dir| !dir.as_os_str().is_empty() && seen.insert(dir.clone()))
        .collect()
}

fn augmented_path_env() -> std::ffi::OsString {
    let dirs = augmented_path_dirs();
    std::env::join_paths(&dirs).unwrap_or_else(|_| std::env::var_os("PATH").unwrap_or_default())
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_executable(name: &str) -> Option<PathBuf> {
    let dirs = augmented_path_dirs();
    #[cfg(windows)]
    let candidates = [
        format!("{name}.cmd"),
        format!("{name}.exe"),
        format!("{name}.bat"),
        name.to_string(),
    ];
    #[cfg(not(windows))]
    let candidates = [name.to_string()];

    for dir in dirs {
        for cand in &candidates {
            let full = dir.join(cand);
            if is_executable_file(&full) {
                return Some(full);
            }
        }
    }
    None
}

fn run_command(program: &Path, args: &[&str]) -> Result<Output> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("PATH", augmented_path_env())
        .env("LARKSUITE_CLI_NO_UPDATE_NOTIFIER", "1")
        .env("LARKSUITE_CLI_NO_SKILLS_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .env("CI", "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.output()
        .with_context(|| format!("failed to run {}", program.display()))
}

fn output_text(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stdout.trim().is_empty() {
        stderr.trim().to_string()
    } else if stderr.trim().is_empty() {
        stdout.trim().to_string()
    } else {
        format!("{}\n{}", stdout.trim(), stderr.trim())
    }
}

// ── Version parsing & comparison ──

/// Extracts a semver string from CLI output. Prefers a line that is a standalone
/// version (important for tools like `playwright-cli --version` that print an
/// ASCII update box containing `0.1.21 → 0.1.27` above the actual `0.1.21` line).
pub(crate) fn extract_semver_from_output(raw: &str) -> Option<String> {
    let trimmed_lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();

    // 1. Standalone version line (scan from bottom up so trailing version wins
    // over any update notice banner above it).
    for line in trimmed_lines.iter().rev() {
        let candidate = line.trim_start_matches('v');
        if semver::Version::parse(candidate).is_ok() {
            return Some(candidate.to_string());
        }
    }

    // 2. JSON envelope with `"version": "..."`
    if let Ok(json) = serde_json::from_str::<Value>(raw.trim()) {
        if let Some(v) = json.get("version").and_then(Value::as_str) {
            let candidate = v.trim().trim_start_matches('v');
            if semver::Version::parse(candidate).is_ok() {
                return Some(candidate.to_string());
            }
        }
    }

    // 3. Token scan (e.g. `agently-cli version 1.0.19`, `lark-cli version 1.0.97`)
    for line in &trimmed_lines {
        if line.contains('→') || line.contains("->") || line.contains("Update available") {
            continue;
        }
        for token in line.split_whitespace() {
            let cleaned = token
                .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-')
                .trim_start_matches('v');
            if semver::Version::parse(cleaned).is_ok() {
                return Some(cleaned.to_string());
            }
        }
    }

    None
}

pub(crate) fn is_newer_version(current: Option<&str>, latest: Option<&str>) -> bool {
    let Some(latest_raw) = latest.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(current_raw) = current.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let l = latest_raw.trim_start_matches('v');
    let c = current_raw.trim_start_matches('v');
    match (semver::Version::parse(l), semver::Version::parse(c)) {
        (Ok(lv), Ok(cv)) => lv > cv,
        _ => l != c,
    }
}

fn probe_cli_live(suite_id: &str) -> LocalCliProbe {
    let cli_name = suite_cli_name(suite_id);
    let Some(path) = find_executable(cli_name) else {
        return LocalCliProbe {
            installed: false,
            path: None,
            version: None,
            probed_at: Instant::now(),
        };
    };

    let args: &[&str] = match suite_id {
        SUITE_ZHIHU => &["version"],
        _ => &["--version"],
    };

    let version = run_command(&path, args).ok().and_then(|out| {
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        extract_semver_from_output(&stdout)
            .or_else(|| extract_semver_from_output(&String::from_utf8_lossy(&out.stderr)))
    });

    LocalCliProbe {
        installed: true,
        path: Some(path.to_string_lossy().to_string()),
        version,
        probed_at: Instant::now(),
    }
}

fn probe_cli_cached(suite_id: &str, force_refresh: bool) -> LocalCliProbe {
    if !force_refresh {
        if let Ok(cache) = probe_cache().lock() {
            if let Some(entry) = cache.get(suite_id) {
                if entry.probed_at.elapsed() < LOCAL_PROBE_TTL {
                    return entry.clone();
                }
            }
        }
    }
    let fresh = probe_cli_live(suite_id);
    if let Ok(mut cache) = probe_cache().lock() {
        cache.insert(suite_id.to_string(), fresh.clone());
    }
    fresh
}

// ── Persistent check cache in SQLite settings ──

fn read_check_cache(store: &SkillStore) -> HashMap<String, CachedCheckEntry> {
    store
        .get_setting(CHECK_CACHE_SETTING)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_check_cache(store: &SkillStore, cache: &HashMap<String, CachedCheckEntry>) {
    if let Ok(json) = serde_json::to_string(cache) {
        let _ = store.set_setting(CHECK_CACHE_SETTING, &json);
    }
}

// ── Local fast inspection (used by GET /v1/state and local list) ──

fn read_zhihu_local_manifest(skill: &SkillRecord) -> Option<(Option<String>, Option<String>)> {
    let manifest_path = Path::new(&skill.central_path).join("manifest.json");
    let raw = std::fs::read_to_string(manifest_path).ok()?;
    let json: Value = serde_json::from_str(&raw).ok()?;
    let version = json
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let url = json
        .get("cli")
        .and_then(|c| c.get("update_manifest_url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((version, url))
}

fn short_rev(rev: Option<&str>) -> Option<String> {
    rev.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(7).collect())
}

fn build_suite_status(
    suite_id: &str,
    matched_skills: &[SkillRecord],
    probe: &LocalCliProbe,
    cached: Option<&CachedCheckEntry>,
) -> CompanionSuiteStatus {
    let mut skill_names: Vec<String> = matched_skills.iter().map(|s| s.name.clone()).collect();
    skill_names.sort();

    let (local_skill_version, local_latest_skill_version, local_skill_update) = match suite_id {
        SUITE_PLAYWRIGHT_CLI => {
            if let Some(skill) = matched_skills.first() {
                (
                    short_rev(skill.source_revision.as_deref()),
                    short_rev(skill.remote_revision.as_deref()),
                    skill.update_status == "update_available",
                )
            } else {
                (None, None, false)
            }
        }
        SUITE_ZHIHU => {
            let local_ver = matched_skills
                .first()
                .and_then(read_zhihu_local_manifest)
                .and_then(|(v, _)| v);
            (local_ver, None, false)
        }
        _ => (None, None, false),
    };

    let mut latest_cli_version = None;
    let mut cli_update_available = false;
    let mut skill_version = local_skill_version;
    let mut latest_skill_version = local_latest_skill_version;
    let mut skill_update_available = local_skill_update;
    let mut checked_at = None;
    let mut check_error = None;

    if let Some(entry) = cached {
        // Re-evaluate update availability against the currently installed CLI version
        // so upgrading the CLI immediately clears stale badges even before re-checking.
        latest_cli_version = entry.latest_cli_version.clone();
        cli_update_available = match (&probe.version, &entry.latest_cli_version) {
            (Some(cur), Some(lat)) => is_newer_version(Some(cur), Some(lat)),
            (None, Some(_)) => true,
            _ => entry.cli_update_available && entry.observed_cli_version == probe.version,
        };
        if skill_version.is_none() {
            skill_version = entry.skill_version.clone();
        }
        if latest_skill_version.is_none() {
            latest_skill_version = entry.latest_skill_version.clone();
        }
        skill_update_available = match suite_id {
            SUITE_ZHIHU => {
                if let (Some(cur), Some(lat)) = (&skill_version, &latest_skill_version) {
                    is_newer_version(Some(cur), Some(lat))
                } else {
                    entry.skill_update_available
                }
            }
            SUITE_PLAYWRIGHT_CLI => local_skill_update,
            _ => entry.skill_update_available,
        };
        checked_at = Some(entry.checked_at);
        check_error = entry.check_error.clone();
    }

    CompanionSuiteStatus {
        id: suite_id.to_string(),
        display_name: suite_display_name(suite_id).to_string(),
        cli_name: suite_cli_name(suite_id).to_string(),
        cli_installed: probe.installed,
        cli_path: probe.path.clone(),
        cli_version: probe.version.clone(),
        latest_cli_version,
        cli_update_available,
        skill_names,
        skill_version,
        latest_skill_version,
        skill_update_available,
        source_summary: suite_source_summary(suite_id).to_string(),
        checked_at,
        check_error,
    }
}

/// Fast, zero-network inspection of all detected companion suites on this device.
/// Only includes suites that have at least one matching skill in the central
/// library (or an installed companion CLI binary).
pub fn inspect_companion_suites(store: &SkillStore) -> Result<Vec<CompanionSuiteStatus>> {
    inspect_companion_suites_inner(store, false)
}

fn inspect_companion_suites_inner(
    store: &SkillStore,
    force_probe: bool,
) -> Result<Vec<CompanionSuiteStatus>> {
    let all_skills = store.get_all_skills()?;
    let check_cache = read_check_cache(store);
    let mut suites = Vec::new();

    for &suite_id in ALL_SUITE_IDS {
        let matched: Vec<SkillRecord> = all_skills
            .iter()
            .filter(|s| skill_matches_suite(suite_id, s))
            .cloned()
            .collect();
        let probe = probe_cli_cached(suite_id, force_probe);
        if matched.is_empty() && !probe.installed {
            continue;
        }
        suites.push(build_suite_status(
            suite_id,
            &matched,
            &probe,
            check_cache.get(suite_id),
        ));
    }

    Ok(suites)
}

// ── Network helpers ──

fn https_client(proxy_url: Option<&str>, timeout_secs: u64) -> Result<Client> {
    let mut builder = Client::builder()
        .user_agent("skills-manager")
        .timeout(Duration::from_secs(timeout_secs))
        .https_only(true);
    if let Some(proxy) = proxy_url.filter(|s| !s.trim().is_empty()) {
        if let Ok(p) = reqwest::Proxy::all(proxy) {
            builder = builder.proxy(p);
        }
    }
    builder.build().context("failed to build HTTPS client")
}

fn query_npm_latest_version(pkg: &str, proxy_url: Option<&str>) -> Result<String> {
    // Prefer `npm view` first because it honors the user's configured npm
    // registry mirror (e.g. npmmirror.com in China).
    if let Some(npm) = find_executable("npm") {
        if let Ok(out) = run_command(&npm, &["view", pkg, "version"]) {
            if out.status.success() {
                if let Some(ver) = extract_semver_from_output(&String::from_utf8_lossy(&out.stdout))
                {
                    return Ok(ver);
                }
            }
        }
    }

    let client = https_client(proxy_url, 20)?;
    let url = format!("https://registry.npmjs.org/{pkg}/latest");
    let resp = client
        .get(&url)
        .send()
        .with_context(|| format!("failed to query npm registry for {pkg}"))?
        .error_for_status()
        .with_context(|| format!("npm registry returned error for {pkg}"))?;
    let bytes = well_known::read_limited(resp, MAX_MANIFEST_BYTES)?;
    let json: Value = serde_json::from_slice(&bytes)?;
    json.get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("npm registry payload for {pkg} is missing version"))
}

fn npm_install_global(pkg: &str) -> Result<String> {
    let npm = find_executable("npm")
        .ok_or_else(|| anyhow::anyhow!("npm executable not found on PATH or nvm"))?;
    let spec = format!("{pkg}@latest");
    let out = run_command(&npm, &["install", "-g", &spec])?;
    if !out.status.success() {
        bail!(
            "npm install -g {spec} failed (exit {:?}): {}",
            out.status.code(),
            output_text(&out)
        );
    }
    Ok(output_text(&out))
}

#[cfg(unix)]
fn npm_global_bin_path(bin_name: &str) -> Option<PathBuf> {
    let npm = find_executable("npm")?;
    let out = run_command(&npm, &["prefix", "-g"]).ok()?;
    if !out.status.success() {
        return None;
    }
    let prefix = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if prefix.is_empty() {
        return None;
    }
    let candidate = PathBuf::from(prefix).join("bin").join(bin_name);
    candidate.exists().then_some(candidate)
}

/// Ensures `~/.local/bin/<bin_name>` points to `<npm_prefix>/bin/<bin_name>` on Unix.
/// When `replace_regular_with_backup` is true (used for standalone `lark-cli`),
/// backs up an existing regular binary to `<bin_name>.bak-<prev_version>` before
/// atomically swapping in the symlink.
#[cfg(unix)]
fn sync_unix_local_bin_symlink(
    bin_name: &str,
    replace_regular_with_backup: bool,
    backup_suffix: Option<&str>,
) -> Option<String> {
    let home = dirs::home_dir()?;
    let local_bin = home.join(".local").join("bin");
    if !local_bin.is_dir() {
        return None;
    }
    let npm_bin = npm_global_bin_path(bin_name)?;
    let link_path = local_bin.join(bin_name);

    if let Ok(meta) = std::fs::symlink_metadata(&link_path) {
        if meta.file_type().is_symlink() {
            if std::fs::read_link(&link_path).ok().as_deref() == Some(npm_bin.as_path()) {
                return None;
            }
        } else if meta.is_file() {
            if !replace_regular_with_backup {
                return None;
            }
            let suffix = backup_suffix
                .map(|s| s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-').collect::<String>())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "prev".to_string());
            let backup_path = local_bin.join(format!("{bin_name}.bak-{suffix}"));
            if !backup_path.exists() {
                if let Err(err) = std::fs::copy(&link_path, &backup_path) {
                    return Some(format!(
                        "failed to back up {} before symlinking npm binary: {err}",
                        link_path.display()
                    ));
                }
            }
        } else {
            return None;
        }
    }

    let tmp_link = local_bin.join(format!(".{bin_name}.tmp-{}", uuid::Uuid::new_v4()));
    if let Err(err) = std::os::unix::fs::symlink(&npm_bin, &tmp_link) {
        return Some(format!(
            "failed to create symlink {} -> {}: {err}",
            link_path.display(),
            npm_bin.display()
        ));
    }
    if let Err(err) = std::fs::rename(&tmp_link, &link_path) {
        let _ = std::fs::remove_file(&tmp_link);
        return Some(format!(
            "failed to replace {} with symlink to {}: {err}",
            link_path.display(),
            npm_bin.display()
        ));
    }
    None
}

#[cfg(not(unix))]
fn sync_unix_local_bin_symlink(
    _bin_name: &str,
    _replace_regular_with_backup: bool,
    _backup_suffix: Option<&str>,
) -> Option<String> {
    None
}

// ── Atomic skill directory replacement helper ──

struct ReplacedSkillInfo {
    changed: bool,
}

#[allow(clippy::too_many_arguments)]
fn replace_central_skill_from_dir(
    store: &SkillStore,
    skill: &SkillRecord,
    source_dir: &Path,
    new_source_type: Option<&str>,
    new_source_ref: Option<&str>,
    new_source_ref_resolved: Option<&str>,
    new_revision: Option<&str>,
) -> Result<ReplacedSkillInfo> {
    let new_hash = content_hash::hash_directory(source_dir)?;
    let content_changed = skill.content_hash.as_deref() != Some(new_hash.as_str());
    let _lock = RepoLock::acquire_foreground("upgrade companion skill")?;

    let unedited = unedited_copies(store, skill).map_err(|e| anyhow::anyhow!(e.message))?;
    let description = if content_changed {
        let staged = staged_path_for(&skill.central_path).map_err(|e| anyhow::anyhow!(e.message))?;
        let install_res = installer::install_skill_dir_to_destination(source_dir, &skill.name, &staged)
            .inspect_err(|_| {
                let _ = std::fs::remove_dir_all(&staged);
            })?;
        swap_skill_directory(&staged, Path::new(&skill.central_path))
            .map_err(|e| anyhow::anyhow!(e.message))?;
        install_res.description
    } else {
        skill.description.clone()
    };

    let source_type = new_source_type.unwrap_or(&skill.source_type);
    let source_ref = new_source_ref.or(skill.source_ref.as_deref());
    let source_ref_resolved = new_source_ref_resolved.or(skill.source_ref_resolved.as_deref());
    let rev = new_revision.or(skill.source_revision.as_deref());

    store.update_skill_after_reinstall(
        &skill.id,
        &skill.name,
        description.as_deref(),
        source_type,
        source_ref,
        source_ref_resolved,
        skill.source_subpath.as_deref(),
        skill.source_branch.as_deref(),
        rev,
        rev,
        Some(&new_hash),
        "up_to_date",
    )?;
    if content_changed {
        let _ = resync_copy_targets(store, &skill.id, &unedited);
    }
    sync_metadata::write_all_from_db_unlocked(store)?;
    Ok(ReplacedSkillInfo {
        changed: content_changed,
    })
}

fn install_new_central_skill_from_dir(
    store: &SkillStore,
    skill_name: &str,
    source_dir: &Path,
    source_type: &str,
    source_ref: Option<&str>,
    source_ref_resolved: Option<&str>,
) -> Result<()> {
    let _lock = RepoLock::acquire_foreground("install new companion skill")?;
    let destination = central_repo::skills_dir().join(skill_name);
    let result = installer::install_skill_dir_to_destination(source_dir, skill_name, &destination)?;
    let metadata = InstallSourceMetadata {
        source_type: source_type.to_string(),
        source_ref: source_ref.map(str::to_string),
        source_ref_resolved: source_ref_resolved.map(str::to_string),
        source_subpath: None,
        source_branch: None,
        source_revision: None,
        remote_revision: None,
        update_status: "up_to_date".to_string(),
    };
    store_installed_skill_unlocked(store, &result, &metadata, None)
        .map_err(|e| anyhow::anyhow!(e.message))?;
    Ok(())
}

// ── Suite-specific Check implementations ──

fn check_agently_mail(
    matched: &[SkillRecord],
    probe: &LocalCliProbe,
    proxy_url: Option<&str>,
) -> CachedCheckEntry {
    let now = chrono::Utc::now().timestamp();
    let mut errors = Vec::new();

    let latest_cli = match query_npm_latest_version(AGENTLY_MAIL_NPM_PKG, proxy_url) {
        Ok(ver) => Some(ver),
        Err(err) => {
            errors.push(format!("CLI 检查失败: {err}"));
            None
        }
    };
    let cli_update = is_newer_version(probe.version.as_deref(), latest_cli.as_deref());

    let mut skill_update = false;
    if let Some(skill) = matched.first() {
        match well_known::download_site_skill(AGENTLY_MAIL_SITE_URL, proxy_url) {
            Ok(downloaded) => {
                if let Ok(remote_hash) = content_hash::hash_directory(&downloaded.skill_dir) {
                    skill_update = skill.content_hash.as_deref() != Some(remote_hash.as_str());
                }
                well_known::cleanup_temp(&downloaded.temp_dir);
            }
            Err(err) => errors.push(format!("Skill 检查失败: {err}")),
        }
    }

    CachedCheckEntry {
        latest_cli_version: latest_cli,
        cli_update_available: cli_update,
        skill_version: None,
        latest_skill_version: None,
        skill_update_available: skill_update,
        observed_cli_version: probe.version.clone(),
        checked_at: now,
        check_error: (!errors.is_empty()).then(|| errors.join("; ")),
    }
}

fn check_lark_cli(
    matched: &[SkillRecord],
    probe: &LocalCliProbe,
    proxy_url: Option<&str>,
) -> CachedCheckEntry {
    let now = chrono::Utc::now().timestamp();
    let mut errors = Vec::new();
    let mut latest_cli: Option<String> = None;
    let mut cli_update = false;
    let mut skills_in_sync = true;

    if let Some(cli_path) = probe.path.as_deref() {
        match run_command(Path::new(cli_path), &["update", "--check", "--json"]) {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                if let Ok(json) = serde_json::from_str::<Value>(stdout.trim()) {
                    latest_cli = json
                        .get("latest_version")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let action = json.get("action").and_then(Value::as_str).unwrap_or("");
                    cli_update = action == "update_available"
                        || is_newer_version(probe.version.as_deref(), latest_cli.as_deref());
                    if let Some(in_sync) = json
                        .get("skills_status")
                        .and_then(|s| s.get("in_sync"))
                        .and_then(Value::as_bool)
                    {
                        skills_in_sync = in_sync;
                    }
                } else {
                    errors.push("无法解析 lark-cli update --check --json 输出".to_string());
                }
            }
            Ok(out) => errors.push(format!("lark-cli 检查返回异常: {}", output_text(&out))),
            Err(err) => errors.push(format!("执行 lark-cli 失败: {err}")),
        }
    }

    if latest_cli.is_none() {
        match query_npm_latest_version(LARK_CLI_NPM_PKG, proxy_url) {
            Ok(ver) => {
                cli_update = is_newer_version(probe.version.as_deref(), Some(&ver));
                latest_cli = Some(ver);
            }
            Err(err) => errors.push(format!("npm 检查 @larksuite/cli 失败: {err}")),
        }
    }

    // When lark-cli itself has a newer release, its embedded skill bundle updates alongside it.
    let skill_update = cli_update || !skills_in_sync || matched.is_empty();

    CachedCheckEntry {
        latest_cli_version: latest_cli.clone(),
        cli_update_available: cli_update,
        skill_version: probe.version.clone(),
        latest_skill_version: latest_cli,
        skill_update_available: skill_update,
        observed_cli_version: probe.version.clone(),
        checked_at: now,
        check_error: (!errors.is_empty()).then(|| errors.join("; ")),
    }
}

fn check_playwright_cli(
    store: &SkillStore,
    matched: &[SkillRecord],
    probe: &LocalCliProbe,
    proxy_url: Option<&str>,
) -> CachedCheckEntry {
    let now = chrono::Utc::now().timestamp();
    let mut errors = Vec::new();

    let latest_cli = match query_npm_latest_version(PLAYWRIGHT_CLI_NPM_PKG, proxy_url) {
        Ok(ver) => Some(ver),
        Err(err) => {
            errors.push(format!("CLI 检查失败: {err}"));
            None
        }
    };
    let cli_update = is_newer_version(probe.version.as_deref(), latest_cli.as_deref());

    let mut skill_version = None;
    let mut latest_skill_version = None;
    let mut skill_update = false;

    if let Some(skill) = matched.first() {
        match skills::check_skill_update_internal(store, &skill.id, true, proxy_url) {
            Ok(dto) => {
                skill_version = short_rev(dto.source_revision.as_deref());
                latest_skill_version = short_rev(dto.remote_revision.as_deref());
                skill_update = dto.update_status == "update_available";
            }
            Err(err) => errors.push(format!("Git Skill 检查失败: {}", err.message)),
        }
    }

    CachedCheckEntry {
        latest_cli_version: latest_cli,
        cli_update_available: cli_update,
        skill_version,
        latest_skill_version,
        skill_update_available: skill_update,
        observed_cli_version: probe.version.clone(),
        checked_at: now,
        check_error: (!errors.is_empty()).then(|| errors.join("; ")),
    }
}

#[derive(Debug, Clone)]
struct ZhihuRemoteManifest {
    cli_latest_version: String,
    skill_latest_version: Option<String>,
    skill_url: Option<String>,
    skill_sha256: Option<String>,
    skill_size: Option<u64>,
}

fn validate_https_manifest_url(raw: &str) -> Result<reqwest::Url> {
    let parsed = reqwest::Url::parse(raw.trim()).context("invalid Zhihu manifest URL")?;
    if parsed.scheme() != "https" {
        bail!("Zhihu manifest URL must use HTTPS");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("Zhihu manifest URL must not contain credentials");
    }
    if parsed.host_str().is_none() {
        bail!("Zhihu manifest URL is missing a host");
    }
    Ok(parsed)
}

fn fetch_zhihu_manifest(manifest_url: &str, proxy_url: Option<&str>) -> Result<ZhihuRemoteManifest> {
    let url = validate_https_manifest_url(manifest_url)?;
    let client = https_client(proxy_url, 25)?;
    let resp = client
        .get(url.clone())
        .send()
        .with_context(|| format!("failed to fetch Zhihu manifest from {url}"))?
        .error_for_status()
        .with_context(|| format!("Zhihu manifest HTTP error from {url}"))?;
    let bytes = well_known::read_limited(resp, MAX_MANIFEST_BYTES)?;
    parse_zhihu_manifest_json(&bytes, &url)
}

fn parse_zhihu_manifest_json(bytes: &[u8], manifest_url: &reqwest::Url) -> Result<ZhihuRemoteManifest> {
    let json: Value = serde_json::from_slice(bytes).context("invalid Zhihu manifest JSON")?;
    if json.get("schema_version").and_then(Value::as_u64) != Some(1) {
        bail!("unsupported Zhihu manifest schema_version");
    }
    let cli_latest_version = json
        .get("cli")
        .and_then(|c| c.get("latest_version"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Zhihu manifest is missing cli.latest_version"))?
        .to_string();

    let skill_obj = json.get("skill");
    let skill_latest_version = skill_obj
        .and_then(|s| s.get("latest_version"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let skill_url = match skill_obj.and_then(|s| s.get("url")).and_then(Value::as_str) {
        Some(raw) if !raw.trim().is_empty() => {
            let parsed = reqwest::Url::parse(raw.trim()).context("invalid Zhihu skill URL")?;
            if parsed.scheme() != manifest_url.scheme()
                || parsed.host_str() != manifest_url.host_str()
                || parsed.port_or_known_default() != manifest_url.port_or_known_default()
            {
                bail!("Zhihu skill artifact host differs from manifest host");
            }
            Some(parsed.to_string())
        }
        _ => None,
    };
    let skill_sha256 = skill_obj
        .and_then(|s| s.get("sha256"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase());
    let skill_size = skill_obj.and_then(|s| s.get("size")).and_then(Value::as_u64);

    Ok(ZhihuRemoteManifest {
        cli_latest_version,
        skill_latest_version,
        skill_url,
        skill_sha256,
        skill_size,
    })
}

fn check_zhihu(
    matched: &[SkillRecord],
    probe: &LocalCliProbe,
    proxy_url: Option<&str>,
) -> CachedCheckEntry {
    let now = chrono::Utc::now().timestamp();
    let (local_skill_ver, manifest_url) = matched
        .first()
        .and_then(read_zhihu_local_manifest)
        .unwrap_or((None, None));

    let Some(manifest_url) = manifest_url else {
        return CachedCheckEntry {
            latest_cli_version: None,
            cli_update_available: false,
            skill_version: local_skill_ver,
            latest_skill_version: None,
            skill_update_available: false,
            observed_cli_version: probe.version.clone(),
            checked_at: now,
            check_error: Some("zhihu/manifest.json 缺少 cli.update_manifest_url".to_string()),
        };
    };

    match fetch_zhihu_manifest(&manifest_url, proxy_url) {
        Ok(remote) => {
            let cli_update =
                is_newer_version(probe.version.as_deref(), Some(&remote.cli_latest_version));
            let skill_update = is_newer_version(
                local_skill_ver.as_deref(),
                remote.skill_latest_version.as_deref(),
            );
            CachedCheckEntry {
                latest_cli_version: Some(remote.cli_latest_version),
                cli_update_available: cli_update,
                skill_version: local_skill_ver,
                latest_skill_version: remote.skill_latest_version,
                skill_update_available: skill_update,
                observed_cli_version: probe.version.clone(),
                checked_at: now,
                check_error: None,
            }
        }
        Err(err) => CachedCheckEntry {
            latest_cli_version: None,
            cli_update_available: false,
            skill_version: local_skill_ver,
            latest_skill_version: None,
            skill_update_available: false,
            observed_cli_version: probe.version.clone(),
            checked_at: now,
            check_error: Some(format!("知乎官方 Manifest 检查失败: {err}")),
        },
    }
}

/// Checks one or all detected companion suites against their official upstreams
/// and persists the results in SQLite so subsequent `/v1/state` polls preserve them.
pub fn check_companion_suites(
    store: &SkillStore,
    suite_id: Option<&str>,
    proxy_url: Option<&str>,
) -> Result<Vec<CompanionSuiteStatus>> {
    let target_ids: Vec<&'static str> = match suite_id {
        Some(id) => vec![validate_suite_id(id)?],
        None => ALL_SUITE_IDS.to_vec(),
    };

    let all_skills = store.get_all_skills()?;
    let mut cache = read_check_cache(store);

    for &id in &target_ids {
        let matched: Vec<SkillRecord> = all_skills
            .iter()
            .filter(|s| skill_matches_suite(id, s))
            .cloned()
            .collect();
        let probe = probe_cli_cached(id, true);
        if matched.is_empty() && !probe.installed {
            continue;
        }
        let entry = match id {
            SUITE_AGENTLY_MAIL => check_agently_mail(&matched, &probe, proxy_url),
            SUITE_LARK_CLI => check_lark_cli(&matched, &probe, proxy_url),
            SUITE_PLAYWRIGHT_CLI => check_playwright_cli(store, &matched, &probe, proxy_url),
            SUITE_ZHIHU => check_zhihu(&matched, &probe, proxy_url),
            _ => continue,
        };
        cache.insert(id.to_string(), entry);
    }

    write_check_cache(store, &cache);
    inspect_companion_suites_inner(store, false)
}

// ── Suite-specific Upgrade implementations ──

fn extract_lark_embedded_skills(cli_path: &Path) -> Result<BTreeMap<String, tempfile::TempDir>> {
    let list_out = run_command(cli_path, &["skills", "list"])?;
    if !list_out.status.success() {
        bail!(
            "lark-cli skills list failed: {}",
            output_text(&list_out)
        );
    }
    let list_json: Value = serde_json::from_slice(&list_out.stdout)
        .context("invalid JSON from lark-cli skills list")?;
    let skills = list_json
        .get("skills")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("lark-cli skills list missing skills array"))?;

    let mut extracted = BTreeMap::new();
    for entry in skills {
        let Some(name) = entry.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !name.starts_with("lark-")
            || name.contains('/')
            || name.contains('\\')
            || name.contains("..")
        {
            continue;
        }

        let mut file_paths = Vec::new();
        collect_lark_skill_paths(cli_path, name, 0, &mut file_paths)?;
        if file_paths.is_empty() {
            continue;
        }

        let temp = tempfile::Builder::new()
            .prefix("skills-manager-lark-")
            .tempdir()?;
        for full_rel in file_paths {
            let Some(within_skill) = full_rel.strip_prefix(&format!("{name}/")) else {
                continue;
            };
            let safe_rel = well_known::safe_relative_path(within_skill)?;
            let read_out = run_command(cli_path, &["skills", "read", &full_rel, "--json"])?;
            if !read_out.status.success() {
                bail!(
                    "lark-cli skills read {full_rel} failed: {}",
                    output_text(&read_out)
                );
            }
            let read_json: Value = serde_json::from_slice(&read_out.stdout)
                .with_context(|| format!("invalid JSON from lark-cli skills read {full_rel}"))?;
            let content = read_json
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    anyhow::anyhow!("lark-cli skills read {full_rel} missing content")
                })?;
            let dest = temp.path().join(safe_rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&dest, content.as_bytes())?;
        }
        if temp.path().join("SKILL.md").is_file() {
            extracted.insert(name.to_string(), temp);
        }
    }
    Ok(extracted)
}

fn collect_lark_skill_paths(
    cli_path: &Path,
    rel_path: &str,
    depth: usize,
    out: &mut Vec<String>,
) -> Result<()> {
    if depth > MAX_LARK_WALK_DEPTH || out.len() >= MAX_LARK_SKILL_FILES {
        return Ok(());
    }
    let list_out = run_command(cli_path, &["skills", "list", rel_path])?;
    if !list_out.status.success() {
        bail!(
            "lark-cli skills list {rel_path} failed: {}",
            output_text(&list_out)
        );
    }
    let json: Value = serde_json::from_slice(&list_out.stdout)
        .with_context(|| format!("invalid JSON from lark-cli skills list {rel_path}"))?;
    let Some(entries) = json.get("entries").and_then(Value::as_array) else {
        return Ok(());
    };
    for item in entries {
        let Some(path) = item.get("path").and_then(Value::as_str) else {
            continue;
        };
        let is_dir = item.get("is_dir").and_then(Value::as_bool).unwrap_or(false);
        if is_dir {
            collect_lark_skill_paths(cli_path, path, depth + 1, out)?;
        } else {
            out.push(path.to_string());
            if out.len() >= MAX_LARK_SKILL_FILES {
                break;
            }
        }
    }
    Ok(())
}

fn resolve_zhihu_extracted_root(extract_dir: &Path) -> Result<PathBuf> {
    if extract_dir.join("SKILL.md").is_file() {
        return Ok(extract_dir.to_path_buf());
    }
    let named = extract_dir.join("zhihu");
    if named.join("SKILL.md").is_file() {
        return Ok(named);
    }
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(extract_dir)?.flatten() {
        if entry.path().is_dir() && entry.path().join("SKILL.md").is_file() {
            dirs.push(entry.path());
        }
    }
    if dirs.len() == 1 {
        return Ok(dirs.remove(0));
    }
    bail!("extracted Zhihu skill archive is missing SKILL.md");
}

#[cfg(unix)]
fn mark_shell_scripts_executable(skill_dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let scripts_dir = skill_dir.join("scripts");
    let Ok(entries) = std::fs::read_dir(scripts_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("sh") {
            if let Ok(meta) = std::fs::metadata(&path) {
                let mut perms = meta.permissions();
                perms.set_mode(perms.mode() | 0o755);
                let _ = std::fs::set_permissions(&path, perms);
            }
        }
    }
}

#[cfg(not(unix))]
fn mark_shell_scripts_executable(_skill_dir: &Path) {}

fn extract_zhihu_skill_zip(
    bytes: &[u8],
    expected_size: Option<u64>,
    expected_sha256: Option<&str>,
) -> Result<(tempfile::TempDir, PathBuf)> {
    if let Some(size) = expected_size {
        if bytes.len() as u64 != size {
            bail!(
                "Zhihu skill archive size mismatch: expected {size} bytes, got {}",
                bytes.len()
            );
        }
    }
    if let Some(sha) = expected_sha256 {
        well_known::verify_digest(bytes, &format!("sha256:{sha}"))?;
    }
    let temp = tempfile::Builder::new()
        .prefix("skills-manager-zhihu-")
        .tempdir()?;
    well_known::extract_zip(bytes, temp.path())?;
    let root = resolve_zhihu_extracted_root(temp.path())?;
    mark_shell_scripts_executable(&root);
    Ok((temp, root))
}

fn upgrade_agently_mail(
    store: &SkillStore,
    proxy_url: Option<&str>,
) -> Result<CompanionSuiteUpgradeResult> {
    let before = probe_cli_live(SUITE_AGENTLY_MAIL);
    let mut warnings = Vec::new();
    let mut skills_updated = Vec::new();
    let mut skills_unchanged = Vec::new();
    let mut skills_added = Vec::new();

    npm_install_global(AGENTLY_MAIL_NPM_PKG)?;
    if let Some(warn) = sync_unix_local_bin_symlink("agently-cli", false, None) {
        warnings.push(warn);
    }
    invalidate_probe_cache(SUITE_AGENTLY_MAIL);
    let after = probe_cli_cached(SUITE_AGENTLY_MAIL, true);

    let downloaded = well_known::download_site_skill(AGENTLY_MAIL_SITE_URL, proxy_url)?;
    let skill_res = (|| -> Result<()> {
        let all = store.get_all_skills()?;
        if let Some(existing) = all.into_iter().find(|s| skill_matches_suite(SUITE_AGENTLY_MAIL, s))
        {
            let info = replace_central_skill_from_dir(
                store,
                &existing,
                &downloaded.skill_dir,
                Some("well-known"),
                Some(AGENTLY_MAIL_SITE_URL),
                Some(&downloaded.resolved_url),
                downloaded.revision.as_deref(),
            )?;
            if info.changed {
                skills_updated.push(existing.name);
            } else {
                skills_unchanged.push(existing.name);
            }
        } else {
            install_new_central_skill_from_dir(
                store,
                "agently-mail",
                &downloaded.skill_dir,
                "well-known",
                Some(AGENTLY_MAIL_SITE_URL),
                Some(&downloaded.resolved_url),
            )?;
            skills_added.push("agently-mail".to_string());
        }
        Ok(())
    })();
    well_known::cleanup_temp(&downloaded.temp_dir);
    skill_res?;

    let mut cache = read_check_cache(store);
    cache.insert(
        SUITE_AGENTLY_MAIL.to_string(),
        CachedCheckEntry {
            latest_cli_version: after.version.clone(),
            cli_update_available: false,
            skill_version: None,
            latest_skill_version: None,
            skill_update_available: false,
            observed_cli_version: after.version.clone(),
            checked_at: chrono::Utc::now().timestamp(),
            check_error: None,
        },
    );
    write_check_cache(store, &cache);

    let matched: Vec<SkillRecord> = store
        .get_all_skills()?
        .into_iter()
        .filter(|s| skill_matches_suite(SUITE_AGENTLY_MAIL, s))
        .collect();
    let status = build_suite_status(
        SUITE_AGENTLY_MAIL,
        &matched,
        &after,
        cache.get(SUITE_AGENTLY_MAIL),
    );
    let cli_upgraded = before.version != after.version && after.version.is_some();

    Ok(CompanionSuiteUpgradeResult {
        suite_id: SUITE_AGENTLY_MAIL.to_string(),
        cli_before: before.version,
        cli_after: after.version,
        cli_upgraded,
        skills_updated,
        skills_unchanged,
        skills_added,
        warnings,
        status,
    })
}

fn upgrade_lark_cli(
    store: &SkillStore,
    proxy_url: Option<&str>,
) -> Result<CompanionSuiteUpgradeResult> {
    let before = probe_cli_live(SUITE_LARK_CLI);
    let mut warnings = Vec::new();
    let mut skills_updated = Vec::new();
    let mut skills_unchanged = Vec::new();
    let mut skills_added = Vec::new();

    npm_install_global(LARK_CLI_NPM_PKG)?;
    if let Some(warn) =
        sync_unix_local_bin_symlink("lark-cli", true, before.version.as_deref())
    {
        warnings.push(warn);
    }
    invalidate_probe_cache(SUITE_LARK_CLI);
    let after = probe_cli_cached(SUITE_LARK_CLI, true);

    let existing_by_name: HashMap<String, SkillRecord> = store
        .get_all_skills()?
        .into_iter()
        .filter(|s| skill_matches_suite(SUITE_LARK_CLI, s))
        .map(|s| (s.name.clone(), s))
        .collect();

    let embedded_result = after
        .path
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("lark-cli binary not found after upgrade"))
        .and_then(|p| extract_lark_embedded_skills(Path::new(p)));

    match embedded_result {
        Ok(extracted_map) if !extracted_map.is_empty() => {
            for (skill_name, temp_dir) in extracted_map {
                let site_url = format!("https://skills.sh/site/open.feishu.cn/{skill_name}");
                if let Some(existing) = existing_by_name.get(&skill_name) {
                    let info = replace_central_skill_from_dir(
                        store,
                        existing,
                        temp_dir.path(),
                        None,
                        None,
                        None,
                        after.version.as_deref(),
                    )?;
                    if info.changed {
                        skills_updated.push(skill_name);
                    } else {
                        skills_unchanged.push(skill_name);
                    }
                } else {
                    install_new_central_skill_from_dir(
                        store,
                        &skill_name,
                        temp_dir.path(),
                        "well-known",
                        Some(&site_url),
                        None,
                    )?;
                    skills_added.push(skill_name);
                }
            }
        }
        Ok(_) | Err(_) => {
            warnings.push(
                "未能从 lark-cli 内置包读取技能，已回退至 open.feishu.cn/.well-known 同步"
                    .to_string(),
            );
            for (skill_name, existing) in &existing_by_name {
                let site_url = format!("https://skills.sh/site/open.feishu.cn/{skill_name}");
                match well_known::download_site_skill(&site_url, proxy_url) {
                    Ok(downloaded) => {
                        let res = replace_central_skill_from_dir(
                            store,
                            existing,
                            &downloaded.skill_dir,
                            Some("well-known"),
                            Some(&site_url),
                            Some(&downloaded.resolved_url),
                            downloaded.revision.as_deref(),
                        );
                        well_known::cleanup_temp(&downloaded.temp_dir);
                        match res {
                            Ok(info) if info.changed => skills_updated.push(skill_name.clone()),
                            Ok(_) => skills_unchanged.push(skill_name.clone()),
                            Err(err) => warnings.push(format!("{skill_name}: {err}")),
                        }
                    }
                    Err(err) => warnings.push(format!("{skill_name}: {err}")),
                }
            }
        }
    }

    skills_updated.sort();
    skills_unchanged.sort();
    skills_added.sort();

    let mut cache = read_check_cache(store);
    cache.insert(
        SUITE_LARK_CLI.to_string(),
        CachedCheckEntry {
            latest_cli_version: after.version.clone(),
            cli_update_available: false,
            skill_version: after.version.clone(),
            latest_skill_version: after.version.clone(),
            skill_update_available: false,
            observed_cli_version: after.version.clone(),
            checked_at: chrono::Utc::now().timestamp(),
            check_error: None,
        },
    );
    write_check_cache(store, &cache);

    let matched: Vec<SkillRecord> = store
        .get_all_skills()?
        .into_iter()
        .filter(|s| skill_matches_suite(SUITE_LARK_CLI, s))
        .collect();
    let status = build_suite_status(SUITE_LARK_CLI, &matched, &after, cache.get(SUITE_LARK_CLI));
    let cli_upgraded = before.version != after.version && after.version.is_some();

    Ok(CompanionSuiteUpgradeResult {
        suite_id: SUITE_LARK_CLI.to_string(),
        cli_before: before.version,
        cli_after: after.version,
        cli_upgraded,
        skills_updated,
        skills_unchanged,
        skills_added,
        warnings,
        status,
    })
}

fn upgrade_playwright_cli(
    store: &SkillStore,
    proxy_url: Option<&str>,
) -> Result<CompanionSuiteUpgradeResult> {
    let before = probe_cli_live(SUITE_PLAYWRIGHT_CLI);
    let mut warnings = Vec::new();
    let mut skills_updated = Vec::new();
    let mut skills_unchanged = Vec::new();

    npm_install_global(PLAYWRIGHT_CLI_NPM_PKG)?;
    if let Some(warn) = sync_unix_local_bin_symlink("playwright-cli", false, None) {
        warnings.push(warn);
    }
    invalidate_probe_cache(SUITE_PLAYWRIGHT_CLI);
    let after = probe_cli_cached(SUITE_PLAYWRIGHT_CLI, true);

    let existing = store
        .get_all_skills()?
        .into_iter()
        .find(|s| skill_matches_suite(SUITE_PLAYWRIGHT_CLI, s));

    let mut skill_version = None;
    let mut latest_skill_version = None;
    let mut skill_update_available = false;

    if let Some(skill) = existing {
        if matches!(skill.source_type.as_str(), "git" | "skillssh") {
            match skills::update_git_skill_internal(store, &skill.id, proxy_url, None, None) {
                Ok(res) => {
                    skill_version = short_rev(res.skill.source_revision.as_deref());
                    latest_skill_version = short_rev(res.skill.remote_revision.as_deref());
                    if !res.pending_removals.is_empty() {
                        skill_update_available = true;
                        warnings.push(format!(
                            "playwright-cli 技能更新将删除 {} 个文件，已暂停替换请手动确认",
                            res.pending_removals.len()
                        ));
                    } else if res.content_changed {
                        skills_updated.push(skill.name);
                    } else {
                        skills_unchanged.push(skill.name);
                    }
                }
                Err(err) => {
                    skill_update_available = true;
                    warnings.push(format!("playwright-cli Git 技能更新失败: {}", err.message));
                }
            }
        } else {
            warnings.push(
                "playwright-cli 当前为本地技能来源，仅已完成 @playwright/cli 升级".to_string(),
            );
            skills_unchanged.push(skill.name);
        }
    }

    let mut cache = read_check_cache(store);
    cache.insert(
        SUITE_PLAYWRIGHT_CLI.to_string(),
        CachedCheckEntry {
            latest_cli_version: after.version.clone(),
            cli_update_available: false,
            skill_version,
            latest_skill_version,
            skill_update_available,
            observed_cli_version: after.version.clone(),
            checked_at: chrono::Utc::now().timestamp(),
            check_error: None,
        },
    );
    write_check_cache(store, &cache);

    let matched: Vec<SkillRecord> = store
        .get_all_skills()?
        .into_iter()
        .filter(|s| skill_matches_suite(SUITE_PLAYWRIGHT_CLI, s))
        .collect();
    let status = build_suite_status(
        SUITE_PLAYWRIGHT_CLI,
        &matched,
        &after,
        cache.get(SUITE_PLAYWRIGHT_CLI),
    );
    let cli_upgraded = before.version != after.version && after.version.is_some();

    Ok(CompanionSuiteUpgradeResult {
        suite_id: SUITE_PLAYWRIGHT_CLI.to_string(),
        cli_before: before.version,
        cli_after: after.version,
        cli_upgraded,
        skills_updated,
        skills_unchanged,
        skills_added: Vec::new(),
        warnings,
        status,
    })
}

fn upgrade_zhihu(
    store: &SkillStore,
    proxy_url: Option<&str>,
) -> Result<CompanionSuiteUpgradeResult> {
    let before = probe_cli_live(SUITE_ZHIHU);
    let mut warnings = Vec::new();
    let mut skills_updated = Vec::new();
    let mut skills_unchanged = Vec::new();

    let existing = store
        .get_all_skills()?
        .into_iter()
        .find(|s| skill_matches_suite(SUITE_ZHIHU, s))
        .ok_or_else(|| anyhow::anyhow!("中央技能库中未找到 zhihu 技能"))?;

    let (_, manifest_url) = read_zhihu_local_manifest(&existing)
        .ok_or_else(|| anyhow::anyhow!("无法读取 zhihu/manifest.json"))?;
    let manifest_url = manifest_url
        .ok_or_else(|| anyhow::anyhow!("zhihu/manifest.json 缺少 cli.update_manifest_url"))?;
    let remote = fetch_zhihu_manifest(&manifest_url, proxy_url)?;

    // Step 1: upgrade zhihu-cli first so min_cli_version is satisfied before updating skill files.
    if let Some(cli_path) = before.path.as_deref() {
        let out = run_command(Path::new(cli_path), &["upgrade"])?;
        if !out.status.success() {
            bail!(
                "zhihu-cli upgrade failed (exit {:?}): {}",
                out.status.code(),
                output_text(&out)
            );
        }
    } else {
        #[cfg(unix)]
        {
            let setup_sh = Path::new(&existing.central_path).join("scripts").join("setup.sh");
            if setup_sh.is_file() {
                let setup_str = setup_sh.to_string_lossy();
                let out = run_command(Path::new("/bin/sh"), &[setup_str.as_ref()])?;
                if !out.status.success() {
                    bail!("zhihu scripts/setup.sh failed: {}", output_text(&out));
                }
            } else {
                warnings.push("未找到 zhihu-cli 或 scripts/setup.sh，跳过 CLI 安装".to_string());
            }
        }
        #[cfg(windows)]
        {
            let setup_ps1 = Path::new(&existing.central_path).join("scripts").join("setup.ps1");
            if setup_ps1.is_file() {
                let setup_str = setup_ps1.to_string_lossy();
                let out = run_command(
                    Path::new("powershell.exe"),
                    &[
                        "-NoProfile",
                        "-ExecutionPolicy",
                        "Bypass",
                        "-File",
                        setup_str.as_ref(),
                    ],
                )?;
                if !out.status.success() {
                    bail!("zhihu scripts/setup.ps1 failed: {}", output_text(&out));
                }
            } else {
                warnings.push("未找到 zhihu-cli 或 scripts/setup.ps1，跳过 CLI 安装".to_string());
            }
        }
    }

    invalidate_probe_cache(SUITE_ZHIHU);
    let after = probe_cli_cached(SUITE_ZHIHU, true);

    // Step 2: download & verify official skill zip archive if manifest declares one.
    if let Some(skill_url) = remote.skill_url.as_deref() {
        let client = https_client(proxy_url, 60)?;
        let resp = client
            .get(skill_url)
            .send()
            .with_context(|| format!("failed to download Zhihu skill from {skill_url}"))?
            .error_for_status()
            .with_context(|| format!("Zhihu skill HTTP error from {skill_url}"))?;
        let bytes = well_known::read_limited(resp, well_known::MAX_DOWNLOAD_BYTES)?;
        let (_temp_dir, skill_root) = extract_zhihu_skill_zip(
            &bytes,
            remote.skill_size,
            remote.skill_sha256.as_deref(),
        )?;
        let info = replace_central_skill_from_dir(
            store,
            &existing,
            &skill_root,
            None,
            None,
            Some(&manifest_url),
            remote.skill_latest_version.as_deref(),
        )?;
        if info.changed {
            skills_updated.push(existing.name.clone());
        } else {
            skills_unchanged.push(existing.name.clone());
        }
    } else {
        skills_unchanged.push(existing.name.clone());
    }

    let updated_skill_ver = store
        .get_skill_by_id(&existing.id)?
        .as_ref()
        .and_then(read_zhihu_local_manifest)
        .and_then(|(v, _)| v);

    let mut cache = read_check_cache(store);
    cache.insert(
        SUITE_ZHIHU.to_string(),
        CachedCheckEntry {
            latest_cli_version: Some(remote.cli_latest_version),
            cli_update_available: false,
            skill_version: updated_skill_ver.clone(),
            latest_skill_version: remote.skill_latest_version.or(updated_skill_ver),
            skill_update_available: false,
            observed_cli_version: after.version.clone(),
            checked_at: chrono::Utc::now().timestamp(),
            check_error: None,
        },
    );
    write_check_cache(store, &cache);

    let matched: Vec<SkillRecord> = store
        .get_all_skills()?
        .into_iter()
        .filter(|s| skill_matches_suite(SUITE_ZHIHU, s))
        .collect();
    let status = build_suite_status(SUITE_ZHIHU, &matched, &after, cache.get(SUITE_ZHIHU));
    let cli_upgraded = before.version != after.version && after.version.is_some();

    Ok(CompanionSuiteUpgradeResult {
        suite_id: SUITE_ZHIHU.to_string(),
        cli_before: before.version,
        cli_after: after.version,
        cli_upgraded,
        skills_updated,
        skills_unchanged,
        skills_added: Vec::new(),
        warnings,
        status,
    })
}

/// Executes an allowlisted companion suite upgrade (CLI + central library skills).
pub fn upgrade_companion_suite(
    store: &SkillStore,
    suite_id: &str,
    proxy_url: Option<&str>,
) -> Result<CompanionSuiteUpgradeResult> {
    let valid_id = validate_suite_id(suite_id)?;
    let res = match valid_id {
        SUITE_AGENTLY_MAIL => upgrade_agently_mail(store, proxy_url),
        SUITE_LARK_CLI => upgrade_lark_cli(store, proxy_url),
        SUITE_PLAYWRIGHT_CLI => upgrade_playwright_cli(store, proxy_url),
        SUITE_ZHIHU => upgrade_zhihu(store, proxy_url),
        _ => bail!("unsupported companion suite {:?}", suite_id),
    };

    match &res {
        Ok(outcome) => {
            store.log_audit(
                AuditDraft::new("companion_suite.upgrade")
                    .ok()
                    .detail(format!(
                        "suite={} cli={:?}->{:?} updated={} added={} unchanged={}",
                        valid_id,
                        outcome.cli_before,
                        outcome.cli_after,
                        outcome.skills_updated.len(),
                        outcome.skills_added.len(),
                        outcome.skills_unchanged.len(),
                    )),
            );
        }
        Err(err) => {
            store.log_audit(
                AuditDraft::new("companion_suite.upgrade")
                    .fail(format!("suite={valid_id}: {err:#}")),
            );
        }
    }

    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    #[test]
    fn validates_allowlisted_suite_ids_only() {
        for valid in ALL_SUITE_IDS {
            assert_eq!(validate_suite_id(valid).unwrap(), *valid);
        }
        for bad in ["", "unknown", "zhihu; rm -rf /", "../agently_mail", "AGently_Mail"] {
            assert!(validate_suite_id(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn extracts_semver_accurately_from_cli_banners_and_json() {
        let playwright_banner = r#"
╔════════════════════════════════════════════════════════════════════╗
║ Update available for @playwright/cli: 0.1.21 → 0.1.27              ║
║ Run `npm install -g @playwright/cli@latest` (global) to update.    ║
╚════════════════════════════════════════════════════════════════════╝

0.1.21
"#;
        assert_eq!(
            extract_semver_from_output(playwright_banner).as_deref(),
            Some("0.1.21")
        );
        assert_eq!(
            extract_semver_from_output("agently-cli version 1.0.19\n").as_deref(),
            Some("1.0.19")
        );
        assert_eq!(
            extract_semver_from_output("lark-cli version 1.0.97").as_deref(),
            Some("1.0.97")
        );
        assert_eq!(
            extract_semver_from_output(
                r#"{"name":"zhihu-cli","version":"0.6.0","os":"linux","arch":"amd64"}"#
            )
            .as_deref(),
            Some("0.6.0")
        );
    }

    #[test]
    fn compares_semver_versions() {
        assert!(is_newer_version(Some("0.1.21"), Some("0.1.27")));
        assert!(is_newer_version(Some("1.0.97"), Some("1.0.102")));
        assert!(is_newer_version(Some("0.6.0"), Some("0.8.0")));
        assert!(!is_newer_version(Some("1.0.19"), Some("1.0.19")));
        assert!(!is_newer_version(Some("1.0.102"), Some("1.0.97")));
        assert!(is_newer_version(None, Some("1.0.0")));
        assert!(!is_newer_version(Some("1.0.0"), None));
    }

    #[test]
    fn parses_zhihu_manifest_and_enforces_same_host() {
        let manifest_url =
            reqwest::Url::parse("https://developer-cdn.zhihu.com/zhihu-cli/releases/stable/manifest.json")
                .unwrap();
        let sha = "a".repeat(64);
        let good = serde_json::json!({
            "schema_version": 1,
            "cli": { "latest_version": "0.8.0" },
            "skill": {
                "latest_version": "0.8.1",
                "url": "https://developer-cdn.zhihu.com/zhihu-cli/releases/stable/skill/0.8.1/zhihu.zip",
                "sha256": sha,
                "size": 1234
            }
        });
        let parsed =
            parse_zhihu_manifest_json(good.to_string().as_bytes(), &manifest_url).unwrap();
        assert_eq!(parsed.cli_latest_version, "0.8.0");
        assert_eq!(parsed.skill_latest_version.as_deref(), Some("0.8.1"));
        assert_eq!(parsed.skill_size, Some(1234));

        let evil = serde_json::json!({
            "schema_version": 1,
            "cli": { "latest_version": "0.8.0" },
            "skill": {
                "latest_version": "0.8.1",
                "url": "https://evil.example.com/zhihu.zip",
                "sha256": sha,
                "size": 1234
            }
        });
        assert!(parse_zhihu_manifest_json(evil.to_string().as_bytes(), &manifest_url).is_err());
    }

    #[test]
    fn extracts_verified_zhihu_skill_zip_with_nested_root_and_rejects_bad_sha() {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file("zhihu/SKILL.md", SimpleFileOptions::default())
            .unwrap();
        writer
            .write_all(b"---\nname: zhihu\ndescription: updated\n---\n")
            .unwrap();
        writer
            .start_file("zhihu/manifest.json", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(br#"{"version":"0.8.1"}"#).unwrap();
        writer
            .start_file("zhihu/scripts/setup.sh", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"#!/bin/sh\necho ok\n").unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let sha = format!("{:x}", Sha256::digest(&bytes));

        assert!(extract_zhihu_skill_zip(&bytes, Some(bytes.len() as u64 + 1), Some(&sha)).is_err());
        assert!(extract_zhihu_skill_zip(&bytes, Some(bytes.len() as u64), Some(&"0".repeat(64))).is_err());

        let (_tmp, root) =
            extract_zhihu_skill_zip(&bytes, Some(bytes.len() as u64), Some(&sha)).unwrap();
        assert!(root.join("SKILL.md").is_file());
        assert!(root.join("manifest.json").is_file());
        assert!(root.join("scripts/setup.sh").is_file());
    }

    #[test]
    fn cached_cli_update_clears_automatically_once_installed_version_catches_up() {
        let probe = LocalCliProbe {
            installed: true,
            path: Some("/usr/local/bin/lark-cli".to_string()),
            version: Some("1.0.102".to_string()),
            probed_at: Instant::now(),
        };
        let cached = CachedCheckEntry {
            latest_cli_version: Some("1.0.102".to_string()),
            cli_update_available: true,
            skill_version: Some("1.0.97".to_string()),
            latest_skill_version: Some("1.0.102".to_string()),
            skill_update_available: false,
            observed_cli_version: Some("1.0.97".to_string()),
            checked_at: 1000,
            check_error: None,
        };
        let status = build_suite_status(SUITE_LARK_CLI, &[], &probe, Some(&cached));
        assert!(!status.cli_update_available);
        assert_eq!(status.cli_version.as_deref(), Some("1.0.102"));
        assert_eq!(status.latest_cli_version.as_deref(), Some("1.0.102"));
    }
}
