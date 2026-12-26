# Database maintenance

The server keeps seven [redb](https://www.redb.org) databases under
`DATABASE_ROOT_PATH/redb/<name>/data.redb` (`tasks`, `service_messages`, `agent_logs`, `heuristics`,
`agents`, `buckets`, `client_api_keys`).

## Retention (always on)

| Data | Env var | Default | Swept |
|------|---------|---------|-------|
| Finished tasks: live → archive | fixed 7 days after finishing | — | startup + every 3 h |
| Archived tasks: deleted | `TASK_ARCHIVE_RETENTION_DAYS` | 30 | same sweep |
| Service messages | `SERVICE_MESSAGE_RETENTION_DAYS` | 30 | startup + every 6 h |
| Agent logs | fixed 14 days | — | startup + every 6 h |

Each sweep posts a `task-archive-job` / `service-messages-cleanup-job` message to the
`bg` service-log class with the counts. A value of `0` (or garbage) falls back to the default.

Each database has a fixed 16 MiB page cache. Every write is an fsynced
transaction, except progress updates of running tasks and agent last-contact stamps, which reach the disk with the next durable
write (a crash can lose the latest ones).

## Reclaiming disk: compaction

redb reuses freed pages, but after a big purge the file can stay larger than its data.
Set `DB_COMPACT_ON_START=1` (Helm: uncomment it under `env:` in `offloadmq-chart/values.yaml`)
for **one** restart, then unset it. Startup blocks until every database is done; the log shows
`Compaction: <db> done in <n>s`. Compaction is transactional and in place, so there are no
backups to clean up.

## Upgrading from a sled-based version

Older servers stored sled databases directly in `DATABASE_ROOT_PATH/<name>/`. The first start
of a redb-based server imports, once:

- `client_api_keys` — active and revoked keys, including ones created through the management API;
- `buckets` — metadata only, so existing files still expire on schedule.

Tasks (queued ones included), agents, logs, service messages and heuristics start empty; agents
re-register by themselves. If the import fails the server refuses to start and nothing is changed.
The log shows `Imported <n> record(s) of api_keys_active from sled`.

The sled directories are never modified by the import or deleted, so the previous image can be
rolled back to (keys created after the upgrade are not in them). Once you trust the result:

```bash
kubectl exec <pod> -- sh -c 'cd /data/db && rm -rf tasks service_messages agent_logs heuristics agents buckets client_api_keys'
```

Do **not** remove `redb/` or `file_storage/`.
