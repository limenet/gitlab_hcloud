//! Cloud-Init template generator.
//!
//! Generates the cloud-init configuration for the GitLab Runner server,
//! based on the Terraform template.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use tracing::info;

/// Docker-Compose configuration - included at compile time.
const DOCKER_COMPOSE: &str = include_str!("../assets/docker-compose.yml");

/// Mount point of the persistent cache volume on the runner server.
const CACHE_MOUNT_POINT: &str = "/mnt/cache";

/// Path of the script that deletes expired cache entries.
const CACHE_EXPIRE_SCRIPT: &str = "/usr/local/bin/runner-cache-expire";

/// Path of the daily cron job that calls the expiry script.
const CACHE_EXPIRE_CRON: &str = "/etc/cron.daily/runner-cache-expire";

/// Generates the cloud-init configuration for the runner server.
///
/// The configuration:
/// 1. Updates packages
/// 2. Writes the runner.toml configuration
/// 3. Writes the docker-compose.yml
/// 4. If a cache volume is set: mounts it at `/mnt/cache` and expires old entries
/// 5. Installs Docker
/// 6. Starts the GitLab Runner container
///
/// Without a cache volume, the output is identical to the configuration
/// generated before volume support existed.
///
/// # Arguments
/// * `runner_config` - Contents of the runner.toml file
/// * `volume_id` - Optional ID of the persistent cache volume (pre-formatted ext4)
/// * `cache_expiry_days` - Days after their last write before cache entries are deleted
///
/// # Returns
/// The complete cloud-init configuration as a string
pub fn generate_cloud_init(
    runner_config: &str,
    volume_id: Option<u64>,
    cache_expiry_days: u32,
) -> String {
    info!("Generating cloud-init configuration");

    // Base64 encode runner config
    let runner_config_b64 = BASE64.encode(runner_config.as_bytes());

    // Base64 encode docker-compose
    let docker_compose_b64 = BASE64.encode(DOCKER_COMPOSE.as_bytes());

    // Volume-specific sections - all empty without a volume
    let (extra_write_files, mounts, pre_docker_runcmd) = match volume_id {
        Some(volume_id) => {
            info!(
                "Including cache volume {} (mounted at {}, expiry: {} days)",
                volume_id, CACHE_MOUNT_POINT, cache_expiry_days
            );
            (
                cache_write_files(cache_expiry_days),
                cache_mounts(volume_id),
                cache_runcmd(volume_id),
            )
        }
        None => (String::new(), String::new(), String::new()),
    };

    // Generate cloud-init YAML
    let cloud_init = format!(
        r#"#cloud-config
package_update: true
package_upgrade: true

write_files:
  - path: /srv/gitlab-runner/docker-compose.yml
    encoding: b64
    content: {docker_compose_b64}
  - path: /srv/gitlab-runner/config/config.toml
    encoding: b64
    content: {runner_config_b64}
{extra_write_files}
{mounts}runcmd:
{pre_docker_runcmd}  - curl -fsSL https://get.docker.com -o install-docker.sh
  - sh install-docker.sh
  - docker compose -f /srv/gitlab-runner/docker-compose.yml up -d
"#,
        docker_compose_b64 = docker_compose_b64,
        runner_config_b64 = runner_config_b64,
        extra_write_files = extra_write_files,
        mounts = mounts,
        pre_docker_runcmd = pre_docker_runcmd,
    );

    info!(
        "Cloud-init configuration generated ({} bytes)",
        cloud_init.len()
    );
    cloud_init
}

/// `write_files` entries for the cache expiry script and its daily cron job.
fn cache_write_files(cache_expiry_days: u32) -> String {
    format!(
        r#"  - path: {script}
    permissions: '0755'
    content: |
      #!/bin/sh
      # Deletes GitLab Runner cache entries not written for {days} days,
      # then removes empty directories (keeping ext4's lost+found).
      if ! mountpoint -q {mnt}; then
        echo "runner-cache-expire: {mnt} is not mounted, skipping" >&2
        exit 0
      fi
      find {mnt} -type f -mtime +{days} -delete
      find {mnt} -mindepth 1 -type d -empty ! -path {mnt}/lost+found -delete
  - path: {cron}
    permissions: '0755'
    content: |
      #!/bin/sh
      exec {script}
"#,
        script = CACHE_EXPIRE_SCRIPT,
        cron = CACHE_EXPIRE_CRON,
        mnt = CACHE_MOUNT_POINT,
        days = cache_expiry_days,
    )
}

/// `mounts` section for the cache volume (not formatted, only mounted).
fn cache_mounts(volume_id: u64) -> String {
    format!(
        r#"mounts:
  - [ /dev/disk/by-id/scsi-0HC_Volume_{volume_id}, {mnt}, ext4, "discard,nofail,defaults", "0", "0" ]

"#,
        volume_id = volume_id,
        mnt = CACHE_MOUNT_POINT,
    )
}

/// `runcmd` entries that run before Docker is installed: mount the volume,
/// verify the mount (the runner starts either way) and expire old entries once,
/// as servers usually live less than a day and cron.daily may never run.
fn cache_runcmd(volume_id: u64) -> String {
    format!(
        r#"  - mkdir -p {mnt}
  - mount -a || true
  - |
    if mountpoint -q {mnt}; then
      echo "runner-cache - volume {volume_id} mounted at {mnt}"
    else
      echo "runner-cache ERROR - volume {volume_id} is NOT mounted at {mnt}, the runner cache will not persist" | tee /dev/console >&2
    fi
  - {script}
"#,
        volume_id = volume_id,
        mnt = CACHE_MOUNT_POINT,
        script = CACHE_EXPIRE_SCRIPT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNER_CONFIG: &str = "concurrent = 1\ncheck_interval = 0";

    /// Position of `needle` in `haystack`, panicking with a clear message if absent.
    fn pos(haystack: &str, needle: &str) -> usize {
        haystack
            .find(needle)
            .unwrap_or_else(|| panic!("'{}' not found in cloud-init", needle))
    }

    #[test]
    fn test_generate_cloud_init() {
        let result = generate_cloud_init(RUNNER_CONFIG, None, 30);

        assert!(result.starts_with("#cloud-config"));
        assert!(result.contains("package_update: true"));
        assert!(result.contains("docker compose"));
    }

    #[test]
    fn test_without_volume_is_unchanged() {
        // The template as it was before volume support - must stay byte-identical.
        let expected = format!(
            r#"#cloud-config
package_update: true
package_upgrade: true

write_files:
  - path: /srv/gitlab-runner/docker-compose.yml
    encoding: b64
    content: {}
  - path: /srv/gitlab-runner/config/config.toml
    encoding: b64
    content: {}

runcmd:
  - curl -fsSL https://get.docker.com -o install-docker.sh
  - sh install-docker.sh
  - docker compose -f /srv/gitlab-runner/docker-compose.yml up -d
"#,
            BASE64.encode(DOCKER_COMPOSE.as_bytes()),
            BASE64.encode(RUNNER_CONFIG.as_bytes()),
        );

        let result = generate_cloud_init(RUNNER_CONFIG, None, 30);

        assert_eq!(result, expected);
        assert!(!result.contains("mounts:"));
        assert!(!result.contains("/mnt/cache"));
    }

    #[test]
    fn test_with_volume_mount_entry() {
        let result = generate_cloud_init(RUNNER_CONFIG, Some(42), 30);

        assert!(result.contains(
            r#"  - [ /dev/disk/by-id/scsi-0HC_Volume_42, /mnt/cache, ext4, "discard,nofail,defaults", "0", "0" ]"#
        ));
        // Mounts section is a top-level key between write_files and runcmd
        assert!(pos(&result, "\nwrite_files:") < pos(&result, "\nmounts:"));
        assert!(pos(&result, "\nmounts:") < pos(&result, "\nruncmd:"));
        // The volume is pre-formatted - never format it
        assert!(!result.contains("mkfs"));
        assert!(!result.contains("fs_setup"));
    }

    #[test]
    fn test_with_volume_expiry_script() {
        let result = generate_cloud_init(RUNNER_CONFIG, Some(42), 30);

        assert!(result.contains("  - path: /usr/local/bin/runner-cache-expire"));
        assert!(result.contains("  - path: /etc/cron.daily/runner-cache-expire"));
        assert!(result.contains("find /mnt/cache -type f -mtime +30 -delete"));
        assert!(result.contains("find /mnt/cache -mindepth 1 -type d -empty"));
        assert!(result.contains("exec /usr/local/bin/runner-cache-expire"));

        let custom = generate_cloud_init(RUNNER_CONFIG, Some(42), 7);
        assert!(custom.contains("-mtime +7 -delete"));
        assert!(!custom.contains("-mtime +30"));
    }

    #[test]
    fn test_with_volume_runcmd_order() {
        let result = generate_cloud_init(RUNNER_CONFIG, Some(42), 30);
        let runcmd = &result[pos(&result, "\nruncmd:")..];

        let mkdir = pos(runcmd, "  - mkdir -p /mnt/cache");
        let mount = pos(runcmd, "  - mount -a");
        let verify = pos(runcmd, "mountpoint -q /mnt/cache");
        let expire = pos(runcmd, "  - /usr/local/bin/runner-cache-expire");
        let install = pos(runcmd, "install-docker.sh");
        let compose = pos(runcmd, "docker compose");

        assert!(mkdir < mount);
        assert!(mount < verify);
        assert!(verify < expire);
        assert!(expire < install);
        assert!(install < compose);
    }
}
