pub mod agent;
pub mod agent_log_storage;
pub mod apikeys;
pub mod app_storage;
pub mod bucket_storage;
pub mod heuristic_storage;
pub mod persistent_task_storage;
pub mod service_message_storage;
pub mod sled_import;

use std::ops::Bound;
use std::path::Path;
use std::sync::Arc;

use redb::{
    CompactionMode, Database, Durability, ReadableDatabase, ReadableTableMetadata, TableDefinition,
    WriteTransaction,
};

/// Sub-directory of `DATABASE_ROOT_PATH` holding the databases, one directory each.
pub const REDB_DIR: &str = "redb";

/// Page-cache cap per database; redb's own default is 1 GiB, times seven databases.
const CACHE_BYTES: usize = 16 * 1024 * 1024;

pub type DbResult<T> = Result<T, redb::Error>;

fn open_db(dir: &Path) -> DbResult<Database> {
    std::fs::create_dir_all(dir)?;
    Ok(Database::builder()
        .set_cache_size(CACHE_BYTES)
        .create(dir.join("data.redb"))?)
}

/// Open (or create) the database in `dir` and the named trees inside it.
pub fn open_trees<const N: usize>(dir: &str, names: [&'static str; N]) -> DbResult<[Tree; N]> {
    let db = Arc::new(open_db(Path::new(dir))?);
    let trees = names.map(|name| Tree {
        db: db.clone(),
        name,
    });
    // Reading a table that was never created is an error in redb.
    let tx = db.begin_write()?;
    for tree in &trees {
        tx.open_table(tree.table())?;
    }
    tx.commit()?;
    Ok(trees)
}

/// Give free space in the database under `dir` back to the filesystem.
/// Fails if the database is already open.
pub fn compact(dir: &Path) -> DbResult<()> {
    open_db(dir)?.compact(CompactionMode::Balanced)?;
    Ok(())
}

/// A bytes -> bytes table. Every write method except `insert_relaxed` is one
/// durable (fsynced) transaction, so use the batch methods for bulk work.
pub struct Tree {
    db: Arc<Database>,
    name: &'static str,
}

impl Tree {
    /// Table definition, for transactions that span several trees of one database.
    pub fn table(&self) -> TableDefinition<'static, &'static [u8], &'static [u8]> {
        TableDefinition::new(self.name)
    }

    /// Start a transaction covering every tree of this database. Writers are
    /// serialized: calling another write method before it ends deadlocks.
    pub fn begin_write(&self) -> DbResult<WriteTransaction> {
        Ok(self.db.begin_write()?)
    }

    pub fn get(&self, key: impl AsRef<[u8]>) -> DbResult<Option<Vec<u8>>> {
        use redb::ReadableTable;
        let table = self.db.begin_read()?.open_table(self.table())?;
        let value = table.get(key.as_ref())?.map(|v| v.value().to_vec());
        Ok(value)
    }

    pub fn insert(&self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> DbResult<()> {
        let tx = self.db.begin_write()?;
        tx.open_table(self.table())?
            .insert(key.as_ref(), value.as_ref())?;
        tx.commit()?;
        Ok(())
    }

    /// Insert without waiting for the disk: visible at once, but a crash loses it
    /// unless a durable write to the same database follows.
    pub fn insert_relaxed(&self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> DbResult<()> {
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::None)?;
        tx.open_table(self.table())?
            .insert(key.as_ref(), value.as_ref())?;
        tx.commit()?;
        Ok(())
    }

    /// Overwrite `key` only if it exists. Returns whether it did.
    pub fn replace(&self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> DbResult<bool> {
        let tx = self.db.begin_write()?;
        let existed = tx
            .open_table(self.table())?
            .insert(key.as_ref(), value.as_ref())?
            .is_some();
        if existed {
            tx.commit()?;
        } else {
            tx.abort()?;
        }
        Ok(existed)
    }

    /// Returns whether the key existed.
    pub fn remove(&self, key: impl AsRef<[u8]>) -> DbResult<bool> {
        Ok(self.remove_all([key])? == 1)
    }

    /// Remove many keys in one transaction. Returns how many existed.
    pub fn remove_all(&self, keys: impl IntoIterator<Item = impl AsRef<[u8]>>) -> DbResult<usize> {
        let tx = self.db.begin_write()?;
        let mut removed = 0;
        {
            let mut table = tx.open_table(self.table())?;
            for key in keys {
                removed += usize::from(table.remove(key.as_ref())?.is_some());
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    /// Move entries to `dest` (same database) in one transaction, storing the
    /// given values there. Keys no longer present here are skipped, so a
    /// concurrently claimed entry is never resurrected. Returns how many moved.
    pub fn move_all(
        &self,
        dest: &Tree,
        entries: impl IntoIterator<Item = (impl AsRef<[u8]>, impl AsRef<[u8]>)>,
    ) -> DbResult<usize> {
        let tx = self.db.begin_write()?;
        let mut moved = 0;
        {
            let mut from = tx.open_table(self.table())?;
            let mut to = tx.open_table(dest.table())?;
            for (key, value) in entries {
                if from.remove(key.as_ref())?.is_some() {
                    to.insert(key.as_ref(), value.as_ref())?;
                    moved += 1;
                }
            }
        }
        tx.commit()?;
        Ok(moved)
    }

    pub fn clear(&self) -> DbResult<()> {
        let tx = self.db.begin_write()?;
        tx.open_table(self.table())?.retain(|_, _| false)?;
        tx.commit()?;
        Ok(())
    }

    /// Number of entries; 0 if the database cannot be read.
    pub fn len(&self) -> usize {
        let count =
            || -> DbResult<u64> { Ok(self.db.begin_read()?.open_table(self.table())?.len()?) };
        count().unwrap_or(0) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = DbResult<(Vec<u8>, Vec<u8>)>> + use<> {
        self.range(Bound::Unbounded, Bound::Unbounded)
    }

    /// Entries whose key starts with `prefix` (non-empty UTF-8, so the last
    /// byte can always be incremented to form the exclusive upper bound).
    pub fn scan_prefix(
        &self,
        prefix: &str,
    ) -> impl DoubleEndedIterator<Item = DbResult<(Vec<u8>, Vec<u8>)>> + use<> {
        let mut end = prefix.as_bytes().to_vec();
        *end.last_mut().expect("scan_prefix needs a prefix") += 1;
        self.range(Bound::Included(prefix.as_bytes()), Bound::Excluded(&end))
    }

    /// Entries in key order from a snapshot taken now, read lazily. A failure to
    /// open the snapshot is yielded as the only item.
    pub fn range(
        &self,
        start: Bound<&[u8]>,
        end: Bound<&[u8]>,
    ) -> impl DoubleEndedIterator<Item = DbResult<(Vec<u8>, Vec<u8>)>> + use<> {
        let open = || -> DbResult<_> {
            let table = self.db.begin_read()?.open_table(self.table())?;
            Ok(table.range_owned((start, end))?)
        };
        let (range, err) = match open() {
            Ok(range) => (Some(range), None),
            Err(e) => (None, Some(Err(e))),
        };
        err.into_iter()
            .chain(range.into_iter().flatten().map(|item| {
                let (k, v) = item?;
                Ok((k.value().to_vec(), v.value().to_vec()))
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relaxed_rewrites_do_not_bloat_the_file() {
        let dir = std::env::temp_dir().join(format!("offloadmq-relaxed-{}", uuid::Uuid::new_v4()));
        {
            let [tree] = open_trees(dir.to_str().unwrap(), ["t"]).unwrap();
            // A long task streaming its log: 1000 rewrites of a 50 KB record.
            for i in 0..1000u32 {
                tree.insert_relaxed("k", [i as u8; 50_000]).unwrap();
            }
            assert_eq!(tree.get("k").unwrap().unwrap()[0], 999u32 as u8);
            tree.insert("other", "durable").unwrap();
        }
        let size = std::fs::metadata(dir.join("data.redb")).unwrap().len();
        assert!(size < 5_000_000, "{size}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scans_are_ordered_bounded_and_survive_compaction() {
        let dir = std::env::temp_dir().join(format!("offloadmq-tree-{}", uuid::Uuid::new_v4()));
        {
            let [tree] = open_trees(dir.to_str().unwrap(), ["t"]).unwrap();
            for k in ["a|1", "b|1", "b|2", "b|3", "ba|1", "c|1"] {
                tree.insert(k, "v").unwrap();
            }
        }
        compact(&dir).unwrap();
        {
            let [tree] = open_trees(dir.to_str().unwrap(), ["t"]).unwrap();
            let rev: Vec<_> = tree
                .scan_prefix("b|")
                .rev()
                .map(|item| String::from_utf8(item.unwrap().0).unwrap())
                .collect();
            assert_eq!(rev, ["b|3", "b|2", "b|1"]);
            assert!(!tree.replace("missing", "v").unwrap());
            assert!(tree.get("missing").unwrap().is_none());
            assert_eq!(tree.remove_all(["a|1", "missing"]).unwrap(), 1);
            assert_eq!(tree.len(), 5);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
