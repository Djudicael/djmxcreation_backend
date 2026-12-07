//! Database migration runner — native only.
//!
//! Reads SQL files from `sql/migrations/` and applies them in order.
//! Usage: DATABASE_URL=postgresql://... cargo run -p migration

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    // Default to `wasi-pg-client`'s `verify-full` TLS mode (TLS 1.3 with post-quantum
    // X25519MLKEM768 key exchange when supported by PostgreSQL) unless `DATABASE_URL` or
    // `PGSSLMODE` explicitly overrides it.
    let ssl_query = std::env::var("PGSSLMODE")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(|mode| format!("?sslmode={mode}"))
        .unwrap_or_default();

    let database_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
        std::env::var("PG_HOST")
            .map(|_| {
                let host = std::env::var("PG_HOST").unwrap();
                let port = std::env::var("PG_PORT").unwrap_or_else(|_| "5432".into());
                let db = std::env::var("PG_DB").unwrap_or_else(|_| "portfolio".into());
                let user = std::env::var("PG_USER").unwrap_or_else(|_| "postgres".into());
                let password = std::env::var("PG_PASSWORD").unwrap_or_else(|_| "".into());
                format!("postgresql://{user}:{password}@{host}:{port}/{db}{ssl_query}")
            })
            .unwrap_or_else(|_| format!("postgresql://localhost:5432/portfolio{ssl_query}"))
    });

    migration::run_migrations(&database_url).await
}
