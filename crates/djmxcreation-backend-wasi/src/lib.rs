pub mod auth;
pub mod error;
pub mod router;
pub mod server;
pub mod service;
pub mod validation;

use axum::Router;

/// Build the router for tests (native) and for WASI runtime (wasm32).
pub fn app_router() -> Router {
    server::starter::build_router()
}

// WASI P3 HTTP server entry point — only compiled when targeting wasm32.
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
        let router = ROUTER.get_or_init(app_router).clone();
        app_http::handle(router, request).await
    }
}
