use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use chrono::{DateTime, Utc};
use num_traits::PrimInt;
use tokio::sync::Mutex;
use crate::dto::{ExternalUser, PremiumVariant, SavedUser, Service, ServiceIdentity, ServiceRef, ServiceRegistrationStatus, ServiceType};
use crate::dto::error::TypeConversionError;
use crate::repo::error::RepoError;
use crate::repo::Repositories;
use crate::repo::services::{Services, TokenHash};
use crate::repo::users::{UpdateTarget, UserId, UserLink, Users};

pub trait CtorWithData<K: PrimInt, V> {
    fn with_data(data: HashMap<K, V>) -> Self;
}

macro_rules! create_mock_struct {
    ($type_name:ident, $id_type:ty, $key_type:ty, $value_type:ty, $data_field:ident $(, $extra_field:ident: $extra_type:ty)*) => {
        pub struct $type_name {
            id_seq: Arc<Mutex<dyn Iterator<Item=$id_type> + Send + Sync + 'static>>,
            $data_field: Arc<Mutex<HashMap<$key_type, $value_type>>>,
            $($extra_field: Arc<Mutex<$extra_type>>,)*
        }

        impl Default for $type_name {
            fn default() -> Self {
                Self {
                    id_seq: Arc::new(Mutex::new((1..).into_iter())),
                    $data_field: Arc::new(Mutex::new(HashMap::new())),
                    $($extra_field: Arc::new(Mutex::new(Default::default())),)*
                }
            }
        }

        impl CtorWithData<$key_type, $value_type> for $type_name {
            fn with_data(data: HashMap<$key_type, $value_type>) -> Self {
                Self {
                    $data_field: Arc::new(Mutex::new(data)),
                    ..Self::default()
                }
            }
        }

        impl $type_name {
            async fn gen_id(&self) -> $id_type {
                self.id_seq.lock().await
                    .next().expect("The range is endless")
            }
        }
    };
}

create_mock_struct!(ServicesMock, i32, i32, Service, services, owners: HashMap<i32, ServiceOwner>);
// all services share the id space of the users in the mock
create_mock_struct!(UsersMock, i64, ExternalId, SavedUser, users, links: HashSet<(i64, i32)>);

/// The tenant that owns a service in [`ServicesMock`] and the hash of the service's current token.
struct ServiceOwner {
    tenant_id: String,
    token_hash: TokenHash,
}

impl Services for ServicesMock {
    async fn create(&self, service_type: ServiceType, name: &str) -> Result<i32, RepoError<TypeConversionError>> {
        tracing::info!(name, ?service_type, "mock: service created");
        let id = self.gen_id().await;
        let service = (name.to_string(), service_type).into();
        self.services.lock().await
            .insert(id, service);
        Ok(id)
    }

    async fn get_id(&self, service: &Service) -> Result<Option<i32>, RepoError<TypeConversionError>> {
        // since this is just a mock, use the simplest O(n) search
        self.services.lock().await
            .iter()
            .filter(|(_, srv)| *srv == service)
            .take(1)
            .map(|(id, _)| Ok(*id))
            .next()
            .transpose()
    }

    async fn register(
        &self,
        service: &Service,
        tenant_id: &str,
        token_hash: &TokenHash,
    ) -> Result<ServiceRegistrationStatus, RepoError<TypeConversionError>> {
        let existing_id = self.get_id(service).await?;
        let (id, outcome) = match existing_id {
            None => (self.create(service.service_type, &service.name).await?, ServiceRegistrationStatus::Created),
            Some(id) => match self.owners.lock().await.get(&id) {
                None => (id, ServiceRegistrationStatus::Claimed),
                Some(owner) if owner.tenant_id == tenant_id => (id, ServiceRegistrationStatus::Rotated),
                Some(_) => return Ok(ServiceRegistrationStatus::Forbidden),
            }
        };
        self.owners.lock().await
            .insert(id, ServiceOwner { tenant_id: tenant_id.to_owned(), token_hash: *token_hash });
        Ok(outcome)
    }

    async fn find_by_token_hash(
        &self,
        token_hash: &TokenHash,
    ) -> Result<Option<ServiceIdentity>, RepoError<TypeConversionError>> {
        let owners = self.owners.lock().await;
        let services = self.services.lock().await;
        let identity = owners.iter()
            .find(|(_, owner)| owner.token_hash == *token_hash)
            .and_then(|(id, owner)| services.get(id).map(|service| ServiceIdentity {
                id: *id,
                name: service.name.clone(),
                service_type: service.service_type,
                tenant_id: owner.tenant_id.clone(),
            }));
        Ok(identity)
    }
}

pub type ExternalId = i64;

impl Users for UsersMock {
    #[tracing::instrument(skip(self), fields(user_id = %id))]
    async fn get(
        &self,
        id: UserId,
        service_id: Option<i32>,
    ) -> Result<Option<SavedUser>, RepoError<TypeConversionError>> {
        Ok(self.get_many(vec![id], service_id).await?
            .remove(&id))
    }

    async fn get_many(
        &self,
        ids: Vec<UserId>,
        service_id: Option<i32>,
    ) -> Result<HashMap<UserId, SavedUser>, RepoError<TypeConversionError>> {
        let users = self.users.lock().await;
        let links = self.links.lock().await;
        let found = ids.into_iter()
            .filter_map(|id| match id {
                UserId::Internal(internal_id) => users.values().find(|usr| usr.id == internal_id),
                UserId::External(external_id) => users.get(&external_id)
                    .filter(|usr| service_id.is_none_or(|srv_id| links.contains(&(usr.id, srv_id)))),
            }.map(|usr| (id, usr.clone())))
            .collect();
        Ok(found)
    }

    async fn register(
        &self,
        user: ExternalUser,
        service_id: i32,
        _: serde_json::Value,
    ) -> Result<i64, RepoError<TypeConversionError>> {
        tracing::info!(?user, service_id, "mock: user registered");
        let id = self.gen_id().await;
        let saved_user = SavedUser {
            id,
            name: user.name,
            language_code: None,
            location: None,
            premium_till: None,
        };

        self.users.lock().await
            .insert(user.external_id as ExternalId, saved_user);
        self.links.lock().await
            .insert((id, service_id));
        Ok(id)
    }

    async fn find_in_id_space(
        &self,
        service: ServiceRef,
        external_id: i64,
    ) -> Result<Option<UserLink>, RepoError<TypeConversionError>> {
        let links = self.links.lock().await;
        let link = self.users.lock().await
            .get(&external_id)
            .map(|usr| UserLink {
                user_id: usr.id,
                linked: links.contains(&(usr.id, service.id)),
            });
        Ok(link)
    }

    async fn link_service(
        &self,
        user_id: i64,
        service_id: i32,
        _: i64,
        _: Option<serde_json::Value>,
    ) -> Result<(), RepoError<TypeConversionError>> {
        tracing::info!(user_id, service_id, "mock: user linked to the service");
        self.links.lock().await
            .insert((user_id, service_id));
        Ok(())
    }

    async fn update_value(&self, user_id: i64, target: UpdateTarget) -> Result<(), RepoError<TypeConversionError>> {
        tracing::info!(user_id, ?target, "mock: user value updated");
        self.modify_user(user_id, |user| {
            match target {
                UpdateTarget::Language(code) => { user.language_code.replace(code); },
                UpdateTarget::Location { latitude, longitude } => { user.location.replace((latitude, longitude).into()); },
            }
        }).await.map_err(|e| RepoError::Database(e.into()))
    }

    async fn activate_premium(
        &self,
        user_id: i64,
        variant: PremiumVariant,
    ) -> Result<Option<DateTime<Utc>>, RepoError<TypeConversionError>> {
        tracing::info!(user_id, ?variant, "mock: premium activated");
        let premium_active = self.find_user(user_id).await
            .map_err(|e| RepoError::Database(e.into()))?
            .premium_till.is_some();
        if premium_active {
            return Ok(None)
        }

        self.modify_user(user_id, |user| {
            user.premium_till.replace(variant.into());
        }).await.map_err(|e| RepoError::Database(e.into()))?;
        Ok(Some(variant.into()))
    }
}

impl UsersMock {
    async fn find_user(&self, id: i64) -> Result<SavedUser, sqlx::Error> {
        let external_id = self.find_external_id(id).await?;
        let user = self.users.lock().await
            .get(&external_id)
            .expect("user must be in the HashMap here!")
            .clone();
        Ok(user)
    }

    async fn modify_user(&self, id: i64, mut action: impl FnMut(&mut SavedUser)) -> Result<(), sqlx::Error> {
        let external_id = self.find_external_id(id).await?;
        let mut users = self.users.lock().await;
        let user= users.get_mut(&external_id)
            .expect("user must be in the HashMap here!");
        action(user);
        Ok(())
    }

    async fn find_external_id(&self, id: i64) -> Result<ExternalId, sqlx::Error> {
        self.users.lock().await.iter()
            .filter(|(_, u)| u.id == id)
            .map(|(ext_id, _)| *ext_id)
            .take(1)
            .next()
            .ok_or(sqlx::Error::RowNotFound)
    }
}

pub type MockRepositories = Repositories<UsersMock, ServicesMock>;

pub fn mock_repositories() -> MockRepositories {
    Repositories::new(
        UsersMock::default(),
        ServicesMock::default(),
    )
}
