//! One-time import of data written by server versions that used sled.
//!
//! Client API keys created through the management API exist nowhere else, so
//! they must survive the switch. Buckets come along so their files still expire
//! instead of being orphaned in the file store. Everything else starts empty.

use std::path::Path;

use anyhow::{Context, Result};
use log::info;
use redb::{TableDefinition, TableHandle};

/// Its presence means the import ran; without it, keys revoked or deleted
/// since then would come back on the next restart.
const MARKER: TableDefinition<&str, &str> = TableDefinition::new("sled_imported");

/// Copy `trees` from the sled database at `sled_dir` into the redb database at
/// `redb_dir`, in one transaction, once. The sled files are left in place.
pub fn import(sled_dir: &Path, redb_dir: &Path, trees: &[&str]) -> Result<()> {
    if !sled_dir.is_dir() {
        return Ok(());
    }
    let db = super::open_db(redb_dir)?;
    let tx = db.begin_write()?;
    if tx.list_tables()?.any(|t| t.name() == MARKER.name()) {
        return Ok(());
    }

    let old = sled::open(sled_dir).with_context(|| format!("opening {}", sled_dir.display()))?;
    for name in trees {
        let mut table = tx.open_table(TableDefinition::<&[u8], &[u8]>::new(name))?;
        let mut copied = 0;
        for item in old.open_tree(name)?.iter() {
            let (k, v) = item.with_context(|| format!("reading sled tree {name}"))?;
            table.insert(k.as_ref(), v.as_ref())?;
            copied += 1;
        }
        info!("Imported {copied} record(s) of {name} from sled");
    }
    tx.open_table(MARKER)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::apikeys::ApiKeysStorage;
    use crate::models::ClientApiKey;

    const TREES: [&str; 2] = ["api_keys_active", "api_keys_archived"];

    fn key(name: &str, is_revoked: bool) -> ClientApiKey {
        ClientApiKey {
            key: name.into(),
            capabilities: vec!["llm.*".into()],
            is_predefined: false,
            created: chrono::Utc::now(),
            is_revoked,
        }
    }

    #[test]
    fn keys_survive_and_are_imported_only_once() {
        let root = std::env::temp_dir().join(format!("offloadmq-import-{}", uuid::Uuid::new_v4()));
        let (sled_dir, redb_dir) = (root.join("client_api_keys"), root.join("redb"));
        {
            let old = sled::open(&sled_dir).unwrap();
            for (tree, k) in [
                (TREES[0], key("a", false)),
                (TREES[0], key("b", false)),
                (TREES[1], key("dead", true)),
            ] {
                old.open_tree(tree)
                    .unwrap()
                    .insert(k.key.as_bytes(), rmp_serde::to_vec(&k).unwrap())
                    .unwrap();
            }
            old.flush().unwrap();
        }

        import(&sled_dir, &redb_dir, &TREES).unwrap();
        {
            let keys = ApiKeysStorage::open(redb_dir.to_str().unwrap()).unwrap();
            assert_eq!(keys.list_all().len(), 2);
            assert!(keys.verify_key("a", "llm.qwen3:8b").is_ok());
            assert!(keys.verify_key("a", "tts.kokoro").is_err());
            assert!(!keys.is_key_real_not_revoked("dead"));
            keys.update_key("b", &key("b", true)).unwrap();
        }

        // The next restart must not bring the revoked key back.
        import(&sled_dir, &redb_dir, &TREES).unwrap();
        {
            let keys = ApiKeysStorage::open(redb_dir.to_str().unwrap()).unwrap();
            assert!(keys.is_key_real_not_revoked("a"));
            assert!(!keys.is_key_real_not_revoked("b"));
        }
        // The sled original stays readable for a rollback.
        let old = sled::open(&sled_dir).unwrap();
        assert_eq!(old.open_tree(TREES[0]).unwrap().len(), 2);
        drop(old);
        let _ = std::fs::remove_dir_all(&root);
    }
}
