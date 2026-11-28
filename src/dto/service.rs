use derive_more::From;
use serde_derive::{Deserialize, Serialize};

#[derive(sqlx::Type, Serialize, Deserialize, Debug, Hash, Eq, PartialEq, Copy, Clone)]
#[sqlx(type_name = "service_type")]
#[sqlx(rename_all = "kebab-case")]
#[serde(rename_all = "kebab-case")]
pub enum ServiceType {
    TelegramBot,
    /// Deprecated: see [`ServiceType::is_deprecated`].
    TelegramChannel,
    Website,
    /// Deprecated in favour of the specific application types: see [`ServiceType::is_deprecated`].
    Application,
    AndroidApplication,
    #[sqlx(rename = "ios-application")]
    #[serde(rename = "ios-application")]
    IosApplication,
    DesktopApplication,
    Backend,
}

impl ServiceType {
    /// Services of a deprecated type keep working, but new ones can't be registered.
    pub fn is_deprecated(self) -> bool {
        matches!(self, ServiceType::TelegramChannel | ServiceType::Application)
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, From, PartialEq, Eq)]
pub struct Service {
    pub name: String,

    #[serde(alias = "type")]
    pub service_type: ServiceType,
}

/// A service that authenticated itself with its token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceIdentity {
    pub id: i32,
    pub name: String,
    pub service_type: ServiceType,
    pub tenant_id: String,
}

/// Just enough to decide which users a service can see: its own id and the id space of its type.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct ServiceRef {
    pub id: i32,
    pub service_type: ServiceType,
}

impl From<&ServiceIdentity> for ServiceRef {
    fn from(value: &ServiceIdentity) -> Self {
        Self { id: value.id, service_type: value.service_type }
    }
}

/// Outcome of `registerService`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceRegistration {
    /// A new service was created.
    Created,
    /// An existing service without an owner (registered before #24) was claimed by the tenant.
    Claimed,
    /// The owning tenant re-registered its service: the old token no longer works.
    Rotated,
    /// The service belongs to another tenant.
    Forbidden,
}
