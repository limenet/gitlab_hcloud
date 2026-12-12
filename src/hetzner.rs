//! Hetzner Cloud API client for server management.
//!
//! Uses raw HTTP requests for server creation, deletion, and status queries.

use reqwest::Client;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::config::HetznerConfig;

/// Hetzner API base URL
const HETZNER_API_URL: &str = "https://api.hetzner.cloud/v1";

/// Errors that can occur during Hetzner API calls.
///
/// NOTE: `ServerNotFound` variant was removed - not needed in this context,
/// as server existence is handled via Option<Server>.
#[derive(Error, Debug)]
pub enum HetznerError {
    #[error("HTTP request failed: {0}")]
    Request(#[from] reqwest::Error),

    #[error("Hetzner API error (status {status}): {message}")]
    Api { status: u16, message: String },

    #[error("SSH key not found: {0}")]
    SshKeyNotFound(String),

    #[error("Invalid API response: {0}")]
    Parse(String),

    #[error("Cache volume {0} not found in Hetzner Cloud (check hetzner.volume_id)")]
    VolumeNotFound(u64),

    #[error(
        "Cache volume {volume_id} is in location '{volume_location}', but servers are created in '{configured}' (hetzner.location) - volumes can only be attached within the same location"
    )]
    VolumeLocationMismatch {
        volume_id: u64,
        volume_location: String,
        configured: String,
    },
}

/// Hetzner server information.
///
/// NOTE: Additional fields like `created`, `server_type`, `datacenter` etc. were removed -
/// not needed in this context.
#[derive(Debug, Deserialize, Clone)]
pub struct Server {
    /// Server ID
    pub id: u64,
    /// Server name
    pub name: String,
    /// Server status (initializing, running, off, etc.)
    pub status: String,
    /// Public IPv4 address
    pub public_net: PublicNet,
}

/// Network information of a server.
///
/// NOTE: `ipv6` was removed - not needed in this context.
#[derive(Debug, Deserialize, Clone)]
pub struct PublicNet {
    pub ipv4: Option<Ipv4>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Ipv4 {
    pub ip: String,
}

/// SSH key information.
///
/// NOTE: `name` and other fields were removed - only `id` is needed.
#[derive(Debug, Deserialize, Clone)]
pub struct SshKey {
    pub id: u64,
}

/// Hetzner volume information.
#[derive(Debug, Deserialize, Clone)]
pub struct Volume {
    /// Volume ID
    pub id: u64,
    /// Volume name
    pub name: String,
    /// ID of the server the volume is attached to, if any
    pub server: Option<u64>,
    /// Location of the volume
    pub location: VolumeLocation,
    /// Filesystem the volume was formatted with via the API (None if unknown)
    pub format: Option<String>,
}

/// Location of a volume.
#[derive(Debug, Deserialize, Clone)]
pub struct VolumeLocation {
    /// Location name (e.g., "nbg1")
    pub name: String,
}

/// Request body for server creation.
#[derive(Debug, Serialize)]
struct CreateServerRequest {
    name: String,
    server_type: String,
    image: String,
    location: String,
    ssh_keys: Vec<u64>,
    user_data: String,
    /// Volumes to attach at creation time (omitted when None)
    #[serde(skip_serializing_if = "Option::is_none")]
    volumes: Option<Vec<u64>>,
    /// Always false: the volume is mounted via cloud-init instead
    automount: bool,
}

/// API response for server creation.
#[derive(Debug, Deserialize)]
struct CreateServerResponse {
    server: Server,
}

/// API response for server list.
#[derive(Debug, Deserialize)]
struct ServersResponse {
    servers: Vec<Server>,
}

/// API response for a single volume.
#[derive(Debug, Deserialize)]
struct VolumeResponse {
    volume: Volume,
}

/// API response for SSH key list.
#[derive(Debug, Deserialize)]
struct SshKeysResponse {
    ssh_keys: Vec<SshKey>,
}

/// Hetzner API client.
pub struct HetznerClient {
    /// HTTP client
    client: Client,
    /// API token
    token: String,
    /// Server configuration
    config: HetznerConfig,
}

impl HetznerClient {
    /// Creates a new Hetzner client.
    ///
    /// # Arguments
    /// * `config` - Hetzner configuration with token and server settings
    pub fn new(config: &HetznerConfig) -> Self {
        let client = Client::new();

        info!("Hetzner client initialized");
        info!("  Server type: {}", config.server_type);
        info!("  Location: {}", config.location);
        info!("  Image: {}", config.image);

        Self {
            client,
            token: config.token.clone(),
            config: config.clone(),
        }
    }

    /// Executes an authenticated GET request.
    async fn get<T: for<'de> Deserialize<'de>>(&self, endpoint: &str) -> Result<T, HetznerError> {
        let url = format!("{}{}", HETZNER_API_URL, endpoint);
        debug!("Hetzner API GET: {}", url);

        let response = self
            .client
            .get(&url)
            .header("Authorization", format!("Bearer {}", self.token))
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let message = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(HetznerError::Api {
                status: status.as_u16(),
                message,
            });
        }

        response
            .json::<T>()
            .await
            .map_err(|e| HetznerError::Parse(format!("JSON parsing failed: {}", e)))
    }

    /// Executes an authenticated POST request.
    async fn post<T: for<'de> Deserialize<'de>, B: Serialize>(
        &self,
        endpoint: &str,
        body: &B,
    ) -> Result<T, HetznerError> {
        let url = format!("{}{}", HETZNER_API_URL, endpoint);
        debug!("Hetzner API POST: {}", url);

        let response = self
            .client
            .post(&url)
            .header("Authorization", format!("Bearer {}", self.token))
            .json(body)
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let message = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(HetznerError::Api {
                status: status.as_u16(),
                message,
            });
        }

        response
            .json::<T>()
            .await
            .map_err(|e| HetznerError::Parse(format!("JSON parsing failed: {}", e)))
    }

    /// Executes an authenticated DELETE request.
    async fn delete(&self, endpoint: &str) -> Result<(), HetznerError> {
        let url = format!("{}{}", HETZNER_API_URL, endpoint);
        debug!("Hetzner API DELETE: {}", url);

        let response = self
            .client
            .delete(&url)
            .header("Authorization", format!("Bearer {}", self.token))
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let message = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(HetznerError::Api {
                status: status.as_u16(),
                message,
            });
        }

        Ok(())
    }

    /// Gets the ID of an SSH key by name.
    pub async fn get_ssh_key_id(&self, name: &str) -> Result<u64, HetznerError> {
        let endpoint = format!("/ssh_keys?name={}", name);
        let response: SshKeysResponse = self.get(&endpoint).await?;

        response
            .ssh_keys
            .first()
            .map(|key| key.id)
            .ok_or_else(|| HetznerError::SshKeyNotFound(name.to_string()))
    }

    /// Finds a server by name.
    ///
    /// # Returns
    /// * `Ok(Some(Server))` - Server found
    /// * `Ok(None)` - No server with this name
    pub async fn find_server_by_name(&self, name: &str) -> Result<Option<Server>, HetznerError> {
        let endpoint = format!("/servers?name={}", name);
        let response: ServersResponse = self.get(&endpoint).await?;

        Ok(response.servers.into_iter().next())
    }

    // NOTE: `server_exists()` was removed - not needed in this context,
    // as `find_server_by_name()` already returns Option<Server>.

    /// Creates a new server.
    ///
    /// # Arguments
    /// * `name` - Name of the server
    /// * `user_data` - Cloud-init configuration (base64-encoded or plain)
    ///
    /// # Returns
    /// The created server with ID and information
    pub async fn create_server(&self, name: &str, user_data: &str) -> Result<Server, HetznerError> {
        info!("Creating server: {}", name);

        // Get SSH key ID
        let ssh_key_id = self.get_ssh_key_id(&self.config.ssh_key_name).await?;
        debug!("SSH Key ID: {}", ssh_key_id);

        let request = CreateServerRequest {
            name: name.to_string(),
            server_type: self.config.server_type.clone(),
            image: self.config.image.clone(),
            location: self.config.location.clone(),
            ssh_keys: vec![ssh_key_id],
            user_data: user_data.to_string(),
            volumes: self.config.volume_id.map(|id| vec![id]),
            automount: false,
        };

        if let Some(volume_id) = self.config.volume_id {
            info!("  Attaching cache volume: {}", volume_id);
        }

        let response: CreateServerResponse = self.post("/servers", &request).await?;

        info!(
            "Server created: {} (ID: {}, status: {})",
            response.server.name, response.server.id, response.server.status
        );

        if let Some(ref ipv4) = response.server.public_net.ipv4 {
            info!("  IPv4: {}", ipv4.ip);
        }

        Ok(response.server)
    }

    /// Verifies that the cache volume exists and is usable by our servers.
    ///
    /// Fails if the volume doesn't exist or is in a different location than
    /// `hetzner.location`. Whether it is attached elsewhere is left to the caller,
    /// which knows the current runner server.
    ///
    /// # Arguments
    /// * `volume_id` - ID of the volume to check
    ///
    /// # Returns
    /// The volume information
    pub async fn verify_volume(&self, volume_id: u64) -> Result<Volume, HetznerError> {
        info!("Verifying cache volume: {}", volume_id);

        let endpoint = format!("/volumes/{}", volume_id);
        let volume = match self.get::<VolumeResponse>(&endpoint).await {
            Ok(response) => response.volume,
            Err(HetznerError::Api { status: 404, .. }) => {
                return Err(HetznerError::VolumeNotFound(volume_id))
            }
            Err(e) => return Err(e),
        };

        if volume.location.name != self.config.location {
            return Err(HetznerError::VolumeLocationMismatch {
                volume_id,
                volume_location: volume.location.name,
                configured: self.config.location.clone(),
            });
        }

        if let Some(format) = volume.format.as_deref().filter(|f| *f != "ext4") {
            warn!(
                "Cache volume {} is formatted as '{}', but ext4 is expected - mounting may fail",
                volume_id, format
            );
        }

        info!(
            "Cache volume verified: {} (ID: {}, location: {})",
            volume.name, volume.id, volume.location.name
        );
        Ok(volume)
    }

    /// Deletes a server by its ID.
    ///
    /// Attached volumes are not deleted: Hetzner detaches them automatically,
    /// so the cache volume survives the server.
    ///
    /// # Arguments
    /// * `server_id` - ID of the server to delete
    pub async fn delete_server(&self, server_id: u64) -> Result<(), HetznerError> {
        info!("Deleting server with ID: {}", server_id);

        let endpoint = format!("/servers/{}", server_id);
        self.delete(&endpoint).await?;

        info!("Server {} successfully deleted", server_id);
        Ok(())
    }

    // NOTE: `delete_server_by_name()` and `get_server_status()` were removed -
    // not needed in this context, as server ID is stored in state.
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(volumes: Option<Vec<u64>>) -> CreateServerRequest {
        CreateServerRequest {
            name: "flexi-runner".to_string(),
            server_type: "ccx23".to_string(),
            image: "ubuntu-24.04".to_string(),
            location: "nbg1".to_string(),
            ssh_keys: vec![1],
            user_data: "#cloud-config".to_string(),
            volumes,
            automount: false,
        }
    }

    #[test]
    fn test_create_server_request_without_volume() {
        let json = serde_json::to_value(request(None)).unwrap();

        assert!(json.get("volumes").is_none());
        assert_eq!(json["automount"], serde_json::json!(false));
    }

    #[test]
    fn test_create_server_request_with_volume() {
        let json = serde_json::to_value(request(Some(vec![123]))).unwrap();

        assert_eq!(json["volumes"], serde_json::json!([123]));
        assert_eq!(json["automount"], serde_json::json!(false));
    }

    #[test]
    fn test_volume_response_parsing() {
        let body = r#"{"volume": {"id": 42, "name": "runner-cache", "server": null,
            "location": {"id": 1, "name": "nbg1"}, "format": "ext4", "size": 50,
            "linux_device": "/dev/disk/by-id/scsi-0HC_Volume_42", "status": "available"}}"#;
        let response: VolumeResponse = serde_json::from_str(body).unwrap();

        assert_eq!(response.volume.id, 42);
        assert_eq!(response.volume.server, None);
        assert_eq!(response.volume.location.name, "nbg1");
        assert_eq!(response.volume.format.as_deref(), Some("ext4"));
    }
}
