use std::net::SocketAddr;
use std::sync::Arc;
use std::time::SystemTime;
use anyhow::anyhow;
use chrono::{DateTime, Months, Timelike, Utc};
use opentelemetry::trace::SpanId;
use tracing::subscriber::set_default;
use serde_json::json;
use tokio::net::TcpListener;
use tonic::Code;
use tonic::transport::{Channel, Server};
use crate::auth::AuthConfig;
use crate::context::AppContext;
use crate::grpc::generated::{ActivatePremiumRequest, ActivateServiceRequest, ExternalUser, GetUsersRequest, GetUserRequest, Location, PremiumVariant, RegistrationRequest, RegistrationStatus, Service, ServiceType, UpdateUserRequest};
use crate::metrics::Metrics;
use crate::tenants::{Permission, Tenants};
use crate::grpc::generated::update_user_request::Target;
use crate::grpc::generated::user_service_client::UserServiceClient;
use crate::grpc::generated::user_service_server::{UserService, UserServiceServer};
use crate::grpc::server::GrpcServer;
use crate::repo;
use crate::repo::test::mocks::mock_repositories;
use crate::repo::test::otel::setup_otel_test;
use crate::repo::users::Users;
use crate::repo::services::Services;

const TENANT_KEY: &str = "tenant-key";

#[tokio::test]
async fn test_all() -> anyhow::Result<()> {
    let addr = start_test_server(mock_repositories(), premium_ctx()).await?;
    let mut client = UserServiceClient::connect(format!("http://{}", addr)).await?;
    let premium_token = register_premium_service(&mut client).await?;

    let (ext_id, username, service_name) = (12345, "SadBot".to_owned(), "SadFavBot".to_owned());
    let get_req_by_internal_id = GetUserRequest {
        id: 1,
        by_external_id: false,
    };
    let get_req_by_external_id = GetUserRequest {
        id: ext_id,
        by_external_id: true,
    };
    test_get_not_found(&mut client, get_req_by_internal_id).await;
    test_get_not_found(&mut client, get_req_by_external_id).await;

    let registration_req = RegistrationRequest {
        user: Some(ExternalUser {
            external_id: ext_id,
            name: Some(username.clone()),
        }),
        service: Some(Service {
            name: service_name.clone(),
            kind: ServiceType::TelegramBot.into(),
        }),
        consent_info: Some(serde_json::from_value(json!({"test": true}))?),
    };
    test_registration(&mut client, registration_req.clone(), RegistrationStatus::Created).await?;
    test_registration(&mut client, registration_req, RegistrationStatus::AlreadyPresent).await?;

    let user = client.get(get_req_by_internal_id).await?.into_inner();
    assert!(!user.is_premium);
    let opts = user.options.unwrap();
    assert_eq!(opts.language_code, None);
    assert_eq!(opts.location, None);

    let (lang, latitude, longitude) = ("ru".to_owned(), 12.345, 67.890);
    client.update(UpdateUserRequest {
        id: 1,
        target: Some(Target::Language(lang.clone())),
    }).await?;
    client.update(UpdateUserRequest {
        id: 1,
        target: Some(Target::Location(Location { latitude, longitude })),
    }).await?;

    let month_later = Utc::now().with_nanosecond(0).unwrap()
        .checked_add_months(Months::new(1)).unwrap();
    let premium_req = ActivatePremiumRequest {
        id: 1,
        variant: PremiumVariant::Month as i32,
    };
    // granting premium needs a token, even while tokens are optional for the other calls
    let resp = client.activate_premium(premium_req).await;
    assert_eq!(resp.err().map(|s| s.code()), Some(Code::Unauthenticated));
    let resp = client.activate_premium(with_token(premium_req, &premium_token)?).await?.into_inner();
    let till: SystemTime = resp.active_till
        .ok_or(anyhow!("active_till must be present in the response"))?
        .try_into()?;
    let till: DateTime<Utc> = till.into();
    let till = till.with_nanosecond(0).unwrap();
    assert_eq!(till, month_later);

    let user = client.get(get_req_by_internal_id).await?.into_inner();
    assert_eq!(user.id, 1);
    assert_eq!(user.name, Some(username));
    assert!(user.is_premium);
    let opts = &user.options.unwrap();
    assert_eq!(opts.language_code, Some(lang.clone()));
    assert_eq!(opts.location, Some(Location { latitude, longitude }));

    // batch getMany: existing id resolved (keyed by the requested internal id), missing id omitted
    let resp = client.get_many(GetUsersRequest {
        ids: vec![1, 999],
        by_external_id: false,
        fields: None,
    }).await?.into_inner();
    assert_eq!(resp.users.len(), 1);
    let fetched = &resp.users[&1];
    assert_eq!(fetched.id, 1);
    assert!(fetched.is_premium);
    assert_eq!(fetched.options.as_ref().unwrap().language_code, Some(lang.clone()));

    // batch getMany by external id with a FieldMask projection; keyed by the requested external id
    let resp = client.get_many(GetUsersRequest {
        ids: vec![ext_id],
        by_external_id: true,
        fields: Some(prost_types::FieldMask {
            paths: vec!["options.language_code".to_owned()],
        }),
    }).await?.into_inner();
    assert_eq!(resp.users.len(), 1);
    let projected = &resp.users[&ext_id];   // keyed by the external id we asked for
    assert_eq!(projected.id, 1);            // inner id is still our internal id
    assert_eq!(projected.name, None);       // pruned
    assert!(!projected.is_premium);         // pruned (cleared to default)
    let opts = projected.options.as_ref().unwrap();
    assert_eq!(opts.language_code, Some(lang));
    assert_eq!(opts.location, None);        // pruned

    Ok(())
}

#[tokio::test]
async fn invalid_arguments() -> anyhow::Result<()> {
    let addr = start_test_server(mock_repositories(), premium_ctx()).await?;
    let mut client = UserServiceClient::connect(format!("http://{}", addr)).await?;
    let premium_token = register_premium_service(&mut client).await?;

    let resp = client.update(UpdateUserRequest {
        id: 1,
        target: None,
    }).await;
    assert_eq!(resp.err().map(|status| status.code()), Some(Code::InvalidArgument));

    let resp = client.activate_premium(with_token(ActivatePremiumRequest {
        id: 1,
        variant: 0,
    }, &premium_token)?).await;
    assert_eq!(resp.err().map(|status| status.code()), Some(Code::InvalidArgument));

    Ok(())
}

/// Two bots of one tenant share a user; tokens are checked and calls are counted per service.
#[tokio::test]
async fn test_service_auth() -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let metrics = Metrics::default();
    let ctx = AppContext {
        auth: AuthConfig { required: true },
        tenants: Arc::new(Tenants::single("kozalo", TENANT_KEY, &[])),
        metrics: metrics.clone(),
    };
    let addr = start_test_server(mock_repositories(), ctx).await?;
    let mut client = UserServiceClient::connect(format!("http://{}", addr)).await?;

    // only a known tenant can register services
    let resp = client.register_service(bot("FirstBot")).await;
    assert_eq!(resp.err().map(|s| s.code()), Some(Code::Unauthenticated));
    let resp = client.register_service(with_metadata(bot("FirstBot"), "x-tenant-key", "wrong")?).await;
    assert_eq!(resp.err().map(|s| s.code()), Some(Code::Unauthenticated));
    let first_token = client.register_service(with_metadata(bot("FirstBot"), "x-tenant-key", TENANT_KEY)?).await?
        .into_inner().token;
    let second_token = client.register_service(with_metadata(bot("SecondBot"), "x-tenant-key", TENANT_KEY)?).await?
        .into_inner().token;

    // new services of deprecated types can't be registered, the new types can
    #[allow(deprecated)]
    for kind in [ServiceType::TelegramChannel, ServiceType::Application] {
        let service = Service { name: "Old".to_owned(), kind: kind as i32 };
        let resp = client.register_service(with_metadata(service, "x-tenant-key", TENANT_KEY)?).await;
        assert_eq!(resp.err().map(|s| s.code()), Some(Code::InvalidArgument), "{kind:?}");
    }
    for kind in [ServiceType::ApplicationAndroid, ServiceType::ApplicationIos, ServiceType::ApplicationDesktop, ServiceType::ApplicationBackend] {
        let service = Service { name: format!("{kind:?}"), kind: kind as i32 };
        client.register_service(with_metadata(service, "x-tenant-key", TENANT_KEY)?).await?;
    }

    // the token is required and must be valid
    let get_req = || GetUserRequest { id: 42, by_external_id: true };
    let resp = client.get(get_req()).await;
    assert_eq!(resp.err().map(|s| s.code()), Some(Code::Unauthenticated));
    let resp = client.get(with_token(get_req(), "forged")?).await;
    assert_eq!(resp.err().map(|s| s.code()), Some(Code::Unauthenticated));

    // the first bot registers the user; the second bot doesn't see them until it activates itself
    let registration = RegistrationRequest {
        user: Some(ExternalUser { external_id: 42, name: None }),
        service: None,
        consent_info: Some(serde_json::from_value(json!({"test": true}))?),
    };
    let resp = client.register(with_token(registration, &first_token)?).await?.into_inner();
    assert_eq!(resp.status, RegistrationStatus::Created as i32);
    let resp = client.get(with_token(get_req(), &second_token)?).await;
    assert_eq!(resp.err().map(|s| s.code()), Some(Code::NotFound));
    let user = client.activate_service(with_token(ActivateServiceRequest { external_id: 42 }, &second_token)?).await?
        .into_inner();
    assert_eq!(user.id, 1);
    let user = client.get(with_token(get_req(), &second_token)?).await?.into_inner();
    assert_eq!(user.id, 1);

    // the tenant has no permission to grant premium
    let premium_req = ActivatePremiumRequest { id: 1, variant: PremiumVariant::Month as i32 };
    let resp = client.activate_premium(with_token(premium_req, &first_token)?).await;
    assert_eq!(resp.err().map(|s| s.code()), Some(Code::PermissionDenied));

    // nobody knows the user 43 yet
    let resp = client.activate_service(with_token(ActivateServiceRequest { external_id: 43 }, &second_token)?).await;
    assert_eq!(resp.err().map(|s| s.code()), Some(Code::NotFound));

    assert_eq!(metrics.requests_count("FirstBot", "register"), 1);
    assert_eq!(metrics.requests_count("SecondBot", "get"), 2);
    assert_eq!(metrics.requests_count("SecondBot", "activateService"), 2);
    Ok(())
}

/// The second bot registers a user it doesn't know yet, but the first bot does: no duplicate is created.
#[tokio::test]
async fn test_registration_with_another_bot() -> anyhow::Result<()> {
    let ctx = AppContext {
        tenants: Arc::new(Tenants::single("kozalo", TENANT_KEY, &[])),
        ..AppContext::default()
    };
    let addr = start_test_server(mock_repositories(), ctx).await?;
    let mut client = UserServiceClient::connect(format!("http://{}", addr)).await?;

    let first_token = client.register_service(with_metadata(bot("FirstBot"), "x-tenant-key", TENANT_KEY)?).await?
        .into_inner().token;
    let second_token = client.register_service(with_metadata(bot("SecondBot"), "x-tenant-key", TENANT_KEY)?).await?
        .into_inner().token;
    let registration = || RegistrationRequest {
        user: Some(ExternalUser { external_id: 42, name: None }),
        service: None,
        consent_info: Some(serde_json::from_value(json!({"test": true})).unwrap()),
    };

    let first = client.register(with_token(registration(), &first_token)?).await?.into_inner();
    let second = client.register(with_token(registration(), &second_token)?).await?.into_inner();
    assert_eq!(first.status, RegistrationStatus::Created as i32);
    assert_eq!(second.status, RegistrationStatus::AlreadyPresent as i32);
    assert_eq!(first.id, second.id);

    // an already linked user needs no consent...
    let without_consent = || RegistrationRequest { consent_info: None, ..registration() };
    let resp = client.register(with_token(without_consent(), &second_token)?).await?;
    assert_eq!(resp.into_inner().status, RegistrationStatus::AlreadyPresent as i32);
    // ...but `register` won't link a user to a new bot without it (`activateService` is for that)
    let third_token = client.register_service(with_metadata(bot("ThirdBot"), "x-tenant-key", TENANT_KEY)?).await?
        .into_inner().token;
    let resp = client.register(with_token(without_consent(), &third_token)?).await;
    assert_eq!(resp.err().map(|s| s.code()), Some(Code::InvalidArgument));
    Ok(())
}

#[tokio::test]
async fn test_span_hierarchy() -> anyhow::Result<()> {
    let (exporter, provider, subscriber) = setup_otel_test();
    let _guard = set_default(subscriber);

    // Call the handler directly in-process — no network, no thread boundaries,
    // so the thread-local subscriber is reliably active for all spans
    let server = GrpcServer::new(Arc::new(mock_repositories()), AppContext::default());
    let _ = server.get(tonic::Request::new(GetUserRequest { id: 1, by_external_id: false })).await;

    let _ = provider.force_flush();
    let spans = exporter.get_finished_spans().expect("Failed to get finished spans");

    println!("=== gRPC spans ({}) ===", spans.len());
    for span in &spans {
        println!(
            "  name={:?} trace_id={:?} span_id={:?} parent_span_id={:?}",
            span.name,
            span.span_context.trace_id(),
            span.span_context.span_id(),
            span.parent_span_id
        );
    }

    // We expect exactly 2 spans: the handler "get" and the repo "get"
    assert!(spans.len() >= 2, "Expected at least 2 spans, got {}", spans.len());

    let handler_span = spans.iter()
        .find(|s| s.name == "get" && s.parent_span_id == SpanId::INVALID)
        .expect("Should have a root handler 'get' span");
    let repo_span = spans.iter()
        .find(|s| s.name == "get" && s.span_context.span_id() != handler_span.span_context.span_id())
        .expect("Should have a repo 'get' span");

    // Same trace
    assert_eq!(
        handler_span.span_context.trace_id(),
        repo_span.span_context.trace_id(),
        "Handler and repo spans must share the same trace_id"
    );

    // Repo span is a child of the handler span
    assert_eq!(
        repo_span.parent_span_id,
        handler_span.span_context.span_id(),
        "Repo span's parent_span_id must equal handler span's span_id"
    );

    Ok(())
}

/// The only tenant may grant premium; tokens are optional.
fn premium_ctx() -> AppContext {
    AppContext {
        tenants: Arc::new(Tenants::single("kozalo", TENANT_KEY, &[Permission::ActivatePremium])),
        ..AppContext::default()
    }
}

async fn register_premium_service(client: &mut UserServiceClient<Channel>) -> anyhow::Result<String> {
    let token = client.register_service(with_metadata(bot("PremiumBot"), "x-tenant-key", TENANT_KEY)?).await?
        .into_inner().token;
    Ok(token)
}

fn bot(name: &str) -> Service {
    Service { name: name.to_owned(), kind: ServiceType::TelegramBot as i32 }
}

fn with_metadata<T>(message: T, key: &'static str, value: &str) -> anyhow::Result<tonic::Request<T>> {
    let mut request = tonic::Request::new(message);
    request.metadata_mut().insert(key, value.parse()?);
    Ok(request)
}

fn with_token<T>(message: T, token: &str) -> anyhow::Result<tonic::Request<T>> {
    with_metadata(message, "authorization", &format!("Bearer {token}"))
}

async fn start_test_server<U, S>(repos: repo::Repositories<U, S>, ctx: AppContext) -> anyhow::Result<SocketAddr>
where
    U: Users + Send + Sync + 'static,
    S: Services + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    tokio::spawn(async move {
        Server::builder()
            .add_service(UserServiceServer::new(GrpcServer::new(Arc::new(repos), ctx)))
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
            .await
            .expect("couldn't start a gRPC server");
    });

    Ok(addr)
}

async fn test_get_not_found(client: &mut UserServiceClient<Channel>, request: GetUserRequest) {
    let resp = client.get(request).await;
    assert!(resp.is_err());
    assert_eq!(resp.unwrap_err().code(), Code::NotFound);
}

async fn test_registration(
    client: &mut UserServiceClient<Channel>,
    request: RegistrationRequest,
    status: RegistrationStatus,
) -> anyhow::Result<()> {
    let resp = client.register(request).await?.into_inner();
    assert_eq!(resp.id, 1);
    assert_eq!(resp.status, status as i32);
    Ok(())
}
