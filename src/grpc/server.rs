use std::sync::Arc;
use std::time::SystemTime;
use autometrics::autometrics;
use derive_more::Constructor;
use tonic::{Request, Response, Status};
use crate::auth::{authenticate, AUTHORIZATION_HEADER};
use crate::context::{AppContext, AuthorizationError};
use crate::grpc::generated::user_service_server::UserService;
use crate::grpc::generated::{ActivatePremiumRequest, ActivatePremiumResponse, ActivateServiceRequest, GetUsersRequest, GetUsersResponse, GetUserRequest, PremiumVariant, RegistrationRequest, RegistrationResponse, Service, ServiceRegistrationResponse, ServiceType, UpdateUserRequest, User};
use crate::grpc::generated::project_user;
use crate::grpc::generated::update_user_request::Target;
use crate::dto::{ServiceIdentity, ServiceRef};
use crate::{dto, repo, usecases};
use crate::metrics::{caller_name, Interface};
use crate::repo::users::{UserId, Users};
use crate::repo::services::Services;
use crate::grpc::error::{internal_status, IntoStatusExt, IntoStatusOptionExt};
use crate::tenants::{Permission, TENANT_KEY_HEADER};
use crate::usecases::{RegistrationError, ServiceRegistrationError};

#[derive(Constructor)]
pub struct GrpcServer<U, S>
where
    U: Users,
    S: Services,
{
    repos: Arc<repo::Repositories<U, S>>,
    ctx: AppContext,
}

type Caller = Option<ServiceIdentity>;

impl<U: Users, S: Services> GrpcServer<U, S> {
    /// Identifies the calling service; the rejected attempts are counted in the metrics.
    async fn authenticate<T>(&self, request: &Request<T>) -> Result<Caller, Status> {
        let header = request.metadata()
            .get(AUTHORIZATION_HEADER)
            .map(|value| value.to_str().map_err(|_| Status::unauthenticated("the authorization header is not valid ASCII")))
            .transpose()?;
        let caller = authenticate(&self.repos.services, self.ctx.auth, header).await
            .inspect_err(|e| self.ctx.metrics.record_auth_failure(Interface::Grpc, e.reason()))?;
        // every handler declares an empty `caller` field in its span
        tracing::Span::current().record("caller", caller_name(caller.as_ref()));
        Ok(caller)
    }

    /// Counts the call in the metrics and passes its result through.
    fn observe<T>(&self, method: &str, caller: &Caller, result: Result<T, Status>) -> Result<T, Status> {
        let code = result.as_ref()
            .map_or_else(|status| status.code(), |_| tonic::Code::Ok);
        self.ctx.metrics.record_request(Interface::Grpc, method, caller.as_ref(), &format!("{code:?}"));
        result
    }

    async fn get_impl(&self, caller: &Caller, req: GetUserRequest) -> Result<User, Status> {
        let id = if req.by_external_id {
            UserId::External(req.id)
        } else {
            UserId::Internal(req.id)
        };
        self.repos.users.get(id, caller.as_ref().map(|c| c.id)).await
            .into_status()?
            .map(Into::into)
            .ok_or_not_found("The user is not found")
    }

    async fn get_many_impl(&self, caller: &Caller, req: GetUsersRequest) -> Result<GetUsersResponse, Status> {
        let mask = req.fields.filter(|m| !m.paths.is_empty());
        let ids = req.ids.into_iter()
            .map(|id| if req.by_external_id { UserId::External(id) } else { UserId::Internal(id) })
            .collect();

        let users = self.repos.users.get_many(ids, caller.as_ref().map(|c| c.id)).await
            .into_status()?
            .into_iter()
            .map(|(key, user)| {
                let mut user: User = user.into();
                if let Some(mask) = &mask {
                    project_user(&mut user, &mask.paths);
                }
                (key.value(), user)
            })
            .collect();
        Ok(GetUsersResponse { users })
    }

    async fn register_impl(&self, caller: &Caller, req: RegistrationRequest) -> Result<RegistrationResponse, Status> {
        let service = match caller {
            Some(identity) => ServiceRef::from(identity),
            // TODO(#31): require the token and drop the `service` field
            None => {
                let service = req.service
                    .ok_or_invalid_argument("The 'service' field is not set")
                    .and_then(to_dto_service)?;
                usecases::legacy_service_ref(&self.repos, &service).await
                    .into_status()?
            }
        };
        let external_user: dto::ExternalUser = req.user
            .map(Into::into)
            .ok_or_invalid_argument("The 'user' field is not set")?;
        let consent_info = req.consent_info
            .and_then(|info| serde_json::to_value(info).ok());

        let response = usecases::register_user(&self.repos, service, external_user, consent_info).await
            .map_err(|e| match e {
                RegistrationError::MissingConsent => Status::invalid_argument(e.to_string()),
                RegistrationError::Repo(e) => internal_status(e),
            })?;
        Ok(response.into())
    }

    async fn update_impl(&self, req: UpdateUserRequest) -> Result<(), Status> {
        let grpc_target = req.target
            .ok_or_invalid_argument("The 'target' field is not set")?;
        if let Target::Location(ref loc) = grpc_target {
            dto::Location { latitude: loc.latitude, longitude: loc.longitude }
                .validate()
                .into_invalid_argument()?;
        }
        let repo_target = grpc_target.try_into()
            .into_invalid_argument()?;
        self.repos.users.update_value(req.id, repo_target).await
            .into_status()?;
        tracing::info!("user updated successfully");
        Ok(())
    }

    async fn activate_premium_impl(
        &self,
        caller: &Caller,
        req: ActivatePremiumRequest,
    ) -> Result<ActivatePremiumResponse, Status> {
        self.ctx.authorize(Interface::Grpc, caller.as_ref(), Permission::ActivatePremium)
            .map_err(authorization_status)?;
        let grpc_variant = PremiumVariant::try_from(req.variant)
            .into_invalid_argument()?;
        let variant = grpc_variant.try_into()
            .into_invalid_argument()?;
        let updated = self.repos.users.activate_premium(req.id, variant).await
            .into_status()?;

        let response = updated
            .inspect(|till| tracing::info!(active_till = %till, "premium activated successfully"))
            .map(|till| ActivatePremiumResponse {
                updated: true,
                active_till: Some(SystemTime::from(till).into()),
            })
            .unwrap_or_else(|| {
                tracing::warn!("premium activation failed - user not found");
                ActivatePremiumResponse {
                    updated: false,
                    active_till: None,
                }
            });
        Ok(response)
    }

    async fn activate_service_impl(&self, caller: &Caller, req: ActivateServiceRequest) -> Result<User, Status> {
        let caller = caller.as_ref()
            .ok_or_else(|| Status::unauthenticated("activateService requires the service token"))?;
        usecases::activate_service(&self.repos, caller, req.external_id).await
            .into_status()?
            .map(Into::into)
            .ok_or_not_found("The user is not registered with any service of this kind")
    }

    async fn register_service_impl(&self, request: Request<Service>) -> Result<ServiceRegistrationResponse, Status> {
        let tenant_key = request.metadata()
            .get(TENANT_KEY_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let service = to_dto_service(request.into_inner())?;
        let token = usecases::register_service(&self.repos, &self.ctx.tenants, tenant_key.as_deref(), &service).await
            .map_err(|e| match e {
                ServiceRegistrationError::UnknownTenant => {
                    self.ctx.metrics.record_auth_failure(Interface::Grpc, "bad_tenant_key");
                    Status::unauthenticated(e.to_string())
                }
                ServiceRegistrationError::Forbidden => {
                    self.ctx.metrics.record_auth_failure(Interface::Grpc, "forbidden");
                    Status::permission_denied(e.to_string())
                }
                ServiceRegistrationError::DeprecatedType(_) => Status::invalid_argument(e.to_string()),
                ServiceRegistrationError::Repo(e) => internal_status(e),
            })?;
        Ok(ServiceRegistrationResponse { token })
    }
}

#[tonic::async_trait]
impl<U, S> UserService for GrpcServer<U, S>
where
    U: Users + Send + Sync + 'static,
    S: Services + Send + Sync + 'static,
{
    #[tracing::instrument(skip(self, request), fields(caller, user_id = %request.get_ref().id, by_external_id = %request.get_ref().by_external_id))]
    #[autometrics]
    async fn get(&self, request: Request<GetUserRequest>) -> Result<Response<User>, Status> {
        let caller = self.authenticate(&request).await?;
        let result = self.get_impl(&caller, request.into_inner()).await;
        self.observe("get", &caller, result).map(Response::new)
    }

    #[tracing::instrument(skip(self, request), fields(caller, ids_count = request.get_ref().ids.len(), by_external_id = %request.get_ref().by_external_id))]
    #[autometrics]
    async fn get_many(&self, request: Request<GetUsersRequest>) -> Result<Response<GetUsersResponse>, Status> {
        let caller = self.authenticate(&request).await?;
        let result = self.get_many_impl(&caller, request.into_inner()).await;
        self.observe("getMany", &caller, result).map(Response::new)
    }

    #[tracing::instrument(skip(self, request), fields(
        caller,
        external_id = request.get_ref().user.as_ref().map(|u| u.external_id).unwrap_or(0),
        service_name = request.get_ref().service.as_ref().map(|s| s.name.as_str()).unwrap_or("")
    ))]
    #[autometrics]
    async fn register(&self, request: Request<RegistrationRequest>) -> Result<Response<RegistrationResponse>, Status> {
        let caller = self.authenticate(&request).await?;
        let result = self.register_impl(&caller, request.into_inner()).await;
        self.observe("register", &caller, result).map(Response::new)
    }

    #[tracing::instrument(skip(self, request), fields(caller, user_id = %request.get_ref().id))]
    #[autometrics]
    async fn update(&self, request: Request<UpdateUserRequest>) -> Result<Response<()>, Status> {
        let caller = self.authenticate(&request).await?;
        let result = self.update_impl(request.into_inner()).await;
        self.observe("update", &caller, result).map(Response::new)
    }

    #[tracing::instrument(skip(self, request), fields(caller, user_id = %request.get_ref().id, variant = %request.get_ref().variant))]
    #[autometrics]
    async fn activate_premium(
        &self,
        request: Request<ActivatePremiumRequest>,
    ) -> Result<Response<ActivatePremiumResponse>, Status> {
        let caller = self.authenticate(&request).await?;
        let result = self.activate_premium_impl(&caller, request.into_inner()).await;
        self.observe("activatePremium", &caller, result).map(Response::new)
    }

    #[tracing::instrument(skip(self, request), fields(service_name = %request.get_ref().name, kind = %request.get_ref().kind))]
    #[autometrics]
    async fn register_service(
        &self,
        request: Request<Service>,
    ) -> Result<Response<ServiceRegistrationResponse>, Status> {
        let result = self.register_service_impl(request).await;
        self.observe("registerService", &None, result).map(Response::new)
    }

    #[tracing::instrument(skip(self, request), fields(caller, external_id = %request.get_ref().external_id))]
    #[autometrics]
    async fn activate_service(&self, request: Request<ActivateServiceRequest>) -> Result<Response<User>, Status> {
        let caller = self.authenticate(&request).await?;
        let result = self.activate_service_impl(&caller, request.into_inner()).await;
        self.observe("activateService", &caller, result).map(Response::new)
    }
}

fn authorization_status(e: AuthorizationError) -> Status {
    match e {
        AuthorizationError::Unauthenticated => Status::unauthenticated(e.to_string()),
        AuthorizationError::Forbidden(_) => Status::permission_denied(e.to_string()),
    }
}

fn to_dto_service(service: Service) -> Result<dto::Service, Status> {
    let grpc_service_type: ServiceType = service.kind.try_into()
        .into_invalid_argument()?;
    let service_type: dto::ServiceType = grpc_service_type.try_into()
        .into_invalid_argument()?;
    Ok((service.name, service_type).into())
}
