//! Per-consumer metrics: who calls the service, how often and with what outcome.

use derive_more::Display;
use prometheus::{IntCounterVec, Opts, Registry};
#[cfg(test)]
use prometheus::core::Collector;
use crate::dto::ServiceIdentity;

/// The `service` label of calls made without a token.
// TODO(#31): drop once every consumer sends its token
pub const ANONYMOUS: &str = "anonymous";

/// The name logs and metrics attribute a call to.
pub fn caller_name(caller: Option<&ServiceIdentity>) -> &str {
    caller.map_or(ANONYMOUS, |identity| identity.name.as_str())
}

#[derive(Debug, Copy, Clone, Display)]
pub enum Interface {
    #[display("grpc")]
    Grpc,
    #[display("rest")]
    Rest,
}

#[derive(Clone)]
pub struct Metrics {
    requests: IntCounterVec,
    auth_failures: IntCounterVec,
}

impl Metrics {
    pub fn new(registry: &Registry) -> prometheus::Result<Self> {
        let requests = IntCounterVec::new(
            Opts::new("user_service_consumer_requests_total", "Requests by calling service, method and result code"),
            &["service", "tenant", "interface", "method", "code"])?;
        let auth_failures = IntCounterVec::new(
            Opts::new("user_service_auth_failures_total", "Rejected authentication attempts by reason"),
            &["interface", "reason"])?;
        registry.register(Box::new(requests.clone()))?;
        registry.register(Box::new(auth_failures.clone()))?;
        Ok(Self { requests, auth_failures })
    }

    /// `code` is the gRPC status code or the HTTP status of the response.
    pub fn record_request(&self, interface: Interface, method: &str, caller: Option<&ServiceIdentity>, code: &str) {
        let tenant = caller.map_or("", |identity| identity.tenant_id.as_str());
        self.requests
            .with_label_values(&[caller_name(caller), tenant, &interface.to_string(), method, code])
            .inc();
    }

    pub fn record_auth_failure(&self, interface: Interface, reason: &str) {
        self.auth_failures
            .with_label_values(&[&interface.to_string(), reason])
            .inc();
    }
}

#[cfg(test)]
impl Default for Metrics {
    fn default() -> Self {
        Self::new(&Registry::new()).expect("metrics must be registered in an empty registry")
    }
}

#[cfg(test)]
impl Metrics {
    pub fn requests_count(&self, service: &str, method: &str) -> u64 {
        self.requests.collect().iter()
            .flat_map(|family| family.get_metric())
            .filter(|metric| {
                let label = |name: &str| metric.get_label().iter()
                    .find(|pair| pair.name() == name)
                    .map(|pair| pair.value().to_owned());
                label("service").as_deref() == Some(service) && label("method").as_deref() == Some(method)
            })
            .map(|metric| metric.get_counter().value() as u64)
            .sum()
    }
}
