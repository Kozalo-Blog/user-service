use std::sync::Arc;
use axum::extract::{MatchedPath, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum_route_error::RouteError;
use crate::auth::{authenticate, AuthError, AUTHORIZATION_HEADER};
use crate::context::AppContext;
use crate::dto::ServiceIdentity;
use crate::metrics::Interface;
use crate::repo::Repositories;
use crate::repo::services::Services;
use crate::repo::users::Users;
use crate::rest::RestError;

/// The authenticated service, put into the request extensions by [`authenticate_layer`].
/// `None` for a call without a token while authentication is not required.
#[derive(Clone)]
pub struct Caller(pub Option<ServiceIdentity>);

pub struct AuthState<U: Users, S: Services> {
    pub repos: Arc<Repositories<U, S>>,
    pub ctx: AppContext,
}

impl<U: Users, S: Services> Clone for AuthState<U, S> {
    fn clone(&self) -> Self {
        Self { repos: self.repos.clone(), ctx: self.ctx.clone() }
    }
}

/// Authenticates the caller by the `Authorization` header and counts the request in the metrics.
pub async fn authenticate_layer<U: Users, S: Services>(
    State(state): State<AuthState<U, S>>,
    mut request: Request,
    next: Next,
) -> Response {
    let header = request.headers()
        .get(AUTHORIZATION_HEADER)
        .map(|value| value.to_str().map_err(|_| AuthError::MalformedHeader))
        .transpose();
    let caller = match header {
        Ok(header) => authenticate(&state.repos.services, state.ctx.auth, header).await,
        Err(e) => Err(e),
    };
    let caller = match caller {
        Ok(caller) => caller,
        Err(e) => {
            state.ctx.metrics.record_auth_failure(Interface::Rest, e.reason());
            return auth_error_response(e);
        }
    };

    let method = format!("{} {}", request.method(), request.extensions().get::<MatchedPath>()
        .map(MatchedPath::as_str)
        .unwrap_or("unknown"));
    request.extensions_mut().insert(Caller(caller.clone()));
    let response = next.run(request).await;
    state.ctx.metrics.record_request(Interface::Rest, &method, caller.as_ref(), response.status().as_str());
    response
}

fn auth_error_response(e: AuthError) -> Response {
    let route_error = match e {
        AuthError::Internal(_) => {
            tracing::error!(error = %e, "Couldn't authenticate the caller");
            RouteError::new_internal_server()
        }
        _ => {
            tracing::warn!(error = %e, "Unauthenticated call");
            RouteError::new_unauthorized()
        }
    };
    route_error.set_error_data(RestError::from(e)).into_response()
}
