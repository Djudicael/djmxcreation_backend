use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use app_core::dto::{content_dto::ContentDto, metadata_dto::MetadataDto};
use app_core::project::project_repository::IProjectRepository;
use app_core::spotlight::spotlight_repository::ISpotlightRepository;
use repository::config::db::DatabaseConfig;
use repository::project_repository::ProjectRepository;
use repository::spotlight_repository::SpotlightRepository;
use test_util::test_db::run_migrations;
use uuid::Uuid;

struct StackGuard {
    containers: Vec<String>,
    network: String,
}

impl Drop for StackGuard {
    fn drop(&mut self) {
        for name in &self.containers {
            let _ = Command::new("podman").args(["rm", "-f", name]).output();
        }
        let _ = Command::new("podman")
            .args(["network", "rm", "-f", &self.network])
            .output();
    }
}

#[tokio::test]
async fn repository_queries_and_transactions_work_through_pgbouncer_transaction_pooling() {
    let suffix = Uuid::new_v4().simple().to_string();
    let network = format!("djmx-pgb-net-{suffix}");
    let pg_name = format!("djmx-pgb-pg-{suffix}");
    let pgb_name = format!("djmx-pgb-pool-{suffix}");

    let _guard = StackGuard {
        containers: vec![pgb_name.clone(), pg_name.clone()],
        network: network.clone(),
    };

    let net_out = Command::new("podman")
        .args(["network", "create", &network])
        .output()
        .expect("podman network create");
    assert!(
        net_out.status.success(),
        "failed to create podman network: {}",
        String::from_utf8_lossy(&net_out.stderr)
    );

    let pg_out = Command::new("podman")
        .args([
            "run",
            "-d",
            "--name",
            &pg_name,
            "--network",
            &network,
            "-e",
            "POSTGRES_USER=postgres",
            "-e",
            "POSTGRES_PASSWORD=postgres",
            "-e",
            "POSTGRES_DB=portfolio",
            "docker.io/library/postgres:18",
        ])
        .output()
        .expect("podman run postgres:18");
    assert!(
        pg_out.status.success(),
        "failed to start postgres:18: {}",
        String::from_utf8_lossy(&pg_out.stderr)
    );

    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let ready = Command::new("podman")
            .args([
                "exec",
                &pg_name,
                "pg_isready",
                "-U",
                "postgres",
                "-d",
                "portfolio",
            ])
            .output()
            .expect("podman exec pg_isready");
        if ready.status.success() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "postgres container did not become ready in time"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    let pgb_out = Command::new("podman")
        .args([
            "run",
            "-d",
            "--name",
            &pgb_name,
            "--network",
            &network,
            "-p",
            "127.0.0.1::5432",
            "-e",
            &format!("DB_HOST={pg_name}"),
            "-e",
            "DB_PORT=5432",
            "-e",
            "DB_USER=postgres",
            "-e",
            "DB_PASSWORD=postgres",
            "-e",
            "DB_NAME=portfolio",
            "-e",
            "POOL_MODE=transaction",
            "-e",
            "AUTH_TYPE=scram-sha-256",
            "-e",
            "DEFAULT_POOL_SIZE=4",
            "-e",
            "MAX_CLIENT_CONN=40",
            "-e",
            "MAX_PREPARED_STATEMENTS=100",
            "docker.io/edoburu/pgbouncer:latest",
        ])
        .output()
        .expect("podman run pgbouncer");
    assert!(
        pgb_out.status.success(),
        "failed to start pgbouncer: {}",
        String::from_utf8_lossy(&pgb_out.stderr)
    );

    let port_out = Command::new("podman")
        .args(["port", &pgb_name, "5432/tcp"])
        .output()
        .expect("podman port");
    assert!(
        port_out.status.success(),
        "podman port failed: {}",
        String::from_utf8_lossy(&port_out.stderr)
    );
    let host_port: u16 = String::from_utf8_lossy(&port_out.stdout)
        .lines()
        .next()
        .and_then(|line| line.rsplit(':').next())
        .expect("host port in podman port output")
        .trim()
        .parse()
        .expect("numeric host port");

    let pgb_uri =
        format!("postgresql://postgres:postgres@127.0.0.1:{host_port}/portfolio?sslmode=disable");

    // Wait for PgBouncer to accept connections and forward a query.
    let pgb_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(mut conn) = DatabaseConfig::connect_str(&pgb_uri).await
            && conn.query_one("SELECT 1").await.is_ok()
        {
            break;
        }
        if Instant::now() >= pgb_deadline {
            let logs = Command::new("podman")
                .args(["logs", &pgb_name])
                .output()
                .map(|o| {
                    format!(
                        "{}{}",
                        String::from_utf8_lossy(&o.stdout),
                        String::from_utf8_lossy(&o.stderr)
                    )
                })
                .unwrap_or_default();
            panic!("PgBouncer did not become ready in time:\n{logs}");
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    run_migrations(&pgb_uri).await;

    let db = Arc::new(DatabaseConfig { url: pgb_uri });
    let projects = Arc::new(ProjectRepository::new(db.clone()));
    let spotlights = Arc::new(SpotlightRepository::new(db.clone()));

    // Create a visible project with content + spotlight through PgBouncer.
    let mut project = projects
        .create(&MetadataDto::new(
            Some("PgBouncer Project".to_string()),
            Some("Transaction Pool".to_string()),
            Some("Test Client".to_string()),
        ))
        .await
        .expect("create project via PgBouncer");
    let project_id = project.id.expect("project id");
    project.visible = true;
    projects
        .update_project_entity(project_id, &project)
        .await
        .expect("update project via PgBouncer");
    projects
        .add_project_content(
            project_id,
            &ContentDto::new(
                None,
                "portfolio".to_string(),
                "file.png".to_string(),
                Some("image/png".to_string()),
            ),
        )
        .await
        .expect("add content via PgBouncer");
    spotlights
        .add_spotlight(project_id)
        .await
        .expect("add spotlight via PgBouncer");

    // Run more concurrent tasks than DEFAULT_POOL_SIZE (4) to verify transaction-level
    // multiplexing and extended-protocol prepared statements do not conflict or starve.
    let mut handles = Vec::new();
    for _ in 0..12 {
        let projects = projects.clone();
        let spotlights = spotlights.clone();
        handles.push(tokio::spawn(async move {
            assert!(
                projects
                    .project_exists(project_id)
                    .await
                    .expect("project_exists via PgBouncer")
            );
            let page = projects
                .get_projects_with_filter(1, 10, None, true)
                .await
                .expect("list projects via PgBouncer");
            assert_eq!(page.total_pages, 1);
            assert_eq!(page.projects.len(), 1);
            let list = spotlights
                .get_spotlights(false)
                .await
                .expect("get_spotlights via PgBouncer");
            assert_eq!(list.len(), 1);
        }));
    }

    for handle in handles {
        handle.await.expect("concurrent PgBouncer task succeeded");
    }
}
