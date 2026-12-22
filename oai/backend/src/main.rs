use std::sync::Arc;

use anyhow::{Context, Result};

mod app;
mod db;
mod error;
mod jobs;
mod mcp;
mod middleware;
mod offload;
mod routes;
mod services;
mod snowflake;
mod state;
mod storage;
mod version;
mod ws;

use middleware::auth::Auth;
use snowflake::SnowflakeGenerator;
use state::AppState;

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    tracing::info!("oai-backend build version: {}", version::build_version());

    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let jwt_secret = require_jwt_secret()?;
    let static_dir = std::env::var("STATIC_DIR").unwrap_or_else(|_| "../frontend/dist".into());
    let addr = std::env::var("SERVER_ADDRESS").unwrap_or_else(|_| "0.0.0.0:3000".into());

    let db = db::connect(&database_url).await?;
    let auth = Auth::new(jwt_secret.as_bytes(), 30);
    let storage = storage::build_operator()?;
    let snowflake = SnowflakeGenerator::new(1);

    ensure_root_admin(&db, &auth, &snowflake).await?;
    seed_settings_from_env(&db).await?;

    let http = reqwest::Client::new();
    let watch = offload::watch::TaskWatch::spawn(db.clone());
    let state = Arc::new(AppState {
        db,
        auth,
        snowflake,
        storage,
        http,
        watch,
    });
    jobs::image_pipeline_worker::spawn(state.clone());
    jobs::image_analysis_worker::spawn(state.clone());
    jobs::image_cycles_worker::spawn(state.clone());
    jobs::persona_photos_worker::spawn(state.clone());
    jobs::nude_detect_worker::spawn(state.clone());
    jobs::llm_capability_cleanup_worker::spawn(state.clone());
    jobs::chat_worker::spawn(state.clone());
    jobs::tts_worker::spawn(state.clone());
    jobs::langgraph_worker::spawn(state.clone());
    jobs::music_generation_worker::spawn(state.clone());
    jobs::img_utils_worker::spawn(state.clone());
    jobs::bg_remover_worker::spawn(state.clone());
    jobs::worlds_worker::spawn(state.clone());
    jobs::llm_compare_worker::spawn(state.clone());
    jobs::llm_debate_worker::spawn(state.clone());
    jobs::movie_worker::spawn(state.clone());
    jobs::stale_job_reaper::spawn(state.clone());
    jobs::pipeline_events_cleanup_worker::spawn(state.clone());
    jobs::oauth_cleanup_worker::spawn(state.clone());

    let app = app::create_app(state, &static_dir);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("listening on {addr}");
    // Connect info gives the rate limiter the peer address when no proxy header is present.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    Ok(())
}

/// Former built-in fallback. Anyone who reads the source knows it, so a deployment
/// still configured with it can have its tokens (admin included) forged.
const LEGACY_DEFAULT_JWT_SECRET: &str = "dev-secret-change-in-prod";

/// `JWT_SECRET` has no fallback: a silently defaulted signing key would let anyone
/// mint valid tokens for any user.
fn require_jwt_secret() -> Result<String> {
    let secret = std::env::var("JWT_SECRET")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .context("JWT_SECRET must be set (see backend/.env.example)")?;
    if secret == LEGACY_DEFAULT_JWT_SECRET {
        anyhow::bail!(
            "JWT_SECRET is set to the publicly known legacy default; choose a real secret"
        );
    }
    Ok(secret)
}

/// Resolves on SIGTERM (what the kubelet sends on pod termination) or Ctrl-C.
/// Without this, a rolling update severs in-flight requests the moment the old
/// pod is signalled instead of letting them finish.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            // Nothing to listen on — fall back to only Ctrl-C.
            Err(_) => std::future::pending::<()>().await,
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    tracing::info!("shutdown signal received, draining in-flight requests");
}

async fn ensure_root_admin(
    db: &sea_orm::DatabaseConnection,
    auth: &Auth,
    snowflake: &SnowflakeGenerator,
) -> Result<()> {
    if db::users::find_by_login(db, "root").await?.is_some() {
        return Ok(());
    }

    let (password, is_default) = match std::env::var("ROOT_ADMIN_PASSWORD") {
        Ok(p) if !p.is_empty() => (p, false),
        _ => ("000000".to_string(), true),
    };

    let hash = auth.hash_password(password).await?;
    let id = snowflake.next_id();
    db::users::create_admin(db, id, "root", hash).await?;

    // Never log the password itself — pod logs outlive the first boot.
    tracing::info!("root admin created (login: root)");
    if is_default {
        tracing::warn!(
            "ROOT_ADMIN_PASSWORD is not set: root was created with the built-in default \
             password. Change it now via POST /api/auth/change_password."
        );
    }

    Ok(())
}

async fn seed_settings_from_env(db: &sea_orm::DatabaseConnection) -> Result<()> {
    let env_client = std::env::var("OFFLOAD_MQ_CLIENT_KEY").ok();
    let env_mgmt = std::env::var("OFFLOAD_MQ_MGMT_TOKEN").ok();

    if env_client.is_none() && env_mgmt.is_none() {
        return Ok(());
    }

    let settings = db::app_settings::get(db).await?;

    let needs_client = settings.client_api_token.is_none() && env_client.is_some();
    let needs_mgmt = settings.management_api_token.is_none() && env_mgmt.is_some();

    if !needs_client && !needs_mgmt {
        return Ok(());
    }

    let new_client = if needs_client {
        env_client
    } else {
        settings.client_api_token
    };
    let new_mgmt = if needs_mgmt {
        env_mgmt
    } else {
        settings.management_api_token
    };

    db::app_settings::update(db, settings.offloadmq_url, new_client, new_mgmt).await?;
    tracing::info!("app settings seeded from env vars");
    Ok(())
}
