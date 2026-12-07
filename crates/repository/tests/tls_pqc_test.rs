use std::process::Command;
use std::time::{Duration, Instant};

use repository::config::db::DatabaseConfig;
use uuid::Uuid;

struct ContainerGuard {
    name: String,
}

impl Drop for ContainerGuard {
    fn drop(&mut self) {
        let _ = Command::new("podman")
            .args(["rm", "-f", &self.name])
            .output();
    }
}

#[test]
fn default_database_uri_enforces_verify_full_tls() {
    let config =
        wasi_pg_client::Config::from_uri("postgresql://app:secret@db.example.com:5432/portfolio")
            .expect("valid PostgreSQL URI");
    assert_eq!(config.get_ssl_mode(), wasi_pg_client::SslMode::VerifyFull);
    assert!(config.get_use_tls());
}

#[tokio::test]
async fn postgres_18_enforces_post_quantum_x25519mlkem768_tls() {
    let name = format!("djmx-pqc-pg18-{}", Uuid::new_v4().simple());
    let _guard = ContainerGuard { name: name.clone() };

    let script = r#"
set -eu
mkdir -p /tmp/pg-tls
openssl ecparam -name prime256v1 -genkey -noout -out /tmp/pg-tls/server.key
openssl req -new -x509 -key /tmp/pg-tls/server.key -out /tmp/pg-tls/server.crt \
  -days 1 -subj "/CN=localhost" -addext "subjectAltName=DNS:localhost,IP:127.0.0.1"
chown -R postgres:postgres /tmp/pg-tls
chmod 600 /tmp/pg-tls/server.key
exec docker-entrypoint.sh postgres \
  -c ssl=on \
  -c ssl_cert_file=/tmp/pg-tls/server.crt \
  -c ssl_key_file=/tmp/pg-tls/server.key \
  -c ssl_min_protocol_version=TLSv1.3 \
  -c ssl_groups=X25519MLKEM768
"#;

    let status = Command::new("podman")
        .args([
            "run",
            "-d",
            "--name",
            &name,
            "-e",
            "POSTGRES_PASSWORD=postgres",
            "-p",
            "127.0.0.1::5432",
            "docker.io/library/postgres:18",
            "sh",
            "-c",
            script,
        ])
        .output()
        .expect("podman run postgres:18");
    assert!(
        status.status.success(),
        "failed to start postgres:18 PQC container: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let ready = Command::new("podman")
            .args([
                "exec", &name, "psql", "-U", "postgres", "-d", "postgres", "-c", "SELECT 1",
            ])
            .output()
            .expect("podman exec psql");
        if ready.status.success() {
            break;
        }
        if Instant::now() >= deadline {
            let logs = Command::new("podman")
                .args(["logs", &name])
                .output()
                .map(|o| {
                    format!(
                        "{}{}",
                        String::from_utf8_lossy(&o.stdout),
                        String::from_utf8_lossy(&o.stderr)
                    )
                })
                .unwrap_or_default();
            panic!("postgres:18 PQC container did not become ready in time:\n{logs}");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let port_out = Command::new("podman")
        .args(["port", &name, "5432/tcp"])
        .output()
        .expect("podman port");
    assert!(
        port_out.status.success(),
        "podman port failed: {}",
        String::from_utf8_lossy(&port_out.stderr)
    );
    let port_line = String::from_utf8_lossy(&port_out.stdout);
    let host_port: u16 = port_line
        .lines()
        .next()
        .and_then(|line| line.rsplit(':').next())
        .expect("host port in podman port output")
        .trim()
        .parse()
        .expect("numeric host port");

    // Self-signed test cert uses sslmode=require; the server itself strictly enforces
    // TLS 1.3 and ssl_groups=X25519MLKEM768 ONLY, so connecting proves PQ negotiation.
    let uri =
        format!("postgresql://postgres:postgres@127.0.0.1:{host_port}/postgres?sslmode=require");
    let mut conn = DatabaseConfig::connect_str(&uri)
        .await
        .expect("wasi-pg-client must negotiate TLS 1.3 X25519MLKEM768 with PostgreSQL 18");

    let row = conn
        .query_one("SELECT ssl, version, cipher FROM pg_stat_ssl WHERE pid = pg_backend_pid()")
        .await
        .expect("query pg_stat_ssl")
        .expect("pg_stat_ssl row for current backend");

    let ssl: bool = row.get(0).expect("ssl column");
    let version: String = row.get(1).expect("version column");
    let cipher: String = row.get(2).expect("cipher column");

    assert!(ssl, "PostgreSQL session must be encrypted over TLS");
    assert_eq!(
        version, "TLSv1.3",
        "PostgreSQL PQC connection must use TLS 1.3"
    );
    assert!(!cipher.is_empty(), "PostgreSQL TLS cipher must be reported");
}
