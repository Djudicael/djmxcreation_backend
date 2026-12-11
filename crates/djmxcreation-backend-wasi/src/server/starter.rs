use std::sync::Arc;

use crate::{
    router::{
        about_me_router::AboutMeRouter, contact_router::ContactRouter,
        observability_router::ObservabilityRouter, project_router::ProjectRouter,
    },
    service::service_register::ServiceRegister,
};
use app_config::config::Config;
use axum::{
    Router,
    extract::{DefaultBodyLimit, Request},
    http::{HeaderValue, header},
    middleware::Next,
    response::Response,
};
use repository::config::{
    db::DatabaseConfig,
    storage::{StorageClient, get_storage_client},
};
use tower_http::{
    cors::{AllowOrigin, CorsLayer},
    trace::TraceLayer,
};

#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context;
#[cfg(not(target_arch = "wasm32"))]
use axum::{BoxError, Json, error_handling::HandleErrorLayer, extract::MatchedPath, routing::get};
#[cfg(not(target_arch = "wasm32"))]
use hyper::StatusCode;
#[cfg(not(target_arch = "wasm32"))]
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::json;
#[cfg(not(target_arch = "wasm32"))]
use std::{future::ready, net::SocketAddr, time::Duration};
#[cfg(not(target_arch = "wasm32"))]
use tower::ServiceBuilder;
#[cfg(not(target_arch = "wasm32"))]
use tracing::{error, info, warn};

/// Default maximum request body size for JSON and non-upload routes (1 MiB).
const DEFAULT_MAX_BODY_BYTES: usize = 1024 * 1024;

#[cfg(not(target_arch = "wasm32"))]
const HTTP_TIMEOUT_SECS: u64 = 30;

#[cfg(not(target_arch = "wasm32"))]
const EXPONENTIAL_SECONDS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

#[cfg(not(target_arch = "wasm32"))]
static METRICS_HANDLE: std::sync::OnceLock<PrometheusHandle> = std::sync::OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
fn get_or_init_metrics() -> &'static PrometheusHandle {
    METRICS_HANDLE.get_or_init(|| {
        PrometheusBuilder::new()
            .set_buckets_for_metric(
                Matcher::Full("http_requests_duration_seconds".to_string()),
                EXPONENTIAL_SECONDS,
            )
            .expect("invalid prometheus bucket configuration")
            .install_recorder()
            .expect("failed to install prometheus recorder")
    })
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    response
}

#[cfg(not(target_arch = "wasm32"))]
async fn handle_timeout_error(err: BoxError) -> (StatusCode, Json<serde_json::Value>) {
    if err.is::<tower::timeout::error::Elapsed>() {
        (
            StatusCode::REQUEST_TIMEOUT,
            Json(json!({
                "error": format!("request took longer than the {HTTP_TIMEOUT_SECS}s timeout")
            })),
        )
    } else {
        error!(error = %err, "unhandled middleware error");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "internal server error" })),
        )
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn track_metrics(request: Request, next: Next) -> Response {
    let path = request
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_else(|| request.uri().path().to_owned());
    let method = request.method().clone();

    let response = next.run(request).await;

    let _ = metrics::histogram!(
        "http_requests_duration_seconds",
        "method" => method.to_string(),
        "path"   => path,
        "status" => response.status().as_u16().to_string(),
    );

    response
}

/// Build the application router (shared between native and WASI).
pub fn build_router() -> Router {
    let config = Config::from_env().expect("failed to load configuration");
    let auth = crate::auth::OidcVerifier::new(
        crate::auth::OidcConfig::from_env().expect("failed to load OIDC configuration"),
    )
    .expect("failed to initialize OIDC verifier");
    build_router_with_auth(config, auth)
}

/// Construct the same protected router with explicit configuration (also used by tests).
pub fn build_router_with_auth(config: Config, auth: crate::auth::OidcVerifier) -> Router {
    let storage_client =
        get_storage_client(config.get_storage()).expect("failed to create storage client");
    build_router_with_dependencies(config, storage_client, auth)
}

fn build_router_with_dependencies(
    config: Config,
    storage_client: StorageClient,
    auth: crate::auth::OidcVerifier,
) -> Router {
    let client_db = Arc::new(DatabaseConfig::new(&config.database));
    let bucket_name = config.storage.bucket.clone();
    let auth = auth.with_db_cache(client_db.clone());

    let service_register = ServiceRegister::new(client_db, storage_client, bucket_name);

    let protected = Router::new()
        .nest(
            "/api/home",
            crate::router::home_router::HomeRouter::new_router(service_register.clone()),
        )
        .nest(
            "/api/about",
            AboutMeRouter::new_router(service_register.clone()),
        )
        .nest(
            "/api/portfolio",
            ProjectRouter::new_router(service_register.clone()),
        )
        .nest(
            "/api/contact",
            ContactRouter::new_router(service_register.clone()),
        );

    #[cfg(not(target_arch = "wasm32"))]
    let protected = {
        let handle = get_or_init_metrics();
        protected.route("/metrics", get(move || ready(handle.render())))
    };

    #[cfg(target_arch = "wasm32")]
    let protected = protected.route(
        "/metrics",
        axum::routing::get(|| async { "# no metrics available in wasi build\n" }),
    );

    #[allow(unused_mut)]
    let mut router = protected
        .route_layer(axum::middleware::from_fn_with_state(
            auth,
            crate::auth::authenticate,
        ))
        .merge(ObservabilityRouter::new_router())
        .merge(crate::router::media_router::maintenance_router(
            service_register.clone(),
        ))
        .layer(DefaultBodyLimit::max(DEFAULT_MAX_BODY_BYTES))
        .layer(axum::middleware::from_fn(security_headers))
        .layer(TraceLayer::new_for_http())
        .layer(if config.cors_origins.is_empty() {
            CorsLayer::new()
        } else {
            CorsLayer::new()
                .allow_origin(AllowOrigin::list(
                    config.cors_origins.iter().filter_map(|o| o.parse().ok()),
                ))
                .allow_methods(tower_http::cors::Any)
                .allow_headers(tower_http::cors::Any)
        });

    #[cfg(not(target_arch = "wasm32"))]
    {
        router = router
            .layer(
                ServiceBuilder::new()
                    .layer(HandleErrorLayer::new(handle_timeout_error))
                    .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS)),
            )
            .route_layer(axum::middleware::from_fn(track_metrics));
    }

    router
}

/// Initialize configuration and storage once, then run the axum server on TCP (native only).
#[cfg(not(target_arch = "wasm32"))]
pub async fn run_server() -> anyhow::Result<()> {
    use repository::config::storage::ensure_bucket;

    let config = Config::from_env().context("failed to load configuration")?;
    let auth = crate::auth::OidcVerifier::new(
        crate::auth::OidcConfig::from_env().context("failed to load OIDC configuration")?,
    )
    .context("failed to initialize OIDC verifier")?;
    let storage_client = get_storage_client(config.get_storage()).context("storage client")?;
    if let Err(err) = ensure_bucket(&config.storage.bucket, &storage_client).await {
        warn!(
            bucket = %config.storage.bucket,
            error = ?err,
            "failed to ensure storage bucket exists on startup"
        );
    }

    let port = config.port.clone();
    let app = build_router_with_dependencies(config, storage_client, auth);
    serve_tcp(app, &port).await
}

/// Run a pre-built axum router on a TCP listener with graceful shutdown (native only).
#[cfg(not(target_arch = "wasm32"))]
pub async fn run_tcp(app: Router) -> anyhow::Result<()> {
    let port = std::env::var("PORT").unwrap_or_else(|_| "8081".to_string());
    serve_tcp(app, &port).await
}

#[cfg(not(target_arch = "wasm32"))]
async fn serve_tcp(app: Router, port: &str) -> anyhow::Result<()> {
    let bind_address = std::env::var("BIND_ADDRESS").unwrap_or_else(|_| "0.0.0.0".into());
    let addr = format!("{bind_address}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("failed to bind to {addr}"))?;
    info!(address = %addr, "server listening");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
async fn shutdown_signal() {
    tokio::signal::ctrl_c()
        .await
        .expect("failed to install Ctrl+C handler");
    info!("shutdown signal received, starting graceful shutdown");
}
