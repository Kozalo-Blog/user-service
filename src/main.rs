mod repo;
mod dto;
mod env;
mod grpc;
mod rest;
mod observability;
mod auth;
mod context;
mod metrics;
mod tenants;
mod usecases;

use std::net::Ipv6Addr;
use std::sync::Arc;
use axum::http::StatusCode;
use axum::routing::get;
use axum_prometheus::PrometheusMetricLayer;
use axum_tracing_opentelemetry::middleware::{OtelAxumLayer, OtelInResponseLayer};
use prometheus::{Encoder, TextEncoder};
use tokio::join;
use tokio::net::TcpListener;
use tonic::transport::Server;
use tonic_tracing_opentelemetry::middleware::server::OtelGrpcLayer;
use tower::ServiceBuilder;
use crate::grpc::generated::user_service_server::UserServiceServer;
use crate::context::AppContext;
use crate::grpc::server::GrpcServer;

const AXUM_PORT: u16 = 8080;
const TONIC_PORT: u16 = 8090;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(debug_assertions)] dotenvy::dotenv()?;

    let tracer_provider = observability::init_tracing()?;
    autometrics::prometheus_exporter::init();

    let db_config = repo::DatabaseConfig::from_env()?;
    let db = repo::establish_database_connection(&db_config).await?;
    let rest_repos = Arc::new(repo::ProdRepositories::from_db(db));
    let grpc_repos = rest_repos.clone();

    let prometheus = prometheus::Registry::new();
    let ctx = AppContext {
        auth: auth::AuthConfig::from_env(),
        tenants: Arc::new(tenants::Tenants::from_env()?),
        metrics: metrics::Metrics::new(&prometheus)?,
    };
    let grpc_ctx = ctx.clone();

    let rest_srv_handle = tokio::spawn(async move {
        run_rest_server(rest_repos, ctx, prometheus).await
    });
    let grpc_srv_handle = tokio::spawn(async move {
        run_grpc_server(grpc_repos, grpc_ctx).await
    });

    let (rest_res, grpc_res) = join!(rest_srv_handle, grpc_srv_handle);
    rest_res??; grpc_res??;

    tracer_provider.shutdown()?;
    Ok(())
}

async fn run_rest_server(
    repos: Arc<repo::ProdRepositories>,
    ctx: AppContext,
    prometheus: prometheus::Registry,
) -> anyhow::Result<()> {
    let (prometheus_layer, metric_handle) = PrometheusMetricLayer::pair();

    let app = axum::Router::new()
        .nest("/api/rest/v1/user", rest::router(repos.clone(), ctx.clone()))
        .nest("/api/rest/v1/service", rest::service_router(repos, ctx))
        .layer(prometheus_layer)
        .layer(OtelInResponseLayer)
        .layer(OtelAxumLayer::default())
        .route("/metrics", get(|| async move {
            let auto_metrics = autometrics::prometheus_exporter::encode_to_string()
                .map_err(|e| {
                    tracing::error!(error = %e, "failed to encode autometrics");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?;
            let mut buffer = vec![];
            TextEncoder::new().encode(&prometheus.gather(), &mut buffer)
                .map_err(|e| {
                    tracing::error!(error = %e, "failed to encode prometheus metrics");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?;
            let custom_metrics = String::from_utf8(buffer)
                .map_err(|e| {
                    tracing::error!(error = %e, "prometheus metrics not valid UTF-8");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?;
            Ok::<String, StatusCode>(metric_handle.render() + &auto_metrics + &custom_metrics)
        }));

    let listener = TcpListener::bind((Ipv6Addr::UNSPECIFIED, AXUM_PORT)).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn run_grpc_server(repos: Arc<repo::ProdRepositories>, ctx: AppContext) -> anyhow::Result<()> {
    Server::builder()
        .layer(ServiceBuilder::new().layer(OtelGrpcLayer::default()))
        .add_service(UserServiceServer::new(GrpcServer::new(repos, ctx)))
        .serve_with_shutdown(([0,0,0,0], TONIC_PORT).into(), shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    tokio::signal::ctrl_c()
        .await
        .expect("failed to install CTRL+C signal handler");
    tracing::info!("shutting down the servers");
}
