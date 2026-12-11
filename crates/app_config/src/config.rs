use std::env;

use crate::{
    config_error::ConfigError, database_configuration::DatabaseConfiguration,
    storage_configuration::StorageConfiguration,
};

#[derive(Default)]
pub struct Config {
    pub database: DatabaseConfiguration,
    pub storage: StorageConfiguration,
    pub port: String,
    /// Allowed CORS origins (comma-separated). Empty means no origins allowed.
    pub cors_origins: Vec<String>,
}

impl Config {
    /// Load configuration from environment variables.
    ///
    /// Primary: `DATABASE_URL` env var.
    /// Fallback: explicit `PG_HOST`, `PG_DB`, `PG_USER`, `PG_PASSWORD` (and optional `PG_PORT`).
    pub fn from_env() -> Result<Self, ConfigError> {
        #[cfg(not(target_arch = "wasm32"))]
        let _ = dotenvy::dotenv();

        // ── Database ────────────────────────────────────────────────────────
        let database_url = match env::var("DATABASE_URL") {
            Ok(url) if !url.trim().is_empty() => url,
            _ => {
                if env::var("PG_HOST").is_ok() {
                    let host = required("PG_HOST")?;
                    let port = env::var("PG_PORT").unwrap_or_else(|_| "5432".into());
                    let db = required("PG_DB")?;
                    let user = required("PG_USER")?;
                    let password = required("PG_PASSWORD")?;
                    format!("postgresql://{user}:{password}@{host}:{port}/{db}")
                } else {
                    return Err(ConfigError::Missing("DATABASE_URL"));
                }
            }
        };

        let pg_max_con = env::var("PG_APP_MAX_CON")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(5);

        let database = DatabaseConfiguration::new(database_url, pg_max_con);

        // ── Object storage (RustFS / S3-compatible) ─────────────────────────
        let storage_endpoint = required("STORAGE_ENDPOINT")?;
        let storage_access_key = required("STORAGE_ACCESS_KEY")?;
        let storage_secret_key = required("STORAGE_SECRET_KEY")?;
        let storage_region = env::var("STORAGE_REGION").unwrap_or_else(|_| "us-east-1".to_string());
        let storage_bucket = env::var("STORAGE_BUCKET").unwrap_or_else(|_| "portfolio".to_string());

        let storage = StorageConfiguration::new(
            storage_endpoint,
            storage_access_key,
            storage_secret_key,
            storage_region,
            storage_bucket,
        );

        // ── Server ──────────────────────────────────────────────────────────
        let port = env::var("PORT").unwrap_or_else(|_| "8081".to_string());

        // ── CORS ────────────────────────────────────────────────────────────
        let cors_origins: Vec<String> = env::var("CORS_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        Ok(Self {
            database,
            storage,
            port,
            cors_origins,
        })
    }

    pub fn get_storage(&self) -> StorageConfiguration {
        self.storage.clone()
    }
}

fn required(key: &'static str) -> Result<String, ConfigError> {
    env::var(key)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or(ConfigError::Missing(key))
}
