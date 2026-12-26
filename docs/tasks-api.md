# Tasks API

Complete documentation for task submission, polling, and execution across both client and agent APIs.

---

## Table of Contents

1. [Overview](#overview)
2. [Client API](#client-api) — Submit, monitor (poll or watch over WebSocket), discover capabilities
3. [Agent API](#agent-api) — Receive, execute, and report tasks
4. [Task Lifecycle](#task-lifecycle) — States and transitions
5. [Status Codes](#status-codes) — Error handling
6. [Examples](#examples)

---

## Overview

Tasks flow through a client-server-agent pipeline:

1. **Client submits** a task via `POST /api/task/submit` or `POST /api/task/submit_blocking`
2. **Server queues** the task (urgent in-memory or persistent DB)
3. **Agent polls** for tasks via `GET /private/agent/task/poll` or `GET /private/agent/task/poll_urgent`
4. **Agent claims** the task via `POST /private/agent/take/{cap}/{id}`
5. **Agent executes** and reports progress via `POST /private/agent/task/progress/{cap}/{id}`
6. **Agent resolves** the task via `POST /private/agent/task/resolve/{cap}/{id}`
7. **Client polls** task status via `POST /api/task/poll/{cap}/{id}` to get results — or, for many tasks at once, opens a single `GET /api/task/watch` WebSocket and receives push updates instead (see [Watch Tasks](#watch-tasks-websocket))
8. *(Optional)* **Client cancels** a task via `POST /api/task/cancel/{cap}/{id}`
9. *(Optional)* **Client changes priority** of a queued non-urgent task via `POST /api/task/priority/{cap}/{id}`

### Key Concepts

| Concept | Description |
|---------|-------------|
| **Capability** | A string like `"llm.mistral"`, `"llm.hf.co/org/model"`, or `"vision[gpu;cuda12.1]"` identifying what a task requires or an agent provides. May contain `/` for namespaced model names (e.g. HuggingFace-style `hf.co/org/model`). Agents can register with extended attributes in brackets; clients submit tasks with base capability only. **When used as a URL path segment, capabilities must be percent-encoded** — slashes become `%2F`, colons `%3A`. |
| **Task ID** | Composed of capability (queue) and a time-sortable unique ID: `TaskId { cap: "llm.mistral", id: "01ARZ3NDE..." }` |
| **Urgent** | Tasks with `urgent: true` are stored in-memory with 60s TTL and return immediate blocking (for `/submit_blocking`). Regular tasks persist to the database with 24h+ lifetime. |
| **Tier** | Agent performance tier (0-255). Higher-tier agents get priority for non-urgent tasks. Lower-tier agents still receive tasks when no higher-tier agents are online. |
| **Input Buckets** (`file_bucket`) | Optional list of storage bucket UIDs where the agent can download input files. Agents learn these UIDs from the task data; the unguessable UUIDs act as capability tokens. |
| **Output Bucket** (`output_bucket`) | Optional single bucket UID where the agent should upload output files (e.g., generated images). The client creates this bucket before submitting the task and downloads results from it afterwards via `GET /api/storage/bucket/{uid}/file/{file_uid}`. |

---

## Client API

Base path: `/api/*`
Authentication: `apiKey` field in JSON body (or `X-API-Key` header)

#### Management Override (`X-MGMT-API-KEY`)

Any client API endpoint can be called with a management token instead of a client API key. Pass the management token in the `X-MGMT-API-KEY` HTTP header — when present and valid, the server:

- Skips the `apiKey` JSON body validation (on most endpoints the field must still be present for JSON parsing, though its value is ignored; on `POST /api/task/priority/{cap}/{id}` `apiKey` may be omitted)
- Bypasses per-key capability restrictions (all capabilities are accessible)
- Bypasses task ownership checks on poll, cancel, and priority endpoints
- Bypasses bucket ownership checks on submit endpoints

```bash
curl -X POST https://mq.example.com/api/task/submit \
  -H "Content-Type: application/json" \
  -H "X-MGMT-API-KEY: <management_token>" \
  -d '{
    "capability": "slavemode.force-rescan",
    "payload": {},
    "apiKey": "mgmt"
  }'
```

This is used by the management frontend to submit tasks (e.g., slavemode commands) without requiring a separate client API key.

### Submit Task (Non-Blocking)

```
POST /api/task/submit
Content-Type: application/json
```

Submits a task to the queue. Returns immediately with task ID. Can be urgent or regular (persistent).

**Request body**

```json
{
  "apiKey": "your-client-api-key",
  "capability": "llm.mistral",
  "payload": {
    "prompt": "What is 2+2?",
    "model": "mistral-7b"
  },
  "urgent": false,
  "restartable": true,
  "timeoutSecs": 300,
  "file_bucket": ["bucket-uid-1", "bucket-uid-2"],
  "output_bucket": "output-bucket-uid",
  "fetchFiles": [],
  "artifacts": []
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `apiKey` | string | Yes | Your client API key |
| `capability` | string | Yes | Base capability required (e.g., `"llm.mistral"`, `"vision"`) — extended attributes are stripped on matching |
| `payload` | object | Yes | Task-specific data (any valid JSON) — passed to agent as-is |
| `urgent` | boolean | No (default: false) | If true, stored in-memory with 60s TTL; if false, persisted to DB |
| `priority` | integer | No (default: 1) | Scheduling priority for **non-urgent** tasks: `0` low, `1` regular, `2` high, `3` critical. Higher-priority tasks are handed out first; FIFO by creation time within one priority. Missing or `null` means `1`; any other value is rejected. Ignored for urgent tasks (their queue is strictly FIFO). See [Task priority](#task-priority). |
| `restartable` | boolean | No (default: false) | If true, task can be retried on another agent if it fails |
| `timeoutSecs` | integer | No | Total wall-clock timeout in seconds, measured from task **creation** (not from when the agent picks it up). Covers both the wait-for-agent phase and the execution phase. When this deadline is reached the server sends a stop signal (HTTP 499) to any executing agent and marks the task failed. No server-side deadline if omitted; agents fall back to `runtimeSecs` or their own defaults (~600 s). |
| `maxWaitSecs` | integer | No | Maximum seconds to wait for an agent to pick up the task. If no agent claims the task within this window the task fails immediately with no execution. For urgent tasks the default is 60 s; for persistent tasks the default is no wait limit. If `timeoutSecs` is also set the effective wait limit is `min(maxWaitSecs, timeoutSecs)`. |
| `runtimeSecs` | integer | No | Maximum seconds the agent may spend **executing** this task (after pickup, excluding wait time). Passed through to the agent unchanged — the server never enforces it. Agents use this as their local kill timer (HTTP timeout for `llm.*`, `tts.*`; process kill for `shell.*`, `docker.*`; etc.). If not set, agents fall back to `timeoutSecs` or their own defaults (~600 s). |
| `file_bucket` | string[] | No | List of bucket UIDs containing input files. Agents can download from these buckets. |
| `output_bucket` | string | No | UID of a bucket the agent should upload output files into. The client must create this bucket beforehand and own it. When provided, the agent uploads output files (e.g., images, video) directly to the bucket instead of embedding them as base64 in the task output. The client can then download them via `GET /api/storage/bucket/{uid}/file/{file_uid}`. |
| `fetchFiles` | object[] | No | Advanced: HTTP fetch rules (see Advanced below). For a stable JSON shape, send **`[]`** when unused (management sandbox apps always do). |
| `artifacts` | object[] | No | Advanced: Output artifact definitions (see Advanced below). Send **`[]`** when unused alongside empty `fetchFiles`. |
| `dataPreparation` | object | No | Map of glob mask → action string, applied to downloaded input files before the executor runs. Key: glob pattern (`*` = all files, `*.jpg`, `video.*`). Value: one of the actions below. Applied after all `file_bucket` and `fetchFiles` downloads complete. |

**`dataPreparation` action strings:**

| Action | Example | Effect |
|--------|---------|--------|
| `scale/WxH` | `"scale/1920x1080"` | Resize to fit within W×H (keeps aspect ratio, LANCZOS) |
| `scale/max[px=N,mp=N]` | `"scale/max[px=1920,mp=12]"` | Resize so every supplied constraint is satisfied: `px` = max pixels per side, `mp` = max megapixels total. Any non-empty subset of constraints is valid (e.g. `scale/max[px=1920]` or `scale/max[mp=12]`). Most restrictive wins; images already within all constraints are not touched. |
| `transcode/FORMAT` | `"transcode/jpeg"` | Convert to target format, rename file |
| `transcode/FORMAT[k=v;…]` | `"transcode/jpeg[quality=85]"` | Convert with options (`quality`, `optimize`, `lossless`) |

For **`llm.*` tasks that use `file_bucket`** (vision / file analysis), follow the contract in [integration-guide-llm.md](integration-guide-llm.md) section **Recommended: `llm.*` task body with `file_bucket` (vision)** — chat-style `payload` with `stream` + `messages`, omit top-level `payload.model` (the offload agent sets `model` from `capability`).

**Response** (202 Accepted for urgent, 201 Created for regular)

Urgent task response:
```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "capability": "llm.mistral",
  "status": "pending",
  "message": "Task submitted to urgent queue, waiting for agent"
}
```

Regular task response:
```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "capability": "llm.mistral",
  "status": "pending",
  "message": "Added to tasks queue"
}
```

| Field | Description |
|-------|-------------|
| `id` | Task identifier (capability + unique ID) |
| `status` | Always "pending" at submission |
| `message` | Human-readable status description |

**Error responses**

| Status | Reason |
|--------|--------|
| `400` | Invalid capability, missing apiKey, or malformed payload |
| `401` | API key not found or lacks capability |
| `403` | Bucket not found or not owned by API key |
| `500` | Server error queuing task |

**Notes**

- Urgent tasks wait for an agent for up to `maxWaitSecs` (default 60 s), then auto-expire
- Regular tasks persist in the database indefinitely unless `maxWaitSecs` or `timeoutSecs` is set
- `timeoutSecs` is a wall-clock deadline from creation; it includes wait time, not just execution time
- File buckets can only be used if they exist and are owned by your API key
- Servers validate bucket ownership on submission

---

### Submit Task (Blocking)

```
POST /api/task/submit_blocking
Content-Type: application/json
```

Submits an urgent task and **blocks the HTTP connection waiting for the result**. Used for synchronous, latency-sensitive operations.

**Request body**

Same as `/api/task/submit`, but `urgent` field is **required** to be `true`.

**Response** (200 OK on completion)

```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "status": "completed",
  "output": {
    "result": "2 + 2 equals 4"
  },
  "log": null
}
```

Or on failure:
```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "status": "failed",
  "output": {
    "error": "Model not found"
  },
  "log": "Error loading model: ..."
}
```

**Behavior**

- HTTP connection remains open until task completes or 60 s timeout (whichever comes first)
- Server uses internal `tokio::sync::watch` channel to notify waiting client
- If task completes before timeout, client gets result immediately
- If the HTTP connection times out, the task continues executing; poll `POST /api/task/poll/{cap}/{id}` for results
- `maxWaitSecs` controls how long the server waits for an agent before returning 503; defaults to 60 s for urgent tasks
- `timeoutSecs` sets a global wall-clock deadline from creation; if it expires while the agent is running, the server cancels the task (HTTP 499 to the agent)
- Useful for request-response patterns (LLM inference, OCR, etc.)

**Error responses**

| Status | Reason |
|--------|--------|
| `400` | `urgent` field is not true, or other validation error |
| `401` | API key not found or lacks capability |
| `408` | Timeout waiting for agent (task still running on server) |
| `500` | Server error |

---

### Poll Task Status

```
POST /api/task/poll/{cap}/{id}
Content-Type: application/json
```

Checks the status of a task by ID. Works for both urgent and regular tasks.

**Path parameters**

| Parameter | Type | Description |
|-----------|------|-------------|
| `cap` | string | The capability (queue) — must be percent-encoded; slashes (`/`) become `%2F`, colons (`:`) become `%3A` |
| `id` | string | The time-sortable task ID |

**Request body**

```json
{
  "apiKey": "your-client-api-key"
}
```

**Response** (200 OK)

Pending task (just submitted, not yet picked up by an agent). `stage`, `output`, and `typicalRuntimeParameters` are omitted entirely (not sent as `null`) when unset — `priority` is always present, and `log` and `typicalRuntimeSeconds` are always present (as `null` when unset):
```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "status": "queued",
  "priority": 1,
  "createdAt": "2026-03-18T14:30:00Z",
  "log": null,
  "typicalRuntimeSeconds": null
}
```

Running task (agent has picked it up; estimate available if heuristic data exists):
```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "status": "running",
  "priority": 1,
  "createdAt": "2026-03-18T14:30:00Z",
  "stage": "inference",
  "log": "Loading model from /models/mistral-7b...\nModel loaded in 2.5s\nProcessing prompt...\n",
  "typicalRuntimeSeconds": { "secs": 12, "nanos": 0 }
}
```

Completed task. `stage` is cleared (and therefore omitted) on every terminal transition:
```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "status": "completed",
  "priority": 1,
  "createdAt": "2026-03-18T14:30:00Z",
  "output": {
    "result": "2 + 2 = 4",
    "tokens_used": 15,
    "inference_time_ms": 245
  },
  "log": "Model loaded in 2.5s\nInference took 245ms\n",
  "typicalRuntimeSeconds": { "secs": 12, "nanos": 0 }
}
```

Failed task:
```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "status": "failed",
  "priority": 1,
  "createdAt": "2026-03-18T14:30:00Z",
  "output": {
    "error": "Out of memory",
    "error_code": "OOM"
  },
  "log": "Loading model...\nModel loaded in 2.5s\nAllocating 8GB for inference...\nError: insufficient memory\n",
  "typicalRuntimeSeconds": { "secs": 12, "nanos": 0 }
}
```

| Field | Description |
|-------|-------------|
| `id` | Task identifier |
| `status` | Current task status (see Task Lifecycle below) |
| `priority` | Scheduling priority for non-urgent tasks (`0` low, `1` regular, `2` high, `3` critical). Always present. |
| `createdAt` | ISO 8601 UTC timestamp when the task was submitted. Always present. |
| `stage` | Optional human-readable current stage (e.g., "inference", "post-processing"). **Omitted from the response entirely when unset** — not sent as `null`. |
| `output` | Task result object. **Omitted entirely** until the task reaches `completed` or `failed`. |
| `log` | Accumulated agent logs. Always present (as `null` until an agent sends updates). |
| `typicalRuntimeSeconds` | Estimated typical duration as `{ "secs": N, "nanos": N }`. Set once when an agent claims the task, based on historical heuristic data. `null` if no heuristic data exists yet (fewer than 2 completed runs). Useful for rendering progress bars. |

**Task Status Values**

| Status | Meaning |
|--------|---------|
| `pending` | Accepted but not yet queued |
| `queued` | Waiting for an available agent |
| `assigned` | Agent has claimed the task |
| `starting` | Agent is preparing the task (loading models, etc.) |
| `running` | Task is actively executing |
| `completed` | Task succeeded, result in `output` |
| `failed` | Task failed, error in `output` |
| `cancelRequested` | Client requested cancellation; agent should stop work |
| `canceled` | Task was cancelled by client |

**Error responses**

| Status | Reason |
|--------|--------|
| `401` / `403` | API key not found, revoked, or missing |
| `404` | Task not found (may have been archived) |
| `500` | Server error retrieving task |

**Notes**

- Task ownership is enforced: clients can only poll tasks they submitted (apiKey matches)
- Polling is non-blocking and can be called repeatedly
- Log accumulates as agent sends progress updates
- Completed/failed tasks are archived after 7 days (configurable)
- Polling a deleted/archived task returns 404
- Watching more than a handful of tasks? `POST /api/task/poll/{cap}/{id}` per task per tick doesn't scale well — see [Watch Tasks (WebSocket)](#watch-tasks-websocket) below for a single-connection push alternative

---

### Watch Tasks (WebSocket)

```
GET /api/task/watch
X-API-Key: your-client-api-key
Upgrade: websocket
```

A single persistent WebSocket connection that replaces repeated calls to `POST /api/task/poll/{cap}/{id}`. The client tells the server which tasks to track; the server runs one internal tick (default every second) that diffs each tracked task against what was last sent *on that connection* and pushes an `update` frame only when something actually changed — an idle tracked set produces no traffic at all. Task log content is sent as append-only deltas rather than being re-sent in full on every change, which is normally the biggest source of poll traffic.

This is a client-side companion to [Poll Task Status](#poll-task-status): both read the same task state, `watch` just amortizes it across one long-lived connection instead of one request per task per tick.

**Authentication**

Unlike the rest of the Client API, auth is via the `X-API-Key` header (not a JSON body — the WebSocket upgrade request has no body). This is the same client API key used everywhere else. `X-MGMT-API-KEY` works the same way as [the management override](#management-override-x-mgmt-api-key) does elsewhere: it bypasses task-ownership checks, so a management-token connection can watch any task regardless of who submitted it. There is no query-parameter auth (contrast with the [agent WebSocket](#communication-model-websocket-push-primary-vs-http-polling-deprecated), which is designed to be opened before an `Authorization` header is available) — a header is always required, so this endpoint is not directly reachable from a browser `WebSocket` constructor.

**Connecting**

```python
import asyncio, json, websockets

async def main():
    async with websockets.connect(
        "wss://mq.example.com/api/task/watch",
        additional_headers={"X-API-Key": "your-client-api-key"},
    ) as ws:
        hello = json.loads(await ws.recv())
        print("connected:", hello)

        await ws.send(json.dumps({
            "type": "track",
            "reqId": "r1",
            "tasks": [{"cap": "llm.mistral", "id": "01ARZ3NDE4V2XTGZUVY7"}],
        }))

        async for raw in ws:
            msg = json.loads(raw)
            if msg["type"] == "update":
                for entry in msg["tasks"]:
                    print(entry)

asyncio.run(main())
```

**Client → Server frames**

| `type` | Payload | Meaning |
|--------|---------|---------|
| `track` | `{ "reqId", "tasks": [{ "cap", "id" }, ...] }` | Add tasks to this connection's tracked set. Answered with `ack`; the next tick sends a full entry for each newly-added task. Tasks that were already tracked are not re-sent. |
| `untrack` | `{ "reqId", "tasks": [{ "cap", "id" }, ...] }` | Remove tasks from the tracked set. Answered with `ack`. |
| `sync` | `{ "reqId" }` | Force a full snapshot of the tracked set on the next tick, without changing it. Answered with `ack`. |
| `ping` | `{}` | Answered with `pong`. |

**Server → Client frames**

```jsonc
// sent once, immediately after connecting
{ "type": "hello", "protocol": 1, "tickMs": 1000, "fullSyncSecs": 30, "maxTracked": 1000 }

// one per track/untrack/sync request
{ "type": "ack", "reqId": "r1", "tracked": 3 }

// sent only when at least one tracked task changed this tick
{
  "type": "update",
  "seq": 7,
  "full": false,
  "tasks": [
    { "id": { "cap": "llm.mistral", "id": "01ARZ3NDE4V2XTGZUVY7" }, "status": "running", "stage": "inference" },
    { "id": { "cap": "llm.mistral", "id": "01ARZ3NDE4V2XTGZUVY9" }, "logAppend": "next token...\n", "logLen": 812 }
  ]
}

// bad frame, or tracked-set limit exceeded
{ "type": "error", "reqId": "r1", "message": "tracked-set limit of 1000 reached", "code": "limit_exceeded" }

{ "type": "pong" }
```

**`update` task entry fields**

| Field | Present when | Description |
|-------|---------------|-------------|
| `id` | always | `{ cap, id }` |
| `status` | changed, or full entry | Same values as [Poll Task Status](#poll-task-status)'s `status` |
| `stage` | changed, or full entry | Same as the poll endpoint's `stage` |
| `createdAt` | full entry only | ISO 8601 UTC; omitted on delta entries since it never changes |
| `log` | full entry only | The complete accumulated log |
| `logAppend` | delta entry, log grew | Only the bytes appended since the last frame sent on *this connection* |
| `logLen` | any entry with a log | Authoritative total log length. Compare against what you've accumulated locally to detect a missed frame — if the server itself detects its own delta can't be applied (the log shrank, or the cached offset lands mid-character), it downgrades that task to a full entry automatically |
| `output` | becomes present | Only sent once, when it transitions from absent to present (in practice: on `completed`/`failed`) |
| `typicalRuntimeSeconds` | changed, or full entry | Plain seconds as a JSON number (`42.0`), **not** the `{ "secs", "nanos" }` shape the HTTP poll endpoint uses |
| `missing` | task not found | `true` if the task doesn't exist in any store (deleted, archived, or never existed) — the push equivalent of the poll endpoint's 404. Sent once per disappearance, not every tick. |

A full entry (on first track, on `full: true` updates, or whenever the server can't express a change as a delta) carries every field the task currently has; a delta entry carries only what changed. `full: true` on the `update` frame itself means *every* tracked task is being sent in full that tick, which happens right after `untrack`/`sync` (not `track` — newly-tracked tasks get their own full entries in an ordinary update), and periodically anyway (`fullSyncSecs`, default 30s) as a resync safety net.

**Notes**

- One WebSocket serves any number of tracked tasks — track everything you care about on a single connection rather than opening one per task
- Ownership is enforced per task exactly as it is for `POST /api/task/poll/{cap}/{id}`: a client key can only track tasks it submitted, unless `X-MGMT-API-KEY` is used
- Urgent tasks are removed from their store as soon as they reach a terminal state (see [Submit Task (Blocking)](#submit-task-blocking)) — a watcher may observe `missing: true` for a completed urgent task rather than a `completed` update, if the completion and the removal land in the same tick
- There is no HTTP fallback: if the connection drops, reconnect and re-`track` your task set — a fresh connection has no diff base, so every re-tracked task comes back as a full entry and no update is lost, only delayed
- `maxTracked` (default 1000, see [Configuration](#configuration)) caps a single connection's tracked set; track a bounded, relevant set of tasks rather than everything a client has ever submitted

---

### Cancel Task

```
POST /api/task/cancel/{cap}/{id}
Content-Type: application/json
```

Request cancellation of a task. Behavior depends on the task's current state:

- **Unassigned (queued) tasks** are immediately removed from the queue and moved to `canceled` state.
- **Assigned/running tasks** are moved to `cancelRequested` state. The agent detects the cancellation via `499` responses on progress/resolve calls and stops work gracefully (see [Agent Cancellation Behavior](#agent-cancellation-behavior) below).

**Path parameters**

| Parameter | Type | Description |
|-----------|------|-------------|
| `cap` | string | The capability (queue) — must be percent-encoded; slashes (`/`) become `%2F`, colons (`:`) become `%3A` |
| `id` | string | The time-sortable task ID |

**Request body**

```json
{
  "apiKey": "your-client-api-key"
}
```

**Response** (200 OK)

Queued task (immediately cancelled):
```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "status": "canceled",
  "message": "Task cancelled (was queued)"
}
```

Assigned/running task (cancel requested):
```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "status": "cancelRequested",
  "message": "Cancellation requested"
}
```

**Error responses**

| Status | Reason |
|--------|--------|
| `401` / `403` | API key not found, revoked, or missing |
| `404` | Task not found or not owned by this API key |
| `409` | Task is already in a terminal state (`completed`, `failed`, `canceled`) or already `cancelRequested` |
| `500` | Server error |

**Notes**

- Task ownership is enforced: only the API key that submitted the task can cancel it
- For queued tasks, cancellation is immediate and final
- For assigned/running tasks, `cancelRequested` is a signal to the agent; the agent gracefully stops work and reports partial output
- Clients can poll the task after requesting cancellation to track the final state

#### Agent Cancellation Behavior

When the agent sends a progress update or resolves a task that is in `cancelRequested` state, the server returns **`499 Client Closed Request`**. The agent interprets this as a cancellation signal and stops work gracefully:

1. **Detection**: Any `report_progress` or `report_starting` call that receives 499 raises `TaskCancelled` inside the executor.
2. **Graceful stop**: The executor catches `TaskCancelled` and performs cleanup:
   - **Shell tasks** (`shell.*`, `custom.shell`): The whole process tree is killed (SIGTERM, then SIGKILL after 5 s for `shell.*`; Windows job object), remaining stdout/stderr is collected, and a final resolve is sent with partial output. No artifacts are uploaded. See [shell-api.md](shell-api.md).
   - **Docker tasks**: The container is killed via `docker kill`, remaining output is collected and reported.
   - **LLM tasks** (`llm.*`, `custom.llm`): The streaming connection is closed and partial response text is reported.
   - **ComfyUI tasks** (`imggen.*`, `img-utils.*`, `txt2music.*`, and ComfyUI-based Worlds): The agent asks ComfyUI to remove the queued prompt or interrupt it by ID. Queued prompts can be removed on older ComfyUI versions. Interrupting a running prompt requires ComfyUI 0.3.57 or newer, or support for the per-job cancellation endpoint.
   - **Non-streaming executors** (`debug.echo`, `shellcmd.bash`, `tts.kokoro`): These run to completion but 499 on the final resolve is handled silently.
3. **Final report**: The agent sends a resolve with the partial output collected so far. The server saves the output but keeps the task in `cancelRequested` state (the status in the resolve is ignored). The server returns 499 again, which the agent accepts silently.

Cancellation is **not instantaneous** — it is graceful. The agent finishes any in-flight I/O, collects partial results, and reports them before moving on to the next task.

---

### Set Task Priority

```
POST /api/task/priority/{cap}/{id}
Content-Type: application/json
```

Update the scheduling [priority](#task-priority) (`0`..`3`) of an **unassigned non-urgent** task in place. Once an agent has claimed a task, its priority can no longer be changed (`409 Conflict`). Urgent tasks use a strict FIFO queue and reject priority changes (`400 Bad Request`).

**Path parameters**

| Parameter | Type | Description |
|-----------|------|-------------|
| `cap` | string | The capability (queue) — must be percent-encoded; slashes (`/`) become `%2F`, colons (`:`) become `%3A` |
| `id` | string | The time-sortable task ID |

**Request body**

```json
{
  "apiKey": "your-client-api-key",
  "priority": 2
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `apiKey` | string | Conditional | Your client API key. May be omitted when `X-API-Key` or `X-MGMT-API-KEY` header is provided. |
| `priority` | integer | Yes | New scheduling priority: `0` (low), `1` (regular), `2` (high), or `3` (critical). Must be an explicit integer `0..=3` (`null`, booleans, strings, and out-of-range integers return `400`). |

**Response** (200 OK)

```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "priority": 2,
  "previousPriority": 1,
  "status": "queued",
  "message": "Task priority updated"
}
```

| Field | Description |
|-------|-------------|
| `id` | Task identifier (`{ cap, id }`) |
| `priority` | Effective priority after the update (`0..=3`) |
| `previousPriority` | Priority the task held before the update (`0..=3`) |
| `status` | Always `"queued"` (priority changes only apply to unassigned tasks) |
| `message` | Human-readable confirmation |

**Error responses**

| Status | Reason |
|--------|--------|
| `400` | `priority` missing, `null`, non-integer, or outside `0..=3`; or the task is an unassigned **urgent** task |
| `403` | API key missing, not found, or revoked (or invalid `X-MGMT-API-KEY`) |
| `404` | Task not found or not owned by this API key |
| `409` | Task has already been assigned to an agent (including running, completed, failed, or canceled tasks) |
| `500` | Server error updating persistent storage |

**Notes**

- **Ownership enforced:** Only the client API key that submitted the task can change its priority (unless `X-MGMT-API-KEY` is supplied, or the management endpoint [`POST /management/tasks/priority/{cap}/{id}`](management-api.md#set-task-priority) is used).
- **FIFO preserved within priority:** Changing `priority` updates the task atomically in persistent storage and in memory while keeping its original `createdAt` timestamp untouched, so the task takes its natural FIFO position relative to peers of the same priority.
- **Immediate dispatch:** After updating priority, the server immediately triggers capability dispatch so any connected eligible agent with free capacity can receive the reprioritized task right away.
- **Idempotent:** Setting `priority` to its current value succeeds (`200 OK`) with `priority == previousPriority`.

---

### Get Online Capabilities (Client-Filtered)

```
POST /api/capabilities/online
Content-Type: application/json
```

Returns the set of base capabilities currently provided by online agents, **filtered to only those the calling API key is authorized to use**. Useful for clients to discover what they can submit without trial-and-error.

**Request body**

```json
{
  "apiKey": "your-client-api-key"
}
```

**Response** (200 OK)

```json
["llm.mistral", "vision"]
```

The response is a JSON array of base capability strings (extended attributes stripped). Only capabilities that satisfy **both** conditions are included:
- At least one online agent advertises the capability
- The API key has that capability in its allowed list

**Error responses**

| Status | Reason |
|--------|--------|
| `401` | API key not found or revoked |
| `500` | Server error |

**Notes**

- Extended attributes are stripped — `"llm.mistral[7b;fp16]"` appears as `"llm.mistral"`
- Online threshold: agent must have contacted the server within the last 120 seconds
- Result is a deduplicated set (unordered)
- Complements the management endpoint `GET /management/capabilities/list/online`, which returns all online capabilities regardless of key permissions

---

### Get Online Capabilities (Extended, Client-Filtered)

```
POST /api/capabilities/list/online_ext
Content-Type: application/json
```

Same authentication and middleware as other Client API routes (`POST /api/*` with a JSON body). Returns **raw capability strings as advertised by online agents**, including extended attributes in brackets (e.g. `llm.qwen3:8b[vision;tools;8b]`).

**Request body**

```json
{
  "apiKey": "your-client-api-key"
}
```

**Response** (200 OK)

```json
[
  "llm.mistral",
  "llm.qwen3:8b[vision;tools;8b]"
]
```

**Filtering (without management override)**

Only capabilities whose **base name** (text before `[`) is allowed for the API key are included — same wildcard rules as [`POST /api/capabilities/online`](#get-online-capabilities-client-filtered). Extended strings from multiple agents are deduplicated as a set.

**Management override**

Pass header `X-MGMT-API-KEY: <management token>` (same as other Client API routes). The JSON body is still required for middleware, but the result is **not** filtered by the key’s capability list (equivalent to `GET /management/capabilities/list/online_ext` for online agents only).

**Error responses**

| Status | Reason |
|--------|--------|
| `401` | API key not found or revoked (or invalid management override header) |
| `500` | Server error |

**Notes**

- Online threshold: agent must have contacted the server within the last 120 seconds
- Result is a deduplicated set (unordered in JSON)
- Complements `GET /management/capabilities/list/online_ext`, which uses Bearer management auth and does not require a client API key in the body

---

### Get Capability Details

```
POST /api/capabilities/details
```

**Request:** `{ "apiKey": "client_secret_key_123" }`

**Response:** `{ "<base capability>": <details document>, ... }`. Each document is JSON that an agent
published with [Push Capability Details](#push-capability-details). The server does not parse it.
The format convention is in [capability-details.md](capability-details.md).

- Only online agents count. When several agents publish the same capability, the one that
  contacted the server most recently wins.
- Only capabilities the agent currently advertises are returned, filtered by the key's
  capabilities. The `X-MGMT-API-KEY` override skips the key filter.

---

## Agent API

Base path: `/private/agent/*`
Authentication: `Authorization: Bearer <JWT>` header

### Communication model: WebSocket push (primary) vs HTTP polling (deprecated)

The server **pushes** tasks to connected agents over a persistent WebSocket. An
agent that holds a live WS connection does **not** need to poll or to claim
tasks — the server selects it, assigns the task atomically, and delivers the
already-assigned task. HTTP polling (`GET /private/agent/task/poll*` +
`POST /private/agent/take/...`) still works for HTTP-polling agents but is
**deprecated**; new agents should use the WebSocket.

> Registration (`/register`), login (`/login`), and the storage/bucket helpers
> remain HTTP. Only the task-distribution loop moves to push.

#### Connect

```
GET /private/agent/ws?token=<JWT>
```

Authentication happens at upgrade time via the `token` query parameter (same JWT
as the HTTP `Authorization` header). On connect the server immediately drains any
already-queued work to the agent (up to its `capacity`).

#### Server → agent messages

All server→agent frames are JSON text with a `type` field:

| `type` | Payload | Meaning |
|--------|---------|---------|
| `connected` | `{ agentId, message }` | Sent once on connect. |
| `heartbeat` | `{ counter, timestamp }` | Liveness only. Sent on a fresh random delay in 60–90 s each beat (tunable via `AGENT_WS_HEARTBEAT_MIN_SECS` / `AGENT_WS_HEARTBEAT_MAX_SECS`). |
| `task` | `{ task: <AssignedTask> }` | **A task has been assigned and pushed to you.** Start executing immediately — it is already in `assigned` state under your `agentId`. Report progress/resolve as usual. |
| `cancel` | `{ taskId: { cap, id } }` | The client cancelled a task you hold. Stop work and report partial output. (HTTP-polling agents instead get **499** on their next progress/resolve call — see [Cancellation](#task-cancellation).) |

The pushed `task` payload is identical to the response of `POST /private/agent/take/{cap}/{id}`.

#### Agent → server messages (request/response RPC)

The agent reports results and performs side calls over the same socket using a
request envelope. Responses are correlated by `req_id`:

```jsonc
// request
{ "req_id": "r1", "action": "resolve_task", "params": { /* TaskResultReport */ } }
// success response
{ "req_id": "r1", "type": "response", "status": 200, "data": { /* ... */ } }
// error response
{ "req_id": "r1", "type": "error", "status": 499, "error": { "type": "...", "message": "..." } }
```

| `action` | `params` | Purpose |
|----------|----------|---------|
| `heartbeat` (alias `ping`) | `{ active?: [{ cap, id }] }` | Agent→server liveness beat. Bumps `last_contact` so the agent stays online even when idle or busy running a job. Sent on a fresh random 60–90 s delay each beat, independent of task execution. The optional `active` **claim** keeps both sides' idea of "busy" in sync — see [Heartbeat claim](#heartbeat-claim-staying-in-sync-about-whats-running). |
| `update_progress` | `TaskUpdate` | Append log / set stage / move to `starting`\|`running`. **Sending this marks the task started** — see disconnect behavior below. |
| `resolve_task` | `TaskResultReport` | Report terminal result (frees the slot; the server then pushes your next task). |
| `upload_file` | `{ bucket_uid, filename }` + a following **binary** frame | Upload an output file. |
| `get` / `post` | `{ path: [...], body? }` | Generic access to the HTTP agent routes (e.g. bucket stat, info update). |
| `poll_task` / `poll_task_urgent` / `take_task` | — | Legacy pull actions. Still available for compatibility; unnecessary under push. |

#### Heartbeat claim: staying in sync about what's running

The server counts a task against your `capacity` until you resolve it. If a
resolve is lost — the socket dropped while you were uploading output, the agent
process restarted, an executor died — the server keeps that slot occupied
forever while you sit idle, and you never receive another task.

To prevent that, send the tasks you are **actually** working on with every
heartbeat:

```jsonc
{
  "req_id": "hb-7",
  "action": "heartbeat",
  "params": { "active": [{ "cap": "imggen.flux", "id": "01JD…" }] }
}
// response
{ "req_id": "hb-7", "type": "response", "status": 200,
  "data": { "status": "ok", "reclaimed": 0 } }
```

The server compares the claim with what it still holds for you and reclaims the
difference: un-started tasks go back to the queue, started ones are failed, and
either way the capacity slot is freed and new work is dispatched immediately.
`data.reclaimed` reports how many tasks that was.

Rules:

- **The claim is authoritative and complete.** Anything you omit is reclaimed.
  Include tasks whose result you have computed but not yet successfully
  resolved, or the server will fail work you are still holding.
- **An empty `active: []` is a real claim** ("I am running nothing") and is how a
  restarted agent releases the slots of tasks it no longer knows about. Omitting
  the `active` field entirely sends no claim and leaves the server's view
  untouched — that is what HTTP-polling agents do.
- **Recently pushed tasks are safe.** A task assigned or updated within the last
  120 s (tunable via `AGENT_CLAIM_GRACE_SECS`) is never reclaimed, so a heartbeat
  that raced with a push cannot drop it.
- Queue results you could not deliver and retry them; until they are
  acknowledged, keep claiming them.

#### Capacity, disconnect, and reconnect

- **Capacity** — the server tracks how many tasks each connection currently holds
  and never pushes beyond the agent's registered `capacity` (a `capacity` of 0 is
  treated as 1). Legacy HTTP polls are not capacity-gated.
- **Reconnect** — a new WS connection for the same agent supersedes the old one.
- **Disconnect** — if your socket drops:
  - tasks you had **not started** (no `update_progress` yet → still `assigned`)
    are returned to the queue and re-dispatched to another agent;
  - tasks you had **started** (`starting`/`running`) stay assigned to you — finish
    them and resolve over a reconnected socket. (Orphan recovery fails them only
    if the agent stays offline and silent for ~30 min; if you reconnect without
    them, the [heartbeat claim](#heartbeat-claim-staying-in-sync-about-whats-running)
    releases them within a beat or two instead.)

---

### Register Agent

```
POST /private/agent/register
Content-Type: application/json
```

Register a new agent with the system. Returns agent ID and login credentials.

**Request body**

```json
{
  "capabilities": ["llm.mistral", "vision[gpu;cuda12.1]"],
  "tier": 5,
  "capacity": 4,
  "apiKey": "agent-registration-key",
  "displayName": "Apple M3 Pro 16GB",
  "systemInfo": {
    "os": "Linux",
    "client": "omq",
    "runtime": "Python 3.11",
    "cpuArch": "aarch64",
    "totalMemoryGb": 32,
    "gpu": {
      "vendor": "NVIDIA",
      "model": "RTX 4090",
      "vramGb": 24
    }
  }
}
```

| Field | Type | Description |
|-------|------|-------------|
| `capabilities` | string[] | List of capabilities with optional extended attributes in brackets (e.g., `"llm.qwen3:8b[vision;tools;8b]"`) |
| `tier` | integer (0-255) | Performance tier. Higher = better. Used for task scheduling priority. |
| `capacity` | integer | Max concurrent tasks this agent can handle |
| `apiKey` | string | Agent registration key (from server config) |
| `displayName` | string (optional) | Human-readable name shown in the management UI (max 50 chars). Auto-computed from system specs if omitted. Returns 400 if longer than 50 characters. |
| `systemInfo` | object | System details (OS, memory, GPU, etc.) |
| `systemInfo.totalMemoryGb` | integer | Total system RAM in whole gigabytes |
| `systemInfo.gpu` | object | Optional GPU info if available |
| `systemInfo.gpu.vramGb` | integer | GPU VRAM in whole gigabytes (0 if unknown) |

**Response** (201 Created)

```json
{
  "agentId": "agent-abc123def456",
  "key": "my-secret-login-token-12345",
  "message": "Registered"
}
```

**Notes**

- Save the `agentId` and `key` — you'll need them to authenticate
- Register only once; to update capabilities/tier, use `/private/agent/update`

---

### Agent Login

```
POST /private/agent/login
Content-Type: application/json
```

Authenticate and receive a JWT token for subsequent requests.

**Request body**

```json
{
  "agentId": "agent-abc123def456",
  "key": "my-secret-login-token-12345"
}
```

**Response** (200 OK)

```json
{
  "token": "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9...",
  "expiresIn": 3600
}
```

| Field | Description |
|-------|-------------|
| `token` | JWT token for `Authorization: Bearer` header |
| `expiresIn` | Token validity in seconds |

**Notes**

- Token is valid for 1 hour (configurable)
- Use token in all subsequent agent API requests: `Authorization: Bearer <token>`
- When token expires, call login again to get a new one

---

### Update Agent Info

```
POST /private/agent/update
Content-Type: application/json
Authorization: Bearer <JWT>
```

Update agent capabilities, tier, or system info.

**Request body**

```json
{
  "capabilities": ["llm.mistral", "llm.qwen", "vision[gpu;cuda12.1]"],
  "tier": 6,
  "capacity": 8,
  "displayName": "RTX 4090 Workstation 32GB",
  "systemInfo": {
    "os": "Linux",
    "client": "omq",
    "runtime": "Python 3.11",
    "cpuArch": "aarch64",
    "totalMemoryGb": 32,
    "gpu": {
      "vendor": "NVIDIA",
      "model": "RTX 4090",
      "vramGb": 24
    }
  }
}
```

**Response** (200 OK)

```json
{
  "agentId": "agent-abc123def456",
  "key": "my-secret-login-token-12345",
  "message": "Updated"
}
```

---

### Push Capability Details

```
POST /private/agent/capabilities/details
Authorization: Bearer <agent JWT>
```

**Request:** a JSON object `{ "<base capability>": <any JSON>, ... }`. It replaces everything
this agent published before. agent_v2 sends it right after each `info/update`. Any other body
gets 400/422. The server stores the values without parsing them. The format convention is in
[capability-details.md](capability-details.md).

**Response:** `{ "status": "ok" }`

---

### Heartbeat Ping

```
GET /private/agent/ping
Authorization: Bearer <JWT>
```

Lightweight liveness check that updates `last_contact` without fetching tasks. Use this when the agent is at full capacity and cannot poll — agents with no contact for > 120s are treated as offline for scheduling.

**Response** (200 OK)

```json
{
  "status": "ok"
}
```

**Notes**

- Updates `last_contact` timestamp
- Agents should ping at least every 60 seconds while busy at full capacity

---

### Poll Urgent Tasks

> **Deprecated.** Prefer the [WebSocket push channel](#communication-model-websocket-push-primary-vs-http-polling-deprecated). Polling still works for HTTP-polling agents.

```
GET /private/agent/task/poll_urgent
Authorization: Bearer <JWT>
```

Fetch an urgent task matching your capabilities. Non-blocking — returns `null` if no tasks available.

**Response** (200 OK)

With available task:
```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "data": {
    "apiKey": "client-key",
    "capability": "llm.mistral",
    "payload": {
      "prompt": "What is 2+2?",
      "model": "mistral-7b"
    },
    "urgent": true,
    "restartable": true,
    "file_bucket": ["bucket-uid-1"],
    "fetchFiles": [],
    "artifacts": []
  },
  "createdAt": "2026-03-18T10:30:45.123Z"
}
```

No tasks available:
```json
null
```

| Field | Description |
|-------|-------------|
| `id` | Task identifier (cap + id) |
| `data` | Full task submission request from client |
| `data.file_bucket` | List of bucket UIDs you can download input files from via `GET /private/agent/bucket/{bucket_uid}/file/{file_uid}` |
| `data.output_bucket` | Optional bucket UID where you should upload output files via `POST /private/agent/bucket/{bucket_uid}/upload` |
| `data.payload` | The client's task payload |
| `createdAt` | When the task was submitted |

**Notes**

- Urgent tasks have 60s TTL; if not picked up, they're auto-expired
- Updates `last_contact` timestamp (agents with no contact for > 120s are treated as offline for scheduling but remain registered)
- Returns `null` if no urgent tasks matching your capabilities exist

---

### Poll Non-Urgent Tasks

> **Deprecated.** Prefer the [WebSocket push channel](#communication-model-websocket-push-primary-vs-http-polling-deprecated). Polling still works for HTTP-polling agents.

```
GET /private/agent/task/poll
Authorization: Bearer <JWT>
```

Fetch a non-urgent (persistent) task matching your capabilities and tier. Always checks urgent queue first. Non-blocking.

**Response** (200 OK)

Same structure as urgent polling, but tasks come from persistent DB.

**Tier-Based Scheduling**

When multiple agents can handle a task:
1. Find the **highest tier** among all online agents with the required capability
2. If your tier < max tier, **skip this task** (reserved for higher-tier agents)
3. If your tier >= max tier, you're eligible; you receive the eligible task with the **highest `priority`**, and among those the **oldest** (FIFO by `createdAt`, task id as tie-break)
4. This ensures premium agents get priority while fallback agents still get work

<a id="task-priority"></a>
**Task priority**

Non-urgent tasks carry an integer `priority`, set by the client on submit and editable while the task is still `queued` via [`POST /api/task/priority/{cap}/{id}`](#set-task-priority) (or [`POST /management/tasks/priority/{cap}/{id}`](management-api.md#set-task-priority)):

| Value | Meaning |
|-------|---------|
| `0` | low |
| `1` | regular — the default when `priority` is omitted or `null` |
| `2` | high |
| `3` | critical |

Priority orders tasks *after* eligibility: the capability, `runner`, and tier
filters above decide which tasks an agent may take, and priority only picks
among those. It is strict — a lower-priority task is handed out only when no
higher-priority task is eligible for that agent, so a steady stream of high
priority work can hold low priority tasks back indefinitely (use `maxWaitSecs`
if a low priority task must not wait forever). Tasks stored before the field
existed are treated as `1`. Changing a queued task's priority keeps its original
`createdAt` timestamp so FIFO order within the target priority is preserved.
The urgent queue ignores `priority`.

**Notes**

- Non-urgent tasks persist for days; no TTL pressure
- Updates `last_contact` timestamp
- Tier-based scheduling ensures optimal resource usage

---

### Claim Task

```
POST /private/agent/take/{cap}/{id}
Authorization: Bearer <JWT>
```

Claim a task you polled and transition it to "assigned" state.

**Path parameters**

| Parameter | Type | Description |
|-----------|------|-------------|
| `cap` | string | The capability — must be percent-encoded; slashes (`/`) become `%2F`, colons (`:`) become `%3A` |
| `id` | string | The task ID |

**Response** (200 OK)

```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "data": {
    "apiKey": "client-key",
    "capability": "llm.mistral",
    "payload": {
      "prompt": "What is 2+2?",
      "model": "mistral-7b"
    },
    "urgent": true,
    "restartable": true,
    "file_bucket": ["bucket-uid-1"],
    "fetchFiles": [],
    "artifacts": []
  }
}
```

**Error responses**

| Status | Reason |
|--------|--------|
| `404` | Task not found (already claimed, expired, or never existed) |
| `409` | Task already claimed by another agent |
| `500` | Server error claiming task |

**Notes**

- Atomic operation: either you claim it or someone else does
- Once claimed, task transitions from "queued" → "assigned"
- For urgent tasks, `take` notifies waiting client via watch channel

---

### Report Task Completion

```
POST /private/agent/task/resolve/{cap}/{id}
Authorization: Bearer <JWT>
Content-Type: application/json
```

Report that you've completed (or failed) the task. Final state transition.

**Path parameters**

| Parameter | Type | Description |
|-----------|------|-------------|
| `cap` | string | The capability — must be percent-encoded; slashes (`/`) become `%2F`, colons (`:`) become `%3A` |
| `id` | string | The task ID |

**Request body**

```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "capability": "llm.mistral",
  "status": {
    "Success": 0.95
  },
  "output": {
    "result": "2 + 2 = 4",
    "tokens_used": 15,
    "inference_time_ms": 245
  }
}
```

Or on failure:

```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "capability": "llm.mistral",
  "status": {
    "Failure": ["Out of memory", 0.0]
  },
  "output": {
    "error": "OOM while loading model",
    "error_code": "OOM"
  }
}
```

| Field | Type | Description |
|-------|------|-------------|
| `id` | TaskId | The task you're resolving |
| `capability` | string | The task's capability |
| `status` | enum | Result status: `Success(confidence)` or `Failure(error_msg, confidence)` or `NotExecuted(reason)` |
| `output` | object | Task result or error details (any valid JSON) |

**Response** (200 OK)

```json
{
  "message": "task report confirmed"
}
```

**Error responses**

| Status | Reason |
|--------|--------|
| `400` | Task ID mismatch or malformed request |
| `404` | Task not found |
| `499` | Client cancelled the task (output is saved but status stays `cancelRequested`) |
| `500` | Server error saving result |

**Notes**

- For urgent tasks, resolving triggers the watch channel to unblock waiting client
- Regular tasks are stored in persistent DB
- Task transitions to "completed" or "failed" state
- If the task is in `cancelRequested` state, the output is still saved but the status is **not** changed; the server returns `499 Client Closed Request` to signal the agent to stop work
- Once resolved, you're done; client polls to get the result

---

### Report Task Progress

```
POST /private/agent/task/progress/{cap}/{id}
Authorization: Bearer <JWT>
Content-Type: application/json
```

Send intermediate progress updates. Optional — use to provide logs and stage information while working.

**Path parameters**

Same as `/task/resolve`

**Request body**

```json
{
  "id": {
    "cap": "llm.mistral",
    "id": "01ARZ3NDE4V2XTGZUVY7"
  },
  "stage": "inference",
  "log_update": "Loading model from /models/mistral-7b...\nModel loaded in 2.5s\nProcessing prompt...\n"
}
```

| Field | Type | Description |
|-------|------|-------------|
| `id` | TaskId | The task you're updating |
| `stage` | string | Optional: human-readable current stage (e.g., "downloading", "processing", "uploading") |
| `log_update` | string | Optional: append to task logs (multi-line text) |

**Response** (200 OK)

```json
{
  "message": "task update confirmed"
}
```

**Error responses**

| Status | Reason |
|--------|--------|
| `400` | Task ID mismatch or invalid status transition |
| `404` | Task not found |
| `499` | Client cancelled the task (logs/stage are still applied but status stays `cancelRequested`) |
| `500` | Server error |

**Notes**

- Non-blocking: updates are appended to task logs
- Multiple progress updates are concatenated in order
- Stage information is shown in client status polls
- Useful for providing visibility into long-running tasks
- Can be called many times; no limit on frequency
- If the task is in `cancelRequested` state, log and stage updates are still applied but any status transition is ignored; the server returns `499 Client Closed Request` to signal the agent to stop work

---

### Upload Output File to Bucket

```
POST /private/agent/bucket/{bucket_uid}/upload
Authorization: Bearer <JWT>
Content-Type: multipart/form-data
```

Upload an output file (e.g., generated image or video) to the task's output bucket. Only meaningful when the task provides an `output_bucket` UID in its `data` field.

**Path parameters**

| Parameter | Type | Description |
|-----------|------|-------------|
| `bucket_uid` | string | The output bucket UID from `task.data.output_bucket` |

**Form fields**

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `file` | file | Yes | The output file to store |

**Response** (201 Created)

```json
{
  "file_uid": "a1b2c3d4-e5f6-47g8-h9i0-j1k2l3m4n5o6",
  "original_name": "ComfyUI_00001_.png",
  "size": 1234567,
  "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
}
```

**Error responses**

| Status | Reason |
|--------|--------|
| `400` | No `file` field in multipart body, or file exceeds bucket remaining space |
| `404` | Bucket not found |
| `500` | Server error storing file |

**Notes**

- Any authenticated agent can write to any bucket; unguessable UUIDs act as capability tokens — agents only learn the output bucket UID from task data
- Once uploaded, include the `file_uid` and `bucket_uid` in the task's resolve output so the client knows how to download results
- The bucket is owned by the client and subject to the same size limits and TTL as input buckets (default 1 GiB per bucket, 24h TTL)

---

### Download Files from Bucket

```
GET /private/agent/bucket/{bucket_uid}/file/{file_uid}
Authorization: Bearer <JWT>
```

Download a file from a task's input bucket. Only works for buckets listed in the task's `file_bucket` field.

**Path parameters**

| Parameter | Type | Description |
|-----------|------|-------------|
| `bucket_uid` | string | The bucket UID from task submission |
| `file_uid` | string | The file UID from bucket listing |

**Response** (200 OK)

Binary file data with headers:
```
Content-Type: application/octet-stream
Content-Disposition: attachment; filename="model.onnx"
Content-Length: 1234567
```

**Error responses**

| Status | Reason |
|--------|--------|
| `404` | Bucket or file not found |
| `500` | Server error retrieving file |

**Notes**

- Any authenticated agent can access any bucket (unguessable UUIDs act as tokens)
- Files can only be downloaded once (by the agent executing the task)
- Agents learn bucket UIDs from task assignment — clients never expose them
- Download through this endpoint, not direct HTTP

---

## Timeout Behavior

OffloadMQ provides three independent per-task timeout knobs. Two are enforced by the server; one is enforced by the agent.

| Field | Enforced by | Covers |
|-------|------------|--------|
| `timeoutSecs` | **Server** | Total wall-clock time from creation (wait + execution) |
| `maxWaitSecs` | **Server** | Wait-for-agent phase only |
| `runtimeSecs` | **Agent** | Execution phase only (after pickup) |

### `timeoutSecs` — global wall-clock deadline (server-enforced)

Measured from **task creation**, covering both the wait-for-agent phase and execution.

| Phase | What happens when deadline passes |
|-------|-----------------------------------|
| Unassigned (waiting for agent) | Task immediately moved to `failed` |
| Assigned / running | Task set to `cancelRequested`; agent receives HTTP **499** on its next progress or resolve call and should stop gracefully |

**Example:** A task with `timeoutSecs: 10800` (3 hours) is picked up after 5 minutes. The agent has at most 2 h 55 min left before the server cancels it, because the 5 min wait counts against the 3 h total.

If `timeoutSecs` is not set the server enforces **no deadline**; agents fall back to `runtimeSecs` or their own internal defaults.

### `maxWaitSecs` — pickup deadline (server-enforced)

Limits only the **wait-for-agent** phase. If no agent claims the task within this window the task fails immediately, without ever being executed.

- For **urgent** tasks the default is 60 s (existing behavior).
- For **persistent** tasks the default is no limit.
- If both `maxWaitSecs` and `timeoutSecs` are set, the effective wait limit is `min(maxWaitSecs, timeoutSecs)`.

### `runtimeSecs` — execution time limit (agent-enforced)

Limits only the **execution** phase (time after the agent picks up the task). The server passes this value through to the agent without inspecting or enforcing it. Agents apply it as their local kill timer:

- `llm.*`, `tts.*` — HTTP request timeout to Ollama / Kokoro
- `shell.*`, `docker.*` — wall-clock process kill timeout
- `onnx.*`, `imggen.*` — execution deadline

**Precedence for agent execution timeout:** `runtimeSecs` → `timeoutSecs` → agent default (~600 s).

Use `runtimeSecs` when you want to bound only execution time without coupling it to the global `timeoutSecs` deadline. For example, a task with `timeoutSecs: 10800` (3 h global) and `runtimeSecs: 300` (5 min execution) will fail fast at the agent if the model doesn't respond in 5 minutes, but the server's 3 h watchdog is still in effect.

### Cancel signal mechanics

When the server decides to stop a running task (either via explicit cancel or timeout expiry) it sets the task status to `cancelRequested`. The executing agent detects this when it makes its next `POST /private/agent/task/progress/{cap}/{id}` or `POST /private/agent/task/resolve/{cap}/{id}` call — the server returns **499 Client Closed Request**. The agent then performs its capability-specific cleanup (SIGKILL for shell, close stream for LLM, etc.) and reports partial output. See [Agent Cancellation Behavior](#agent-cancellation-behavior) for the full protocol.

---

## Task Lifecycle

```
Client Submission
     ↓
[Urgent] ──────────────────────→  In-Memory Queue (maxWaitSecs TTL, default 60s)
                                        ↓
[Regular] ──────────────────────→  Persistent DB
     ↓                                  ↓
     ↓                           [Client Cancels]  (POST /cancel/{cap}/{id})
     ↓                                  → queued tasks: immediately canceled
     ↓                           [Client Changes Priority]  (POST /priority/{cap}/{id})
     ↓                                  → queued non-urgent tasks: reordered in place
     ↓
[Agent Polls]  (urgent first, then regular)
     ↓
[Agent Claims]  (POST /take/{cap}/{id})
     Task: queued → assigned
     ↓
[Agent Executes & Updates]  (POST /progress/{cap}/{id})
     Task: starting → running ←── [Client Cancels] → cancelRequested
     ↓
[Agent Resolves]  (POST /resolve/{cap}/{id})
     Task: running → completed/failed
     ↓
[Client Polls]  (POST /poll/{cap}/{id})
     Gets result from completed task
     ↓
[Archived]  (after 7 days, configurable)
```

### State Diagram

| From | Event | To | Notes |
|------|-------|----|----|
| `pending` | Task queued by server | `queued` | Immediate for regular, after poll for urgent |
| `queued` | Client updates priority (POST /priority) | `queued` | Non-urgent only; reorders queue while keeping original `createdAt` |
| `queued` | Agent claims (POST /take) | `assigned` | Exact transfer point |
| `assigned` | Agent updates (POST /progress) | `starting` | Optional; agent may skip to `running` |
| `starting` \| `queued` | Agent sends progress | `running` | When log/stage is first sent |
| `running` | Agent sends more progress | `running` | Logs/stage accumulate |
| `running` | Agent reports success (POST /resolve) | `completed` | Result available in `output` |
| `running` | Agent reports failure (POST /resolve) | `failed` | Error details in `output` |
| `queued` | Client cancels (POST /cancel) | `canceled` | Removed from queue immediately |
| `queued` | `maxWaitSecs` or `timeoutSecs` expires | `failed` | Server-enforced deadline; no execution occurred |
| `assigned` \| `starting` \| `running` | Client cancels (POST /cancel) | `cancelRequested` | Agent should stop work |
| `assigned` \| `starting` \| `running` | `timeoutSecs` from creation expires | `cancelRequested` | Server sends HTTP 499 to agent on next progress/resolve |
| `completed` \| `failed` | 7 days pass | (archived) | No longer pollable (404) |

---

## Status Codes

### Successful Responses

| Code | Meaning | Endpoint |
|------|---------|----------|
| `200 OK` | Request succeeded | Poll, priority, cancel, login, progress, resolve, update |
| `201 Created` | Resource created | Submit task (regular), register agent |
| `202 Accepted` | Request accepted, processing | Submit blocking, submit urgent |

### Client Errors

| Code | Meaning | Common Reasons |
|------|---------|----------------|
| `400 Bad Request` | Malformed request | Invalid JSON, missing required field, invalid capability format, invalid priority, priority change on urgent task |
| `401 Unauthorized` | Auth failed | Missing/invalid agent JWT, API key lacks capability |
| `403 Forbidden` | Access denied | Missing/invalid client API key or management token, bucket not owned by API key |
| `404 Not Found` | Resource missing | Task not found, bucket not found, agent not found |
| `408 Timeout` | Timeout waiting | `/submit_blocking` waited 60s with no result |
| `409 Conflict` | Conflict | Task already claimed by another agent, or priority change attempted on assigned/terminal task |
| `413 Payload Too Large` | File too large | Upload exceeds bucket size limit |
| `499 Client Closed Request` | Client cancelled | Task is in `cancelRequested` state; agent should stop work. Logs/output are still saved but status is not changed. |

### Server Errors

| Code | Meaning |
|------|---------|
| `500 Internal Server Error` | Database error, file store error, other server-side failures |

---

## Examples

### Task with `dataPreparation` — resize and transcode input files

Submit a task that instructs the agent to scale all JPEGs to 1920×1080 and convert PNG files to WebP before running the executor:

```json
{
  "apiKey": "your-client-api-key",
  "capability": "onnx.nudenet",
  "payload": { "threshold": 0.25 },
  "file_bucket": ["bucket-uid-abc123"],
  "dataPreparation": {
    "*.jpg": "scale/1920x1080",
    "*.jpeg": "scale/1920x1080",
    "*.png": "transcode/webp[quality=85]"
  }
}
```

The agent downloads bucket files first, then applies each rule (first matching mask wins per file) before handing `data_path` to the executor. Non-image files and files with no matching mask are left untouched.

---

### Python Client - Submit and Poll

```python
import requests
import time
import json

BASE_URL = "http://localhost:3069"
API_KEY = "my-client-key"

# 1. Submit a regular task
task_payload = {
    "apiKey": API_KEY,
    "capability": "llm.mistral",
    "payload": {
        "prompt": "What is the capital of France?",
        "model": "mistral-7b",
        "max_tokens": 100
    },
    "urgent": False,
    "restartable": True
}

response = requests.post(f"{BASE_URL}/api/task/submit", json=task_payload)
task_data = response.json()
task_id = task_data["id"]
print(f"Submitted task: {task_id}")

# 2. Poll task status until complete
while True:
    poll_payload = {"apiKey": API_KEY}
    from urllib.parse import quote
    response = requests.post(
        f"{BASE_URL}/api/task/poll/{quote(task_id['cap'], safe='')}/{task_id['id']}",
        json=poll_payload
    )
    status_data = response.json()
    print(f"Status: {status_data['status']}, Stage: {status_data.get('stage')}")

    if status_data["status"] in ["completed", "failed"]:
        print(f"Result: {status_data.get('output')}")
        print(f"Logs:\n{status_data.get('log')}")
        break

    time.sleep(1)
```

### Python Client - Blocking Submit

```python
import requests

BASE_URL = "http://localhost:3069"
API_KEY = "my-client-key"

# Submit and wait synchronously (60s timeout built-in)
task_payload = {
    "apiKey": API_KEY,
    "capability": "llm.mistral",
    "payload": {
        "prompt": "2+2=?",
        "model": "mistral-7b"
    },
    "urgent": True  # Must be True for blocking
}

try:
    response = requests.post(
        f"{BASE_URL}/api/task/submit_blocking",
        json=task_payload,
        timeout=65  # Slightly longer than server's 60s
    )
    result = response.json()
    print(f"Result: {result['output']}")
except requests.Timeout:
    print("Task timed out after 60s (still running on server)")
```

### Python Agent - Register, Poll, Execute

```python
import requests
import json
import time

BASE_URL = "http://localhost:3069"

# 1. Register agent
register_payload = {
    "apiKey": "agent-registration-key",
    "capabilities": ["llm.mistral", "vision"],
    "tier": 5,
    "capacity": 4,
    "systemInfo": {
        "os": "Linux",
        "client": "omq",
        "runtime": "Python 3.11",
        "cpuArch": "x86_64",
        "totalMemoryGb": 16,
        "gpu": {
            "vendor": "NVIDIA",
            "model": "RTX 3080",
            "vramGb": 10
        }
    }
}

response = requests.post(f"{BASE_URL}/private/agent/register", json=register_payload)
agent_data = response.json()
agent_id = agent_data["agentId"]
agent_key = agent_data["key"]
print(f"Registered agent: {agent_id}")

# 2. Login to get JWT
login_payload = {
    "agentId": agent_id,
    "key": agent_key
}

response = requests.post(f"{BASE_URL}/private/agent/login", json=login_payload)
auth_data = response.json()
jwt_token = auth_data["token"]
headers = {"Authorization": f"Bearer {jwt_token}"}
print(f"Logged in, token expires in {auth_data['expiresIn']}s")

# 3. Poll for tasks
while True:
    response = requests.get(f"{BASE_URL}/private/agent/task/poll", headers=headers)
    task = response.json()

    if task is None:
        print("No tasks available, waiting...")
        time.sleep(2)
        continue

    task_id = task["id"]
    task_data = task["data"]
    print(f"Got task: {task_id}")
    print(f"Payload: {task_data['payload']}")

    # 4. Claim the task
    from urllib.parse import quote
    cap = task_id["cap"]
    cap_enc = quote(cap, safe="")  # encode slashes, colons, etc.
    task_id_str = task_id["id"]
    response = requests.post(
        f"{BASE_URL}/private/agent/take/{cap_enc}/{task_id_str}",
        headers=headers
    )
    print("Task claimed")

    # 5. Send progress updates
    progress_payload = {
        "id": task_id,
        "stage": "inference",
        "log_update": "Loading model...\n"
    }
    requests.post(
        f"{BASE_URL}/private/agent/task/progress/{cap_enc}/{task_id_str}",
        json=progress_payload,
        headers=headers
    )

    # Execute task (simulate)
    time.sleep(1)

    # 6. Report completion
    resolve_payload = {
        "id": task_id,
        "capability": cap,
        "status": {"Success": 0.95},
        "output": {
            "result": "The capital of France is Paris.",
            "confidence": 0.99
        }
    }
    response = requests.post(
        f"{BASE_URL}/private/agent/task/resolve/{cap_enc}/{task_id_str}",
        json=resolve_payload,
        headers=headers
    )
    print("Task completed and reported")

    # Get next task
    break  # or continue loop
```

### cURL - Submit Task

```bash
curl -X POST http://localhost:3069/api/task/submit \
  -H "Content-Type: application/json" \
  -d '{
    "apiKey": "my-client-key",
    "capability": "llm.mistral",
    "payload": {"prompt": "2+2=?"},
    "urgent": false
  }'
```

### cURL - Poll Task Status

```bash
# Extract task ID from previous response
TASK_CAP="llm.mistral"
TASK_ID="01ARZ3NDE4V2XTGZUVY7"

curl -X POST "http://localhost:3069/api/task/poll/$TASK_CAP/$TASK_ID" \
  -H "Content-Type: application/json" \
  -d '{"apiKey": "my-client-key"}'
```

### cURL - Change Queued Task Priority

```bash
TASK_CAP="llm.mistral"
TASK_ID="01ARZ3NDE4V2XTGZUVY7"

curl -X POST "http://localhost:3069/api/task/priority/$TASK_CAP/$TASK_ID" \
  -H "Content-Type: application/json" \
  -d '{"apiKey": "my-client-key", "priority": 3}'
```

---

## Advanced

### File References (fetchFiles, artifacts)

Tasks can specify HTTP fetch rules and artifact definitions:

```json
{
  "fetchFiles": [
    {
      "path": "/inputs/model.onnx",
      "get": "https://example.com/models/mistral-7b.onnx"
    },
    {
      "path": "/inputs/data.json",
      "s3_file": "s3://my-bucket/data.json"
    }
  ],
  "artifacts": [
    {
      "path": "/outputs/result.json",
      "post": "https://example.com/results"
    }
  ]
}
```

These are agent-specific; servers don't validate or enforce them — agents interpret fetch rules and handle artifact uploads.

### Extended Capabilities

Agents register with extended attributes:

```json
{
  "capabilities": [
    "llm.mistral",
    "llm.qwen3:8b[vision;tools;8b]",
    "vision[gpu;cuda12.1;fp16]"
  ]
}
```

Clients submit with base capability only:

```json
{
  "capability": "llm.qwen3:8b"
}
```

Server strips brackets when matching: `"llm.qwen3:8b[vision;tools;8b]"` matches tasks requiring `"llm.qwen3:8b"`.

---

## Configuration

Server-side task behavior is configured via environment variables:

| Variable | Default | Purpose |
|----------|---------|---------|
| `URGENT_TASK_TTL_SECONDS` | 60 | Urgent task lifetime (in-memory) |
| `URGENT_EXPIRATION_CHECK_INTERVAL_SECS` | 10 | How often to clean expired urgent tasks |
| `SERVER_ADDRESS` | `0.0.0.0:3069` | HTTP server bind address |
| `TASK_WATCH_TICK_MS` | 1000 | Diff-tick interval for `/api/task/watch` connections |
| `TASK_WATCH_FULL_SYNC_SECS` | 30 | How often a watch connection re-sends a full snapshot even without an explicit `sync`/`track`/`untrack` |
| `TASK_WATCH_MAX_TRACKED` | 1000 | Max tasks a single `/api/task/watch` connection may track |

---

## Notes & Best Practices

1. **Always use HTTPS in production** — don't send API keys over plain HTTP
2. **Store JWT tokens securely** — treat them like passwords
3. **Handle timeouts gracefully** — `/submit_blocking` has a 60s limit; plan accordingly
4. **Validate bucket ownership** — servers enforce it, but clients should double-check
5. **Resend progress updates** — if an update fails, the task is still running; retry
6. **Prefer watch over polling for more than a task or two** — `GET /api/task/watch` amortizes many tasks over one connection; reserve `POST /api/task/poll/{cap}/{id}` for one-off checks
7. **Poll with backoff** — if you do poll directly, don't poll too aggressively; exponential backoff is better
8. **Clean up old tasks** — archived tasks are deleted after 7 days; plan data retention
9. **Use tier strategically** — higher tiers get better hardware; price accordingly


### Python LLM runtime

Agent v2 supports explicitly enabled `llm-runtime.<ollama-model>` tasks with
Python applications, cached dependencies, prompts/tools, attachments, and mixed
text/JSON/file outputs. See [LLM runtime contract and runner setup](llm-runtime-api.md).
