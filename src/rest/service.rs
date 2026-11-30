use std::str::FromStr;
use std::sync::Arc;
use axum::{Extension, Json};
use axum::extract::{Path, Query};
use axum::http::HeaderMap;
use axum::routing::{get, patch, post};
use axum_route_error::RouteError;
use axum::http::StatusCode;
use crate::context::{AppContext, AuthorizationError};
use crate::dto::{Code, Location, RegistrationResponse, RegistrationStatus, Service, ServiceRef};
use crate::metrics::{caller_name, Interface};
use crate::rest::error::RestErrorExt;
use crate::{repo, usecases};
use crate::repo::users::{UpdateTarget, UserId, Users};
use crate::repo::services::Services;
use crate::rest::auth::{authenticate_layer, AuthState, Caller};
use crate::rest::{SearchParams, PremiumActivationResult, PremiumVariantRest, RegistrationRequest, RestError, ServiceRegistrationResult, Success, UserView};
use crate::tenants::{Permission, TENANT_KEY_HEADER};
use crate::usecases::{RegistrationError, ServiceRegistrationError};

/// JSON response group names for `GET /search` — users looked up by internal vs external id.
const BY_ID_GROUP: &str = "users_by_id";
const BY_EXTERNAL_ID_GROUP: &str = "users_by_external_id";

/// Routes of `/user`: every call is authenticated by the service token.
pub fn router<U, S>(repos: Arc<repo::Repositories<U, S>>, ctx: AppContext) -> axum::Router
where
    U: Users + Send + Sync + 'static,
    S: Services + Send + Sync + 'static,
{
    let auth_state = AuthState { repos: repos.clone(), ctx: ctx.clone() };
    axum::Router::new()
        .route("/{id}", get(get_user::<U, S>))
        .route("/external/{external_id}", get(get_external_user::<U, S>))
        .route("/external/{external_id}/activate", post(activate_service::<U, S>))
        .route("/search", get(search_users::<U, S>))
        .route("/external", post(register_user::<U, S>))
        .route("/{id}/language/{code}", patch(update_language::<U, S>))
        .route("/{id}/location/", patch(update_location::<U, S>))
        .route("/{id}/premium/activate/{variant}", post(activate_premium::<U, S>))
        .route_layer(axum::middleware::from_fn_with_state(auth_state, authenticate_layer::<U, S>))
        .layer(Extension(repos))
        .layer(Extension(ctx))
}

/// Routes of `/service`: registration of services by tenants.
pub fn service_router<U, S>(repos: Arc<repo::Repositories<U, S>>, ctx: AppContext) -> axum::Router
where
    U: Users + Send + Sync + 'static,
    S: Services + Send + Sync + 'static,
{
    axum::Router::new()
        .route("/", post(register_service::<U, S>))
        .layer(Extension(repos))
        .layer(Extension(ctx))
}

#[tracing::instrument(skip(repos, caller), fields(caller = caller.name(), user_id = %id))]
async fn get_user<U, S>(
    Extension(repos): Extension<Arc<repo::Repositories<U, S>>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Json<UserView>, RouteError>
where
    U: Users,
    S: Services,
{
    get_user_impl(repos, caller, UserId::Internal(id)).await
}

#[tracing::instrument(skip(repos, caller), fields(caller = caller.name(), external_id = %id))]
async fn get_external_user<U, S>(
    Extension(repos): Extension<Arc<repo::Repositories<U, S>>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Json<UserView>, RouteError>
where
    U: Users,
    S: Services,
{
    get_user_impl(repos, caller, UserId::External(id)).await
}

#[tracing::instrument(skip(repos, caller), fields(caller = caller_name(caller.as_ref()), external_id = %external_id))]
async fn activate_service<U, S>(
    Extension(repos): Extension<Arc<repo::Repositories<U, S>>>,
    Extension(Caller(caller)): Extension<Caller>,
    Path(external_id): Path<i64>,
) -> Result<Json<UserView>, RouteError<RestError>>
where
    U: Users,
    S: Services,
{
    let caller = caller.ok_or_else(|| RouteError::new_unauthorized()
        .set_error_data(RestError::new("this call requires the service token")))?;
    let user = usecases::activate_service(&repos, &caller, external_id).await
        .log_route_error("failed to activate the service")?
        .ok_or_else(|| RouteError::new_not_found()
            .set_error_data(RestError::new("the user is not registered with any service of this kind")))?;
    Ok(Json(user.into()))
}

#[tracing::instrument(skip(repos, caller, params), fields(caller = caller_name(caller.as_ref()), id = ?params.id, external_id = ?params.external_id))]
async fn search_users<U, S>(
    Extension(repos): Extension<Arc<repo::Repositories<U, S>>>,
    Extension(Caller(caller)): Extension<Caller>,
    Query(params): Query<SearchParams>,
) -> Result<Json<serde_json::Value>, RouteError<RestError>>
where
    U: Users,
    S: Services,
{
    let internal_ids = parse_ids(&params.id)
        .log_route_warn("invalid 'id' query parameter")?;
    let external_ids = parse_ids(&params.external_id)
        .log_route_warn("invalid 'external_id' query parameter")?;
    let ids: Vec<UserId> = internal_ids.into_iter().map(UserId::Internal)
        .chain(external_ids.into_iter().map(UserId::External))
        .collect();

    let paths: Option<Vec<String>> = params.fields
        .filter(|f| !f.trim().is_empty())
        .map(|f| f.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect());

    let users = repos.users.get_many(ids, caller.map(|c| c.id)).await
        .log_route_error("failed to fetch users")?;

    // Split the results into two id-keyed objects: { "internal": {..}, "external": {..} }.
    let (internal, external): (Vec<KeyedUser>, Vec<KeyedUser>) = users.into_iter()
        .map(|(key, user)| {
            let mut value = serde_json::to_value(UserView::from(user))?;
            if let Some(paths) = &paths {
                project_value(&mut value, paths);
            }
            Ok((key, value))
        })
        .collect::<Result<Vec<_>, serde_json::Error>>()
        .log_route_error("failed to serialize users")?
        .into_iter()
        .partition(|(key, _)| matches!(key, UserId::Internal(_)));

    let to_object = |entries: Vec<KeyedUser>| serde_json::Value::Object(
        entries.into_iter()
            .map(|(key, value)| (key.value().to_string(), value))
            .collect()
    );
    // Omit a group entirely when it has no results, rather than emitting an empty object.
    let response: serde_json::Map<String, serde_json::Value> = [(BY_ID_GROUP, internal), (BY_EXTERNAL_ID_GROUP, external)]
        .into_iter()
        .filter(|(_, entries)| !entries.is_empty())
        .map(|(name, entries)| (name.to_owned(), to_object(entries)))
        .collect();
    Ok(Json(serde_json::Value::Object(response)))
}

#[tracing::instrument(skip(repos, caller, req), fields(caller = caller_name(caller.as_ref()), external_id = %req.user.external_id))]
async fn register_user<U, S>(
    Extension(repos): Extension<Arc<repo::Repositories<U, S>>>,
    Extension(Caller(caller)): Extension<Caller>,
    Json(req): Json<RegistrationRequest>,
) -> Result<(StatusCode, Json<RegistrationResponse>), RouteError<RestError>>
where
    U: Users,
    S: Services,
{
    let service = match (&caller, req.service) {
        (Some(identity), _) => ServiceRef::from(identity),
        // TODO(#31): require the token and drop the `service` field
        (None, Some(service)) => usecases::legacy_service_ref(&repos, &service).await
            .log_route_error("failed to get the service")?,
        (None, None) => return Err(RouteError::new_bad_request()
            .set_error_data(RestError::new("either the service token or the 'service' field is required"))),
    };

    let response = match usecases::register_user(&repos, service, req.user, req.consent_info).await {
        Ok(response) => response,
        Err(e @ RegistrationError::MissingConsent) => return Err(e).log_route_warn("invalid registration request"),
        Err(RegistrationError::Repo(e)) => return Err(e).log_route_error("failed to register user"),
    };
    let status = match response.status {
        RegistrationStatus::Created => StatusCode::CREATED,
        RegistrationStatus::AlreadyPresent => StatusCode::FOUND,
    };
    Ok((status, Json(response)))
}

#[tracing::instrument(skip(repos, ctx, headers, service), fields(service_name = %service.name, service_type = ?service.service_type))]
async fn register_service<U, S>(
    Extension(repos): Extension<Arc<repo::Repositories<U, S>>>,
    Extension(ctx): Extension<AppContext>,
    headers: HeaderMap,
    Json(service): Json<Service>,
) -> Result<Json<ServiceRegistrationResult>, RouteError<RestError>>
where
    U: Users,
    S: Services,
{
    let tenant_key = headers.get(TENANT_KEY_HEADER)
        .and_then(|value| value.to_str().ok());
    let result = usecases::register_service(&repos, &ctx.tenants, tenant_key, &service).await
        .map(|token| Json(ServiceRegistrationResult { token }))
        .map_err(|e| {
            let route_error = match &e {
                ServiceRegistrationError::UnknownTenant => {
                    ctx.metrics.record_auth_failure(Interface::Rest, "bad_tenant_key");
                    RouteError::new_unauthorized()
                }
                ServiceRegistrationError::Forbidden => {
                    ctx.metrics.record_auth_failure(Interface::Rest, "forbidden");
                    RouteError::new_forbidden()
                }
                ServiceRegistrationError::DeprecatedType(_) => RouteError::new_bad_request(),
                ServiceRegistrationError::Repo(_) => RouteError::new_internal_server(),
            };
            tracing::warn!(error = %e, "service registration failed");
            route_error.set_error_data(RestError::from(e))
        });
    let code = result.as_ref().map_or_else(|e| e.status_code(), |_| StatusCode::OK);
    ctx.metrics.record_request(Interface::Rest, "POST /api/rest/v1/service", None, code.as_str());
    result
}

#[tracing::instrument(skip(repos, caller), fields(caller = caller.name(), user_id = %id, language_code = %code))]
async fn update_language<U, S>(
    Extension(repos): Extension<Arc<repo::Repositories<U, S>>>,
    Extension(caller): Extension<Caller>,
    Path((id, code)): Path<(i64, String)>,
) -> Result<Success, RouteError<RestError>>
where
    U: Users,
    S: Services,
{
    let lang_code: Code = code.try_into()
        .log_route_warn("invalid language code format")?;
    update_impl(repos, id, lang_code.into()).await
}

#[tracing::instrument(skip(repos, caller), fields(caller = caller.name(), user_id = %id, lat = %location.latitude, lon = %location.longitude))]
async fn update_location<U, S>(
    Extension(repos): Extension<Arc<repo::Repositories<U, S>>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Query(location): Query<Location>,
) -> Result<Success, RouteError<RestError>>
where
    U: Users,
    S: Services,
{
    location.validate()
        .log_route_warn("invalid location coordinates")?;
    update_impl(repos, id, location.into()).await
}

#[tracing::instrument(skip(repos, ctx, caller), fields(caller = caller_name(caller.as_ref()), user_id = %id, variant = %till))]
async fn activate_premium<U, S>(
    Extension(repos): Extension<Arc<repo::Repositories<U, S>>>,
    Extension(ctx): Extension<AppContext>,
    Extension(Caller(caller)): Extension<Caller>,
    Path((id, till)): Path<(i64, String)>,
) -> Result<Json<PremiumActivationResult>, RouteError<RestError>>
where
    U: Users,
    S: Services,
{
    ctx.authorize(Interface::Rest, caller.as_ref(), Permission::ActivatePremium)
        .map_err(|e| {
            let route_error = match e {
                AuthorizationError::Unauthenticated => RouteError::new_unauthorized(),
                AuthorizationError::Forbidden(_) => RouteError::new_forbidden(),
            };
            route_error.set_error_data(RestError::from(e))
        })?;
    let variant = PremiumVariantRest::from_str(&till)
        .log_route_warn("invalid premium variant")?;
    let activation_result = repos.users.activate_premium(id, variant.into()).await
        .log_route_error("failed to activate premium")?;
    tracing::info!(?activation_result, "premium activation completed");
    Ok(Json(PremiumActivationResult::from(activation_result)))
}

async fn get_user_impl<U, S>(
    repos: Arc<repo::Repositories<U, S>>,
    Caller(caller): Caller,
    id: UserId,
) -> Result<Json<UserView>, RouteError>
where
    U: Users,
    S: Services,
{
    let user = repos.users.get(id, caller.map(|c| c.id))
        .await?
        .ok_or(RouteError::new_not_found())?
        .into();
    Ok(Json(user))
}

/// A user serialized to JSON, tagged with the [`UserId`] it was requested under.
type KeyedUser = (UserId, serde_json::Value);

/// Parses a comma-separated id list (from a query parameter) into numeric ids, ignoring blanks.
fn parse_ids(raw: &Option<String>) -> Result<Vec<i64>, std::num::ParseIntError> {
    raw.as_deref().unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::parse::<i64>)
        .collect()
}

/// Prunes a JSON value in place, keeping only object keys named in `paths` (and, for keys with
/// nested selections like `options.language_code`, recursing into the selected sub-paths). Mirrors
/// the gRPC-side `project_user` semantics for `FieldMask` projections.
fn project_value(value: &mut serde_json::Value, paths: &[String]) {
    let serde_json::Value::Object(map) = value else { return };
    map.retain(|key, child| {
        if paths.iter().any(|p| p == key) {
            return true;
        }
        let prefix = format!("{key}.");
        let sub_paths: Vec<String> = paths.iter()
            .filter_map(|p| p.strip_prefix(&prefix).map(String::from))
            .collect();
        if sub_paths.is_empty() {
            false
        } else {
            project_value(child, &sub_paths);
            true
        }
    });
}

async fn update_impl<U, S>(
    repos: Arc<repo::Repositories<U, S>>,
    id: i64,
    target: UpdateTarget,
) -> Result<Success, RouteError<RestError>>
where
    U: Users,
    S: Services,
{
    repos.users.update_value(id, target).await
        .log_route_error("failed to update user")?;
    Ok(Success)
}
