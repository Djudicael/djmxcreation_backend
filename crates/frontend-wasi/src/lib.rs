//! Admin and portfolio assets embedded at build time; no runtime filesystem.
use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::get,
};

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

type Assets = &'static [(&'static str, &'static [u8], &'static str)];

const HTML_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob: https: http:; media-src 'self' blob: https: http:; font-src 'self' data:; connect-src 'self' https: http:; object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'";

pub fn app_router(app: &str) -> Router {
    let assets = match app {
        "admin" => ADMIN,
        "portfolio" => PORTFOLIO,
        _ => panic!("FRONTEND_APP must be admin or portfolio"),
    };
    Router::new()
        .route("/", get(index))
        .route("/{*path}", get(serve))
        .with_state(assets)
}

async fn index(State(assets): State<Assets>, headers: HeaderMap) -> Response {
    serve_path(assets, "", &headers)
}

async fn serve(
    State(assets): State<Assets>,
    Path(path): Path<String>,
    headers: HeaderMap,
) -> Response {
    serve_path(assets, &path, &headers)
}

fn serve_path(assets: Assets, path: &str, req_headers: &HeaderMap) -> Response {
    if path.split('/').any(|segment| matches!(segment, "." | ".."))
        || path == "api"
        || path.starts_with("api/")
        || path == "ping"
        || path == "health"
        || path.starts_with("health/")
    {
        return not_found();
    }
    let selected = assets
        .iter()
        .find(|(name, _, _)| *name == path)
        .or_else(|| {
            if path.is_empty() || !path.rsplit('/').next().unwrap_or("").contains('.') {
                assets.iter().find(|(name, _, _)| *name == "index.html")
            } else {
                None
            }
        });
    match selected {
        Some((name, bytes, etag)) => asset_response(name, bytes, etag, req_headers),
        None => not_found(),
    }
}

fn is_fingerprinted(path: &str) -> bool {
    let filename = path.rsplit('/').next().unwrap_or(path);
    let Some((stem, _ext)) = filename.rsplit_once('.') else {
        return false;
    };
    let hash_part = stem
        .rsplit_once('.')
        .or_else(|| stem.rsplit_once('-'))
        .map(|(_, suffix)| suffix);
    matches!(
        hash_part,
        Some(h) if h.len() >= 8 && h.bytes().all(|b| b.is_ascii_hexdigit())
    )
}

fn cache_control_for(path: &str) -> &'static str {
    if path == "index.html" || path.ends_with(".html") {
        "no-cache"
    } else if is_fingerprinted(path) {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600"
    }
}

fn if_none_match_matches(req_headers: &HeaderMap, etag: &str) -> bool {
    let Some(header_val) = req_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    header_val.split(',').map(str::trim).any(|tag| {
        tag == "*" || tag == etag || tag.strip_prefix("W/").is_some_and(|weak| weak == etag)
    })
}

fn asset_response(
    name: &str,
    bytes: &'static [u8],
    etag: &'static str,
    req_headers: &HeaderMap,
) -> Response {
    let mime = content_type(name);
    let cache_control = cache_control_for(name);
    let is_html = name == "index.html" || name.ends_with(".html");

    let mut builder = Response::builder()
        .header(header::CACHE_CONTROL, cache_control)
        .header(header::ETAG, etag)
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("x-frame-options", "DENY");

    if is_html {
        builder = builder.header(header::CONTENT_SECURITY_POLICY, HTML_CSP);
    }

    if if_none_match_matches(req_headers, etag) {
        return builder
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .unwrap();
    }

    builder
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .body(Body::from(bytes))
        .unwrap()
}

fn not_found() -> Response {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("x-frame-options", "DENY")
        .body(Body::from(&b"not found"[..]))
        .unwrap()
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "json" => "application/json",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    }
}

#[cfg(target_arch = "wasm32")]
static WASI_ROUTER: std::sync::OnceLock<Router> = std::sync::OnceLock::new();

#[cfg(target_arch = "wasm32")]
wasip3::http::service::export!(HttpServer);

#[cfg(target_arch = "wasm32")]
struct HttpServer;

#[cfg(target_arch = "wasm32")]
impl wasip3::exports::http::handler::Guest for HttpServer {
    async fn handle(
        request: wasip3::http::types::Request,
    ) -> Result<wasip3::http::types::Response, wasip3::http::types::ErrorCode> {
        let router = WASI_ROUTER
            .get_or_init(|| {
                let app = std::env::var("FRONTEND_APP").expect("FRONTEND_APP is required");
                app_router(&app)
            })
            .clone();
        app_http::handle(router, request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn embeds_both_apps_and_sets_security_and_caching_headers() {
        for app in ["admin", "portfolio"] {
            let server = axum_test::TestServer::new(super::app_router(app));

            let root = server.get("/").await;
            root.assert_status_ok();
            root.assert_header("content-type", "text/html; charset=utf-8");
            root.assert_header("cache-control", "no-cache");
            root.assert_header("x-content-type-options", "nosniff");
            root.assert_header("x-frame-options", "DENY");
            root.assert_header("referrer-policy", "no-referrer");
            let csp = root
                .headers()
                .get("content-security-policy")
                .expect("CSP header on HTML")
                .to_str()
                .unwrap();
            assert!(csp.contains("frame-ancestors 'none'"));
            assert!(csp.contains("script-src 'self'"));
            let root_etag = root
                .headers()
                .get("etag")
                .expect("ETag header on HTML")
                .to_str()
                .unwrap()
                .to_string();

            // Conditional GET returns 304 Not Modified
            server
                .get("/")
                .add_header(header::IF_NONE_MATCH, root_etag.as_str())
                .await
                .assert_status(StatusCode::NOT_MODIFIED);

            server.get("/projects/example").await.assert_status_ok();

            let js = server.get("/js/index.js").await;
            js.assert_status_ok();
            js.assert_header("content-type", "text/javascript; charset=utf-8");
            js.assert_header("cache-control", "public, max-age=3600");
            js.assert_header("x-content-type-options", "nosniff");
            js.assert_header("referrer-policy", "no-referrer");

            server
                .get("/ressource/missing.svg")
                .await
                .assert_status_not_found();
            server
                .get("/api/portfolio/v1/projects")
                .await
                .assert_status_not_found();
            server.get("/ping").await.assert_status_not_found();
            server.get("/health").await.assert_status_not_found();
            server.get("/health/live").await.assert_status_not_found();
            server
                .post("/")
                .await
                .assert_status(StatusCode::METHOD_NOT_ALLOWED);
            if app == "admin" {
                server
                    .get("/ressource/icon/pen%20tool.svg")
                    .await
                    .assert_status_ok();
            }
        }
    }

    #[test]
    fn fingerprinted_assets_receive_immutable_cache_control() {
        assert_eq!(cache_control_for("index.html"), "no-cache");
        assert_eq!(cache_control_for("js/index.js"), "public, max-age=3600");
        assert_eq!(
            cache_control_for("js/index.a1b2c3d4.js"),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            cache_control_for("assets/app-deadbeef1234.css"),
            "public, max-age=31536000, immutable"
        );
    }
}
