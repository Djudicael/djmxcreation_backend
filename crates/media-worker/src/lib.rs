pub mod processing;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use repository::optimization_repository::{OptimizationJob, OptimizationRepository, VariantWrite};
use serde_json::{Value, json};
use std::sync::Arc;

pub fn app_router(repo: OptimizationRepository) -> Router {
    Router::new()
        .route("/health", get(|| async { "DJMX media worker / WASI P3" }))
        .route("/internal/media/process-due", post(process_due))
        .with_state(Arc::new(repo))
}

async fn process_due(
    State(repo): State<Arc<OptimizationRepository>>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    if !app_core::optimization::internal_authorized(
        headers
            .get("X-Media-Worker-Key")
            .and_then(|h| h.to_str().ok()),
    ) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if !app_core::optimization::enabled() {
        return Ok(Json(json!({"status":"disabled"})));
    }
    let Some(job) = repo
        .claim()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    else {
        return Ok(Json(json!({"status":"idle"})));
    };
    match process_one(&repo, &job).await {
        Ok(status) => Ok(Json(json!({"status":status,"mediaId":job.id}))),
        Err(_) => {
            let _ = repo
                .fail(
                    &job,
                    "Storage unavailable; processing will be retried",
                    false,
                )
                .await;
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

pub async fn process_one(
    repo: &OptimizationRepository,
    job: &OptimizationJob,
) -> Result<&'static str, app_error::Error> {
    let original = match repo.original(job).await {
        Ok(bytes) => bytes,
        Err(app_error::Error::InvalidInput(_)) => {
            repo.fail(job, "Original exceeds processing limits", true)
                .await?;
            return Ok("skipped");
        }
        Err(error) => return Err(error),
    };
    let Some(&target) = processing::WIDTHS.get(job.step as usize) else {
        repo.fail(job, "Invalid processing step", true).await?;
        return Ok("skipped");
    };
    let variant = match processing::resize(&original, target) {
        Ok(variant) => variant,
        Err(reason) => {
            repo.fail(job, &reason, true).await?;
            return Ok("skipped");
        }
    };
    // Release up to 32 MiB of original bytes before uploading variants.
    drop(original);
    let width = variant.width as i32;
    let height = variant.height as i32;
    let mut outputs = vec![variant.baseline];
    if let Some(webp) = variant.webp {
        outputs.push(webp);
    }
    for output in outputs {
        if !repo
            .store(
                job,
                VariantWrite {
                    target: target as i32,
                    width,
                    height,
                    extension: output.extension,
                    mime: output.mime,
                    bytes: output.bytes,
                },
            )
            .await?
        {
            return Ok("cancelled");
        }
    }
    let done = variant.width < target || variant.original_width <= target || job.step == 3;
    repo.finish(
        job,
        done,
        variant.original_width as i32,
        variant.original_height as i32,
    )
    .await?;
    Ok(if done { "ready" } else { "pending" })
}

pub fn configured_router() -> Router {
    let config = app_config::config::Config::from_env().expect("media worker configuration");
    let storage = repository::config::storage::get_storage_client(config.storage)
        .expect("storage configuration");
    app_router(OptimizationRepository::new(
        Arc::new(repository::config::db::DatabaseConfig::new(
            &config.database,
        )),
        storage,
    ))
}

#[cfg(target_arch = "wasm32")]
wasip3::http::service::export!(HttpServer);

#[cfg(target_arch = "wasm32")]
struct HttpServer;

#[cfg(target_arch = "wasm32")]
static ROUTER: std::sync::OnceLock<Router> = std::sync::OnceLock::new();

#[cfg(target_arch = "wasm32")]
impl wasip3::exports::http::handler::Guest for HttpServer {
    async fn handle(
        request: wasip3::http::types::Request,
    ) -> Result<wasip3::http::types::Response, wasip3::http::types::ErrorCode> {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
            )
            .try_init();
        let router = ROUTER.get_or_init(configured_router).clone();
        app_http::handle(router, request).await
    }
}
