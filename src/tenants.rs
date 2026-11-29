//! Tenants are the only parties allowed to register services. They are listed in a YAML file
//! that stores SHA-256 hashes of their keys, so the file itself is not a secret:
//!
//! ```yaml
//! tenants:
//!   - id: kozalo
//!     key_sha256: "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
//!     permissions: [activate_premium]   # optional
//! ```
//!
//! Permissions apply to every service of the tenant.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use anyhow::Context;
use derive_more::Display;
use serde_derive::Deserialize;
use sha2::{Digest, Sha256};
use crate::env::get_value_or_default;

pub const TENANT_KEY_HEADER: &str = "x-tenant-key";
const DEFAULT_TENANTS_FILE: &str = "/config/tenants.yaml";

/// Calls only the services of some tenants may make.
#[derive(Debug, Display, Copy, Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    /// `activatePremium`: the premium is shared by all the bots, so granting it is a privilege.
    #[display("activate_premium")]
    ActivatePremium,
}

#[derive(Deserialize)]
struct TenantsFile {
    tenants: Vec<TenantEntry>,
}

#[derive(Deserialize)]
struct TenantEntry {
    id: String,
    key_sha256: String,
    #[serde(default)]
    permissions: HashSet<Permission>,
}

#[derive(Default)]
pub struct Tenants {
    by_key_hash: HashMap<[u8; 32], String>,
    permissions: HashMap<String, HashSet<Permission>>,
}

impl Tenants {
    /// Loads the file named by `TENANTS_FILE`. A missing file disables service registration.
    pub fn from_env() -> anyhow::Result<Self> {
        let path: String = get_value_or_default("TENANTS_FILE", DEFAULT_TENANTS_FILE.to_owned());
        let path = Path::new(&path);
        if !path.exists() {
            tracing::warn!(path = %path.display(), "The tenants file is not found: registration of services is disabled");
            return Ok(Self::default());
        }
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("couldn't read {}", path.display()))?;
        let tenants = Self::parse(&content)
            .with_context(|| format!("invalid tenants file {}", path.display()))?;
        tracing::info!(count = tenants.by_key_hash.len(), "Tenants loaded");
        Ok(tenants)
    }

    pub fn parse(yaml: &str) -> anyhow::Result<Self> {
        let file: TenantsFile = serde_norway::from_str(yaml)?;
        let entries = file.tenants.into_iter()
            .map(|tenant| {
                let hash: [u8; 32] = hex::decode(tenant.key_sha256.trim())
                    .ok()
                    .and_then(|bytes| bytes.try_into().ok())
                    .with_context(|| format!("key_sha256 of tenant '{}' is not a hex-encoded SHA-256 hash", tenant.id))?;
                Ok((hash, tenant.id, tenant.permissions))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let (by_key_hash, permissions) = entries.into_iter()
            .map(|(hash, id, permissions)| ((hash, id.clone()), (id, permissions)))
            .unzip();
        Ok(Self { by_key_hash, permissions })
    }

    /// Returns the id of the tenant the key belongs to.
    pub fn identify(&self, key: &str) -> Option<&str> {
        let hash: [u8; 32] = Sha256::digest(key.as_bytes()).into();
        self.by_key_hash.get(&hash).map(String::as_str)
    }

    /// A tenant that is no longer in the file has no permissions, though its services still authenticate.
    pub fn has_permission(&self, tenant_id: &str, permission: Permission) -> bool {
        self.permissions.get(tenant_id)
            .is_some_and(|permissions| permissions.contains(&permission))
    }
}

#[cfg(test)]
impl Tenants {
    /// A single tenant with the given plain key and permissions.
    pub fn single(id: &str, key: &str, permissions: &[Permission]) -> Self {
        let hash: [u8; 32] = Sha256::digest(key.as_bytes()).into();
        Self {
            by_key_hash: HashMap::from([(hash, id.to_owned())]),
            permissions: HashMap::from([(id.to_owned(), permissions.iter().copied().collect())]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Permission, Tenants};

    #[test]
    fn identify_by_key() -> anyhow::Result<()> {
        // sha256("test") and sha256("other")
        let tenants = Tenants::parse(r#"
tenants:
  - id: kozalo
    key_sha256: "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
    permissions: [activate_premium]
  - id: partner
    key_sha256: "d9298a10d1b0735837dc4bd85dac641b0f3cef27a47e5d53a54f2f3f5b2fcffa"
"#)?;
        assert_eq!(tenants.identify("test"), Some("kozalo"));
        assert_eq!(tenants.identify("other"), Some("partner"));
        assert_eq!(tenants.identify("wrong"), None);

        assert!(tenants.has_permission("kozalo", Permission::ActivatePremium));
        assert!(!tenants.has_permission("partner", Permission::ActivatePremium));
        assert!(!tenants.has_permission("unknown", Permission::ActivatePremium));
        Ok(())
    }

    #[test]
    fn reject_invalid_entries() {
        assert!(Tenants::parse("tenants: [{id: x, key_sha256: nothex}]").is_err());
        let unknown_permission = "tenants: [{id: x, key_sha256: 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08, permissions: [rule_the_world]}]";
        assert!(Tenants::parse(unknown_permission).is_err());
    }
}
