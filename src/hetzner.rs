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

    #[error("Primary IP {0} not found in Hetzner Cloud (check hetzner.primary_ipv4_id)")]
    PrimaryIpNotFound(u64),

    #[error(
        "Primary IP {primary_ip_id} is of type '{ip_type}', but 'ipv4' is required (check hetzner.primary_ipv4_id)"
    )]
    PrimaryIpWrongType { primary_ip_id: u64, ip_type: String },

    #[error(
        "Primary IP {primary_ip_id} is in location '{ip_location}', but servers are created in '{configured}' (hetzner.location) - Primary IPs can only be assigned within the same location"
    )]
    PrimaryIpLocationMismatch {
        primary_ip_id: u64,
        ip_location: String,
        configured: String,
    },

    #[error(
        "Primary IP {0} has auto_delete enabled and would be deleted together with the runner server - disable auto_delete on the Primary IP first"
    )]
    PrimaryIpAutoDelete(u64),

    #[error("Firewall {0} not found in Hetzner Cloud (check hetzner.firewall_id)")]
    FirewallNotFound(u64),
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
    pub location: Location,
    /// Filesystem the volume was formatted with via the API (None if unknown)
    pub format: Option<String>,
}

/// Location of a volume or Primary IP.
#[derive(Debug, Deserialize, Clone)]
pub struct Location {
    /// Location name (e.g., "nbg1")
    pub name: String,
}

/// Hetzner Primary IP information.
#[derive(Debug, Deserialize, Clone)]
pub struct PrimaryIp {
    /// Primary IP ID
    pub id: u64,
    /// Primary IP name
    pub name: String,
    /// IP address
    pub ip: String,
    /// IP version ("ipv4" or "ipv6")
    #[serde(rename = "type")]
    pub ip_type: String,
    /// Whether the Primary IP is deleted along with the resource it is assigned to
    pub auto_delete: bool,
    /// Type of the resource the Primary IP is assigned to. Kept as a string, as
    /// it isn't always "server": "unassigned" and Load Balancers are possible too.
    pub assignee_type: String,
    /// ID of the resource the Primary IP is assigned to, if any
    pub assignee_id: Option<u64>,
    /// Location of the Primary IP
    pub location: Location,
}

impl PrimaryIp {
    /// Returns true if the Primary IP is assigned to the given server.
    pub fn is_assigned_to_server(&self, server_id: u64) -> bool {
        self.assignee_type == "server" && self.assignee_id == Some(server_id)
    }
}

/// Hetzner Firewall information.
#[derive(Debug, Deserialize, Clone)]
pub struct Firewall {
    /// Firewall ID
    pub id: u64,
    /// Firewall name
    pub name: String,
    /// Inbound and outbound rules
    pub rules: Vec<FirewallRule>,
    /// Resources the firewall is applied to
    pub applied_to: Vec<FirewallResource>,
}

/// Rule of a firewall. Only the direction is needed.
#[derive(Debug, Deserialize, Clone)]
pub struct FirewallRule {
    /// Traffic direction ("in" or "out")
    pub direction: String,
}

/// Resource a firewall is applied to: a server, or a label selector with the
/// servers it matches.
#[derive(Debug, Deserialize, Clone)]
pub struct FirewallResource {
    /// The server, if the firewall is applied to it directly
    pub server: Option<FirewallServer>,
    /// The matching servers, if the firewall is applied via a label selector
    pub applied_to_resources: Option<Vec<FirewallResource>>,
}

/// Server a firewall is applied to.
#[derive(Debug, Deserialize, Clone)]
pub struct FirewallServer {
    /// Server ID
    pub id: u64,
}

impl Firewall {
    /// Returns the number of rules for the given direction ("in" or "out").
    pub fn rule_count(&self, direction: &str) -> usize {
        self.rules
            .iter()
            .filter(|rule| rule.direction == direction)
            .count()
    }

    /// Returns true if the firewall is applied to the given server, either
    /// directly or via a label selector.
    pub fn is_applied_to_server(&self, server_id: u64) -> bool {
        self.applied_to
            .iter()
            .flat_map(|resource| {
                std::iter::once(resource).chain(resource.applied_to_resources.iter().flatten())
            })
            .any(|resource| resource.server.as_ref().is_some_and(|s| s.id == server_id))
    }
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
    /// Public network options (omitted when None, i.e. Hetzner's defaults apply)
    #[serde(skip_serializing_if = "Option::is_none")]
    public_net: Option<CreateServerPublicNet>,
    /// Firewalls to apply at creation time (omitted when None)
    #[serde(skip_serializing_if = "Option::is_none")]
    firewalls: Option<Vec<CreateServerFirewall>>,
}

/// Firewall reference for server creation.
#[derive(Debug, Serialize)]
struct CreateServerFirewall {
    /// ID of the firewall
    firewall: u64,
}

/// Public network options for server creation with a persistent Primary IPv4.
#[derive(Debug, Serialize)]
struct CreateServerPublicNet {
    enable_ipv4: bool,
    enable_ipv6: bool,
    /// ID of the Primary IPv4 to assign
    ipv4: u64,
}

impl CreateServerPublicNet {
    /// Uses the given Primary IPv4. IPv6 stays enabled, with a new address per server.
    fn with_primary_ipv4(primary_ipv4_id: u64) -> Self {
        Self {
            enable_ipv4: true,
            enable_ipv6: true,
            ipv4: primary_ipv4_id,
        }
    }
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

/// API response for a single Primary IP.
#[derive(Debug, Deserialize)]
struct PrimaryIpResponse {
    primary_ip: PrimaryIp,
}

/// API response for a single firewall.
#[derive(Debug, Deserialize)]
struct FirewallResponse {
    firewall: Firewall,
}

/// API response for SSH key list.
#[derive(Debug, Deserialize)]
struct SshKeysResponse {
    ssh_keys: Vec<SshKey>,
}

/// Validates the API result for the configured Primary IP.
///
/// Fails if the Primary IP doesn't exist, isn't an IPv4, is in a different
/// location than the servers, or would be deleted along with a server.
/// Free of HTTP calls, so it can be tested on its own.
fn validate_primary_ip(
    primary_ip_id: u64,
    result: Result<PrimaryIpResponse, HetznerError>,
    configured_location: &str,
) -> Result<PrimaryIp, HetznerError> {
    let primary_ip = match result {
        Ok(response) => response.primary_ip,
        Err(HetznerError::Api { status: 404, .. }) => {
            return Err(HetznerError::PrimaryIpNotFound(primary_ip_id))
        }
        Err(e) => return Err(e),
    };

    if primary_ip.ip_type != "ipv4" {
        return Err(HetznerError::PrimaryIpWrongType {
            primary_ip_id,
            ip_type: primary_ip.ip_type,
        });
    }

    if primary_ip.location.name != configured_location {
        return Err(HetznerError::PrimaryIpLocationMismatch {
            primary_ip_id,
            ip_location: primary_ip.location.name,
            configured: configured_location.to_string(),
        });
    }

    if primary_ip.auto_delete {
        return Err(HetznerError::PrimaryIpAutoDelete(primary_ip_id));
    }

    Ok(primary_ip)
}

/// Validates the API result for the configured firewall.
///
/// Fails if the firewall doesn't exist. Free of HTTP calls, so it can be tested
/// on its own.
fn validate_firewall(
    firewall_id: u64,
    result: Result<FirewallResponse, HetznerError>,
) -> Result<Firewall, HetznerError> {
    match result {
        Ok(response) => Ok(response.firewall),
        Err(HetznerError::Api { status: 404, .. }) => {
            Err(HetznerError::FirewallNotFound(firewall_id))
        }
        Err(e) => Err(e),
    }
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
    /// If a Primary IPv4 is configured but can't be assigned (e.g. the previous
    /// server is still being deleted), this fails rather than falling back to a
    /// random IPv4. The next poll retries. The same applies to a configured
    /// firewall: a server is never created without it.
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
            public_net: self
                .config
                .primary_ipv4_id
                .map(CreateServerPublicNet::with_primary_ipv4),
            firewalls: self
                .config
                .firewall_id
                .map(|firewall| vec![CreateServerFirewall { firewall }]),
        };

        if let Some(volume_id) = self.config.volume_id {
            info!("  Attaching cache volume: {}", volume_id);
        }
        if let Some(primary_ipv4_id) = self.config.primary_ipv4_id {
            info!("  Assigning Primary IPv4: {}", primary_ipv4_id);
        }
        if let Some(firewall_id) = self.config.firewall_id {
            info!("  Applying firewall: {}", firewall_id);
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

    /// Verifies that the Primary IP exists and is usable by our servers.
    ///
    /// Fails if the Primary IP doesn't exist, isn't an IPv4, is in a different
    /// location than `hetzner.location` or has `auto_delete` enabled. Whether it is
    /// assigned elsewhere is left to the caller, which knows the current runner server.
    ///
    /// # Arguments
    /// * `primary_ip_id` - ID of the Primary IP to check
    ///
    /// # Returns
    /// The Primary IP information
    pub async fn verify_primary_ip(&self, primary_ip_id: u64) -> Result<PrimaryIp, HetznerError> {
        info!("Verifying Primary IP: {}", primary_ip_id);

        let endpoint = format!("/primary_ips/{}", primary_ip_id);
        let result = self.get::<PrimaryIpResponse>(&endpoint).await;
        let primary_ip = validate_primary_ip(primary_ip_id, result, &self.config.location)?;

        info!(
            "Primary IP verified: {} (ID: {}, location: {}, IPv4: {})",
            primary_ip.name, primary_ip.id, primary_ip.location.name, primary_ip.ip
        );
        Ok(primary_ip)
    }

    /// Verifies that the firewall exists.
    ///
    /// Whether it is applied to the current runner server is left to the caller,
    /// which knows that server.
    ///
    /// # Arguments
    /// * `firewall_id` - ID of the firewall to check
    ///
    /// # Returns
    /// The firewall information
    pub async fn verify_firewall(&self, firewall_id: u64) -> Result<Firewall, HetznerError> {
        info!("Verifying firewall: {}", firewall_id);

        let endpoint = format!("/firewalls/{}", firewall_id);
        let result = self.get::<FirewallResponse>(&endpoint).await;
        let firewall = validate_firewall(firewall_id, result)?;

        info!(
            "Firewall verified: {} (ID: {}, inbound rules: {}, outbound rules: {})",
            firewall.name,
            firewall.id,
            firewall.rule_count("in"),
            firewall.rule_count("out")
        );
        Ok(firewall)
    }

    /// Deletes a server by its ID.
    ///
    /// Attached volumes are not deleted: Hetzner detaches them automatically,
    /// so the cache volume survives the server. The same applies to a Primary IP
    /// without `auto_delete`, which is checked at startup.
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

    fn request(
        volumes: Option<Vec<u64>>,
        primary_ipv4_id: Option<u64>,
        firewall_id: Option<u64>,
    ) -> CreateServerRequest {
        CreateServerRequest {
            name: "flexi-runner".to_string(),
            server_type: "ccx23".to_string(),
            image: "ubuntu-24.04".to_string(),
            location: "nbg1".to_string(),
            ssh_keys: vec![1],
            user_data: "#cloud-config".to_string(),
            volumes,
            automount: false,
            public_net: primary_ipv4_id.map(CreateServerPublicNet::with_primary_ipv4),
            firewalls: firewall_id.map(|firewall| vec![CreateServerFirewall { firewall }]),
        }
    }

    #[test]
    fn test_create_server_request_without_volume() {
        let json = serde_json::to_value(request(None, None, None)).unwrap();

        assert!(json.get("volumes").is_none());
        assert_eq!(json["automount"], serde_json::json!(false));
    }

    #[test]
    fn test_create_server_request_with_volume() {
        let json = serde_json::to_value(request(Some(vec![123]), None, None)).unwrap();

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

    #[test]
    fn test_create_server_request_without_options_is_unchanged() {
        let json = serde_json::to_value(request(None, None, None)).unwrap();

        // The request as it was before Primary IP and firewall support
        assert_eq!(
            json,
            serde_json::json!({
                "name": "flexi-runner",
                "server_type": "ccx23",
                "image": "ubuntu-24.04",
                "location": "nbg1",
                "ssh_keys": [1],
                "user_data": "#cloud-config",
                "automount": false,
            })
        );
    }

    #[test]
    fn test_create_server_request_with_primary_ip() {
        let json = serde_json::to_value(request(None, Some(42), None)).unwrap();

        assert_eq!(
            json["public_net"],
            serde_json::json!({"enable_ipv4": true, "enable_ipv6": true, "ipv4": 42})
        );
    }

    /// Primary IP API response in the format documented by Hetzner, usable by our servers.
    fn primary_ip_json() -> serde_json::Value {
        serde_json::json!({"primary_ip": {
            "id": 42,
            "name": "gitlab-runner",
            "labels": {},
            "created": "2026-12-01T12:00:00Z",
            "blocked": false,
            "location": {"id": 2, "name": "nbg1", "network_zone": "eu-central"},
            "ip": "192.0.2.10",
            "dns_ptr": [{"ip": "192.0.2.10", "dns_ptr": "runner.example.com"}],
            "protection": {"delete": false},
            "type": "ipv4",
            "auto_delete": false,
            "assignee_type": "unassigned",
            "assignee_id": null
        }})
    }

    /// Response from `primary_ip_json()` with one field replaced.
    fn primary_ip_response(field: &str, value: serde_json::Value) -> PrimaryIpResponse {
        let mut json = primary_ip_json();
        json["primary_ip"][field] = value;
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn test_primary_ip_response_parsing_unassigned() {
        let response: PrimaryIpResponse = serde_json::from_value(primary_ip_json()).unwrap();
        let primary_ip = response.primary_ip;

        assert_eq!(primary_ip.id, 42);
        assert_eq!(primary_ip.name, "gitlab-runner");
        assert_eq!(primary_ip.ip, "192.0.2.10");
        assert_eq!(primary_ip.ip_type, "ipv4");
        assert_eq!(primary_ip.location.name, "nbg1");
        assert!(!primary_ip.auto_delete);
        assert_eq!(primary_ip.assignee_type, "unassigned");
        assert_eq!(primary_ip.assignee_id, None);
        assert!(!primary_ip.is_assigned_to_server(17));
    }

    #[test]
    fn test_primary_ip_response_parsing_assigned() {
        let mut json = primary_ip_json();
        json["primary_ip"]["assignee_type"] = "server".into();
        json["primary_ip"]["assignee_id"] = 17.into();
        let response: PrimaryIpResponse = serde_json::from_value(json.clone()).unwrap();

        assert_eq!(response.primary_ip.assignee_id, Some(17));
        assert!(response.primary_ip.is_assigned_to_server(17));
        assert!(!response.primary_ip.is_assigned_to_server(18));

        // Same ID, but a different kind of resource
        json["primary_ip"]["assignee_type"] = "load_balancer".into();
        let response: PrimaryIpResponse = serde_json::from_value(json).unwrap();
        assert!(!response.primary_ip.is_assigned_to_server(17));
    }

    #[test]
    fn test_validate_primary_ip_ok() {
        let response = serde_json::from_value(primary_ip_json()).unwrap();

        let primary_ip = validate_primary_ip(42, Ok(response), "nbg1").unwrap();
        assert_eq!(primary_ip.ip, "192.0.2.10");
    }

    #[test]
    fn test_validate_primary_ip_not_found() {
        let api_error = |status| {
            Err(HetznerError::Api {
                status,
                message: "error".to_string(),
            })
        };

        assert!(matches!(
            validate_primary_ip(42, api_error(404), "nbg1"),
            Err(HetznerError::PrimaryIpNotFound(42))
        ));
        // Other API errors are passed through
        assert!(matches!(
            validate_primary_ip(42, api_error(401), "nbg1"),
            Err(HetznerError::Api { status: 401, .. })
        ));
    }

    #[test]
    fn test_validate_primary_ip_wrong_type() {
        let response = primary_ip_response("type", "ipv6".into());

        assert!(matches!(
            validate_primary_ip(42, Ok(response), "nbg1"),
            Err(HetznerError::PrimaryIpWrongType { ip_type, .. }) if ip_type == "ipv6"
        ));
    }

    #[test]
    fn test_validate_primary_ip_location_mismatch() {
        let response = primary_ip_response("location", serde_json::json!({"name": "fsn1"}));

        assert!(matches!(
            validate_primary_ip(42, Ok(response), "nbg1"),
            Err(HetznerError::PrimaryIpLocationMismatch { ip_location, configured, .. })
                if ip_location == "fsn1" && configured == "nbg1"
        ));
    }

    #[test]
    fn test_validate_primary_ip_auto_delete() {
        let response = primary_ip_response("auto_delete", true.into());

        assert!(matches!(
            validate_primary_ip(42, Ok(response), "nbg1"),
            Err(HetznerError::PrimaryIpAutoDelete(42))
        ));
    }

    #[test]
    fn test_create_server_request_with_firewall() {
        let json = serde_json::to_value(request(None, None, Some(38))).unwrap();

        assert_eq!(json["firewalls"], serde_json::json!([{"firewall": 38}]));
        assert!(json.get("public_net").is_none());
    }

    /// Firewall API response in the format documented by Hetzner.
    fn firewall_response(
        rules: serde_json::Value,
        applied_to: serde_json::Value,
    ) -> FirewallResponse {
        serde_json::from_value(serde_json::json!({"firewall": {
            "id": 38,
            "name": "gitlab-runner",
            "labels": {},
            "created": "2026-12-01T12:00:00Z",
            "rules": rules,
            "applied_to": applied_to
        }}))
        .unwrap()
    }

    #[test]
    fn test_firewall_response_parsing_unused() {
        let firewall = firewall_response(serde_json::json!([]), serde_json::json!([])).firewall;

        assert_eq!(firewall.id, 38);
        assert_eq!(firewall.name, "gitlab-runner");
        assert_eq!(firewall.rule_count("in"), 0);
        assert_eq!(firewall.rule_count("out"), 0);
        assert!(!firewall.is_applied_to_server(17));
    }

    #[test]
    fn test_firewall_response_parsing_applied() {
        let firewall = firewall_response(
            serde_json::json!([{
                "description": "SSH",
                "direction": "in",
                "protocol": "tcp",
                "port": "22",
                "source_ips": ["192.0.2.1/32"],
                "destination_ips": []
            }]),
            serde_json::json!([
                {"type": "server", "server": {"id": 17}},
                {
                    "type": "label_selector",
                    "label_selector": {"selector": "env=prod"},
                    "applied_to_resources": [{"type": "server", "server": {"id": 18}}]
                }
            ]),
        )
        .firewall;

        assert_eq!(firewall.rule_count("in"), 1);
        assert_eq!(firewall.rule_count("out"), 0);
        // Directly and via label selector
        assert!(firewall.is_applied_to_server(17));
        assert!(firewall.is_applied_to_server(18));
        assert!(!firewall.is_applied_to_server(19));
    }

    #[test]
    fn test_validate_firewall() {
        let api_error = |status| {
            Err(HetznerError::Api {
                status,
                message: "error".to_string(),
            })
        };
        let response = firewall_response(serde_json::json!([]), serde_json::json!([]));

        assert_eq!(validate_firewall(38, Ok(response)).unwrap().id, 38);
        assert!(matches!(
            validate_firewall(38, api_error(404)),
            Err(HetznerError::FirewallNotFound(38))
        ));
        // Other API errors are passed through
        assert!(matches!(
            validate_firewall(38, api_error(401)),
            Err(HetznerError::Api { status: 401, .. })
        ));
    }
}
