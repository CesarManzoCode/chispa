//! `chispa serve` configuration (vault/CONTRACT.md §14): a JSON file whose
//! keys are all optional. Keys that later sprints implement are ignored for
//! now.

use std::path::Path;

use serde::Deserialize;

use crate::alerts::AlertRule;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub listen: String,
    pub admin_listen: String,
    pub workers: usize,
    pub max_isolates_per_function: usize,
    pub pool: PoolConfig,
    pub snapshot: SnapshotConfig,
    pub otlp: OtlpConfig,
    pub alerts: Vec<AlertRule>,
    /// DevTools inspector of `--inspect` and `--inspect-function`, never
    /// read from the file.
    #[serde(skip)]
    pub inspect: Option<InspectConfig>,
}

/// Where the inspector listens and the function its sessions inspect
/// (vault/CONTRACT.md §12).
#[derive(Debug, Clone)]
pub struct InspectConfig {
    pub listen: String,
    pub project: String,
    pub function: String,
}

/// OTLP export (vault/CONTRACT.md §9): without an endpoint nothing is
/// exported.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct OtlpConfig {
    pub endpoint: Option<String>,
}

/// Blank and warm isolate pools (vault/CONTRACT.md §6).
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct PoolConfig {
    pub enabled: bool,
    pub blank_per_worker: usize,
    pub idle_ttl_ms: u64,
    pub max_idle_total: usize,
    pub rss_high_water_mb: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct SnapshotConfig {
    pub enabled: bool,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            listen: "127.0.0.1:9700".into(),
            admin_listen: "127.0.0.1:9701".into(),
            workers: 4,
            max_isolates_per_function: 8,
            pool: PoolConfig::default(),
            snapshot: SnapshotConfig::default(),
            otlp: OtlpConfig::default(),
            alerts: Vec::new(),
            inspect: None,
        }
    }
}

impl Default for PoolConfig {
    fn default() -> PoolConfig {
        PoolConfig {
            enabled: true,
            blank_per_worker: 2,
            idle_ttl_ms: 60_000,
            max_idle_total: 64,
            rss_high_water_mb: 2048,
        }
    }
}

impl Default for SnapshotConfig {
    fn default() -> SnapshotConfig {
        SnapshotConfig { enabled: true }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("config {}: {e}", path.display()))?;
        let config: Config =
            serde_json::from_str(&text).map_err(|e| format!("config {}: {e}", path.display()))?;
        if config.workers == 0 || config.max_isolates_per_function == 0 {
            return Err(format!(
                "config {}: workers and max_isolates_per_function must be at least 1",
                path.display()
            ));
        }
        Ok(config)
    }
}
