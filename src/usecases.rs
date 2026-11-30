//! Flows shared by the gRPC and REST interfaces.

use derive_more::Display;
use thiserror::Error;
use crate::auth::generate_token;
use crate::dto::{ExternalUser, RegistrationResponse, RegistrationStatus, SavedUser, Service, ServiceIdentity, ServiceRef, ServiceRegistrationStatus, ServiceType};
use crate::dto::error::TypeConversionError;
use crate::repo::Repositories;
use crate::repo::error::RepoError;
use crate::repo::services::Services;
use crate::repo::users::{UserId, UserLink, Users};
use crate::tenants::Tenants;

type RepoResult<T> = Result<T, RepoError<TypeConversionError>>;

#[derive(Debug, Display, Error)]
pub enum RegistrationError {
    #[display("the consent info is not set or invalid")]
    MissingConsent,
    #[display("{_0}")]
    Repo(RepoError<TypeConversionError>),
}

impl From<RepoError<TypeConversionError>> for RegistrationError {
    fn from(value: RepoError<TypeConversionError>) -> Self {
        Self::Repo(value)
    }
}

/// Registers the user for the service. A user already known in the service's id space
/// (e.g. through another Telegram bot) is linked to the service instead of being created twice.
/// The consent is needed unless the user is already linked to the service.
#[tracing::instrument(skip(repos, user, consent_info), fields(service_id = %service.id, external_id = %user.external_id))]
pub async fn register_user<U: Users, S: Services>(
    repos: &Repositories<U, S>,
    service: ServiceRef,
    user: ExternalUser,
    consent_info: Option<serde_json::Value>,
) -> Result<RegistrationResponse, RegistrationError> {
    let external_id = user.external_id;
    let response = match repos.users.find_in_id_space(service, external_id).await? {
        Some(UserLink { user_id, linked: true }) => {
            tracing::info!(user_id, "user already registered");
            RegistrationStatus::AlreadyPresent.with_id(user_id)
        }
        Some(UserLink { user_id, linked: false }) => {
            let consent_info = consent_info.ok_or(RegistrationError::MissingConsent)?;
            repos.users.link_service(user_id, service.id, external_id, Some(consent_info)).await?;
            tracing::info!(user_id, "user of another service linked to this one");
            RegistrationStatus::AlreadyPresent.with_id(user_id)
        }
        None => {
            let consent_info = consent_info.ok_or(RegistrationError::MissingConsent)?;
            let user_id = repos.users.register(user, service.id, consent_info).await?;
            tracing::info!(user_id, "user registered successfully");
            RegistrationStatus::Created.with_id(user_id)
        }
    };
    Ok(response)
}

/// Links a user known in the caller's id space to the caller, inheriting the consent.
/// Returns `None` if the id space doesn't know the user.
#[tracing::instrument(skip(repos, caller), fields(service = %caller.name, external_id = %external_id))]
pub async fn activate_service<U: Users, S: Services>(
    repos: &Repositories<U, S>,
    caller: &ServiceIdentity,
    external_id: i64,
) -> RepoResult<Option<SavedUser>> {
    let Some(link) = repos.users.find_in_id_space(caller.into(), external_id).await? else {
        tracing::info!("the user is unknown to the id space");
        return Ok(None);
    };
    if !link.linked {
        repos.users.link_service(link.user_id, caller.id, external_id, None).await?;
        tracing::info!(user_id = link.user_id, "user linked to the service with an inherited consent");
    }
    repos.users.get(UserId::Internal(link.user_id), None).await
}

/// Finds or creates the service named in the request of an unauthenticated caller.
// TODO(#31): remove together with the unauthenticated `register` flow
pub async fn legacy_service_ref<U: Users, S: Services>(
    repos: &Repositories<U, S>,
    service: &Service,
) -> RepoResult<ServiceRef> {
    let id = match repos.services.get_id(service).await? {
        Some(id) => id,
        None => repos.services.create(service.service_type, &service.name).await?,
    };
    Ok(ServiceRef { id, service_type: service.service_type })
}

#[derive(Debug, Display, Error)]
pub enum ServiceRegistrationError {
    #[display("the tenant key is missing or unknown")]
    UnknownTenant,
    #[display("the service belongs to another tenant")]
    Forbidden,
    #[display("the service type {_0:?} is deprecated")]
    DeprecatedType(ServiceType),
    #[display("{_0}")]
    Repo(RepoError<TypeConversionError>),
}

/// Registers the service for the tenant the key belongs to and returns a new token.
#[tracing::instrument(skip(repos, tenants, tenant_key), fields(service_name = %service.name, service_type = ?service.service_type))]
pub async fn register_service<U: Users, S: Services>(
    repos: &Repositories<U, S>,
    tenants: &Tenants,
    tenant_key: Option<&str>,
    service: &Service,
) -> Result<String, ServiceRegistrationError> {
    let tenant_id = tenant_key
        .and_then(|key| tenants.identify(key))
        .ok_or(ServiceRegistrationError::UnknownTenant)?;
    if service.service_type.is_deprecated() {
        return Err(ServiceRegistrationError::DeprecatedType(service.service_type));
    }
    let (token, token_hash) = generate_token();
    match repos.services.register(service, tenant_id, &token_hash).await
        .map_err(ServiceRegistrationError::Repo)?
    {
        ServiceRegistrationStatus::Forbidden => Err(ServiceRegistrationError::Forbidden),
        outcome => {
            tracing::info!(tenant_id, ?outcome, "token issued");
            Ok(token)
        }
    }
}
