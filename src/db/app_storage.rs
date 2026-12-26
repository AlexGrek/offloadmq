use std::{path::Path, sync::Arc};

use crate::{
    config::StorageConfig,
    db::{
        DbResult, REDB_DIR, agent::AgentStorage, agent_log_storage::AgentLogStorage,
        apikeys::ApiKeysStorage, bucket_storage::BucketStorage,
        heuristic_storage::HeuristicStorage, persistent_task_storage::TaskStorage,
        service_message_storage::ServiceMessageStorage, sled_import,
    },
    models::Agent,
    storage::FileStore,
};

// Composite storage for agents, tasks, keys, file buckets, heuristics, and service messages
#[derive(Clone)]
pub struct AppStorage {
    pub agents: Arc<AgentStorage>,
    pub tasks: Arc<TaskStorage>,
    pub client_keys: Arc<ApiKeysStorage>,
    pub buckets: Arc<BucketStorage>,
    pub file_store: Arc<FileStore>,
    pub heuristics: Arc<HeuristicStorage>,
    pub service_messages: Arc<ServiceMessageStorage>,
    pub agent_logs: Arc<AgentLogStorage>,
}

impl AppStorage {
    pub fn new(base_path: &str, storage_config: &StorageConfig) -> anyhow::Result<Self> {
        let root = Path::new(base_path);
        let redb_root = root.join(REDB_DIR);
        for (name, trees) in [
            ("client_api_keys", ["api_keys_active", "api_keys_archived"]),
            ("buckets", ["buckets", "owner_idx"]),
        ] {
            sled_import::import(&root.join(name), &redb_root.join(name), &trees)?;
        }
        let dir = |name: &str| redb_root.join(name).to_str().unwrap().to_string();

        let agents = Arc::new(AgentStorage::new(&dir("agents"))?);
        let tasks = Arc::new(TaskStorage::open(&dir("tasks"))?);
        let client_keys = Arc::new(ApiKeysStorage::open(&dir("client_api_keys"))?);
        let buckets = Arc::new(BucketStorage::open(&dir("buckets"))?);
        let file_store = Arc::new(FileStore::new(storage_config)?);
        let heuristics = Arc::new(HeuristicStorage::open(&dir("heuristics"))?);
        let service_messages = Arc::new(ServiceMessageStorage::open(&dir("service_messages"))?);
        let agent_logs = Arc::new(AgentLogStorage::open(&dir("agent_logs"))?);

        Ok(Self {
            agents,
            tasks,
            client_keys,
            buckets,
            file_store,
            heuristics,
            service_messages,
            agent_logs,
        })
    }

    pub fn agent_count(&self) -> usize {
        self.agents.agent_count()
    }
}

impl AppStorage {
    pub async fn create_agent(&self, agent: &mut Agent) -> DbResult<()> {
        self.agents.create_agent(agent).await
    }

    pub fn get_agent(&self, id: &str) -> Option<Agent> {
        self.agents.get_agent(id)
    }

    pub async fn update_agent(&self, agent: Agent) -> DbResult<()> {
        self.agents.update_agent(agent).await
    }

    pub async fn delete_agent(&self, id: &str) -> DbResult<()> {
        self.agents.delete_agent(id).await
    }
}
