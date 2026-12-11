//! Resource-server authentication for OpenID Connect WASI Hub realm tokens.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{Request, State},
    http::{Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    jwk::{AlgorithmParameters, Jwk, JwkSet, KeyAlgorithm},
};
use repository::config::db::DatabaseConfig;
use serde::Deserialize;
use url::Url;

const CACHE_TTL: Duration = Duration::from_secs(300);
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const MAX_DOCUMENT_BYTES: usize = 256 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct OidcConfig {
    issuer: String,
    audience: String,
    admin_client_id: String,
    admin_role: String,
    pinned_jwks: Option<String>,
}

impl OidcConfig {
    pub fn new(
        issuer: &str,
        audience: &str,
        admin_client_id: &str,
        admin_role: &str,
    ) -> anyhow::Result<Self> {
        let issuer = issuer.trim_end_matches('/');
        validate_url(issuer)?;
        anyhow::ensure!(
            !audience.trim().is_empty(),
            "OIDC_AUDIENCE must not be empty"
        );
        anyhow::ensure!(
            !admin_client_id.trim().is_empty(),
            "OIDC_ADMIN_CLIENT_ID must not be empty"
        );
        anyhow::ensure!(
            !admin_role.trim().is_empty(),
            "OIDC_ADMIN_ROLE must not be empty"
        );
        Ok(Self {
            issuer: issuer.into(),
            audience: audience.into(),
            admin_client_id: admin_client_id.into(),
            admin_role: admin_role.into(),
            pinned_jwks: None,
        })
    }

    /// Supply a static JWKS document (e.g. from `OIDC_JWKS_JSON`) to verify tokens
    /// without outbound discovery/JWKS calls on every stateless WASI instance.
    pub fn with_pinned_jwks(mut self, jwks_json: impl Into<String>) -> anyhow::Result<Self> {
        let jwks_json = jwks_json.into();
        let raw: RawJwkSet = serde_json::from_str(&jwks_json)
            .map_err(|e| anyhow::anyhow!("invalid OIDC_JWKS_JSON: {e}"))?;
        let keys = parse_usable_jwks(raw.keys);
        anyhow::ensure!(
            !keys.keys.is_empty(),
            "OIDC_JWKS_JSON must contain at least one usable signing key"
        );
        self.pinned_jwks = Some(jwks_json);
        Ok(self)
    }

    pub fn from_env() -> anyhow::Result<Self> {
        let config = Self::new(
            &std::env::var("OIDC_ISSUER")
                .map_err(|_| anyhow::anyhow!("OIDC_ISSUER is required"))?,
            &std::env::var("OIDC_AUDIENCE")
                .map_err(|_| anyhow::anyhow!("OIDC_AUDIENCE is required"))?,
            &std::env::var("OIDC_ADMIN_CLIENT_ID").unwrap_or_else(|_| "portfolio".into()),
            &std::env::var("OIDC_ADMIN_ROLE").unwrap_or_else(|_| "admin".into()),
        )?;
        match std::env::var("OIDC_JWKS_JSON") {
            Ok(jwks) if !jwks.trim().is_empty() => config.with_pinned_jwks(jwks),
            _ => Ok(config),
        }
    }
}

fn validate_url(value: &str) -> anyhow::Result<Url> {
    let url = Url::parse(value)?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    anyhow::ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && loopback),
        "OIDC URLs require HTTPS (HTTP is allowed on loopback for development)"
    );
    anyhow::ensure!(
        url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "invalid OIDC URL"
    );
    Ok(url)
}

/// Parse JWKS entries tolerantly so unsupported or future post-quantum key types
/// (for example `kty: "AKP"` / `alg: "ML-DSA-65"`) published alongside classical keys
/// do not break verification during an identity provider's PQC migration.
fn parse_usable_jwks(raw_keys: Vec<serde_json::Value>) -> JwkSet {
    let mut keys = Vec::with_capacity(raw_keys.len());
    for raw in raw_keys {
        match serde_json::from_value::<Jwk>(raw) {
            Ok(jwk)
                if matches!(jwk.algorithm, AlgorithmParameters::Other(_))
                    || jwk.common.key_algorithm == Some(KeyAlgorithm::UNKNOWN_ALGORITHM) =>
            {
                tracing::debug!(
                    kid = ?jwk.common.key_id,
                    "skipping unsupported or future post-quantum JWKS entry"
                );
            }
            Ok(jwk) => keys.push(jwk),
            Err(error) => {
                tracing::debug!(%error, "skipping unparseable JWKS entry");
            }
        }
    }
    JwkSet { keys }
}

#[derive(Default)]
struct KeyCache {
    keys: Option<JwkSet>,
    fetched_at: Option<Instant>,
    attempted_at: Option<Instant>,
}

struct DbCacheEntry {
    keys: Option<JwkSet>,
    is_fresh: bool,
    throttled: bool,
}

#[derive(Clone)]
pub struct OidcVerifier {
    config: OidcConfig,
    pinned_keys: Option<Arc<JwkSet>>,
    db_cache: Option<Arc<DatabaseConfig>>,
    cache: Arc<Mutex<KeyCache>>,
    refresh: Arc<futures::lock::Mutex<()>>,
}

#[derive(Debug, Clone)]
pub struct AdminIdentity {
    pub subject: String,
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    jwks_uri: String,
}

#[derive(Deserialize)]
struct RawJwkSet {
    keys: Vec<serde_json::Value>,
}

#[derive(Deserialize, Default)]
struct Roles {
    #[serde(default)]
    roles: Vec<String>,
}

#[derive(Deserialize)]
struct AccessClaims {
    sub: String,
    iat: u64,
    // Hub ID tokens have no scope. Requiring it rejects their use as API tokens.
    scope: String,
    #[serde(default)]
    cnf: Option<serde_json::Value>,
    #[serde(default)]
    realm_access: Roles,
    #[serde(default)]
    resource_access: HashMap<String, Roles>,
}

#[derive(Debug)]
pub enum AuthError {
    Unauthorized,
    Forbidden,
    Unavailable,
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "invalid or missing access token"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "administrator role required"),
            Self::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "identity provider unavailable",
            ),
        };
        let mut response = (status, Json(serde_json::json!({"error": message}))).into_response();
        if status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, "Bearer".parse().unwrap());
        }
        response
    }
}

impl OidcVerifier {
    pub fn new(config: OidcConfig) -> anyhow::Result<Self> {
        let pinned_keys = match &config.pinned_jwks {
            Some(jwks_json) => {
                let raw: RawJwkSet = serde_json::from_str(jwks_json)?;
                let keys = parse_usable_jwks(raw.keys);
                anyhow::ensure!(
                    !keys.keys.is_empty(),
                    "pinned JWKS must contain at least one usable signing key"
                );
                Some(Arc::new(keys))
            }
            None => None,
        };
        Ok(Self {
            config,
            pinned_keys,
            db_cache: None,
            cache: Arc::new(Mutex::new(KeyCache::default())),
            refresh: Arc::new(futures::lock::Mutex::new(())),
        })
    }

    /// Back the JWKS cache and refresh throttle with PostgreSQL (`oidc_jwks_cache`),
    /// allowing stateless WASI instances to share cached keys and throttle refreshes.
    pub fn with_db_cache(mut self, db: Arc<DatabaseConfig>) -> Self {
        self.db_cache = Some(db);
        self
    }

    async fn fetch_keys(&self) -> anyhow::Result<(serde_json::Value, JwkSet)> {
        let discovery: Discovery = serde_json::from_slice(
            &self
                .get_document(&format!(
                    "{}/.well-known/openid-configuration",
                    self.config.issuer
                ))
                .await?,
        )?;
        anyhow::ensure!(
            discovery.issuer == self.config.issuer,
            "discovery issuer mismatch"
        );
        let jwks_url = validate_url(&discovery.jwks_uri)?;
        let issuer_url = validate_url(&self.config.issuer)?;
        anyhow::ensure!(
            jwks_url.origin() == issuer_url.origin(),
            "JWKS must use the issuer origin"
        );
        let raw_bytes = self.get_document(&discovery.jwks_uri).await?;
        let raw_json: serde_json::Value = serde_json::from_slice(&raw_bytes)?;
        let raw_keys: RawJwkSet = serde_json::from_value(raw_json.clone())?;
        let keys = parse_usable_jwks(raw_keys.keys);
        anyhow::ensure!(!keys.keys.is_empty(), "empty JWKS");
        Ok((raw_json, keys))
    }

    async fn get_document(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        let request = app_http::Request::get(url).body(app_http::Body::empty())?;
        app_http::timeout(
            FETCH_TIMEOUT,
            anyhow::anyhow!("OIDC document request timed out"),
            async {
                let response = app_http::send(request).await?;
                anyhow::ensure!(response.status().is_success(), "OIDC endpoint failed");
                let body = app_http::read_body(response, MAX_DOCUMENT_BYTES)
                    .await
                    .map_err(|_| anyhow::anyhow!("OIDC document too large"))?;
                Ok(body.to_vec())
            },
        )
        .await
    }

    async fn load_db_cache(&self, db: &DatabaseConfig) -> Option<DbCacheEntry> {
        let mut conn = match db.connect().await {
            Ok(conn) => conn,
            Err(error) => {
                tracing::warn!(%error, "failed to connect to PostgreSQL for OIDC JWKS cache");
                return None;
            }
        };
        let rows = match conn
            .query_params(
                "SELECT jwks, \
                    (fetched_at IS NOT NULL AND fetched_at > NOW() - INTERVAL '300 seconds') AS is_fresh, \
                    (attempted_at > NOW() - INTERVAL '30 seconds') AS throttled \
                 FROM oidc_jwks_cache WHERE issuer = $1",
                &[&self.config.issuer],
            )
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "failed to read OIDC JWKS cache from PostgreSQL");
                return None;
            }
        };
        let row = rows.into_rows().into_iter().next()?;
        let jwks_val: Option<serde_json::Value> = row.get_by_name("jwks").ok().flatten();
        let is_fresh: bool = row.get_by_name("is_fresh").unwrap_or(false);
        let throttled: bool = row.get_by_name("throttled").unwrap_or(false);
        let keys = jwks_val.and_then(|val| {
            let raw: RawJwkSet = serde_json::from_value(val).ok()?;
            let parsed = parse_usable_jwks(raw.keys);
            (!parsed.keys.is_empty()).then_some(parsed)
        });
        Some(DbCacheEntry {
            keys,
            is_fresh,
            throttled,
        })
    }

    async fn claim_db_refresh(&self, db: &DatabaseConfig) -> Option<bool> {
        let mut conn = db.connect().await.ok()?;
        let rows = conn
            .query_params(
                "INSERT INTO oidc_jwks_cache (issuer, attempted_at) VALUES ($1, NOW()) \
                 ON CONFLICT (issuer) DO UPDATE \
                 SET attempted_at = NOW() \
                 WHERE oidc_jwks_cache.attempted_at <= NOW() - INTERVAL '30 seconds' \
                 RETURNING issuer",
                &[&self.config.issuer],
            )
            .await
            .ok()?;
        Some(!rows.into_rows().is_empty())
    }

    async fn save_db_cache(&self, db: &DatabaseConfig, raw_jwks: &serde_json::Value) {
        let Ok(mut conn) = db.connect().await else {
            return;
        };
        if let Err(error) = conn
            .execute_params(
                "INSERT INTO oidc_jwks_cache (issuer, jwks, fetched_at, attempted_at) \
                 VALUES ($1, $2, NOW(), NOW()) \
                 ON CONFLICT (issuer) DO UPDATE \
                 SET jwks = EXCLUDED.jwks, fetched_at = NOW(), attempted_at = NOW()",
                &[&self.config.issuer, raw_jwks],
            )
            .await
        {
            tracing::warn!(%error, "failed to persist OIDC JWKS cache to PostgreSQL");
        }
    }

    async fn resolve_jwk(&self, kid: &str) -> Result<Jwk, AuthError> {
        if let Some(pinned) = &self.pinned_keys {
            return pinned.find(kid).cloned().ok_or(AuthError::Unauthorized);
        }

        // Fast path: fresh in-memory cache already contains the requested key.
        {
            let cache = self.cache.lock().map_err(|_| AuthError::Unavailable)?;
            if cache.fetched_at.is_some_and(|at| at.elapsed() < CACHE_TTL)
                && let Some(jwk) = cache.keys.as_ref().and_then(|keys| keys.find(kid))
            {
                return Ok(jwk.clone());
            }
        }

        let _refresh = self.refresh.lock().await;

        // Re-check in-memory cache after acquiring the refresh lock.
        {
            let cache = self.cache.lock().map_err(|_| AuthError::Unavailable)?;
            if cache.fetched_at.is_some_and(|at| at.elapsed() < CACHE_TTL)
                && let Some(jwk) = cache.keys.as_ref().and_then(|keys| keys.find(kid))
            {
                return Ok(jwk.clone());
            }
        }

        // Check shared PostgreSQL cache (used across stateless WASI instances).
        if let Some(db) = &self.db_cache
            && let Some(entry) = self.load_db_cache(db).await
        {
            let mut cache = self.cache.lock().map_err(|_| AuthError::Unavailable)?;
            if let Some(keys) = entry.keys {
                cache.keys = Some(keys);
                if entry.is_fresh {
                    cache.fetched_at = Some(Instant::now());
                }
            }
            if entry.throttled {
                cache.attempted_at = Some(Instant::now());
            }
            if entry.is_fresh
                && let Some(jwk) = cache.keys.as_ref().and_then(|keys| keys.find(kid))
            {
                return Ok(jwk.clone());
            }
        }

        let (fresh, known, throttled) = {
            let mut cache = self.cache.lock().map_err(|_| AuthError::Unavailable)?;
            let fresh = cache.fetched_at.is_some_and(|at| at.elapsed() < CACHE_TTL);
            let known = cache
                .keys
                .as_ref()
                .is_some_and(|keys| keys.find(kid).is_some());
            let throttled = cache
                .attempted_at
                .is_some_and(|at| at.elapsed() < REFRESH_INTERVAL);
            if !throttled {
                cache.attempted_at = Some(Instant::now());
            }
            (fresh, known, throttled)
        };

        if throttled {
            if fresh {
                return Err(AuthError::Unauthorized);
            }
            if known {
                tracing::warn!(
                    kid,
                    "OIDC refresh throttled; falling back to cached signing key"
                );
                let cache = self.cache.lock().map_err(|_| AuthError::Unavailable)?;
                return cache
                    .keys
                    .as_ref()
                    .and_then(|keys| keys.find(kid))
                    .cloned()
                    .ok_or(AuthError::Unavailable);
            }
            return Err(AuthError::Unavailable);
        }

        // Coordinate refresh throttling across stateless instances via PostgreSQL.
        if let Some(db) = &self.db_cache
            && matches!(self.claim_db_refresh(db).await, Some(false))
        {
            if let Some(entry) = self.load_db_cache(db).await {
                let mut cache = self.cache.lock().map_err(|_| AuthError::Unavailable)?;
                if let Some(keys) = entry.keys {
                    cache.keys = Some(keys);
                    if entry.is_fresh {
                        cache.fetched_at = Some(Instant::now());
                    }
                }
                cache.attempted_at = Some(Instant::now());
                if let Some(jwk) = cache.keys.as_ref().and_then(|keys| keys.find(kid)) {
                    return Ok(jwk.clone());
                }
                return Err(if entry.is_fresh {
                    AuthError::Unauthorized
                } else {
                    AuthError::Unavailable
                });
            }
            return Err(if fresh {
                AuthError::Unauthorized
            } else {
                AuthError::Unavailable
            });
        }

        match self.fetch_keys().await {
            Ok((raw_jwks, keys)) => {
                if let Some(db) = &self.db_cache {
                    self.save_db_cache(db, &raw_jwks).await;
                }
                let result = keys.find(kid).cloned().ok_or(AuthError::Unauthorized);
                let mut cache = self.cache.lock().map_err(|_| AuthError::Unavailable)?;
                cache.keys = Some(keys);
                cache.fetched_at = Some(Instant::now());
                result
            }
            Err(error) => {
                tracing::warn!(%error, "OIDC signing-key refresh failed");
                let cache = self.cache.lock().map_err(|_| AuthError::Unavailable)?;
                if let Some(jwk) = cache.keys.as_ref().and_then(|keys| keys.find(kid)) {
                    tracing::warn!(
                        kid,
                        "falling back to cached OIDC signing key after provider outage"
                    );
                    return Ok(jwk.clone());
                }
                Err(if fresh {
                    AuthError::Unauthorized
                } else {
                    AuthError::Unavailable
                })
            }
        }
    }

    pub async fn verify(&self, token: &str) -> Result<Option<AdminIdentity>, AuthError> {
        if token.len() > 16 * 1024 {
            return Err(AuthError::Unauthorized);
        }
        let header = decode_header(token).map_err(|_| AuthError::Unauthorized)?;
        if !matches!(header.alg, Algorithm::RS256 | Algorithm::EdDSA) {
            return Err(AuthError::Unauthorized);
        }
        let kid = header
            .kid
            .as_deref()
            .filter(|kid| !kid.is_empty())
            .ok_or(AuthError::Unauthorized)?;
        let jwk = self.resolve_jwk(kid).await?;

        let expected_alg = if header.alg == Algorithm::RS256 {
            KeyAlgorithm::RS256
        } else {
            KeyAlgorithm::EdDSA
        };
        match (&jwk.algorithm, header.alg) {
            (AlgorithmParameters::RSA(_), Algorithm::RS256) => {}
            (AlgorithmParameters::OctetKeyPair(parameters), Algorithm::EdDSA)
                if parameters.curve == jsonwebtoken::jwk::EllipticCurve::Ed25519 => {}
            _ => return Err(AuthError::Unauthorized),
        }
        if jwk
            .common
            .key_algorithm
            .is_some_and(|alg| alg != expected_alg)
            || jwk
                .common
                .public_key_use
                .as_ref()
                .is_some_and(|usage| *usage != jsonwebtoken::jwk::PublicKeyUse::Signature)
            || jwk
                .common
                .key_operations
                .as_ref()
                .is_some_and(|ops| !ops.contains(&jsonwebtoken::jwk::KeyOperations::Verify))
        {
            return Err(AuthError::Unauthorized);
        }
        let key = DecodingKey::from_jwk(&jwk).map_err(|_| AuthError::Unauthorized)?;
        if header.alg == Algorithm::EdDSA
            && key
                .try_get_as_bytes()
                .map_err(|_| AuthError::Unauthorized)?
                .len()
                != 32
        {
            return Err(AuthError::Unauthorized);
        }

        let mut validation = Validation::new(header.alg);
        validation.set_issuer(&[&self.config.issuer]);
        validation.set_audience(&[&self.config.audience]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub", "iat"]);
        validation.validate_nbf = true;
        validation.leeway = 30;
        let claims = decode::<AccessClaims>(token, &key, &validation)
            .map_err(|_| AuthError::Unauthorized)?
            .claims;
        if claims.sub.is_empty()
            || claims.scope.is_empty()
            || claims.iat > jsonwebtoken::get_current_timestamp() + 30
            || claims.cnf.is_some()
        {
            return Err(AuthError::Unauthorized);
        }
        let admin = claims.realm_access.roles.contains(&self.config.admin_role)
            || claims
                .resource_access
                .get(&self.config.admin_client_id)
                .is_some_and(|roles| roles.roles.contains(&self.config.admin_role));
        Ok(admin.then_some(AdminIdentity {
            subject: claims.sub,
        }))
    }

    #[cfg(test)]
    fn expire_cache_for_test(&self) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.fetched_at = Instant::now().checked_sub(CACHE_TTL + Duration::from_secs(10));
            cache.attempted_at =
                Instant::now().checked_sub(REFRESH_INTERVAL + Duration::from_secs(10));
        }
    }
}

/// Authentication runs on every API route; public reads may omit a bearer token.
pub async fn authenticate(
    State(verifier): State<OidcVerifier>,
    mut request: Request,
    next: Next,
) -> Result<Response, AuthError> {
    let values = request.headers().get_all(header::AUTHORIZATION);
    let mut values = values.iter();
    let identity = if let Some(value) = values.next() {
        if values.next().is_some() {
            return Err(AuthError::Unauthorized);
        }
        let value = value.to_str().map_err(|_| AuthError::Unauthorized)?;
        let (scheme, token) = value.split_once(' ').ok_or(AuthError::Unauthorized)?;
        if !scheme.eq_ignore_ascii_case("Bearer")
            || token.is_empty()
            || token.contains(char::is_whitespace)
        {
            return Err(AuthError::Unauthorized);
        }
        verifier.verify(token).await?
    } else {
        None
    };
    let admin_required = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) || matches!(
        request.uri().path().trim_end_matches('/'),
        "/api/portfolio/v1/projects" | "/api/home/v1/settings" | "/metrics"
    );
    if admin_required && identity.is_none() {
        return Err(if request.headers().contains_key(header::AUTHORIZATION) {
            AuthError::Forbidden
        } else {
            AuthError::Unauthorized
        });
    }
    if let Some(identity) = identity {
        request.extensions_mut().insert(identity);
    }
    Ok(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stale_key_fallback_allows_verification_when_provider_becomes_unavailable() {
        let rsa_jwks = include_str!("../tests/support/test-rsa-jwks.json");
        let raw: RawJwkSet = serde_json::from_str(rsa_jwks).unwrap();
        let keys = parse_usable_jwks(raw.keys);

        let config = OidcConfig::new(
            "http://127.0.0.1:1/realms/portfolio",
            "portfolio-api",
            "portfolio",
            "admin",
        )
        .unwrap();
        let verifier = OidcVerifier::new(config).unwrap();
        {
            let mut cache = verifier.cache.lock().unwrap();
            cache.keys = Some(keys);
            cache.fetched_at = Some(Instant::now());
        }
        verifier.expire_cache_for_test();

        let now = jsonwebtoken::get_current_timestamp();
        let claims = serde_json::json!({
            "iss": "http://127.0.0.1:1/realms/portfolio",
            "aud": "portfolio-api",
            "sub": "test-admin",
            "scope": "openid profile",
            "iat": now,
            "exp": now + 300,
            "realm_access": { "roles": ["admin"] }
        });
        let mut header = jsonwebtoken::Header::new(Algorithm::RS256);
        header.kid = Some("hub-rsa".into());
        let token = jsonwebtoken::encode(
            &header,
            &claims,
            &jsonwebtoken::EncodingKey::from_rsa_der(include_bytes!(
                "../tests/support/test-rsa.der"
            )),
        )
        .unwrap();

        let identity = verifier
            .verify(&token)
            .await
            .expect("stale key fallback should verify known kid during IdP outage")
            .expect("admin role should be granted");
        assert_eq!(identity.subject, "test-admin");
    }

    #[tokio::test]
    async fn pinned_jwks_verifies_without_idp_calls() {
        let rsa_jwks = include_str!("../tests/support/test-rsa-jwks.json");
        let config = OidcConfig::new(
            "http://127.0.0.1:1/realms/portfolio",
            "portfolio-api",
            "portfolio",
            "admin",
        )
        .unwrap()
        .with_pinned_jwks(rsa_jwks)
        .unwrap();
        let verifier = OidcVerifier::new(config).unwrap();

        let now = jsonwebtoken::get_current_timestamp();
        let claims = serde_json::json!({
            "iss": "http://127.0.0.1:1/realms/portfolio",
            "aud": "portfolio-api",
            "sub": "pinned-admin",
            "scope": "openid profile",
            "iat": now,
            "exp": now + 300,
            "realm_access": { "roles": ["admin"] }
        });
        let mut header = jsonwebtoken::Header::new(Algorithm::RS256);
        header.kid = Some("hub-rsa".into());
        let token = jsonwebtoken::encode(
            &header,
            &claims,
            &jsonwebtoken::EncodingKey::from_rsa_der(include_bytes!(
                "../tests/support/test-rsa.der"
            )),
        )
        .unwrap();

        let identity = verifier.verify(&token).await.unwrap().unwrap();
        assert_eq!(identity.subject, "pinned-admin");
    }
}
