//! Tenants are the only parties allowed to register services. They are listed in a YAML file
//! that stores SHA-256 hashes of their keys, so the file itself is not a secret:
//!
//! ```yaml
//! tenants:
//!   - id: kozalo
//!     key_sha256: "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
//! ```

use std::collections::HashMap;
use std::path::Path;
use anyhow::Context;
use serde_derive::Deserialize;
use sha2::{Digest, Sha256};
use crate::env::get_value_or_default;

pub const TENANT_KEY_HEADER: &str = "x-tenant-key";
const DEFAULT_TENANTS_FILE: &str = "/config/tenants.yaml";

#[derive(Deserialize)]
struct TenantsFile {
    tenants: Vec<TenantEntry>,
}

#[derive(Deserialize)]
struct TenantEntry {
    id: String,
    key_sha256: String,
}

#[derive(Default)]
pub struct Tenants {
    by_key_hash: HashMap<[u8; 32], String>,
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
        let by_key_hash = file.tenants.into_iter()
            .map(|tenant| {
                let hash: [u8; 32] = hex::decode(tenant.key_sha256.trim())
                    .ok()
                    .and_then(|bytes| bytes.try_into().ok())
                    .with_context(|| format!("key_sha256 of tenant '{}' is not a hex-encoded SHA-256 hash", tenant.id))?;
                Ok((hash, tenant.id))
            })
            .collect::<anyhow::Result<_>>()?;
        Ok(Self { by_key_hash })
    }

    /// Returns the id of the tenant the key belongs to.
    pub fn identify(&self, key: &str) -> Option<&str> {
        let hash: [u8; 32] = Sha256::digest(key.as_bytes()).into();
        self.by_key_hash.get(&hash).map(String::as_str)
    }
}

#[cfg(test)]
impl Tenants {
    /// A single tenant with the given plain key.
    pub fn single(id: &str, key: &str) -> Self {
        let hash: [u8; 32] = Sha256::digest(key.as_bytes()).into();
        Self { by_key_hash: HashMap::from([(hash, id.to_owned())]) }
    }
}

#[cfg(test)]
mod tests {
    use super::Tenants;

    #[test]
    fn identify_by_key() -> anyhow::Result<()> {
        // sha256("test")
        let tenants = Tenants::parse(r#"
tenants:
  - id: kozalo
    key_sha256: "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
"#)?;
        assert_eq!(tenants.identify("test"), Some("kozalo"));
        assert_eq!(tenants.identify("wrong"), None);
        Ok(())
    }

    #[test]
    fn reject_invalid_hash() {
        assert!(Tenants::parse("tenants: [{id: x, key_sha256: nothex}]").is_err());
    }
}
