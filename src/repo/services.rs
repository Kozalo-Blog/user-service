use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use crate::dto::{Service, ServiceIdentity, ServiceRegistrationStatus, ServiceType};
use crate::dto::error::TypeConversionError;
use crate::repo::error::RepoError;

pub type TokenHash = [u8; 32];

pub trait Services: Send + Sync {
    // TODO(#31): `create` and `get_id` serve only the legacy unauthenticated `register` flow.
    fn create(
        &self,
        service_type: ServiceType,
        name: &str,
    ) -> impl Future<Output = Result<i32, RepoError<TypeConversionError>>> + Send;
    fn get_id(
        &self,
        service: &Service,
    ) -> impl Future<Output = Result<Option<i32>, RepoError<TypeConversionError>>> + Send;

    /// Creates the service, claims an unowned one or rotates the token of a service owned by `tenant_id`.
    fn register(
        &self,
        service: &Service,
        tenant_id: &str,
        token_hash: &TokenHash,
    ) -> impl Future<Output = Result<ServiceRegistrationStatus, RepoError<TypeConversionError>>> + Send;
    fn find_by_token_hash(
        &self,
        token_hash: &TokenHash,
    ) -> impl Future<Output = Result<Option<ServiceIdentity>, RepoError<TypeConversionError>>> + Send;
}

pub struct ServicesPostgres {
    pool: sqlx::Pool<sqlx::Postgres>,
    id_cache: Arc<RwLock<HashMap<ServiceKey, i32>>>,
    token_cache: Arc<RwLock<HashMap<TokenHash, ServiceIdentity>>>,
}

impl ServicesPostgres {
    pub fn new(pool: sqlx::Pool<sqlx::Postgres>) -> Self {
        Self {
            pool,
            id_cache: Arc::new(RwLock::new(HashMap::new())),
            token_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

impl Services for ServicesPostgres {
    #[tracing::instrument(skip(self), fields(service_type = ?service_type, name = %name))]
    async fn create(&self, service_type: ServiceType, name: &str) -> Result<i32, RepoError<TypeConversionError>> {
        tracing::info!("creating new service");
        let result = sqlx::query_scalar!("INSERT INTO Services (type, name) VALUES ($1, $2) RETURNING id",
                service_type as ServiceType, name)
            .fetch_one(&self.pool)
            .await?;
        tracing::info!(service_id = %result, "service created successfully");
        Ok(result)
    }

    #[tracing::instrument(skip(self), fields(service_name = %service.name, service_type = ?service.service_type))]
    async fn get_id(&self, service: &Service) -> Result<Option<i32>, RepoError<TypeConversionError>> {
        let cached_id = {
            self.id_cache
                .read().await
                .get(&service.clone().into())
                .copied()
        };
        let id = if cached_id.is_none() {
            tracing::debug!("cache miss - fetching service ID from database");
            let fetched_id = sqlx::query_scalar!("SELECT id FROM Services WHERE name = $1 AND type = $2",
                    &service.name, service.service_type as ServiceType)
                .fetch_optional(&self.pool)
                .await?;
            if let Some(id) = fetched_id {
                tracing::debug!(service_id = %id, "service ID found, caching");
                self.id_cache
                    .write().await
                    .insert(service.clone().into(), id);
            } else {
                tracing::debug!("service not found in database");
            }
            fetched_id
        } else {
            tracing::debug!(cached_id = ?cached_id, "cache hit - using cached service ID");
            cached_id
        };
        Ok(id)
    }

    #[tracing::instrument(skip(self, token_hash), fields(service_name = %service.name, service_type = ?service.service_type, tenant_id = %tenant_id))]
    async fn register(
        &self,
        service: &Service,
        tenant_id: &str,
        token_hash: &TokenHash,
    ) -> Result<ServiceRegistrationStatus, RepoError<TypeConversionError>> {
        let mut tx = self.pool.begin().await?;
        let existing = sqlx::query!(
            "SELECT id, tenant_id FROM Services WHERE name = $1 AND type = $2 FOR UPDATE",
            &service.name, service.service_type as ServiceType)
            .fetch_optional(&mut *tx)
            .await?;

        let (service_id, outcome) = match existing {
            None => {
                let id = sqlx::query_scalar!(
                    "INSERT INTO Services (name, type, tenant_id, token_hash) VALUES ($1, $2, $3, $4) RETURNING id",
                    &service.name, service.service_type as ServiceType, tenant_id, token_hash.as_slice())
                    .fetch_one(&mut *tx)
                    .await?;
                (id, ServiceRegistrationStatus::Created)
            }
            Some(row) if row.tenant_id.as_deref().is_some_and(|owner| owner != tenant_id) => {
                tracing::warn!(owner = ?row.tenant_id, "the service belongs to another tenant");
                return Ok(ServiceRegistrationStatus::Forbidden);
            }
            Some(row) => {
                sqlx::query!("UPDATE Services SET tenant_id = $2, token_hash = $3 WHERE id = $1",
                        row.id, tenant_id, token_hash.as_slice())
                    .execute(&mut *tx)
                    .await?;
                let outcome = if row.tenant_id.is_none() { ServiceRegistrationStatus::Claimed } else { ServiceRegistrationStatus::Rotated };
                (row.id, outcome)
            }
        };
        tx.commit().await?;

        // the old token must stop working at once
        self.token_cache.write().await
            .retain(|_, identity| identity.id != service_id);
        tracing::info!(service_id, ?outcome, "service registered");
        Ok(outcome)
    }

    #[tracing::instrument(skip_all)]
    async fn find_by_token_hash(
        &self,
        token_hash: &TokenHash,
    ) -> Result<Option<ServiceIdentity>, RepoError<TypeConversionError>> {
        if let Some(identity) = self.token_cache.read().await.get(token_hash).cloned() {
            return Ok(Some(identity));
        }
        let identity = sqlx::query_as!(ServiceIdentity,
                r#"SELECT id, name, type AS "service_type: ServiceType", tenant_id AS "tenant_id!"
                FROM Services WHERE token_hash = $1"#, token_hash.as_slice())
            .fetch_optional(&self.pool)
            .await?;
        if let Some(identity) = &identity {
            self.token_cache.write().await
                .insert(*token_hash, identity.clone());
        }
        Ok(identity)
    }
}

#[derive(Hash, Eq, PartialEq)]
struct ServiceKey(String, ServiceType);

impl From<Service> for ServiceKey {
    fn from(value: Service) -> Self {
        Self(value.name, value.service_type)
    }
}
