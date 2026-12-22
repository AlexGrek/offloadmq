use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use log::info;
use serde::Serialize;

use crate::{
    db::apikeys::ApiKeysStorage,
    error::AppError,
    models::{AssignedTask, UnassignedTask},
    mq::{scheduler::submit_urgent_task, types::UrgentSubmitOutcome},
    schema::{
        TaskId, TaskPriority, TaskPriorityUpdateResponse, TaskStatus, TaskStatusResponse,
        TaskSubmissionRequest,
    },
    state::{AppState, StreamEvent, TaskLifecycleEvent, TaskQueueKind},
    utils::base_capability,
};

// ---------------------------------------------------------------------------
// Service result types (no framework dependency)
// ---------------------------------------------------------------------------

pub enum SubmitOutcome {
    Urgent(UrgentSubmitOutcome),
    Queued { id: TaskId, capability: String },
}

pub enum PollOutcome {
    Found(TaskStatusResponse),
    FoundUrgent(Box<AssignedTask>),
}

#[derive(Debug, Serialize)]
pub struct CancelOutcome {
    pub id: TaskId,
    pub status: String,
    pub message: String,
}

// ---------------------------------------------------------------------------
// Helpers (moved from mod.rs)
// ---------------------------------------------------------------------------

/// Record `task_id` in every bucket listed in `file_bucket`.
/// Failures are logged as warnings rather than surfaced to the caller —
/// the task has already been accepted and bucket tracking is best-effort.
pub async fn record_task_in_buckets(state: &AppState, task_id: &str, file_bucket: &[String]) {
    for bucket_uid in file_bucket {
        if let Err(e) = state.storage.buckets.add_task(bucket_uid, task_id).await {
            log::warn!(
                "Failed to record task {} in bucket {}: {}",
                task_id,
                bucket_uid,
                e
            );
        }
    }
}

/// Verify that every bucket UID in `req.file_bucket` exists and is owned by
/// the submitting API key. Returns an error on the first violation.
pub fn validate_file_buckets(
    state: &AppState,
    req: &TaskSubmissionRequest,
    skip_owner: bool,
) -> Result<(), AppError> {
    for bucket_uid in &req.file_bucket {
        let bucket = state
            .storage
            .buckets
            .get_bucket(bucket_uid)?
            .ok_or_else(|| AppError::NotFound(format!("Bucket {} not found", bucket_uid)))?;
        if !skip_owner && bucket.api_key != req.api_key {
            return Err(AppError::Authorization(format!(
                "Bucket {} is not owned by the provided API key",
                bucket_uid
            )));
        }
        if bucket.rm_after_task && !bucket.tasks.is_empty() {
            return Err(AppError::Conflict(format!(
                "Bucket {} has rm_after_task set and has already been used by task {}",
                bucket_uid, bucket.tasks[0],
            )));
        }
    }
    if let Some(output_uid) = &req.output_bucket {
        let bucket = state
            .storage
            .buckets
            .get_bucket(output_uid)?
            .ok_or_else(|| AppError::NotFound(format!("Output bucket {} not found", output_uid)))?;
        if !skip_owner && bucket.api_key != req.api_key {
            return Err(AppError::Authorization(format!(
                "Output bucket {} is not owned by the provided API key",
                output_uid
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Service functions
// ---------------------------------------------------------------------------

pub async fn do_submit_task_blocking(
    state: &Arc<AppState>,
    req: TaskSubmissionRequest,
    skip_owner: bool,
) -> Result<UrgentSubmitOutcome, AppError> {
    if !skip_owner {
        state
            .storage
            .client_keys
            .verify_key(&req.api_key, &req.capability)?;
    }
    if !req.urgent {
        return Err(AppError::BadRequest(
            "Only urgent tasks can be submitted to this endpoint".to_string(),
        ));
    }
    super::llm_runtime::validate(&req)?;
    let file_bucket = req.file_bucket.clone();
    let id = TaskId::new_with_cap(req.capability.clone());
    // Hold the reservation lock across validate + record so a concurrent
    // submission cannot slip between the rm_after_task check and the recording.
    {
        let _reservation = state.bucket_submit_lock.lock().await;
        validate_file_buckets(state, &req, skip_owner)?;
        record_task_in_buckets(state, &id.to_string(), &file_bucket).await;
    }
    let task = UnassignedTask {
        id,
        data: req,
        created_at: Utc::now(),
    };
    // Not `{:?}`: the request carries the client API key and the full payload.
    info!(
        "New urgent task: {} (capability {})",
        task.id, task.data.capability
    );
    let outcome = submit_urgent_task(state, task).await?;
    emit_urgent_expired_if_needed(state, &outcome);
    Ok(outcome)
}

pub async fn do_submit_task(
    state: &Arc<AppState>,
    req: TaskSubmissionRequest,
    skip_owner: bool,
) -> Result<SubmitOutcome, AppError> {
    if !skip_owner {
        state
            .storage
            .client_keys
            .verify_key(&req.api_key, &req.capability)?;
    }
    let urgent = req.urgent;
    super::llm_runtime::validate(&req)?;
    let file_bucket = req.file_bucket.clone();
    let id = TaskId::new_with_cap(req.capability.clone());
    // Hold the reservation lock across validate + record so a concurrent
    // submission cannot slip between the rm_after_task check and the recording.
    {
        let _reservation = state.bucket_submit_lock.lock().await;
        validate_file_buckets(state, &req, skip_owner)?;
        record_task_in_buckets(state, &id.to_string(), &file_bucket).await;
    }
    let task = UnassignedTask {
        id,
        data: req,
        created_at: Utc::now(),
    };
    info!(
        "New unassigned task: {} (capability {})",
        task.id, task.data.capability
    );
    if urgent {
        let outcome = submit_urgent_task(state, task).await?;
        emit_urgent_expired_if_needed(state, &outcome);
        Ok(SubmitOutcome::Urgent(outcome))
    } else {
        let id = task.id.clone();
        let capability = task.id.cap.clone();
        state.storage.tasks.add_unassigned(&task)?;
        state.regular.add_task(task).await;
        // Push the freshly-queued task to a connected agent immediately instead of
        // waiting for it to poll. No-op if no eligible agent is connected — the
        // task stays queued for HTTP pollers / a later connect.
        crate::mq::dispatch::dispatch_for_capability(state, &capability).await;
        Ok(SubmitOutcome::Queued { id, capability })
    }
}

pub async fn do_poll_task_status(
    state: &Arc<AppState>,
    task_id: TaskId,
    api_key: &str,
    skip_owner: bool,
) -> Result<PollOutcome, AppError> {
    let task = state
        .storage
        .tasks
        .get_assigned(&task_id)?
        .and_then(|ass| {
            if !skip_owner && ass.data.api_key != api_key {
                None
            } else {
                Some(ass.into_status_report())
            }
        })
        .or(state.regular.get_task(&task_id).await.and_then(|unass| {
            if !skip_owner && unass.data.api_key != api_key {
                None
            } else {
                Some(unass.into_status_report())
            }
        }))
        .or(state
            .storage
            .tasks
            .get_unassigned(&task_id)?
            .and_then(|unass| {
                if !skip_owner && unass.data.api_key != api_key {
                    None
                } else {
                    Some(unass.into_status_report())
                }
            }));

    if let Some(response) = task {
        return Ok(PollOutcome::Found(response));
    }
    if let Some(urgent) = state.urgent.get_assigned_task(&task_id).await {
        return Ok(PollOutcome::FoundUrgent(Box::new(urgent)));
    }
    Err(AppError::NotFound(task_id.to_string()))
}

pub async fn do_set_task_priority(
    state: &Arc<AppState>,
    task_id: TaskId,
    priority: TaskPriority,
    api_key: &str,
    skip_owner: bool,
) -> Result<TaskPriorityUpdateResponse, AppError> {
    if let Some(previous_priority) = state
        .regular
        .update_priority(
            &task_id,
            priority,
            &state.storage.tasks,
            api_key,
            skip_owner,
        )
        .await?
    {
        info!(
            "Task {} priority updated: {:?} -> {:?}",
            task_id, previous_priority, priority
        );
        emit_task_lifecycle(
            state,
            TaskLifecycleEvent {
                task_id: task_id.clone(),
                queue: TaskQueueKind::Regular,
                action: "priority_changed".to_string(),
                agent_id: None,
                status: Some(TaskStatus::Queued),
                result_status: None,
                stage: None,
            },
        );
        crate::mq::dispatch::dispatch_for_capability(state, &task_id.cap).await;
        return Ok(TaskPriorityUpdateResponse {
            id: task_id,
            priority,
            previous_priority,
            status: TaskStatus::Queued,
            message: "Task priority updated".to_string(),
        });
    }

    if let Some(assigned) = state.storage.tasks.get_assigned(&task_id)? {
        if !skip_owner && assigned.data.api_key != api_key {
            return Err(AppError::NotFound(task_id.to_string()));
        }
        return Err(AppError::Conflict(format!(
            "Task {} is already assigned (status: {:?})",
            task_id, assigned.status
        )));
    }

    state
        .urgent
        .check_priority_change(&task_id, api_key, skip_owner)
        .await?;

    Err(AppError::NotFound(task_id.to_string()))
}

pub async fn do_cancel_task(
    state: &Arc<AppState>,
    task_id: TaskId,
    api_key: &str,
    skip_owner: bool,
) -> Result<CancelOutcome, AppError> {
    if let Ok(outcome) = cancel_regular_task(state, &task_id, api_key, skip_owner).await {
        emit_task_lifecycle(
            state,
            TaskLifecycleEvent {
                task_id: task_id.clone(),
                queue: TaskQueueKind::Regular,
                action: "cancel".to_string(),
                agent_id: None,
                status: cancel_status_from_str(&outcome.status),
                result_status: None,
                stage: None,
            },
        );
        return Ok(outcome);
    }

    match state.urgent.cancel_task(&task_id).await {
        Ok(TaskStatus::CancelRequested) => {
            info!("Urgent task {} cancel requested (was assigned)", task_id);
            if let Some(assigned) = state.urgent.get_assigned_task(&task_id).await {
                push_cancel_to_agent(state, &assigned.agent_id, &task_id);
            }
            emit_task_lifecycle(
                state,
                TaskLifecycleEvent {
                    task_id: task_id.clone(),
                    queue: TaskQueueKind::Urgent,
                    action: "cancel".to_string(),
                    agent_id: None,
                    status: Some(TaskStatus::CancelRequested),
                    result_status: None,
                    stage: None,
                },
            );
            Ok(CancelOutcome {
                id: task_id,
                status: "cancelRequested".into(),
                message: "Cancellation requested".into(),
            })
        }
        Ok(TaskStatus::Canceled) => {
            info!("Urgent task {} cancelled (was unassigned)", task_id);
            emit_task_lifecycle(
                state,
                TaskLifecycleEvent {
                    task_id: task_id.clone(),
                    queue: TaskQueueKind::Urgent,
                    action: "cancel".to_string(),
                    agent_id: None,
                    status: Some(TaskStatus::Canceled),
                    result_status: None,
                    stage: None,
                },
            );
            Ok(CancelOutcome {
                id: task_id,
                status: "canceled".into(),
                message: "Task cancelled (was queued)".into(),
            })
        }
        Ok(_) => Err(AppError::Internal(anyhow::anyhow!(
            "unexpected status from urgent cancel for {}",
            task_id
        ))),
        Err(e) => Err(e),
    }
}

async fn cancel_regular_task(
    state: &Arc<AppState>,
    task_id: &TaskId,
    api_key: &str,
    skip_owner: bool,
) -> Result<CancelOutcome, AppError> {
    // Check assigned tasks first
    if let Some(mut task) = state.storage.tasks.get_assigned(task_id)? {
        if !skip_owner && task.data.api_key != api_key {
            return Err(AppError::NotFound(task_id.to_string()));
        }
        match task.status {
            TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Canceled => {
                return Err(AppError::Conflict(format!(
                    "Task {} is already in terminal state {:?}",
                    task_id, task.status
                )));
            }
            TaskStatus::CancelRequested => {
                return Err(AppError::Conflict(format!(
                    "Task {} is already cancel-requested",
                    task_id
                )));
            }
            _ => {}
        }
        task.change_status(TaskStatus::CancelRequested);
        state.storage.tasks.update_assigned(&task)?;
        push_cancel_to_agent(state, &task.agent_id, task_id);
        info!("Task {} cancel requested (was assigned)", task_id);
        return Ok(CancelOutcome {
            id: task_id.clone(),
            status: "cancelRequested".into(),
            message: "Cancellation requested".into(),
        });
    }

    // Check unassigned tasks — remove from queue and create an assigned record
    // in Canceled state so the client can still poll it
    if let Some(unassigned_snapshot) = state.regular.get_task(task_id).await {
        if !skip_owner && unassigned_snapshot.data.api_key != api_key {
            return Err(AppError::NotFound(task_id.to_string()));
        }
        let removed_persistent = state.storage.tasks.remove_unassigned(task_id)?;
        if !removed_persistent {
            return Err(AppError::Conflict(format!(
                "Task {} not found in persistent queue",
                task_id
            )));
        }

        let Some(unassigned) = state.regular.remove_task(task_id).await else {
            // In-memory race after persistent remove. Restore and report conflict.
            let _ = state.storage.tasks.add_unassigned(&unassigned_snapshot);
            return Err(AppError::Conflict(format!(
                "Task {} is no longer queued",
                task_id
            )));
        };

        let mut assigned = unassigned.into_assigned("(cancelled)");
        assigned.change_status(TaskStatus::Canceled);
        if let Err(e) = state.storage.tasks.update_assigned(&assigned) {
            let _ = state.storage.tasks.add_unassigned(&unassigned_snapshot);
            state.regular.add_task(unassigned_snapshot).await;
            return Err(e.into());
        }
        info!("Task {} cancelled (was unassigned)", task_id);
        return Ok(CancelOutcome {
            id: task_id.clone(),
            status: "canceled".into(),
            message: "Task cancelled (was queued)".into(),
        });
    }

    Err(AppError::NotFound(task_id.to_string()))
}

pub fn do_capabilities_online(
    state: &Arc<AppState>,
    api_key: &str,
    skip_owner: bool,
    strip_extended: bool,
) -> Result<HashSet<String>, AppError> {
    let mut capabilities = HashSet::new();
    state
        .storage
        .agents
        .list_all_agents()
        .into_iter()
        .filter(|a| a.is_online())
        .flat_map(|agent| agent.capabilities)
        .for_each(|cap| {
            if strip_extended {
                capabilities.insert(base_capability(&cap).to_string());
            } else {
                capabilities.insert(cap);
            }
        });
    if !skip_owner {
        let key = state
            .storage
            .client_keys
            .find_active(api_key)?
            .ok_or_else(|| AppError::Authorization("API key not found".to_string()))?;
        capabilities
            .retain(|el| ApiKeysStorage::has_capability(&key.capabilities, base_capability(el)));
    }
    Ok(capabilities)
}

/// Capability details of online agents, keyed by base capability. When several agents
/// expose one capability, the most recently contacted agent wins. Only capabilities the
/// agent currently advertises (and the key may use) are returned.
pub fn do_capabilities_details(
    state: &Arc<AppState>,
    api_key: &str,
    skip_owner: bool,
) -> Result<serde_json::Map<String, serde_json::Value>, AppError> {
    let key_caps = if skip_owner {
        None
    } else {
        let key = state
            .storage
            .client_keys
            .find_active(api_key)?
            .ok_or_else(|| AppError::Authorization("API key not found".to_string()))?;
        Some(key.capabilities)
    };
    let agents_db = &state.storage.agents;
    let mut agents: Vec<_> = agents_db
        .list_all_agents()
        .into_iter()
        .filter(|a| a.is_online())
        .collect();
    agents.sort_by_key(|a| a.last_contact);
    let mut out = serde_json::Map::new();
    for agent in agents {
        let Some(serde_json::Value::Object(details)) = agents_db.capability_details(&agent.uid)
        else {
            continue;
        };
        let advertised: HashSet<&str> = agent
            .capabilities
            .iter()
            .map(|c| base_capability(c))
            .collect();
        for (cap, value) in details {
            let base = base_capability(&cap).to_string();
            let allowed = key_caps
                .as_ref()
                .is_none_or(|k| ApiKeysStorage::has_capability(k, &base));
            if allowed && advertised.contains(base.as_str()) {
                out.insert(base, value);
            }
        }
    }
    Ok(out)
}

/// Proactively notify a connected agent that a task it holds has been cancelled,
/// so it can stop work immediately instead of learning on its next progress or
/// resolve call. No-op for HTTP-only agents (not connected over WS) — they keep
/// receiving the cancel signal via the existing 499-on-next-call path.
fn push_cancel_to_agent(state: &Arc<AppState>, agent_id: &str, task_id: &TaskId) {
    if let Some(tx) = state.registry.sender(agent_id) {
        let msg = serde_json::json!({ "type": "cancel", "taskId": task_id }).to_string();
        let _ = tx.try_send(crate::mq::registry::WsOut::Text(msg));
    }
}

fn emit_task_lifecycle(state: &Arc<AppState>, event: TaskLifecycleEvent) {
    let _ = state
        .channels
        .stream_tx
        .send(StreamEvent::TaskLifecycle(event));
}

fn cancel_status_from_str(status: &str) -> Option<TaskStatus> {
    match status {
        "cancelRequested" => Some(TaskStatus::CancelRequested),
        "canceled" => Some(TaskStatus::Canceled),
        _ => None,
    }
}

fn emit_urgent_expired_if_needed(state: &Arc<AppState>, outcome: &UrgentSubmitOutcome) {
    if let UrgentSubmitOutcome::CompletedPartial { id, status, .. } = outcome
        && *status == TaskStatus::Failed
    {
        emit_task_lifecycle(
            state,
            TaskLifecycleEvent {
                task_id: id.clone(),
                queue: TaskQueueKind::Urgent,
                action: "expired".to_string(),
                agent_id: None,
                status: Some(TaskStatus::Failed),
                result_status: None,
                stage: None,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        AgentWsConfig, AppConfig, HeuristicsConfig, OpenRouterConfig, RetentionConfig,
        StaleAgentsConfig, StorageConfig, TaskWatchConfig,
    };
    use crate::db::app_storage::AppStorage;
    use crate::middleware::auth::Auth;
    use crate::state::AppChannels;

    struct TempDirGuard(std::path::PathBuf);

    impl TempDirGuard {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "offloadmq-service-test-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn path(&self) -> &str {
            self.0.to_str().expect("utf-8 temp path")
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_state() -> (Arc<AppState>, TempDirGuard) {
        let guard = TempDirGuard::new();
        let storage_cfg = StorageConfig {
            backend: "local".into(),
            local_root: format!("{}/files", guard.path()),
            webdav_endpoint: None,
            webdav_username: None,
            webdav_password: None,
            s3_bucket: None,
            s3_region: None,
            s3_access_key_id: None,
            s3_secret_access_key: None,
            s3_endpoint: None,
            max_buckets_per_key: 16,
            bucket_size_bytes: 1024 * 1024,
            bucket_ttl_minutes: 60,
        };
        let app_storage = AppStorage::new(guard.path(), &storage_cfg).expect("open app storage");
        let config = AppConfig {
            jwt_secret: "test-secret".into(),
            database_root_path: guard.path().into(),
            agent_api_keys: vec!["agent-key".into()],
            client_api_keys: vec!["owner-key".into(), "other-key".into()],
            management_token: "mgmt-token".into(),
            host: "127.0.0.1".into(),
            port: 0,
            max_request_body_bytes: 1024 * 1024,
            storage: storage_cfg,
            heuristics: HeuristicsConfig {
                ttl_days: 7,
                max_records_per_runner_cap: 100,
                cleanup_interval_min_hours: 16,
                cleanup_interval_max_hours: 22,
            },
            stale_agents: StaleAgentsConfig {
                ttl_days: 7,
                cleanup_interval_min_hours: 16,
                cleanup_interval_max_hours: 22,
            },
            retention: RetentionConfig {
                task_archive_days: 30,
                service_message_days: 30,
            },
            db_compact_on_start: false,
            agent_ws: AgentWsConfig {
                heartbeat_min_secs: 60,
                heartbeat_max_secs: 90,
                claim_grace_secs: 120,
            },
            task_watch: TaskWatchConfig {
                tick_ms: 1000,
                full_sync_secs: 30,
                max_tracked: 100,
            },
            openrouter: OpenRouterConfig {
                model_aliases: vec![],
                max_wait_secs: 60,
                timeout_secs: 300,
                max_body_bytes: 1024 * 1024,
            },
        };
        let auth = Auth::new(config.jwt_secret.as_bytes());
        let (channels, _workers) = AppChannels::new();
        let state = Arc::new(AppState::new(app_storage, config.clone(), auth, channels));
        state
            .storage
            .client_keys
            .initialize_from_list(&config.client_api_keys)
            .expect("init client keys");
        (state, guard)
    }

    #[tokio::test]
    async fn capabilities_details_newest_agent_wins_and_filters() {
        use crate::models::{Agent, CommunicationMethod};
        use crate::schema::SystemInfo;
        use serde_json::json;

        let (state, _guard) = test_state();
        let agents = &state.storage.agents;
        let now = Utc::now();
        let mk = |uid: &str, secs_ago: i64, caps: &[&str]| Agent {
            uid: uid.into(),
            uid_short: uid.into(),
            personal_login_token: String::new(),
            registered_at: now,
            last_contact: Some(now - chrono::TimeDelta::seconds(secs_ago)),
            last_comm_method: CommunicationMethod::Http,
            capabilities: caps.iter().map(|c| c.to_string()).collect(),
            tier: 0,
            capacity: 1,
            system_info: SystemInfo {
                os: "t".into(),
                client: "t".into(),
                runtime: "t".into(),
                cpu_arch: "t".into(),
                cpu_model: None,
                total_memory_gb: 0,
                gpu: None,
                machine_id: None,
            },
            app_version: None,
            display_name: None,
        };
        let entries = [
            (
                mk("old", 60, &["imggen.a[txt2img]"]),
                json!({"imggen.a": 1, "tts.x": 9}),
            ),
            (mk("new", 5, &["imggen.a"]), json!({"imggen.a": 2})),
            (mk("offline", 600, &["imggen.a"]), json!({"imggen.a": 3})),
        ];
        for (agent, details) in &entries {
            agents
                .db
                .insert(
                    agent.uid.as_bytes(),
                    rmp_serde::to_vec_named(agent).unwrap(),
                )
                .unwrap();
            agents
                .set_capability_details(&agent.uid, details)
                .await
                .unwrap();
        }

        // Newest online agent wins; "tts.x" is not advertised; offline agent ignored.
        let all = do_capabilities_details(&state, "", true).unwrap();
        assert_eq!(serde_json::Value::Object(all), json!({"imggen.a": 2}));

        state
            .storage
            .client_keys
            .upsert_key(
                "limited-key",
                &crate::models::ClientApiKey {
                    key: "limited-key".into(),
                    capabilities: vec!["llm.*".into()],
                    is_predefined: false,
                    created: now,
                    is_revoked: false,
                },
            )
            .unwrap();
        assert!(
            do_capabilities_details(&state, "limited-key", false)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            do_capabilities_details(&state, "owner-key", false)
                .unwrap()
                .len(),
            1
        );

        agents.delete_agent("new").await.unwrap();
        assert!(agents.capability_details("new").is_none());
    }

    #[tokio::test]
    async fn set_task_priority_handles_queued_assigned_urgent_and_ownership() {
        let (state, _guard) = test_state();
        let mut rx = state.subscribe_stream();

        let SubmitOutcome::Queued { id, .. } = do_submit_task(
            &state,
            TaskSubmissionRequest {
                capability: "llm.test".into(),
                priority: TaskPriority::Low,
                payload: serde_json::json!({"prompt": "hi"}),
                api_key: "owner-key".into(),
                ..Default::default()
            },
            false,
        )
        .await
        .expect("submit queued task") else {
            panic!("expected queued outcome");
        };

        // Non-owner cannot probe or mutate the task.
        assert!(matches!(
            do_set_task_priority(
                &state,
                id.clone(),
                TaskPriority::Critical,
                "other-key",
                false
            )
            .await,
            Err(AppError::NotFound(_))
        ));

        // Owner updates priority while queued; lifecycle event fires and poll reflects it.
        let updated = do_set_task_priority(
            &state,
            id.clone(),
            TaskPriority::Critical,
            "owner-key",
            false,
        )
        .await
        .expect("update priority");
        assert_eq!(updated.previous_priority, TaskPriority::Low);
        assert_eq!(updated.priority, TaskPriority::Critical);
        assert_eq!(updated.status, TaskStatus::Queued);

        let Ok(StreamEvent::TaskLifecycle(ev)) = rx.try_recv() else {
            panic!("expected priority_changed lifecycle event");
        };
        assert_eq!(ev.action, "priority_changed");
        assert_eq!(ev.task_id, id);

        let PollOutcome::Found(polled) =
            do_poll_task_status(&state, id.clone(), "owner-key", false)
                .await
                .expect("poll queued task")
        else {
            panic!("expected regular poll outcome");
        };
        assert_eq!(polled.priority, TaskPriority::Critical);

        // Once assigned, owner & management receive 409 Conflict, while non-owner still gets 404.
        let assigned = state
            .regular
            .assign_task(&id, "agent-1")
            .await
            .expect("assign in memory");
        state.storage.tasks.remove_unassigned(&id).unwrap();
        state.storage.tasks.update_assigned(&assigned).unwrap();

        assert!(matches!(
            do_set_task_priority(&state, id.clone(), TaskPriority::Low, "other-key", false).await,
            Err(AppError::NotFound(_))
        ));
        assert!(matches!(
            do_set_task_priority(&state, id.clone(), TaskPriority::Low, "owner-key", false).await,
            Err(AppError::Conflict(_))
        ));
        assert!(matches!(
            do_set_task_priority(&state, id.clone(), TaskPriority::Low, "", true).await,
            Err(AppError::Conflict(_))
        ));

        // Urgent unassigned task rejects priority change with 400 (or 404 for non-owner);
        // urgent assigned task rejects with 409.
        let urgent_id = TaskId {
            cap: "llm.test".into(),
            id: "urgent-1".into(),
        };
        state
            .urgent
            .add_task(
                UnassignedTask {
                    id: urgent_id.clone(),
                    data: TaskSubmissionRequest {
                        capability: "llm.test".into(),
                        urgent: true,
                        api_key: "owner-key".into(),
                        ..Default::default()
                    },
                    created_at: Utc::now(),
                },
                60,
                None,
            )
            .await
            .unwrap();

        assert!(matches!(
            do_set_task_priority(
                &state,
                urgent_id.clone(),
                TaskPriority::High,
                "other-key",
                false
            )
            .await,
            Err(AppError::NotFound(_))
        ));
        assert!(matches!(
            do_set_task_priority(
                &state,
                urgent_id.clone(),
                TaskPriority::High,
                "owner-key",
                false
            )
            .await,
            Err(AppError::BadRequest(_))
        ));

        assert!(state.urgent.assign_task(&urgent_id, "agent-1").await);
        assert!(matches!(
            do_set_task_priority(
                &state,
                urgent_id.clone(),
                TaskPriority::High,
                "owner-key",
                false
            )
            .await,
            Err(AppError::Conflict(_))
        ));

        // Unknown task returns 404.
        let missing = TaskId {
            cap: "llm.test".into(),
            id: "does-not-exist".into(),
        };
        assert!(matches!(
            do_set_task_priority(&state, missing, TaskPriority::High, "owner-key", false).await,
            Err(AppError::NotFound(_))
        ));
    }
}
