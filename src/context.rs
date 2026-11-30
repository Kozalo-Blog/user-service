use std::sync::Arc;
use derive_more::Display;
use thiserror::Error;
use crate::auth::AuthConfig;
use crate::dto::ServiceIdentity;
use crate::metrics::{Interface, Metrics};
use crate::tenants::{Permission, Tenants};

/// Everything the servers need besides the repositories.
#[derive(Clone)]
pub struct AppContext {
    pub auth: AuthConfig,
    pub tenants: Arc<Tenants>,
    pub metrics: Metrics,
}

#[derive(Debug, Display, Error)]
pub enum AuthorizationError {
    #[display("this call requires the service token")]
    Unauthenticated,
    #[display("the tenant of the service has no '{_0}' permission")]
    Forbidden(Permission),
}

impl AppContext {
    /// Checks that the caller is authenticated (even while [`AuthConfig::required`] is off)
    /// and that its tenant has the permission. Rejections are counted in the metrics.
    pub fn authorize<'a>(
        &self,
        interface: Interface,
        caller: Option<&'a ServiceIdentity>,
        permission: Permission,
    ) -> Result<&'a ServiceIdentity, AuthorizationError> {
        let result = match caller {
            None => Err(AuthorizationError::Unauthenticated),
            Some(caller) if self.tenants.has_permission(&caller.tenant_id, permission) => Ok(caller),
            Some(_) => Err(AuthorizationError::Forbidden(permission)),
        };
        result.inspect_err(|e| {
            let reason = match e {
                AuthorizationError::Unauthenticated => "missing",
                AuthorizationError::Forbidden(_) => "forbidden",
            };
            tracing::warn!(error = %e, "unauthorized call");
            self.metrics.record_auth_failure(interface, reason);
        })
    }
}

#[cfg(test)]
impl Default for AppContext {
    fn default() -> Self {
        Self {
            auth: AuthConfig { required: false },
            tenants: Arc::new(Tenants::default()),
            metrics: Metrics::default(),
        }
    }
}
