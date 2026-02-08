use glob_match::glob_match;
use win_rpc_shared::config::{AclConfig, AclRule};

/// Access-control engine that evaluates ordered rules with glob patterns.
pub struct AclEngine {
    enabled: bool,
    rules: Vec<AclRule>,
}

impl AclEngine {
    /// Build an ACL engine from the agent configuration.
    pub fn new(config: &AclConfig) -> Self {
        Self {
            enabled: config.enabled,
            rules: config.rules.clone(),
        }
    }

    /// Check whether `principal` is allowed to invoke `function`.
    ///
    /// If ACL is disabled, every call is allowed.
    /// Rules are evaluated in order; the first rule whose principal pattern
    /// matches AND whose function list contains a matching pattern wins.
    /// If no rule matches, access is denied.
    pub fn is_allowed(&self, principal: &str, function: &str) -> bool {
        if !self.enabled {
            return true;
        }

        for rule in &self.rules {
            if !glob_match(&rule.principal, principal) {
                continue;
            }
            let function_matches = rule.functions.iter().any(|pat| glob_match(pat, function));
            if function_matches {
                return rule.allow;
            }
        }

        // No rule matched — deny by default.
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(principal: &str, functions: &[&str], allow: bool) -> AclRule {
        AclRule {
            principal: principal.to_string(),
            functions: functions.iter().map(|s| s.to_string()).collect(),
            allow,
        }
    }

    #[test]
    fn disabled_acl_allows_everything() {
        let engine = AclEngine::new(&AclConfig {
            enabled: false,
            rules: vec![],
        });
        assert!(engine.is_allowed("anyone", "anything"));
        assert!(engine.is_allowed("", ""));
    }

    #[test]
    fn specific_allow_and_deny() {
        let config = AclConfig {
            enabled: true,
            rules: vec![
                rule("admin", &["*"], true),
                rule("readonly", &["system.ping"], true),
                rule("readonly", &["*"], false),
            ],
        };
        let engine = AclEngine::new(&config);

        assert!(engine.is_allowed("admin", "system.ping"));
        assert!(engine.is_allowed("admin", "wua.scan_updates"));
        assert!(engine.is_allowed("readonly", "system.ping"));
        assert!(!engine.is_allowed("readonly", "wua.scan_updates"));
    }

    #[test]
    fn glob_matching_principals_and_functions() {
        // In glob_match, `\` is an escape char, so to match a literal backslash
        // the pattern must contain `\\`. In Rust string literals that's `\\\\`.
        let config = AclConfig {
            enabled: true,
            rules: vec![
                rule("DOMAIN\\\\admin*", &["*"], true),
                rule("DOMAIN\\\\user*", &["system.*"], true),
            ],
        };
        let engine = AclEngine::new(&config);

        assert!(engine.is_allowed("DOMAIN\\admin_joe", "wua.scan"));
        assert!(engine.is_allowed("DOMAIN\\user_jane", "system.ping"));
        assert!(!engine.is_allowed("DOMAIN\\user_jane", "wua.scan"));
        assert!(!engine.is_allowed("OTHER\\admin", "system.ping"));
    }

    #[test]
    fn no_matching_rule_denies() {
        let config = AclConfig {
            enabled: true,
            rules: vec![rule("admin", &["system.*"], true)],
        };
        let engine = AclEngine::new(&config);

        assert!(!engine.is_allowed("unknown", "system.ping"));
        assert!(!engine.is_allowed("admin", "wua.scan"));
    }
}
