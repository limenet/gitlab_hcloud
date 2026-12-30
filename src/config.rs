//! Configuration module for the GitLab Runner Orchestrator.
//!
//! Loads configuration from `config/config.toml` and provides
//! typed structs for all settings.

use serde::Deserialize;
use std::path::Path;
use thiserror::Error;
use tracing::{info, warn};

/// Errors that can occur when loading configuration.
#[derive(Error, Debug)]
pub enum ConfigError {
    #[error("Failed to read configuration file: {0}")]
    Read(#[from] std::io::Error),

    #[error("Failed to parse configuration: {0}")]
    Parse(#[from] toml::de::Error),

    #[error("Failed to read runner configuration (runner.toml): {0}")]
    RunnerConfig(std::io::Error),
}

/// Main configuration - contains all sub-configurations.
#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub gitlab: GitLabConfig,
    pub hetzner: HetznerConfig,
    pub runner: RunnerConfig,
}

/// GitLab-specific configuration.
#[derive(Debug, Deserialize, Clone)]
pub struct GitLabConfig {
    /// URL of the GitLab instance (e.g., "https://gitlab.example.com")
    pub url: String,
    /// Personal Access Token for API authentication
    pub token: String,
    /// Optional runner tag filter - only spin up a runner when a pending job has one of these tags.
    /// If absent, all pending jobs trigger a runner (original behavior).
    pub tag_filter: Option<Vec<String>>,
    /// How often the project list is refreshed, in minutes (cached in between)
    #[serde(default = "default_project_refresh")]
    pub project_refresh_minutes: u64,
}

/// Hetzner Cloud configuration.
#[derive(Debug, Deserialize, Clone)]
pub struct HetznerConfig {
    /// Hetzner API Token
    pub token: String,
    /// Server type (e.g., "ccx23" for AMD dedicated CPU)
    pub server_type: String,
    /// Datacenter location (e.g., "nbg1", "fsn1", "hel1")
    pub location: String,
    /// OS Image (e.g., "ubuntu-24.04")
    pub image: String,
    /// Name of the SSH key in Hetzner Cloud
    pub ssh_key_name: String,
    /// Optional ID of a persistent, pre-formatted (ext4) Hetzner Volume that
    /// holds the GitLab Runner cache. It is attached at server creation and
    /// mounted at `/mnt/cache`. If absent, no volume is used.
    pub volume_id: Option<u64>,
    /// Optional ID of a persistent Hetzner Primary IPv4 that is assigned to every
    /// runner server at creation, so its public IPv4 stays the same. If absent,
    /// each server gets a new random IPv4.
    pub primary_ipv4_id: Option<u64>,
    /// Optional ID of a Hetzner Firewall that is applied to every runner server at
    /// creation. If absent, servers are created without a firewall.
    pub firewall_id: Option<u64>,
}

/// Runner-specific configuration.
#[derive(Debug, Deserialize, Clone)]
pub struct RunnerConfig {
    /// Name of the server in Hetzner Cloud
    pub name: String,
    /// Minimum runtime in minutes before the server can be deleted
    #[serde(default = "default_min_lifetime")]
    pub min_lifetime_minutes: u32,
    /// Polling interval in seconds
    #[serde(default = "default_poll_interval")]
    pub poll_interval_seconds: u64,
    /// Days after their last write (mtime) before cache entries on the
    /// cache volume are deleted. Only used when `hetzner.volume_id` is set.
    #[serde(default = "default_cache_expiry_days")]
    pub cache_expiry_days: u32,
}

/// Default value for minimum lifetime: 20 minutes
fn default_min_lifetime() -> u32 {
    20
}

/// Default value for polling interval: 30 seconds
fn default_poll_interval() -> u64 {
    30
}

/// Default value for project list refresh: 10 minutes
fn default_project_refresh() -> u64 {
    10
}

/// Default value for cache expiry: 30 days
fn default_cache_expiry_days() -> u32 {
    30
}

/// Lowest accepted cache expiry. `find -mtime +0` would delete everything
/// older than a day, so 0 is raised to this value.
const MIN_CACHE_EXPIRY_DAYS: u32 = 1;

/// Lowest accepted polling interval, to stay within GitLab API rate limits.
const MIN_POLL_INTERVAL_SECONDS: u64 = 10;

/// Highest accepted polling interval. Idle runners are only deleted within a
/// ~10-minute window around each billing hour; longer intervals could miss it.
const MAX_POLL_INTERVAL_SECONDS: u64 = 300;

impl Config {
    /// Loads configuration from the specified file.
    ///
    /// # Arguments
    /// * `path` - Path to the config.toml file
    ///
    /// # Returns
    /// The loaded configuration or an error
    pub fn load<P: AsRef<Path>>(path: P) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        info!("Loading configuration from: {}", path.display());

        let content = std::fs::read_to_string(path)?;
        let mut config: Config = toml::from_str(&content)?;

        if config.runner.poll_interval_seconds < MIN_POLL_INTERVAL_SECONDS {
            warn!(
                "poll_interval_seconds = {} is too low, using {}s to respect GitLab rate limits",
                config.runner.poll_interval_seconds, MIN_POLL_INTERVAL_SECONDS
            );
            config.runner.poll_interval_seconds = MIN_POLL_INTERVAL_SECONDS;
        } else if config.runner.poll_interval_seconds > MAX_POLL_INTERVAL_SECONDS {
            warn!(
                "poll_interval_seconds = {} is too high, using {}s so idle servers are deleted in time",
                config.runner.poll_interval_seconds, MAX_POLL_INTERVAL_SECONDS
            );
            config.runner.poll_interval_seconds = MAX_POLL_INTERVAL_SECONDS;
        }

        if config.runner.cache_expiry_days < MIN_CACHE_EXPIRY_DAYS {
            warn!(
                "cache_expiry_days = {} is too low, using {}",
                config.runner.cache_expiry_days, MIN_CACHE_EXPIRY_DAYS
            );
            config.runner.cache_expiry_days = MIN_CACHE_EXPIRY_DAYS;
        }

        info!("Configuration loaded successfully");
        info!("  GitLab URL: {}", config.gitlab.url);
        info!("  Hetzner server type: {}", config.hetzner.server_type);
        info!("  Runner name: {}", config.runner.name);
        if let Some(volume_id) = config.hetzner.volume_id {
            info!(
                "  Cache volume: {} (expiry: {} days)",
                volume_id, config.runner.cache_expiry_days
            );
        }
        if let Some(primary_ipv4_id) = config.hetzner.primary_ipv4_id {
            info!("  Primary IPv4: {}", primary_ipv4_id);
        }
        if let Some(firewall_id) = config.hetzner.firewall_id {
            info!("  Firewall: {}", firewall_id);
        }

        Ok(config)
    }

    // NOTE: `load_default()` was removed - not needed in this context,
    // as the config path is explicitly defined in main.rs.
}

/// Loads the contents of runner.toml for cloud-init.
///
/// # Arguments
/// * `path` - Path to the runner.toml file
///
/// # Returns
/// The file contents as a string or an error
pub fn load_runner_config<P: AsRef<Path>>(path: P) -> Result<String, ConfigError> {
    let path = path.as_ref();
    info!("Loading runner configuration from: {}", path.display());

    std::fs::read_to_string(path).map_err(ConfigError::RunnerConfig)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_values() {
        assert_eq!(default_min_lifetime(), 20);
        assert_eq!(default_poll_interval(), 30);
        assert_eq!(default_project_refresh(), 10);
        assert_eq!(default_cache_expiry_days(), 30);
    }

    const MINIMAL_CONFIG: &str = r#"
[gitlab]
url = "https://gitlab.example.com"
token = "glpat-test"

[hetzner]
token = "hcloud-test"
server_type = "ccx23"
location = "nbg1"
image = "ubuntu-24.04"
ssh_key_name = "my-ssh-key"

[runner]
name = "flexi-runner"
"#;

    #[test]
    fn test_volume_defaults() {
        let config: Config = toml::from_str(MINIMAL_CONFIG).unwrap();

        assert_eq!(config.hetzner.volume_id, None);
        assert_eq!(config.runner.cache_expiry_days, 30);
    }

    #[test]
    fn test_volume_explicit_values() {
        let content = MINIMAL_CONFIG
            .replace(
                "ssh_key_name = \"my-ssh-key\"",
                "ssh_key_name = \"my-ssh-key\"\nvolume_id = 12345678",
            )
            .replace(
                "name = \"flexi-runner\"",
                "name = \"flexi-runner\"\ncache_expiry_days = 14",
            );
        let config: Config = toml::from_str(&content).unwrap();

        assert_eq!(config.hetzner.volume_id, Some(12345678));
        assert_eq!(config.runner.cache_expiry_days, 14);
    }

    #[test]
    fn test_primary_ipv4_default() {
        let config: Config = toml::from_str(MINIMAL_CONFIG).unwrap();

        assert_eq!(config.hetzner.primary_ipv4_id, None);
    }

    #[test]
    fn test_primary_ipv4_explicit_value() {
        let content = MINIMAL_CONFIG.replace(
            "ssh_key_name = \"my-ssh-key\"",
            "ssh_key_name = \"my-ssh-key\"\nprimary_ipv4_id = 87654321",
        );
        let config: Config = toml::from_str(&content).unwrap();

        assert_eq!(config.hetzner.primary_ipv4_id, Some(87654321));
    }

    #[test]
    fn test_firewall_default() {
        let config: Config = toml::from_str(MINIMAL_CONFIG).unwrap();

        assert_eq!(config.hetzner.firewall_id, None);
    }

    #[test]
    fn test_firewall_explicit_value() {
        let content = MINIMAL_CONFIG.replace(
            "ssh_key_name = \"my-ssh-key\"",
            "ssh_key_name = \"my-ssh-key\"\nfirewall_id = 1234567",
        );
        let config: Config = toml::from_str(&content).unwrap();

        assert_eq!(config.hetzner.firewall_id, Some(1234567));
    }
}
