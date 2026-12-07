//! Runtime adapters: outbound HTTP, sleep, and timeouts with one API for
//! native (tokio + reqwest) and WASI 0.3 components (P3 executor).

use std::future::Future;
use std::time::Duration;

pub use axum::body::{Body, Bytes};
pub use axum::http::{Request, Response};

/// An outbound request failed before a response arrived.
#[derive(Debug)]
pub struct SendError(pub String);

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "outbound request failed: {}", self.0)
    }
}

impl std::error::Error for SendError {}

/// Read a response body, failing when it exceeds `max_bytes`.
pub async fn read_body(response: Response<Body>, max_bytes: usize) -> Result<Bytes, axum::Error> {
    axum::body::to_bytes(response.into_body(), max_bytes).await
}

/// Run `work`, returning `Err(on_timeout)` if it does not finish in time.
pub async fn timeout<T, E>(
    duration: Duration,
    on_timeout: E,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    #[cfg(target_arch = "wasm32")]
    {
        use futures_concurrency::future::Race;
        let expired = async {
            sleep(duration).await;
            Err(on_timeout)
        };
        (work, expired).race().await
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        tokio::time::timeout(duration, work)
            .await
            .unwrap_or(Err(on_timeout))
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::{Body, Request, Response, SendError};
    use axum::body::HttpBody;
    use std::time::Duration;
    use tower::ServiceExt;
    use wasip3::http::types::{self, ErrorCode};
    use wasip3::http_compat::{
        http_from_wasi_request, http_from_wasi_response, http_into_wasi_request,
        http_into_wasi_response,
    };

    /// Dispatch an incoming P3 request through an Axum router.
    pub async fn handle(
        router: axum::Router,
        request: types::Request,
    ) -> Result<types::Response, ErrorCode> {
        let request = http_from_wasi_request(request)?.map(Body::new);
        let response = router
            .oneshot(request)
            .await
            .unwrap_or_else(|never| match never {});
        http_into_wasi_response(response)
    }

    /// Send an outbound HTTP request over WASI 0.3 `wasi:http`.
    pub async fn send(mut request: Request<Body>) -> Result<Response<Body>, SendError> {
        // Keep a known body length: some upstreams (RustFS) reject chunked framing.
        if !request
            .headers()
            .contains_key(axum::http::header::CONTENT_LENGTH)
            && let Some(length) = request.body().size_hint().exact()
        {
            request.headers_mut().insert(
                axum::http::header::CONTENT_LENGTH,
                axum::http::HeaderValue::from(length),
            );
        }
        let error = |e: ErrorCode| SendError(format!("{e:?}"));
        let request = http_into_wasi_request(request).map_err(error)?;
        let response = wasip3::http::client::send(request).await.map_err(error)?;
        Ok(http_from_wasi_response(response)
            .map_err(error)?
            .map(Body::new))
    }

    /// Sleep on the WASI 0.3 monotonic clock.
    pub async fn sleep(duration: Duration) {
        let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        wasip3::clocks::monotonic_clock::wait_for(nanos).await;
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use super::{Body, Request, Response, SendError};
    use std::sync::OnceLock;
    use std::time::Duration;

    fn client() -> &'static reqwest::Client {
        static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
        CLIENT.get_or_init(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("reqwest client")
        })
    }

    /// Send an outbound HTTP request via reqwest (no automatic redirects).
    pub async fn send(request: Request<Body>) -> Result<Response<Body>, SendError> {
        let error = |e: &dyn std::fmt::Display| SendError(e.to_string());
        let (parts, body) = request.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX)
            .await
            .map_err(|e| error(&e))?;
        let request =
            reqwest::Request::try_from(Request::from_parts(parts, body)).map_err(|e| error(&e))?;
        let response = client().execute(request).await.map_err(|e| error(&e))?;
        Ok(Response::from(response).map(Body::new))
    }

    /// Sleep on the tokio timer.
    pub async fn sleep(duration: Duration) {
        tokio::time::sleep(duration).await;
    }
}

pub use imp::*;
