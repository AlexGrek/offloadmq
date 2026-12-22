use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    middleware::from_fn_with_state,
    routing::*,
};
use log::{info, warn};
use offloadmq::{
    api::agent::{agent_ping, auth_agent, register_agent, update_agent_info, websocket_handler},
    db::app_storage::AppStorage,
    preferences::init_config,
    state::{AppChannels, AppState, DbWriteRequest, StreamEvent},
};
use offloadmq::{middleware::auth::Auth, *};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::{net::TcpListener, time};
use tower_http::{
    cors::{Any, CorsLayer},
    trace::TraceLayer,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    init_config(true, false);

    let config = config::AppConfig::from_env()?;
    env_logger::init_from_env(env_logger::Env::new().default_filter_or("info"));

    info!("Starting application with config:");
    info!("  Host: {}", config.host);
    info!("  Port: {}", config.port);
    info!("  Database path: {}", config.database_root_path);
    // Counts only — these values are credentials and must not reach the logs.
    info!(
        "  Agent API keys: {} configured",
        config.agent_api_keys.len()
    );
    info!(
        "  Client API keys: {} configured",
        config.client_api_keys.len()
    );
    info!(
        "  Management token: {}",
        if config.management_token.is_empty() {
            "NOT SET"
        } else {
            "set"
        }
    );
    info!("  Storage backend: {}", config.storage.backend);

    if config.db_compact_on_start {
        compact_databases_on_start(&config.database_root_path);
    }

    let app_storage = AppStorage::new(&config.database_root_path, &config.storage)
        .expect("Failed to initialize storage");

    let auth = Auth::new(config.jwt_secret.as_bytes());
    let (channels, workers) = AppChannels::new();
    let app_state = AppState::new(app_storage, config.clone(), auth, channels);
    let shared_state = Arc::new(app_state);
    match shared_state
        .regular
        .load_from_persistent(&shared_state.storage.tasks)
        .await
    {
        Ok(n) if n > 0 => info!("Restored {n} queued regular task(s) from persistent storage"),
        Ok(_) => {}
        Err(e) => warn!(
            "Failed to restore regular task queue from persistent storage: {}",
            e
        ),
    }
    // Seed the authoritative per-agent in-flight load from persisted assigned
    // tasks so a restart with in-flight work starts with a correct capacity gate.
    shared_state
        .agent_load
        .reconcile(rebuild_agent_load(&shared_state).await);
    tokio::spawn(run_db_write_worker(
        shared_state.clone(),
        workers.db_write_rx,
        workers.shutdown_rx,
    ));
    shared_state
        .storage
        .client_keys
        .initialize_from_list(&shared_state.config.client_api_keys)?;

    // Build the application router
    let app = Router::new()
        // Agent routes
        .route("/agent/register", post(register_agent))
        .route("/agent/auth", post(auth_agent))
        // Agent WebSocket (auth via query params)
        .route("/private/agent/ws", get(websocket_handler))
        // Health check and stats
        .route("/health", get(health_check))
        .route("/stats", get(get_stats))
        .route("/version", get(api::mgmt::version))
        .nest(
            "/private/agent",
            Router::new()
                .route("/ping", get(agent_ping))
                .route("/info/update", post(update_agent_info))
                .route(
                    "/capabilities/details",
                    post(api::agent::update_capability_details),
                )
                .route(
                    "/task/poll_urgent",
                    get(api::agent::fetch_task_urgent_handler),
                )
                .route("/task/poll", get(api::agent::fetch_task_non_urgent_handler))
                .route("/take/{cap}/{id}", post(api::agent::try_take_task_handler))
                .route(
                    "/task/resolve/{cap}/{id}",
                    post(api::agent::post_task_resolution),
                )
                .route(
                    "/task/progress/{cap}/{id}",
                    post(api::agent::post_task_progress_update),
                )
                .route("/bucket/{bucket_uid}/stat", get(api::agent::bucket_stat))
                .route(
                    "/bucket/{bucket_uid}/file/{file_uid}",
                    get(api::agent::download_bucket_file),
                )
                .route(
                    "/bucket/{bucket_uid}/upload",
                    post(api::agent::upload_to_bucket),
                )
                .route("/logs", post(api::agent::submit_agent_log))
                .layer(from_fn_with_state(
                    shared_state.clone(),
                    middleware::jwt_auth_middleware_agent,
                ))
                .layer(DefaultBodyLimit::max(
                    shared_state.config.storage.bucket_size_bytes as usize,
                )),
        )
        .nest(
            "/management",
            Router::new()
                .route("/version", get(api::mgmt::version))
                .route(
                    "/capabilities/list/online",
                    get(api::mgmt::capabilities_online),
                )
                .route(
                    "/capabilities/list/online_ext",
                    get(api::mgmt::capabilities_online_ext),
                )
                .route("/tasks/list", get(api::mgmt::list_tasks))
                .route("/tasks/reset", post(api::mgmt::reset_tasks))
                .route("/tasks/cancel/{cap}/{id}", post(api::mgmt::cancel_task))
                .route(
                    "/tasks/priority/{cap}/{id}",
                    post(api::mgmt::set_task_priority),
                )
                .route("/agents/list", get(api::mgmt::list_agents))
                .route("/agents/reset", post(api::mgmt::reset_agents))
                .route("/agents/list/online", get(api::mgmt::list_agents_online))
                .route("/agents/delete/{agent_id}", post(api::mgmt::remove_agent))
                .route("/client_api_keys/list", get(api::mgmt::client_api_keys))
                .route(
                    "/client_api_keys/update",
                    post(api::mgmt::add_client_api_key),
                )
                .route(
                    "/client_api_keys/revoke/{id}",
                    post(api::mgmt::revoke_client_api_key),
                )
                .route(
                    "/storage/buckets",
                    get(api::mgmt::storage::list_all_buckets)
                        .delete(api::mgmt::storage::purge_all_buckets),
                )
                .route("/storage/quotas", get(api::mgmt::storage::get_quotas))
                .route(
                    "/storage/bucket/{bucket_uid}",
                    delete(api::mgmt::storage::delete_bucket),
                )
                .route(
                    "/storage/key/{api_key}/buckets",
                    delete(api::mgmt::storage::delete_key_buckets),
                )
                .route(
                    "/storage/cleanup/trigger",
                    post(api::mgmt::storage::trigger_storage_cleanup),
                )
                .route(
                    "/heuristics/records",
                    get(api::mgmt::heuristics::list_records),
                )
                .route(
                    "/heuristics/stats/runners",
                    get(api::mgmt::heuristics::list_runner_stats),
                )
                .route(
                    "/heuristics/stats/machines",
                    get(api::mgmt::heuristics::list_machine_stats),
                )
                .route(
                    "/heuristics/estimate_duration",
                    get(api::mgmt::heuristics::estimate_duration),
                )
                .route(
                    "/heuristics/cleanup/trigger",
                    post(api::mgmt::trigger_heuristics_cleanup),
                )
                .route(
                    "/agents/cleanup/trigger",
                    post(api::mgmt::trigger_stale_agents_cleanup),
                )
                .route("/service_logs", get(api::mgmt::list_service_messages))
                .route(
                    "/service_logs/stream/ws",
                    get(api::mgmt::stream_service_messages_ws),
                )
                .route("/tasks/stream/ws", get(api::mgmt::stream_task_lifecycle_ws))
                .route(
                    "/tasks/stream/sse",
                    get(api::mgmt::stream_task_lifecycle_sse),
                )
                .route(
                    "/agent_logs/by_severity",
                    get(api::mgmt::list_agent_logs_by_severity),
                )
                .route(
                    "/agent_logs/by_agent",
                    get(api::mgmt::list_agent_logs_by_agent),
                )
                .route("/agent_logs/latest", get(api::mgmt::list_agent_logs_latest))
                .route(
                    "/agent_logs/cleanup/trigger",
                    post(api::mgmt::trigger_agent_logs_cleanup),
                )
                .route("/k8s/self/pod", get(api::mgmt::k8s::k8s_self_pod))
                .route("/k8s/self/logs", get(api::mgmt::k8s::k8s_self_logs))
                .layer(from_fn_with_state(
                    shared_state.clone(),
                    middleware::token_auth_middleware_mgmt,
                )),
        )
        .nest(
            "/api",
            Router::new()
                .route("/ping", get(health_check))
                .route("/task/submit", post(api::client::submit_task))
                .route("/task/poll/{cap}/{id}", post(api::client::poll_task_status))
                .route(
                    "/task/submit_blocking",
                    post(api::client::submit_task_blocking),
                )
                .route("/task/cancel/{cap}/{id}", post(api::client::cancel_task))
                .route(
                    "/task/priority/{cap}/{id}",
                    post(api::client::set_task_priority),
                )
                .route("/task/watch", get(api::client::watch::task_watch_handler))
                .route(
                    "/capabilities/online",
                    post(api::client::capabilities_online),
                )
                .route(
                    "/capabilities/list/online_ext",
                    post(api::client::capabilities_online_ext),
                )
                .route(
                    "/capabilities/details",
                    post(api::client::capabilities_details),
                )
                .layer(from_fn_with_state(
                    shared_state.clone(),
                    middleware::apikey_auth_middleware_user,
                )),
        )
        // OpenRouter-compatible API — `Authorization: Bearer <client key>`,
        // OpenAI wire format. See docs/openrouter-api.md.
        .nest(
            "/api/v1",
            Router::new()
                .route("/chat/completions", post(api::openrouter::chat_completions))
                .route("/models", get(api::openrouter::list_models))
                .route("/key", get(api::openrouter::key_info))
                .layer(from_fn_with_state(
                    shared_state.clone(),
                    middleware::bearer_client_key_auth,
                ))
                .layer(DefaultBodyLimit::max(
                    shared_state.config.openrouter.max_body_bytes,
                )),
        )
        // Storage API — uses X-API-Key header auth (supports multipart + GET + DELETE)
        .nest(
            "/api/storage",
            Router::new()
                .route("/limits", get(api::client::storage::get_limits))
                .route("/buckets", get(api::client::storage::list_buckets))
                .route("/bucket/create", post(api::client::storage::create_bucket))
                .route(
                    "/bucket/{bucket_uid}/upload",
                    post(api::client::storage::upload_file),
                )
                .route(
                    "/bucket/{bucket_uid}/stat",
                    get(api::client::storage::bucket_stat),
                )
                .route(
                    "/bucket/{bucket_uid}/file/{file_uid}/hash",
                    get(api::client::storage::file_hash),
                )
                .route(
                    "/bucket/{bucket_uid}/file/{file_uid}",
                    get(api::client::storage::download_file)
                        .delete(api::client::storage::delete_file),
                )
                .route(
                    "/bucket/{bucket_uid}",
                    delete(api::client::storage::delete_bucket),
                )
                .layer(from_fn_with_state(
                    shared_state.clone(),
                    middleware::apikey_header_auth_middleware_storage,
                ))
                .layer(DefaultBodyLimit::max(
                    shared_state.config.storage.bucket_size_bytes as usize,
                )),
        )
        .with_state(shared_state.clone())
        .layer(TraceLayer::new_for_http())
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        );

    // Start the server
    let bind_address = format!("{}:{}", config.host, config.port);
    let listener = TcpListener::bind(&bind_address).await?;
    info!("Server starting on http://{}", bind_address);

    // Background: log online agents every 120 s
    {
        let state = shared_state.clone();
        tokio::spawn(async move {
            let mut interval = time::interval(time::Duration::from_secs(120));
            let mut shutdown = state.subscribe_shutdown();
            loop {
                tokio::select! {
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        state.storage.agents.log_online_agents();
                    }
                }
            }
        });
    }

    // Background: purge expired buckets on startup and then every 3 hours
    {
        let state = shared_state.clone();
        tokio::spawn(async move {
            let interval_secs = 3 * 60 * 60; // 3 hours
            let mut interval = time::interval(time::Duration::from_secs(interval_secs));
            let mut shutdown = state.subscribe_shutdown();
            loop {
                tokio::select! {
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        // First reclaim buckets whose task is over: `rm_after_task`
                        // is only auto-honoured when an agent resolves the task, so
                        // cancels, timeouts and orphaned assignments leave theirs
                        // behind for this sweep rather than for the TTL below.
                        let spent = crate::storage::bucket_reaper::sweep_spent_buckets(&state).await;

                        let ttl = state.config.storage.bucket_ttl_minutes;
                        let expired = state.storage.buckets.list_expired_buckets(ttl);
                        if expired.is_empty() {
                            if spent.deleted > 0 || spent.errors > 0 {
                                enqueue_service_message(
                                    &state,
                                    "bg",
                                    "storage-cleanup-job",
                                    serde_json::json!({
                                        "expired_found": 0,
                                        "deleted": 0,
                                        "errors": 0,
                                        "spent_deleted": spent.deleted,
                                        "spent_errors": spent.errors,
                                    }),
                                ).await;
                            }
                            continue;
                        }
                        info!("Storage cleanup: purging {} expired bucket(s)", expired.len());
                        let mut deleted = 0usize;
                        let mut errors = 0usize;
                        for bucket in &expired {
                            let mut ok = true;
                            if let Err(e) = state.storage.file_store.delete_bucket(&bucket.uid).await {
                                log::warn!("Failed to delete bucket files {}: {}", bucket.uid, e);
                                ok = false;
                            }
                            if let Err(e) = state
                                .storage
                                .buckets
                                .delete_bucket(&bucket.uid, &bucket.api_key)
                                .await
                            {
                                log::warn!("Failed to delete bucket metadata {}: {}", bucket.uid, e);
                                ok = false;
                            }
                            if ok { deleted += 1; } else { errors += 1; }
                        }
                        enqueue_service_message(
                            &state,
                            "bg",
                            "storage-cleanup-job",
                            serde_json::json!({
                                "expired_found": expired.len(),
                                "deleted": deleted,
                                "errors": errors,
                                "spent_deleted": spent.deleted,
                                "spent_errors": spent.errors,
                            }),
                        ).await;
                    }
                }
            }
        });
    }

    // Background: clean up old heuristic records on startup and periodically
    {
        let state = shared_state.clone();
        tokio::spawn(async move {
            let mut first_run = true;
            let mut shutdown = state.subscribe_shutdown();
            loop {
                // On first run, clean up immediately
                if !first_run {
                    // Generate random delay between min and max hours
                    let min_hours = state.config.heuristics.cleanup_interval_min_hours as u64;
                    let max_hours = state.config.heuristics.cleanup_interval_max_hours as u64;
                    let random_hours = if min_hours == max_hours {
                        min_hours
                    } else {
                        use rand::Rng;
                        let mut rng = rand::rng();
                        rng.random_range(min_hours..=max_hours)
                    };
                    let sleep_secs = random_hours * 60 * 60;
                    tokio::select! {
                        _ = shutdown.changed() => {
                            if *shutdown.borrow() {
                                break;
                            }
                        }
                        _ = time::sleep(time::Duration::from_secs(sleep_secs)) => {}
                    }
                }
                first_run = false;

                if *shutdown.borrow() {
                    break;
                }

                let ttl_days = state.config.heuristics.ttl_days;
                let max_records = state.config.heuristics.max_records_per_runner_cap;

                match state.storage.heuristics.cleanup(ttl_days, max_records) {
                    Ok((deleted_by_age, deleted_by_limit)) => {
                        if deleted_by_age > 0 || deleted_by_limit > 0 {
                            info!(
                                "Heuristics cleanup: deleted {} records by age, {} by limit (ttl={}d, max={})",
                                deleted_by_age, deleted_by_limit, ttl_days, max_records
                            );
                        }
                        enqueue_service_message(
                            &state,
                            "bg",
                            "heuristics-cleanup-job",
                            serde_json::json!({
                                "deleted_by_age": deleted_by_age,
                                "deleted_by_limit": deleted_by_limit,
                                "ttl_days": ttl_days,
                                "max_records_per_runner_cap": max_records,
                            }),
                        )
                        .await;
                    }
                    Err(e) => {
                        log::warn!("Heuristics cleanup failed: {}", e);
                        enqueue_service_message(
                            &state,
                            "bg",
                            "heuristics-cleanup-job",
                            serde_json::json!({ "error": e.to_string() }),
                        )
                        .await;
                    }
                }
            }
        });
    }

    // Background: clean up stale agents on startup and periodically
    {
        let state = shared_state.clone();
        tokio::spawn(async move {
            let mut first_run = true;
            let mut shutdown = state.subscribe_shutdown();
            loop {
                // On first run, clean up immediately
                if !first_run {
                    // Generate random delay between min and max hours
                    let min_hours = state.config.stale_agents.cleanup_interval_min_hours as u64;
                    let max_hours = state.config.stale_agents.cleanup_interval_max_hours as u64;
                    let random_hours = if min_hours == max_hours {
                        min_hours
                    } else {
                        use rand::Rng;
                        let mut rng = rand::rng();
                        rng.random_range(min_hours..=max_hours)
                    };
                    let sleep_secs = random_hours * 60 * 60;
                    tokio::select! {
                        _ = shutdown.changed() => {
                            if *shutdown.borrow() {
                                break;
                            }
                        }
                        _ = time::sleep(time::Duration::from_secs(sleep_secs)) => {}
                    }
                }
                first_run = false;
                if *shutdown.borrow() {
                    break;
                }

                let ttl_days = state.config.stale_agents.ttl_days;

                match state.storage.agents.cleanup_stale_agents(ttl_days).await {
                    Ok(deleted) => {
                        if deleted > 0 {
                            info!(
                                "Stale agents cleanup: deleted {} agent(s) (ttl={}d)",
                                deleted, ttl_days
                            );
                        }
                        enqueue_service_message(
                            &state,
                            "bg",
                            "stale-agents-cleanup-job",
                            serde_json::json!({
                                "deleted": deleted,
                                "ttl_days": ttl_days,
                            }),
                        )
                        .await;
                    }
                    Err(e) => {
                        log::warn!("Stale agents cleanup failed: {}", e);
                        enqueue_service_message(
                            &state,
                            "bg",
                            "stale-agents-cleanup-job",
                            serde_json::json!({ "error": e.to_string() }),
                        )
                        .await;
                    }
                }
            }
        });
    }

    // Background: purge agent log records older than 14 days. Runs once at
    // startup, then every 6 hours.
    {
        const AGENT_LOG_TTL_DAYS: i64 = 14;
        let state = shared_state.clone();
        tokio::spawn(async move {
            let mut interval = time::interval(time::Duration::from_secs(6 * 60 * 60));
            loop {
                interval.tick().await;
                match state
                    .storage
                    .agent_logs
                    .cleanup_older_than(AGENT_LOG_TTL_DAYS)
                {
                    Ok(deleted) => {
                        if deleted > 0 {
                            info!(
                                "Agent logs cleanup: deleted {} record(s) older than {} days",
                                deleted, AGENT_LOG_TTL_DAYS
                            );
                        }
                        let _ = state.storage.service_messages.push(
                            "bg",
                            "agent-logs-cleanup-job",
                            serde_json::json!({
                                "deleted": deleted,
                                "max_age_days": AGENT_LOG_TTL_DAYS,
                            }),
                        );
                    }
                    Err(e) => {
                        log::warn!("Agent logs cleanup failed: {}", e);
                        let _ = state.storage.service_messages.push(
                            "bg",
                            "agent-logs-cleanup-job",
                            serde_json::json!({ "error": e.to_string() }),
                        );
                    }
                }
            }
        });
    }

    // Background: purge service messages past SERVICE_MESSAGE_RETENTION_DAYS.
    // Runs once at startup, then every 6 hours, on a blocking thread (the tree
    // can hold hundreds of thousands of rows).
    {
        let state = shared_state.clone();
        tokio::spawn(async move {
            let mut interval = time::interval(time::Duration::from_secs(6 * 60 * 60));
            let mut shutdown = state.subscribe_shutdown();
            loop {
                tokio::select! {
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        let retention_days = state.config.retention.service_message_days;
                        let worker_state = state.clone();
                        let result = tokio::task::spawn_blocking(move || {
                            worker_state
                                .storage
                                .service_messages
                                .cleanup_older_than(retention_days)
                        })
                        .await;
                        match result {
                            Ok(Ok(deleted)) => {
                                if deleted > 0 {
                                    info!(
                                        "Service messages cleanup: deleted {} message(s) older than {} days",
                                        deleted, retention_days
                                    );
                                }
                                // Pushed after the sweep so the report itself survives it.
                                let _ = state.storage.service_messages.push(
                                    "bg",
                                    "service-messages-cleanup-job",
                                    serde_json::json!({
                                        "deleted": deleted,
                                        "max_age_days": retention_days,
                                    }),
                                );
                            }
                            Ok(Err(e)) => {
                                log::warn!("Service messages cleanup failed: {}", e);
                                let _ = state.storage.service_messages.push(
                                    "bg",
                                    "service-messages-cleanup-job",
                                    serde_json::json!({ "error": e.to_string() }),
                                );
                            }
                            Err(e) => log::warn!("Service messages cleanup task panicked: {}", e),
                        }
                    }
                }
            }
        });
    }

    // Background: move finished tasks past their 7-day retention from the live
    // `assigned` tree into the archive, at startup and then every 3 hours. Runs
    // on a blocking thread — walking a large tree is synchronous sled I/O.
    {
        let state = shared_state.clone();
        tokio::spawn(async move {
            let mut interval = time::interval(time::Duration::from_secs(3 * 60 * 60));
            let mut shutdown = state.subscribe_shutdown();
            loop {
                tokio::select! {
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        let worker_state = state.clone();
                        let retention_days = state.config.retention.task_archive_days;
                        let result = tokio::task::spawn_blocking(move || {
                            let tasks = &worker_state.storage.tasks;
                            let archived = tasks.archive_stale_tasks()?;
                            let purged = tasks.purge_archived_older_than(retention_days)?;
                            Ok::<_, anyhow::Error>((archived, purged))
                        })
                        .await;
                        match result {
                            Ok(Ok((n, purged))) => {
                                if n > 0 {
                                    info!("Task archive: moved {} finished task(s) past retention", n);
                                }
                                if purged > 0 {
                                    info!(
                                        "Task archive: purged {} task(s) older than {} days",
                                        purged, retention_days
                                    );
                                }
                                let _ = state.storage.service_messages.push(
                                    "bg",
                                    "task-archive-job",
                                    serde_json::json!({
                                        "archived": n,
                                        "purged": purged,
                                        "retention_days": retention_days,
                                    }),
                                );
                            }
                            Ok(Err(e)) => {
                                log::warn!("Task archive failed: {}", e);
                                let _ = state.storage.service_messages.push(
                                    "bg",
                                    "task-archive-job",
                                    serde_json::json!({ "error": e.to_string() }),
                                );
                            }
                            Err(e) => log::warn!("Task archive task panicked: {}", e),
                        }
                    }
                }
            }
        });
    }

    // Background: maintain persistent (non-urgent) task state every 30 s.
    // - Unassigned tasks past maxWaitSecs or timeoutSecs are moved to Failed.
    // - Assigned tasks past timeoutSecs are set to CancelRequested so the
    //   executing agent receives HTTP 499 on its next progress/resolve call.
    // - CancelRequested tasks unacknowledged past the grace window are failed.
    // - Tasks held by an offline, silent agent are recovered (failed).
    {
        // How long to wait after requesting cancel before presuming the agent
        // is dead and force-failing the task.
        const CANCEL_ACK_GRACE_SECS: i64 = 120;
        // How long a task may go untouched by an offline agent before it is
        // treated as orphaned. Long enough not to disturb legitimately running
        // tasks that report progress infrequently.
        const ORPHAN_SILENCE_SECS: i64 = 30 * 60;

        let state = shared_state.clone();
        tokio::spawn(async move {
            let mut interval = time::interval(time::Duration::from_secs(30));
            let mut shutdown = state.subscribe_shutdown();
            loop {
                tokio::select! {
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        match state.regular.expire_timed_out_unassigned(&state.storage.tasks).await {
                            Ok(n) if n > 0 => {
                                info!("Task timeout: failed {} unassigned task(s) past wait/total deadline", n);
                            }
                            Err(e) => log::warn!("Task timeout check (unassigned) error: {}", e),
                            _ => {}
                        }
                        match state.storage.tasks.cancel_timed_out_assigned() {
                            Ok(n) if n > 0 => {
                                info!("Task timeout: sent cancel signal to {} assigned task(s) past total deadline", n);
                            }
                            Err(e) => log::warn!("Task timeout check (assigned) error: {}", e),
                            _ => {}
                        }
                        match state.storage.tasks.fail_stale_cancel_requested(CANCEL_ACK_GRACE_SECS) {
                            Ok(n) if n > 0 => {
                                info!("Task cleanup: failed {} cancel-requested task(s) the agent never acknowledged", n);
                            }
                            Err(e) => log::warn!("Cancel-requested escalation error: {}", e),
                            _ => {}
                        }
                        let agents = &state.storage.agents;
                        match state.storage.tasks.recover_orphaned_assigned(
                            ORPHAN_SILENCE_SECS,
                            |agent_id| agents.get_agent(agent_id).map(|a| a.is_online()).unwrap_or(false),
                        ) {
                            Ok(n) if n > 0 => {
                                info!("Task cleanup: recovered {} orphaned task(s) from offline agents", n);
                            }
                            Err(e) => log::warn!("Orphan recovery error: {}", e),
                            _ => {}
                        }
                        // Pull any unassigned tasks that exist in persistent
                        // storage but are missing from the in-memory queue —
                        // notably tasks that were already unassigned when this
                        // process started — into the dispatchable queue so the
                        // backstop below delivers them.
                        match state
                            .regular
                            .reconcile_unassigned_from_persistent(&state.storage.tasks)
                            .await
                        {
                            Ok(n) if n > 0 => {
                                info!("Reconcile: restored {n} unassigned task(s) into the in-memory queue");
                            }
                            Err(e) => log::warn!("Unassigned queue reconcile error: {}", e),
                            _ => {}
                        }
                        // Self-heal the per-agent in-flight load from the source
                        // of truth BEFORE the backstop runs. Any slot left
                        // occupied by a task the sweeps above just drove terminal
                        // (or a missed incremental release) is reclaimed here, so
                        // the gate can never pin an idle agent at capacity forever.
                        state
                            .agent_load
                            .reconcile(rebuild_agent_load(&state).await);
                        // Dispatch backstop: deliver any queued work that a push
                        // missed (submit/connect/resolve races, reconnects, or
                        // capacity self-heal) to currently-connected agents.
                        for uid in state.registry.connected_uids() {
                            crate::mq::dispatch::dispatch_to_agent(&state, &uid).await;
                        }
                    }
                }
            }
        });
    }

    let shutdown_state = shared_state.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                info!("Shutdown requested, signaling workers");
                let _ = shutdown_state.channels.shutdown_tx.send(true);
            }
        })
        .await?;

    Ok(())
}

/// Rebuild each sled database under `root` to reclaim disk (opt-in via
/// `DB_COMPACT_ON_START`). Must run before any of them is opened. A failure on
/// one database is logged and skipped — the original is left in place and the
/// server starts regardless.
fn compact_databases_on_start(root: &str) {
    const DBS: [&str; 7] = [
        "tasks",
        "service_messages",
        "agent_logs",
        "heuristics",
        "agents",
        "buckets",
        "client_api_keys",
    ];
    let cache_mb = offloadmq::db::sled_cache_mb();
    info!(
        "DB_COMPACT_ON_START set: compacting {} database(s) under {}",
        DBS.len(),
        root
    );
    for name in DBS {
        let path = std::path::Path::new(root).join(name);
        if !path.is_dir() {
            info!(
                "Compaction: {} does not exist yet, skipping",
                path.display()
            );
            continue;
        }
        let started = std::time::Instant::now();
        match offloadmq::db::compact::compact_sled_dir(&path, cache_mb) {
            Ok(r) => info!(
                "Compaction: {} {} -> {} bytes in {:.1}s (backup kept at {})",
                name,
                r.bytes_before,
                r.bytes_after,
                started.elapsed().as_secs_f32(),
                r.backup.display()
            ),
            Err(e) => warn!(
                "Compaction of {} failed, original left untouched: {:#}",
                name, e
            ),
        }
    }
}

/// Rebuild the authoritative per-agent in-flight load from the source of truth:
/// non-terminal assigned tasks in the persistent regular store plus in-flight
/// urgent assignments, grouped by owning agent uid. Used to seed the load at
/// startup and to reconcile it on every maintenance tick (self-healing).
async fn rebuild_agent_load(
    state: &Arc<AppState>,
) -> std::collections::HashMap<String, std::collections::HashSet<offloadmq::schema::TaskId>> {
    use std::collections::{HashMap, HashSet};
    let mut live: HashMap<String, HashSet<offloadmq::schema::TaskId>> = HashMap::new();
    match state.storage.tasks.list_active_assigned() {
        Ok(assigned) => {
            for task in assigned {
                if !task.status.is_terminal() {
                    live.entry(task.agent_id.clone())
                        .or_default()
                        .insert(task.id.clone());
                }
            }
        }
        Err(e) => warn!("agent_load reconcile: failed to list assigned tasks: {e}"),
    }
    for (agent_id, task_id) in state.urgent.list_assigned_owners().await {
        live.entry(agent_id).or_default().insert(task_id);
    }
    live
}

// Utility handlers
async fn health_check(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "status": "healthy",
        "agents": state.storage.agent_count(),
        "timestamp": chrono::Utc::now()
    }))
}

async fn get_stats(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "agents": state.storage.agent_count(),
        "storage_paths": {
            "agents": "./data/agents",
            "tasks": "./data/tasks"
        }
    }))
}

async fn enqueue_service_message(state: &Arc<AppState>, class: &str, kind: &str, content: Value) {
    if let Err(e) = state
        .channels
        .db_write_tx
        .send(DbWriteRequest::ServiceMessage {
            class: class.to_string(),
            kind: kind.to_string(),
            content,
        })
        .await
    {
        warn!("Failed to enqueue service message {}: {}", kind, e);
    }
}

async fn run_db_write_worker(
    state: Arc<AppState>,
    mut rx: mpsc::Receiver<DbWriteRequest>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    info!("DB write worker shutting down");
                    break;
                }
            }
            req = rx.recv() => {
                let Some(req) = req else {
                    info!("DB write queue closed, worker exiting");
                    break;
                };
                match req {
                    DbWriteRequest::ServiceMessage { class, kind, content } => {
                        match state.storage.service_messages.push(&class, &kind, content) {
                            Ok(message) => {
                                let _ = state
                                    .channels
                                    .stream_tx
                                    .send(StreamEvent::ServiceMessage(message));
                            }
                            Err(e) => {
                                warn!("Failed to persist service message {}: {}", kind, e);
                            }
                        }
                    }
                }
            }
        }
    }
}
