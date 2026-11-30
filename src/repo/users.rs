use std::collections::HashMap;
use chrono::{DateTime, Utc};
use derive_more::{Constructor, From};
use num_traits::Zero;
use sqlx::postgres::PgQueryResult;
use crate::dto::{SavedUser, Code, ExternalUser, error::TypeConversionError, Location, PremiumVariant, ServiceRef, ServiceType};
use crate::repo::error::RepoError;

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum UserId {
    Internal(i64),
    External(i64),
}

impl UserId {
    /// The underlying numeric id, regardless of kind.
    pub fn value(self) -> i64 {
        match self {
            UserId::Internal(id) | UserId::External(id) => id,
        }
    }
}

impl std::fmt::Display for UserId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UserId::Internal(id) => write!(f, "internal:{id}"),
            UserId::External(id) => write!(f, "external:{id}"),
        }
    }
}

#[derive(Debug, From)]
pub enum UpdateTarget {
    Language(Code),
    Location { latitude: f64, longitude: f64 },
}

impl From<Location> for UpdateTarget {
    fn from(value: Location) -> Self {
        let Location { latitude, longitude } = value;
        Self::Location { latitude, longitude }
    }
}

/// A user found in the id space of a service.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct UserLink {
    pub user_id: i64,
    /// Whether the user is already mapped to the service the lookup was made for.
    pub linked: bool,
}

pub trait Users: Send + Sync {
    /// External ids are resolved among the users mapped to `service_id`, or among all users if it's `None`.
    fn get(
        &self,
        id: UserId,
        service_id: Option<i32>,
    ) -> impl Future<Output = Result<Option<SavedUser>, RepoError<TypeConversionError>>> + Send;
    /// Batch fetch. Keyed by the [`UserId`] the caller passed so results can be correlated.
    /// Missing ids are simply absent from the map. `service_id` scopes external ids as in [`Users::get`].
    fn get_many(
        &self,
        ids: Vec<UserId>,
        service_id: Option<i32>,
    ) -> impl Future<Output = Result<HashMap<UserId, SavedUser>, RepoError<TypeConversionError>>> + Send;
    fn register(
        &self,
        user: ExternalUser,
        service_id: i32,
        consent_info: serde_json::Value,
    ) -> impl Future<Output = Result<i64, RepoError<TypeConversionError>>> + Send;
    /// Looks the user up in the id space of the service (see [`shares_telegram_ids`]).
    fn find_in_id_space(
        &self,
        service: ServiceRef,
        external_id: i64,
    ) -> impl Future<Output = Result<Option<UserLink>, RepoError<TypeConversionError>>> + Send;
    /// Maps an existing user to one more service and records the consent for it.
    /// Without `consent_info`, the consent is inherited from the service the user consented to first.
    fn link_service(
        &self,
        user_id: i64,
        service_id: i32,
        external_id: i64,
        consent_info: Option<serde_json::Value>,
    ) -> impl Future<Output = Result<(), RepoError<TypeConversionError>>> + Send;
    fn update_value(
        &self,
        user_id: i64,
        target: UpdateTarget,
    ) -> impl Future<Output = Result<(), RepoError<TypeConversionError>>> + Send;
    fn activate_premium(
        &self,
        user_id: i64,
        variant: PremiumVariant,
    ) -> impl Future<Output = Result<Option<DateTime<Utc>>, RepoError<TypeConversionError>>> + Send;
}

#[derive(Clone, Constructor)]
pub struct UsersPostgres {
    pool: sqlx::Pool<sqlx::Postgres>
}

impl Users for UsersPostgres {
    #[tracing::instrument(skip(self), fields(user_id = %id, service_id = ?service_id))]
    async fn get(
        &self,
        id: UserId,
        service_id: Option<i32>,
    ) -> Result<Option<SavedUser>, RepoError<TypeConversionError>> {
        let result = match id {
            UserId::Internal(id) => {
                tracing::debug!(id, "fetching user by internal ID");
                Self::get_user_internal(&self.pool, id).await
            }
            UserId::External(external_id) => {
                tracing::debug!(external_id, "fetching user by external ID");
                // TODO(#31): make `service_id` mandatory once every consumer sends its token
                sqlx::query_as!(UserInternal,
                    "SELECT id, name, language_code, location, premium_till FROM Users u
                    JOIN User_Service_Mappings usm ON u.id = usm.user_id
                    WHERE external_id = $1 AND ($2::int IS NULL OR usm.service_id = $2)
                    ORDER BY u.id LIMIT 1", external_id, service_id)
                .fetch_optional(&self.pool)
                .await
            }
        };
        match result {
            Ok(Some(user)) => {
                tracing::debug!("user found in database");
                user.try_into().map_err(RepoError::Other).map(Some)
            }
            Ok(None) => {
                tracing::debug!("user not found in database");
                Ok(None)
            }
            Err(e) => {
                tracing::error!(error = %e, "database error while fetching user");
                Err(e.into())
            }
        }
    }

    #[tracing::instrument(skip(self), fields(ids_count = ids.len(), service_id = ?service_id))]
    async fn get_many(
        &self,
        ids: Vec<UserId>,
        service_id: Option<i32>,
    ) -> Result<HashMap<UserId, SavedUser>, RepoError<TypeConversionError>> {
        let (internal, external): (Vec<UserId>, Vec<UserId>) = ids.into_iter()
            .partition(|id| matches!(id, UserId::Internal(_)));
        let internal_ids: Vec<i64> = internal.into_iter().map(UserId::value).collect();
        let external_ids: Vec<i64> = external.into_iter().map(UserId::value).collect();

        let internal = if internal_ids.is_empty() {
            Vec::new()
        } else {
            tracing::debug!(count = internal_ids.len(), "fetching users by internal IDs");
            sqlx::query_as!(UserInternal,
                "SELECT id, name, language_code, location, premium_till FROM Users WHERE id = ANY($1)",
                &internal_ids)
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(|user| SavedUser::try_from(user).map(|u| (UserId::Internal(u.id), u)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(RepoError::Other)?
        };

        let external = if external_ids.is_empty() {
            Vec::new()
        } else {
            tracing::debug!(count = external_ids.len(), "fetching users by external IDs");
            // Select external_id alongside so we can key results by the requested (external) id.
            sqlx::query!(
                "SELECT DISTINCT usm.external_id, u.id, u.name, u.language_code, u.location, u.premium_till
                FROM Users u
                JOIN User_Service_Mappings usm ON u.id = usm.user_id
                WHERE usm.external_id = ANY($1) AND ($2::int IS NULL OR usm.service_id = $2)",
                &external_ids, service_id)
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(|r| {
                let key = UserId::External(r.external_id);
                let user = UserInternal {
                    id: r.id,
                    name: r.name,
                    language_code: r.language_code,
                    location: r.location,
                    premium_till: r.premium_till,
                };
                SavedUser::try_from(user).map(|u| (key, u))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(RepoError::Other)?
        };

        let result: HashMap<UserId, SavedUser> = internal.into_iter().chain(external).collect();
        tracing::debug!(found = result.len(), "users fetched from database");
        Ok(result)
    }

    #[tracing::instrument(skip(self, user, consent_info), fields(external_id = %user.external_id, service_id = %service_id))]
    async fn register(
        &self,
        user: ExternalUser,
        service_id: i32,
        consent_info: serde_json::Value,
    ) -> Result<i64, RepoError<TypeConversionError>> {
        tracing::debug!("starting user registration transaction");
        let mut tx = self.pool.begin().await?;

        tracing::debug!("inserting user into Users table");
        let user_id = sqlx::query_scalar!("INSERT INTO Users (name) VALUES ($1) RETURNING id",
                user.name)
            .fetch_one(&mut *tx)
            .await?;
        tracing::debug!(user_id, "user created with ID");

        tracing::debug!("inserting user-service mapping");
        let rows = sqlx::query!(
            "INSERT INTO User_Service_Mappings (user_id, service_id, external_id)
             VALUES ($1, $2, $3) ON CONFLICT (service_id, external_id) DO NOTHING",
            user_id, service_id, user.external_id
        )
            .execute(&mut *tx)
            .await?;

        if rows.rows_affected() == 0 {
            tracing::debug!(orphan_user_id = %user_id, "concurrent registration detected, rolling back orphan");
            tx.rollback().await?;
            return Ok(sqlx::query_scalar!(
                "SELECT user_id FROM User_Service_Mappings
                 WHERE service_id = $1 AND external_id = $2",
                service_id, user.external_id
            )
                .fetch_one(&self.pool)
                .await?);
        }

        tracing::debug!("inserting consent information");
        sqlx::query!("INSERT INTO Consents (uid, service_id, info) VALUES ($1, $2, $3)",
                user_id, service_id, consent_info)
            .execute(&mut *tx)
            .await?;

        tracing::debug!("committing transaction");
        tx.commit().await?;
        tracing::info!(user_id, "user registered successfully");
        Ok(user_id)
    }

    #[tracing::instrument(skip(self), fields(service_id = %service.id, service_type = ?service.service_type, external_id = %external_id))]
    async fn find_in_id_space(
        &self,
        service: ServiceRef,
        external_id: i64,
    ) -> Result<Option<UserLink>, RepoError<TypeConversionError>> {
        let link = sqlx::query_as!(UserLink,
                r#"SELECT usm.user_id, bool_or(usm.service_id = $2) AS "linked!"
                FROM User_Service_Mappings usm
                JOIN Services s ON s.id = usm.service_id
                WHERE usm.external_id = $1 AND (usm.service_id = $2 OR ($3 AND s.type = 'telegram-bot'))
                GROUP BY usm.user_id
                ORDER BY usm.user_id
                LIMIT 1"#,
                external_id, service.id, shares_telegram_ids(service.service_type))
            .fetch_optional(&self.pool)
            .await?;
        tracing::debug!(?link, "looked up the user in the id space");
        Ok(link)
    }

    #[tracing::instrument(skip(self, consent_info), fields(user_id = %user_id, service_id = %service_id, external_id = %external_id))]
    async fn link_service(
        &self,
        user_id: i64,
        service_id: i32,
        external_id: i64,
        consent_info: Option<serde_json::Value>,
    ) -> Result<(), RepoError<TypeConversionError>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query!(
            "INSERT INTO User_Service_Mappings (user_id, service_id, external_id)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
            user_id, service_id, external_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query!(
            "INSERT INTO Consents (uid, service_id, info)
             VALUES ($1, $2, COALESCE($3, (
                 SELECT jsonb_build_object('inherited_from_service_id', c.service_id) FROM Consents c
                 WHERE c.uid = $1 ORDER BY c.obtained_at LIMIT 1)))
             ON CONFLICT (uid, service_id) DO NOTHING",
            user_id, service_id, consent_info)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        tracing::info!(inherited_consent = consent_info.is_none(), "user linked to the service");
        Ok(())
    }

    #[tracing::instrument(skip(self), fields(user_id = %user_id, update_target = ?target))]
    async fn update_value(&self, user_id: i64, target: UpdateTarget) -> Result<(), RepoError<TypeConversionError>> {
        tracing::debug!("updating user value");
        let rows_affected = match target {
            UpdateTarget::Language(code) => self.update_language(user_id, code).await,
            UpdateTarget::Location { latitude, longitude } => self.update_location(user_id, latitude, longitude).await,
        }?.rows_affected();

        if rows_affected.is_zero() {
            tracing::warn!("no rows affected - user not found");
            Err(sqlx::Error::RowNotFound.into())
        } else {
            tracing::info!(rows_affected, "user value updated successfully");
            Ok(())
        }
    }

    #[tracing::instrument(skip(self), fields(user_id = %user_id, variant = ?variant))]
    async fn activate_premium(
        &self,
        user_id: i64,
        variant: PremiumVariant,
    ) -> Result<Option<DateTime<Utc>>, RepoError<TypeConversionError>> {
        tracing::debug!("fetching current premium status");
        let Some(current_premium_till) = sqlx::query!(
            "SELECT premium_till FROM Users WHERE id = $1",
            user_id
        )
            .fetch_optional(&self.pool)
            .await?
            .map(|row| row.premium_till)
        else {
            tracing::warn!("user not found");
            return Ok(None);
        };

        let start_datetime = current_premium_till.unwrap_or_else(|| {
            tracing::debug!("no existing premium - starting from now");
            Utc::now()
        });
        let till = variant + start_datetime;
        tracing::debug!(premium_till = %till, "calculated new premium expiry");

        let rows_affected = sqlx::query!(
            "UPDATE Users SET premium_till = $2
             WHERE id = $1 AND premium_till IS NOT DISTINCT FROM $3",
            user_id, till, current_premium_till
        ).execute(&self.pool).await?.rows_affected();

        if rows_affected == 0 {
            tracing::warn!("concurrent premium activation detected");
            return Err(sqlx::Error::RowNotFound.into());
        }

        tracing::info!(premium_till = %till, "premium activated successfully");
        Ok(Some(till))
    }
}

impl UsersPostgres {
    async fn update_language(&self, user_id: i64, language: Code) -> Result<PgQueryResult, sqlx::Error> {
        tracing::debug!(?language, "updating language");
        let lang_code: String = language.into();
        sqlx::query!("UPDATE Users SET language_code = $2 WHERE id = $1", user_id, lang_code)
            .execute(&self.pool)
            .await
    }

    async fn update_location(
        &self,
        user_id: i64,
        latitude: f64,
        longitude: f64,
    ) -> Result<PgQueryResult, sqlx::Error> {
        tracing::debug!(latitude, longitude, "updating location");
        sqlx::query!("UPDATE Users SET location = ARRAY[$2::float8, $3::float8] WHERE id = $1", user_id, latitude, longitude)
            .execute(&self.pool)
            .await
    }

    async fn get_user_internal<'a, E>(executor: E, id: i64) -> Result<Option<UserInternal>, sqlx::Error>
    where E: sqlx::Executor<'a, Database = sqlx::Postgres>
    {
        sqlx::query_as!(UserInternal,
                    "SELECT id, name, language_code, location, premium_till FROM Users WHERE id = $1", id)
            .fetch_optional(executor)
            .await
    }
}

#[derive(sqlx::FromRow)]
struct UserInternal {
    id: i64,
    name: Option<String>,
    language_code: Option<String>,
    location: Option<Vec<f64>>,
    premium_till: Option<DateTime<Utc>>
}

impl TryFrom<UserInternal> for SavedUser {
    type Error = TypeConversionError;

    fn try_from(value: UserInternal) -> Result<Self, Self::Error> {
        let language_code = value.language_code
            .map(|code| code.try_into())
            .transpose()
            .map_err(TypeConversionError::new)?;

        let location = value.location
            .map(|loc| loc.try_into())
            .transpose()
            .map_err(TypeConversionError::new)?;

        Ok(Self {
            id: value.id,
            name: value.name,
            language_code,
            location,
            premium_till: value.premium_till,
        })
    }
}

/// Telegram bots see the same user ids, so a user of one bot is the same user for every other bot.
/// Any other kind of service has an id space of its own.
fn shares_telegram_ids(service_type: ServiceType) -> bool {
    matches!(service_type, ServiceType::TelegramBot)
}
