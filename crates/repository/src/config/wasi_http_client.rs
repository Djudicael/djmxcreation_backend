//! AWS SDK HTTP connector that sends requests through the host's P3 `wasi:http`.
#![cfg(target_arch = "wasm32")]

use app_http::{Body, Request};
use aws_sdk_s3::primitives::ByteStream;
use aws_smithy_runtime_api::client::http::{
    HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpConnector,
};
use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
use aws_smithy_runtime_api::client::result::ConnectorError;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_runtime_api::http::{Response as SmithyResponse, StatusCode};
use aws_smithy_types::body::SdkBody;

/// Largest response body the connector buffers (object reads included).
/// Keep it at or above the largest object a component downloads.
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct WasiHttpClient;

impl WasiHttpClient {
    pub fn new() -> Self {
        Self
    }
}

fn io_error(context: &str, error: impl std::fmt::Debug) -> ConnectorError {
    ConnectorError::io(format!("{context}: {error:?}").into())
}

impl HttpConnector for WasiHttpClient {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        HttpConnectorFuture::new(async move {
            let method = request.method().to_string();
            let uri = request.uri().to_string();
            let headers = request.headers().clone();
            let body = ByteStream::new(request.into_body())
                .collect()
                .await
                .map_err(|e| io_error("read request body", e))?
                .into_bytes();

            let mut builder = Request::builder().method(method.as_str()).uri(uri.as_str());
            for (name, value) in headers.iter() {
                builder = builder.header(name, value);
            }
            // RustFS answers 411 to empty mutating calls without an explicit length.
            if body.is_empty()
                && matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE")
                && headers.get("content-length").is_none()
            {
                builder = builder.header("content-length", "0");
            }
            let request = builder
                .body(Body::from(body))
                .map_err(|e| ConnectorError::user(e.into()))?;

            let response = app_http::send(request)
                .await
                .map_err(|e| io_error("wasi:http send", e))?;
            let status = StatusCode::try_from(response.status().as_u16())
                .map_err(|e| io_error("status", e))?;
            let response_headers = response.headers().clone();
            let bytes = app_http::read_body(response, MAX_RESPONSE_BYTES)
                .await
                .map_err(|e| io_error("read response body", e))?;

            let mut out = SmithyResponse::new(status, SdkBody::from(bytes));
            for (name, value) in response_headers.iter() {
                if let Ok(value) = value.to_str() {
                    out.headers_mut()
                        .insert(name.as_str().to_owned(), value.to_owned());
                }
            }
            Ok(out)
        })
    }
}

impl HttpClient for WasiHttpClient {
    fn http_connector(
        &self,
        _settings: &HttpConnectorSettings,
        _components: &RuntimeComponents,
    ) -> SharedHttpConnector {
        SharedHttpConnector::new(self.clone())
    }
}
