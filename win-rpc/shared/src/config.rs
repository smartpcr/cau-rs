use serde::Deserialize;

/// Top-level agent configuration, loaded from TOML.
#[derive(Debug, Clone, Deserialize)]
pub struct AgentConfig {
    #[serde(default = "default_listen")]
    pub listen: String,

    #[serde(default = "default_port")]
    pub port: u16,

    #[serde(default)]
    pub tls: Option<TlsConfig>,

    #[serde(default)]
    pub acl: AclConfig,

    #[serde(default = "default_log_level")]
    pub log_level: String,
}

fn default_listen() -> String {
    "0.0.0.0".into()
}

fn default_port() -> u16 {
    50051
}

fn default_log_level() -> String {
    "info".into()
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            listen: default_listen(),
            port: default_port(),
            tls: None,
            acl: AclConfig::default(),
            log_level: default_log_level(),
        }
    }
}

impl AgentConfig {
    pub fn from_toml(content: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(content)
    }

    pub fn socket_addr(&self) -> std::net::SocketAddr {
        format!("{}:{}", self.listen, self.port)
            .parse()
            .expect("invalid listen address")
    }
}

/// TLS configuration for the agent server.
#[derive(Debug, Clone, Deserialize)]
pub struct TlsConfig {
    pub cert_path: String,
    pub key_path: String,
    pub ca_cert_path: Option<String>,
    #[serde(default)]
    pub require_client_cert: bool,
}

/// Access control list configuration.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct AclConfig {
    #[serde(default)]
    pub enabled: bool,

    #[serde(default)]
    pub rules: Vec<AclRule>,
}

/// A single ACL rule mapping a principal pattern to allowed function patterns.
#[derive(Debug, Clone, Deserialize)]
pub struct AclRule {
    pub principal: String,
    pub functions: Vec<String>,
    #[serde(default = "default_allow")]
    pub allow: bool,
}

fn default_allow() -> bool {
    true
}

/// Client-side TLS configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct ClientTlsConfig {
    pub ca_cert_path: String,
    pub client_cert_path: Option<String>,
    pub client_key_path: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_minimal_config() {
        let toml = "";
        let config = AgentConfig::from_toml(toml).unwrap();
        assert_eq!(config.port, 50051);
        assert_eq!(config.listen, "0.0.0.0");
        assert!(!config.acl.enabled);
    }

    #[test]
    fn parse_full_config() {
        let toml = r#"
listen = "127.0.0.1"
port = 9000
log_level = "debug"

[tls]
cert_path = "C:\\certs\\server.pem"
key_path = "C:\\certs\\server-key.pem"
ca_cert_path = "C:\\certs\\ca.pem"
require_client_cert = true

[acl]
enabled = true

[[acl.rules]]
principal = "DOMAIN\\admin*"
functions = ["*"]
allow = true

[[acl.rules]]
principal = "DOMAIN\\readonly"
functions = ["system.*", "wua.scan_updates"]
allow = true
"#;
        let config = AgentConfig::from_toml(toml).unwrap();
        assert_eq!(config.port, 9000);
        assert!(config.tls.is_some());
        let tls = config.tls.unwrap();
        assert!(tls.require_client_cert);
        assert_eq!(config.acl.rules.len(), 2);
    }
}
