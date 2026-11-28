use std::sync::Arc;
use crate::auth::AuthConfig;
use crate::metrics::Metrics;
use crate::tenants::Tenants;

/// Everything the servers need besides the repositories.
#[derive(Clone)]
pub struct AppContext {
    pub auth: AuthConfig,
    pub tenants: Arc<Tenants>,
    pub metrics: Metrics,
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
