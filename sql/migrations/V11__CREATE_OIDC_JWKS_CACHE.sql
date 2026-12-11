-- Shared OIDC JWKS cache across stateless WASI component instances.
CREATE TABLE oidc_jwks_cache (
    issuer TEXT PRIMARY KEY,
    jwks JSONB,
    fetched_at TIMESTAMPTZ,
    attempted_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
