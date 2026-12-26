use crate::{
    db::{DbResult, Tree, open_trees},
    error::AppError,
    models::{Agent, CommunicationMethod},
};
use chrono::Utc;
use log::info;
use rmp_serde::{from_slice, to_vec_named};
use uuid::Uuid;

pub struct AgentStorage {
    pub db: Tree,
    /// Agent uid -> capability-details JSON (opaque, see docs/capability-details.md).
    /// Kept off the `Agent` record, which is rewritten on every heartbeat.
    details: Tree,
}

impl AgentStorage {
    pub fn new(path: &str) -> DbResult<Self> {
        let [db, details] = open_trees(path, ["agents", "capability_details"])?;
        Ok(Self { db, details })
    }

    pub async fn set_capability_details(
        &self,
        id: &str,
        details: &serde_json::Value,
    ) -> Result<(), AppError> {
        let bytes = serde_json::to_vec(details)
            .map_err(|e| anyhow::anyhow!("serialize capability details: {e}"))?;
        self.details.insert(id.as_bytes(), bytes)?;
        Ok(())
    }

    pub fn capability_details(&self, id: &str) -> Option<serde_json::Value> {
        let data = self.details.get(id.as_bytes()).ok()??;
        serde_json::from_slice(&data).ok()
    }

    fn generate_unique_uid(&self) -> String {
        loop {
            let uid = Uuid::new_v4().to_string();

            if self.get_agent(&uid).is_none() {
                return uid;
            }

            eprintln!("UUID collision detected for {}, generating new one", uid);
        }
    }

    pub async fn create_agent(&self, agent: &mut Agent) -> DbResult<()> {
        if agent.uid.is_empty() || self.get_agent(&agent.uid).is_some() {
            agent.uid = self.generate_unique_uid();
            agent.uid_short = agent.uid.chars().take(8).collect();
        }

        let id = agent.uid.clone();
        let data = to_vec_named(&agent).map_err(|e| {
            redb::Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("Serialization error: {}", e),
            ))
        })?;

        self.db.insert(id.as_bytes(), data)?;

        info!(
            "Created agent {} ({})",
            agent.uid_short,
            agent.display_name.as_deref().unwrap_or("-")
        );
        Ok(())
    }

    pub fn get_agent(&self, id: &str) -> Option<Agent> {
        let data = self.db.get(id.as_bytes()).ok()??;
        from_slice::<Agent>(&data).ok()
    }

    pub async fn update_agent_last_contact(
        &self,
        mut agent: Agent,
        method: CommunicationMethod,
    ) -> DbResult<Agent> {
        agent.last_contact = Some(Utc::now());
        agent.last_comm_method = method;
        // Written on every agent call; a stamp lost in a crash is renewed on reconnect.
        let data = self.encode_existing(&agent)?;
        self.db.insert_relaxed(agent.uid.as_bytes(), data)?;
        Ok(agent)
    }

    pub async fn update_agent(&self, agent: Agent) -> DbResult<()> {
        let data = self.encode_existing(&agent)?;
        self.db.insert(agent.uid.as_bytes(), data)
    }

    /// Serialize `agent`, failing if it is not registered (e.g. deleted meanwhile).
    fn encode_existing(&self, agent: &Agent) -> DbResult<Vec<u8>> {
        if self.get_agent(&agent.uid).is_none() {
            return Err(redb::Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("Agent {} not found", agent.uid),
            )));
        }

        to_vec_named(agent).map_err(|e| {
            redb::Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("Serialization error: {}", e),
            ))
        })
    }

    pub async fn delete_agent(&self, id: &str) -> DbResult<()> {
        self.db.remove(id.as_bytes())?;
        self.details.remove(id.as_bytes())?;
        Ok(())
    }

    pub fn clear(&self) -> Result<(), AppError> {
        self.db.clear()?;
        self.details.clear()?;
        Ok(())
    }

    pub fn list_all_agents(&self) -> Vec<Agent> {
        let mut agents = Vec::new();

        for (_, v) in self.db.iter().flatten() {
            if let Ok(agent) = from_slice::<Agent>(&v) {
                agents.push(agent);
            }
        }

        agents
    }

    pub fn agent_count(&self) -> usize {
        self.db.len()
    }

    pub fn log_online_agents(&self) {
        let agents: Vec<_> = self
            .list_all_agents()
            .into_iter()
            .filter(|agent| agent.is_online())
            .collect();
        info!("Online agents: ");
        // Never `{:?}` the whole Agent: it carries `personal_login_token`.
        for agent in agents {
            info!(
                "     {} ({}) tier={} capacity={} via {:?} last_contact={:?}",
                agent.uid_short,
                agent.display_name.as_deref().unwrap_or("-"),
                agent.tier,
                agent.capacity,
                agent.last_comm_method,
                agent.last_contact,
            );
        }
    }

    pub async fn cleanup_stale_agents(&self, ttl_days: u32) -> DbResult<usize> {
        let mut deleted = 0usize;
        let now = Utc::now();
        let ttl_secs = ttl_days as i64 * 24 * 60 * 60;

        let agents_to_delete: Vec<String> = self
            .list_all_agents()
            .into_iter()
            .filter_map(|agent| {
                let age_secs = now
                    .signed_duration_since(agent.last_activity_at())
                    .num_seconds();
                if age_secs > ttl_secs {
                    Some(agent.uid)
                } else {
                    None
                }
            })
            .collect();

        for agent_id in agents_to_delete {
            self.delete_agent(&agent_id).await?;
            deleted += 1;
        }

        Ok(deleted)
    }
}
