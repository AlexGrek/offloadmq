use std::{cmp::Reverse, sync::Arc};

use anyhow::Result;
use chrono::Utc;
use indexmap::IndexMap;
use log::info;

use crate::{
    db::{agent::AgentStorage, persistent_task_storage::TaskStorage},
    error::AppError,
    models::{AssignedTask, UnassignedTask},
    schema::{TaskId, TaskPriority},
    utils::base_capability,
};

#[derive(Clone)]
pub struct RegularTaskStore {
    tasks: Arc<tokio::sync::RwLock<IndexMap<TaskId, UnassignedTask>>>,
}

impl RegularTaskStore {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            tasks: Arc::new(tokio::sync::RwLock::new(IndexMap::new())),
        })
    }

    pub async fn add_task(&self, task: UnassignedTask) {
        self.tasks.write().await.insert(task.id.clone(), task);
    }

    pub async fn load_from_persistent(&self, task_storage: &TaskStorage) -> Result<usize> {
        let tasks = task_storage.list_unassigned_all()?;
        let count = tasks.len();
        let mut guard = self.tasks.write().await;
        for task in tasks {
            guard.insert(task.id.clone(), task);
        }
        Ok(count)
    }

    /// Re-sync the in-memory queue from the persistent unassigned tree, adding any
    /// task that is missing in memory — tasks that were already unassigned when
    /// the process started, or any drift between the two stores. Run on every
    /// reconcile tick so such tasks are guaranteed to be in the dispatchable
    /// queue and picked up by the dispatch backstop.
    ///
    /// **Additive only:** it never removes in-memory entries, so a task submitted
    /// concurrently (added to the DB before memory) can't be dropped by a stale
    /// snapshot. A truly-assigned task is already gone from the unassigned tree,
    /// so it is never resurrected here. Returns the number of tasks newly added.
    pub async fn reconcile_unassigned_from_persistent(
        &self,
        task_storage: &TaskStorage,
    ) -> Result<usize> {
        let persistent = task_storage.list_unassigned_all()?;
        let mut guard = self.tasks.write().await;
        let mut added = 0;
        for task in persistent {
            if !guard.contains_key(&task.id) {
                guard.insert(task.id.clone(), task);
                added += 1;
            }
        }
        Ok(added)
    }

    pub async fn get_task(&self, task_id: &TaskId) -> Option<UnassignedTask> {
        self.tasks.read().await.get(task_id).cloned()
    }

    pub async fn list_all(&self) -> Vec<UnassignedTask> {
        self.tasks.read().await.values().cloned().collect()
    }

    pub async fn hard_clear(&self) {
        info!("Cleaning up regular tasks queue");
        self.tasks.write().await.clear();
    }

    pub async fn remove_task(&self, task_id: &TaskId) -> Option<UnassignedTask> {
        self.tasks.write().await.shift_remove(task_id)
    }

    pub async fn assign_task(&self, task_id: &TaskId, agent_id: &str) -> Option<AssignedTask> {
        self.tasks
            .write()
            .await
            .shift_remove(task_id)
            .map(|task| task.assign_to(agent_id))
    }

    /// Update the scheduling priority of a still-unassigned regular task in both
    /// persistent storage and the in-memory queue while preserving `created_at`.
    ///
    /// Holds the in-memory write lock across the synchronous transactional DB
    /// update so `assign_task` / `remove_task` / `reconcile_unassigned_from_persistent`
    /// cannot observe divergent priorities or resurrect a task whose persistent
    /// record was concurrently claimed.
    ///
    /// Returns:
    /// - `Ok(Some(previous_priority))` when the unassigned task was updated
    /// - `Ok(None)` when no unassigned regular task with `task_id` exists
    /// - `Err(AppError::NotFound)` when `!skip_owner` and `api_key` does not own it
    /// - `Err(AppError::Conflict)` if a concurrent claim/cancel removed it from the DB mid-flight
    pub async fn update_priority(
        &self,
        task_id: &TaskId,
        priority: TaskPriority,
        task_storage: &TaskStorage,
        api_key: &str,
        skip_owner: bool,
    ) -> Result<Option<TaskPriority>, AppError> {
        let mut guard = self.tasks.write().await;
        if let Some(mem_task) = guard.get_mut(task_id) {
            if !skip_owner && mem_task.data.api_key != api_key {
                return Err(AppError::NotFound(task_id.to_string()));
            }
            return match task_storage.update_unassigned_priority(task_id, priority)? {
                Some(previous) => {
                    mem_task.data.priority = priority;
                    Ok(Some(previous))
                }
                None => {
                    // Persistent unassigned entry was already removed by a concurrent
                    // pickup, cancellation, or timeout sweep waiting for this write lock.
                    Err(AppError::Conflict(format!(
                        "Task {} is no longer unassigned",
                        task_id
                    )))
                }
            };
        }

        // Fallback if a task exists in the DB `tasks_unassigned` before being loaded into memory.
        if let Some(mut disk_task) = task_storage.get_unassigned(task_id)? {
            if !skip_owner && disk_task.data.api_key != api_key {
                return Err(AppError::NotFound(task_id.to_string()));
            }
            if let Some(previous) = task_storage.update_unassigned_priority(task_id, priority)? {
                disk_task.data.priority = priority;
                guard.insert(task_id.clone(), disk_task);
                return Ok(Some(previous));
            }
        }

        Ok(None)
    }

    /// Pick the next assignable non-urgent task for an agent: **highest
    /// priority first, then oldest first**.
    ///
    /// Among eligible tasks the highest
    /// [`TaskPriority`](crate::schema::TaskPriority) wins; lower priorities
    /// only run when nothing higher is eligible for this agent. Within one
    /// priority, selection is strict FIFO by `created_at` (task id as a
    /// deterministic tie-break, since ids are incremental): the longest-waiting
    /// task always wins, so a priority level that is drained slower than it
    /// fills can never starve its earliest entries. Insertion order of the
    /// underlying `IndexMap` is deliberately *not* used as the ordering key —
    /// tasks reloaded from the DB on startup or re-added by the reconcile sweep
    /// arrive in key order, not creation order.
    pub async fn find_with_capabilities_for_tier(
        &self,
        caps: &[String],
        tier: u8,
        agents: &AgentStorage,
        agent_uid: &str,
    ) -> Option<UnassignedTask> {
        let tasks = self.tasks.read().await;
        let mut best: Option<&UnassignedTask> = None;

        for task in tasks.values() {
            // Match on base capability for BOTH sides. Clients are supposed to
            // submit base caps, but a task whose cap carries extended attributes
            // (e.g. `llm.gemma4[vision;tools]`) must still match an agent that
            // advertises the same base — otherwise it sits unassigned forever.
            let task_base = base_capability(&task.id.cap);
            if !caps.iter().any(|cap| base_capability(cap) == task_base) {
                continue;
            }
            if !super::runtime_models::matches(&task.id.cap, &task.data.payload, caps) {
                continue;
            }
            let runner = task
                .data
                .payload
                .get("runner")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            if let Some(runner) = runner {
                if runner != agent_uid {
                    continue;
                }
            } else {
                let top_online_tier = agents
                    .list_all_agents()
                    .into_iter()
                    .filter(|agent| {
                        agent.is_online()
                            && super::runtime_models::matches(
                                &task.id.cap,
                                &task.data.payload,
                                &agent.capabilities,
                            )
                            && agent
                                .capabilities
                                .iter()
                                .any(|cap| base_capability(cap) == task_base)
                    })
                    .map(|agent| agent.tier)
                    .max()
                    .unwrap_or_default();

                if top_online_tier > tier {
                    continue;
                }
            }

            let is_better = match best {
                None => true,
                Some(best) => {
                    // Higher priority first (hence `Reverse`), then FIFO.
                    (
                        Reverse(task.data.priority),
                        task.created_at,
                        task.id.id.as_str(),
                    ) < (
                        Reverse(best.data.priority),
                        best.created_at,
                        best.id.id.as_str(),
                    )
                }
            };
            if is_better {
                best = Some(task);
            }
        }

        best.cloned()
    }

    /// Fail queued non-urgent tasks that exceeded max wait or total timeout.
    pub async fn expire_timed_out_unassigned(&self, task_storage: &TaskStorage) -> Result<usize> {
        let now = Utc::now();
        let snapshot: Vec<(TaskId, UnassignedTask)> = self
            .tasks
            .read()
            .await
            .iter()
            .map(|(id, task)| (id.clone(), task.clone()))
            .collect();

        let mut to_expire: Vec<TaskId> = Vec::new();
        for (task_id, task) in snapshot {
            let elapsed = (now - task.created_at).num_seconds().max(0) as u64;
            let wait_expired = task.data.max_wait_secs.is_some_and(|mw| elapsed >= mw);
            let total_expired = task.data.timeout_secs.is_some_and(|ts| elapsed >= ts);
            if wait_expired || total_expired {
                to_expire.push(task_id);
            }
        }

        let mut count = 0;
        for task_id in to_expire {
            let Some(task_snapshot) = self.get_task(&task_id).await else {
                continue;
            };
            let removed_persistent = task_storage.remove_unassigned(&task_snapshot.id)?;
            if !removed_persistent {
                continue;
            }
            let Some(task) = self.remove_task(&task_id).await else {
                // In-memory race after persistent remove. Restore persistence.
                task_storage.add_unassigned(&task_snapshot)?;
                continue;
            };
            let reason = task.queue_timeout_reason(now);
            let mut assigned = task.into_assigned("(timeout)");
            assigned.fail_by_server(&reason);
            if let Err(e) = task_storage.update_assigned(&assigned) {
                // Best-effort rollback to avoid orphaning the queue entry.
                task_storage.add_unassigned(&task_snapshot)?;
                self.add_task(task_snapshot).await;
                return Err(e);
            }
            count += 1;
            info!(
                "Task {} timed out while queued in regular store, marked failed",
                assigned.id
            );
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Agent, CommunicationMethod};
    use crate::schema::{SystemInfo, TaskPriority, TaskSubmissionRequest};
    use chrono::TimeDelta;

    /// A disk-backed `AgentStorage` in a throwaway temp dir holding one online
    /// tier-0 agent for `cap` — enough for the tier filter to pass.
    fn agent_storage_with_online_agent(cap: &str) -> (AgentStorage, tempdir::TempDirGuard) {
        let guard = tempdir::TempDirGuard::new();
        let storage = AgentStorage::new(guard.path()).expect("open agent storage");
        let now = Utc::now();
        let agent = Agent {
            uid: "agent-1".into(),
            uid_short: "agent-1".into(),
            personal_login_token: String::new(),
            registered_at: now,
            last_contact: Some(now),
            last_comm_method: CommunicationMethod::Http,
            capabilities: vec![cap.to_string()],
            tier: 0,
            capacity: 1,
            system_info: SystemInfo {
                os: "test".into(),
                client: "test".into(),
                runtime: "test".into(),
                cpu_arch: "test".into(),
                cpu_model: None,
                total_memory_gb: 0,
                gpu: None,
                machine_id: None,
            },
            app_version: None,
            display_name: None,
        };
        let bytes = rmp_serde::to_vec_named(&agent).expect("serialize agent");
        storage
            .db
            .insert(agent.uid.as_bytes(), bytes)
            .expect("insert agent");
        (storage, guard)
    }

    #[tokio::test]
    async fn runtime_roles_filter_candidates_and_higher_tier_reservations() {
        let cap = "llm-runtime.qwen3:8b";
        let (agents, _guard) = agent_storage_with_online_agent(cap);
        let mut low = agents.list_all_agents().pop().unwrap();
        let mut high = low.clone();
        high.uid = "higher-tier".into();
        high.tier = 10;
        low.capabilities.push("llm-runtime.gemma3:12b".into());
        for agent in [&low, &high] {
            agents
                .db
                .insert(
                    agent.uid.as_bytes(),
                    rmp_serde::to_vec_named(agent).unwrap(),
                )
                .unwrap();
        }
        let queue = RegularTaskStore::new();
        let mut task = task(cap, "role-task", Utc::now());
        task.data.payload =
            serde_json::json!({"model":"qwen3:8b", "models":{"critic":"gemma3:12b"}});
        queue.add_task(task).await;
        assert!(
            queue
                .find_with_capabilities_for_tier(&high.capabilities, high.tier, &agents, &high.uid)
                .await
                .is_none()
        );
        assert!(
            queue
                .find_with_capabilities_for_tier(&low.capabilities, low.tier, &agents, &low.uid)
                .await
                .is_some()
        );
    }

    #[tokio::test]
    async fn pinned_tasks_can_run_on_a_lower_tier_agent() {
        let cap = "slavemode.force-rescan";
        let (agents, _guard) = agent_storage_with_online_agent(cap);
        let low = agents.list_all_agents().pop().unwrap();
        let mut high = low.clone();
        high.uid = "higher-tier".into();
        high.tier = 10;
        agents
            .db
            .insert(high.uid.as_bytes(), rmp_serde::to_vec_named(&high).unwrap())
            .unwrap();

        let queue = RegularTaskStore::new();
        let mut pinned = task(cap, "pinned", Utc::now());
        pinned.data.payload = serde_json::json!({ "runner": low.uid });
        queue.add_task(pinned).await;
        assert!(
            queue
                .find_with_capabilities_for_tier(&high.capabilities, high.tier, &agents, &high.uid)
                .await
                .is_none()
        );

        queue
            .add_task(task(cap, "unpinned", Utc::now() - TimeDelta::seconds(1)))
            .await;
        let next = queue
            .find_with_capabilities_for_tier(&low.capabilities, low.tier, &agents, &low.uid)
            .await
            .unwrap();
        assert_eq!(next.id.id, "pinned");
    }

    fn task(cap: &str, id: &str, created_at: chrono::DateTime<Utc>) -> UnassignedTask {
        prio_task(cap, id, created_at, TaskPriority::Regular)
    }

    fn prio_task(
        cap: &str,
        id: &str,
        created_at: chrono::DateTime<Utc>,
        priority: TaskPriority,
    ) -> UnassignedTask {
        UnassignedTask {
            id: TaskId {
                cap: cap.to_string(),
                id: id.to_string(),
            },
            data: TaskSubmissionRequest {
                capability: cap.to_string(),
                payload: serde_json::Value::Null,
                priority,
                ..Default::default()
            },
            created_at,
        }
    }

    /// Minimal scoped temp directory — redb needs a real path and the crate has
    /// no dev-dependency on `tempfile`.
    mod tempdir {
        use std::path::PathBuf;

        pub struct TempDirGuard(PathBuf);

        impl TempDirGuard {
            pub fn new() -> Self {
                let path = std::env::temp_dir().join(format!(
                    "offloadmq-test-{}-{}",
                    std::process::id(),
                    uuid::Uuid::new_v4()
                ));
                std::fs::create_dir_all(&path).expect("create temp dir");
                Self(path)
            }

            pub fn path(&self) -> &str {
                self.0.to_str().expect("utf-8 temp path")
            }
        }

        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[tokio::test]
    async fn picks_oldest_task_first_regardless_of_insertion_order() {
        let cap = "test.cap";
        let (agents, _guard) = agent_storage_with_online_agent(cap);
        let store = RegularTaskStore::new();

        let now = Utc::now();
        let oldest = task(cap, "t-oldest", now - TimeDelta::seconds(300));
        let middle = task(cap, "t-middle", now - TimeDelta::seconds(200));
        let newest = task(cap, "t-newest", now - TimeDelta::seconds(100));

        // Inserted newest-first: insertion order must not decide the pick.
        store.add_task(newest.clone()).await;
        store.add_task(middle.clone()).await;
        store.add_task(oldest.clone()).await;

        let caps = vec![cap.to_string()];
        let picked = store
            .find_with_capabilities_for_tier(&caps, 0, &agents, "agent-1")
            .await
            .expect("a task is eligible");
        assert_eq!(picked.id.id, "t-oldest");

        // Draining proceeds strictly in creation order.
        store.remove_task(&oldest.id).await;
        let picked = store
            .find_with_capabilities_for_tier(&caps, 0, &agents, "agent-1")
            .await
            .expect("a task is eligible");
        assert_eq!(picked.id.id, "t-middle");

        store.remove_task(&middle.id).await;
        let picked = store
            .find_with_capabilities_for_tier(&caps, 0, &agents, "agent-1")
            .await
            .expect("a task is eligible");
        assert_eq!(picked.id.id, "t-newest");
    }

    #[tokio::test]
    async fn ties_on_created_at_break_deterministically_by_task_id() {
        let cap = "test.cap";
        let (agents, _guard) = agent_storage_with_online_agent(cap);
        let store = RegularTaskStore::new();

        let created = Utc::now() - TimeDelta::seconds(60);
        store.add_task(task(cap, "t-3", created)).await;
        store.add_task(task(cap, "t-1", created)).await;
        store.add_task(task(cap, "t-2", created)).await;

        let picked = store
            .find_with_capabilities_for_tier(&[cap.to_string()], 0, &agents, "agent-1")
            .await
            .expect("a task is eligible");
        assert_eq!(picked.id.id, "t-1");
    }
    #[tokio::test]
    async fn higher_priority_wins_over_older_tasks() {
        let cap = "test.cap";
        let (agents, _guard) = agent_storage_with_online_agent(cap);
        let store = RegularTaskStore::new();

        let now = Utc::now();
        let low = prio_task(
            cap,
            "t-low",
            now - TimeDelta::seconds(500),
            TaskPriority::Low,
        );
        let regular_old = task(cap, "t-reg-old", now - TimeDelta::seconds(400));
        let regular_new = task(cap, "t-reg-new", now - TimeDelta::seconds(300));
        let high = prio_task(
            cap,
            "t-high",
            now - TimeDelta::seconds(200),
            TaskPriority::High,
        );
        let critical = prio_task(
            cap,
            "t-critical",
            now - TimeDelta::seconds(100),
            TaskPriority::Critical,
        );
        for t in [&low, &regular_old, &regular_new, &high, &critical] {
            store.add_task(t.clone()).await;
        }

        let caps = vec![cap.to_string()];
        let mut order = Vec::new();
        while let Some(picked) = store
            .find_with_capabilities_for_tier(&caps, 0, &agents, "agent-1")
            .await
        {
            store.remove_task(&picked.id).await;
            order.push(picked.id.id);
        }
        assert_eq!(
            order,
            ["t-critical", "t-high", "t-reg-old", "t-reg-new", "t-low"]
        );
    }

    #[tokio::test]
    async fn priority_does_not_bypass_capability_match() {
        let cap = "test.cap";
        let (agents, _guard) = agent_storage_with_online_agent(cap);
        let store = RegularTaskStore::new();

        let now = Utc::now();
        store
            .add_task(prio_task(
                "other.cap",
                "t-critical-other",
                now - TimeDelta::seconds(10),
                TaskPriority::Critical,
            ))
            .await;
        store
            .add_task(prio_task(
                cap,
                "t-low",
                now - TimeDelta::seconds(5),
                TaskPriority::Low,
            ))
            .await;

        let picked = store
            .find_with_capabilities_for_tier(&[cap.to_string()], 0, &agents, "agent-1")
            .await
            .expect("a task is eligible");
        assert_eq!(picked.id.id, "t-low");
    }

    #[tokio::test]
    async fn update_priority_reorders_queue_and_enforces_ownership_and_claim_races() {
        let cap = "test.cap";
        let (agents, _agent_guard) = agent_storage_with_online_agent(cap);
        let task_guard = tempdir::TempDirGuard::new();
        let task_storage = TaskStorage::open(task_guard.path()).expect("open task storage");
        let store = RegularTaskStore::new();

        let now = Utc::now();
        let mut older_low = prio_task(
            cap,
            "t-low",
            now - TimeDelta::seconds(300),
            TaskPriority::Low,
        );
        older_low.data.api_key = "owner-key".into();
        let mut regular = prio_task(
            cap,
            "t-reg",
            now - TimeDelta::seconds(200),
            TaskPriority::Regular,
        );
        regular.data.api_key = "owner-key".into();
        let mut newer_high = prio_task(
            cap,
            "t-high",
            now - TimeDelta::seconds(100),
            TaskPriority::High,
        );
        newer_high.data.api_key = "owner-key".into();

        for t in [&older_low, &regular, &newer_high] {
            task_storage.add_unassigned(t).unwrap();
            store.add_task(t.clone()).await;
        }

        // Wrong owner gets NotFound unless skip_owner is true.
        assert!(matches!(
            store
                .update_priority(
                    &older_low.id,
                    TaskPriority::Critical,
                    &task_storage,
                    "other-key",
                    false
                )
                .await,
            Err(AppError::NotFound(_))
        ));

        // Promote `t-low` to High: because its `created_at` (300s ago) is preserved,
        // it now beats `t-high` (100s ago) at the same High priority!
        let prev = store
            .update_priority(
                &older_low.id,
                TaskPriority::High,
                &task_storage,
                "owner-key",
                false,
            )
            .await
            .unwrap();
        assert_eq!(prev, Some(TaskPriority::Low));
        assert_eq!(
            task_storage
                .get_unassigned(&older_low.id)
                .unwrap()
                .unwrap()
                .data
                .priority,
            TaskPriority::High
        );

        let caps = vec![cap.to_string()];
        let picked = store
            .find_with_capabilities_for_tier(&caps, 0, &agents, "agent-1")
            .await
            .unwrap();
        assert_eq!(picked.id.id, "t-low");

        // Management override (`skip_owner = true`) demotes `t-high` to Low behind `t-reg`.
        let prev_high = store
            .update_priority(&newer_high.id, TaskPriority::Low, &task_storage, "", true)
            .await
            .unwrap();
        assert_eq!(prev_high, Some(TaskPriority::High));

        store.remove_task(&older_low.id).await;
        task_storage.remove_unassigned(&older_low.id).unwrap();

        let next = store
            .find_with_capabilities_for_tier(&caps, 0, &agents, "agent-1")
            .await
            .unwrap();
        assert_eq!(next.id.id, "t-reg");

        // Simulate mid-pickup race: persistent `unassigned` removed before memory entry.
        task_storage.remove_unassigned(&regular.id).unwrap();
        assert!(matches!(
            store
                .update_priority(
                    &regular.id,
                    TaskPriority::Critical,
                    &task_storage,
                    "owner-key",
                    false
                )
                .await,
            Err(AppError::Conflict(_))
        ));
        assert!(task_storage.get_unassigned(&regular.id).unwrap().is_none());
    }
}
