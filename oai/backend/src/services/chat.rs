//! Chat orchestration behind the WebSocket. The `ws::chat` module owns the
//! socket transport (framing, ping/idle, dispatch); this module owns the
//! domain flow: capability listing, message persistence, task submission and
//! the background poll loop that streams results back over the channel.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;

use crate::db;
use crate::db::chats as db_chats;
use crate::db::chats::ChatKind;
use crate::db::llm_capabilities;
use crate::error::{AppError, ResultExt};
use crate::offload::{ChatMessage, LlmCapabilityInfo, OffloadClient, TaskId, task_status};
use crate::services::chat_attachments;
use crate::services::offload_factory;
use crate::state::AppState;
use crate::ws::events::ServerEvent;

/// Agent flushes streaming log to OffloadMQ about every 2s; poll slightly faster.
const POLL_INTERVAL: Duration = Duration::from_secs(1);

const DEFAULT_MAX_WAIT_SECS: u32 = 24 * 3600;
const DEFAULT_RUNTIME_SECS: u32 = 15 * 60;

/// Queue/runtime limits for one chat task after per-chat defaults were applied.
#[derive(Debug, PartialEq, Eq)]
struct ResolvedTimeouts {
    /// Explicit overall timeout from the client; forwarded to OffloadMQ as-is.
    timeout_secs: Option<u32>,
    max_wait_secs: Option<u32>,
    runtime_secs: u32,
    /// Local deadline for interactive chat. Studio relies on OffloadMQ limits.
    deadline_secs: Option<u64>,
}

/// Interactive chat supplies a queue limit and a local deadline. Studio uses
/// OffloadMQ's task status and has no queue limit unless explicitly requested.
fn resolve_timeouts(
    kind: ChatKind,
    timeout_secs: Option<u32>,
    max_wait_secs: Option<u32>,
    runtime_secs: Option<u32>,
) -> ResolvedTimeouts {
    let runtime_secs = runtime_secs.unwrap_or(DEFAULT_RUNTIME_SECS);
    if kind == ChatKind::PromptStudio {
        return ResolvedTimeouts {
            timeout_secs,
            max_wait_secs,
            runtime_secs,
            deadline_secs: None,
        };
    }
    let max_wait_secs = max_wait_secs.unwrap_or(DEFAULT_MAX_WAIT_SECS);
    let deadline_secs = timeout_secs
        .map(u64::from)
        .unwrap_or(u64::from(max_wait_secs) + u64::from(runtime_secs));

    ResolvedTimeouts {
        timeout_secs,
        max_wait_secs: Some(max_wait_secs),
        runtime_secs,
        deadline_secs: Some(deadline_secs),
    }
}

/// Everything the poll loop needs to persist the assistant reply and address
/// events back to the originating request.
struct PollContext {
    req_id: String,
    cap: String,
    id: String,
    chat_id: i64,
    assistant_msg_id: i64,
}

pub async fn list_capabilities(
    req_id: String,
    tx: &UnboundedSender<ServerEvent>,
    state: &Arc<AppState>,
) {
    match load_capabilities(state).await {
        Ok(capabilities) => {
            let _ = tx.send(ServerEvent::Capabilities {
                req_id,
                capabilities,
            });
        }
        Err(e) => send_error(tx, &req_id, &e.to_string()),
    }
}

pub(crate) async fn load_capabilities(
    state: &AppState,
) -> Result<Vec<LlmCapabilityInfo>, AppError> {
    let client = offload_factory::chat_client(state).await?;
    let online = client.list_llm_capabilities().await?;
    llm_capabilities::sync_online(&state.db, &online).await?;
    let online_bases: HashSet<String> = online.iter().map(|c| c.base.clone()).collect();
    llm_capabilities::list_for_display(&state.db, &online_bases).await
}

/// One `chat` command from the client, as received over the WebSocket.
pub struct ChatRequest {
    pub req_id: String,
    pub capability: String,
    /// Chat id as sent on the wire (a decimal string); validated in [`run_chat`].
    pub chat_id: String,
    pub content: String,
    pub attachment_ids: Vec<String>,
    pub timeout_secs: Option<u32>,
    pub max_wait_secs: Option<u32>,
    pub runtime_secs: Option<u32>,
}

pub async fn chat(
    req: ChatRequest,
    tx: &UnboundedSender<ServerEvent>,
    state: &Arc<AppState>,
    user_id: i64,
) {
    let req_id = req.req_id.clone();
    if let Err(message) = run_chat(req, tx, state, user_id).await {
        send_error(tx, &req_id, &message);
    }
}

/// User-facing text for a failed turn on the WebSocket (kept as plain as the
/// pre-REST messages were).
fn turn_error_message(e: AppError) -> String {
    match e {
        AppError::BadRequest(m) => m,
        AppError::NotFound => "chat not found".to_string(),
        other => other.to_string(),
    }
}

/// WebSocket turn: submit, announce `task:queued`, and stream via the poll loop.
async fn run_chat(
    req: ChatRequest,
    tx: &UnboundedSender<ServerEvent>,
    state: &Arc<AppState>,
    user_id: i64,
) -> Result<(), String> {
    let chat_id: i64 = req
        .chat_id
        .parse()
        .map_err(|_| "invalid chat_id".to_string())?;
    let turn = submit_turn(
        state,
        user_id,
        TurnRequest {
            capability: Some(req.capability),
            chat_id,
            content: req.content,
            attachment_ids: req
                .attachment_ids
                .iter()
                .filter_map(|s| s.parse::<i64>().ok())
                .collect(),
            timeout_secs: req.timeout_secs,
            max_wait_secs: req.max_wait_secs,
            runtime_secs: req.runtime_secs,
        },
    )
    .await
    .map_err(turn_error_message)?;

    let _ = tx.send(ServerEvent::TaskQueued {
        req_id: req.req_id.clone(),
        cap: turn.task_id.cap.clone(),
        id: turn.task_id.id.clone(),
    });
    spawn_poll_loop(state, turn, req.req_id, tx.clone());
    Ok(())
}

/// One chat turn to submit, independent of transport (WebSocket or REST).
pub struct TurnRequest {
    /// `None` = the chat's last model, else (persona chats) the persona's LLM.
    pub capability: Option<String>,
    pub chat_id: i64,
    pub content: String,
    pub attachment_ids: Vec<i64>,
    pub timeout_secs: Option<u32>,
    pub max_wait_secs: Option<u32>,
    pub runtime_secs: Option<u32>,
}

/// A submitted turn: the pending assistant row and the task it waits on.
pub struct SubmittedTurn {
    pub chat_id: i64,
    pub user_message_id: i64,
    pub assistant_message_id: i64,
    pub capability: String,
    pub task_id: TaskId,
    client: OffloadClient,
    deadline_secs: Option<u64>,
}

/// Starts the live poll loop for a submitted turn. It finalizes the assistant row
/// itself; `tx` events are best-effort (a dropped receiver is fine — REST callers
/// pass one and read the row instead).
pub fn spawn_poll_loop(
    state: &Arc<AppState>,
    turn: SubmittedTurn,
    req_id: String,
    tx: UnboundedSender<ServerEvent>,
) {
    // A Studio turn with no observer is reconciled by the chat worker.
    if turn.deadline_secs.is_none() && tx.is_closed() {
        return;
    }
    let ctx = PollContext {
        req_id,
        cap: turn.task_id.cap.clone(),
        id: turn.task_id.id.clone(),
        chat_id: turn.chat_id,
        assistant_msg_id: turn.assistant_message_id,
    };
    tokio::spawn(poll_loop(
        ctx,
        turn.task_id,
        turn.client,
        tx,
        state.clone(),
        turn.deadline_secs,
    ));
}

/// The system prompt a chat sends: a persona chat renders its persona's current
/// prompt (so persona edits apply to existing chats), other chats use their own.
pub async fn effective_system_prompt(
    state: &AppState,
    chat: &db_chats::Chat,
) -> Result<String, AppError> {
    match chat.persona_id {
        Some(pid) => {
            let persona = crate::db::personas::get(&state.db, pid, chat.user_id).await?;
            Ok(crate::services::personas::rendered_system_prompt(&persona))
        }
        None => Ok(chat.system_prompt.clone()),
    }
}

/// Persists the user message, submits the chat task, and records the pending
/// assistant reply (finalized by the poll loop or the background worker).
pub async fn submit_turn(
    state: &AppState,
    user_id: i64,
    req: TurnRequest,
) -> Result<SubmittedTurn, AppError> {
    let TurnRequest {
        capability,
        chat_id,
        content,
        attachment_ids: parsed_attachment_ids,
        timeout_secs,
        max_wait_secs,
        runtime_secs,
    } = req;
    if parsed_attachment_ids.len() > chat_attachments::MAX_ATTACHMENTS_PER_MESSAGE {
        return Err(AppError::BadRequest(format!(
            "too many attachments (max {})",
            chat_attachments::MAX_ATTACHMENTS_PER_MESSAGE
        )));
    }

    let chat = db_chats::get_chat(&state.db, chat_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let kind = db_chats::ChatKind::from_stored(&chat.kind);

    // OffloadMQ matches agents by BASE capability and requires tasks to be
    // submitted without extended attributes. The model picker may hand us the
    // raw cap (e.g. `llm.gemma4[vision;tools]`); strip it to base here so the
    // task is actually schedulable and stored consistently everywhere below.
    let requested = capability
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .or_else(|| chat.last_model.clone());
    let capability = match requested {
        Some(c) => c,
        None => match chat.persona_id {
            Some(pid) => {
                let persona = crate::db::personas::get(&state.db, pid, user_id).await?;
                crate::services::personas::resolve_llm(state, &persona)
                    .await?
                    .map(|c| c.capability)
                    .ok_or_else(|| AppError::BadRequest("no LLM is online".into()))?
            }
            None => return Err(AppError::BadRequest("capability is required".into())),
        },
    };
    let capability = crate::offload::base_capability(&capability).to_string();
    if !capability.starts_with("llm.") {
        return Err(AppError::BadRequest(
            "capability must be an llm.* model".into(),
        ));
    }

    let system_prompt = effective_system_prompt(state, &chat).await?;
    // Record the system prompt actually used for this turn as a recent (best-effort),
    // so it's reusable across chats without the frontend issuing a second request.
    // Persona prompts belong to the persona, not the shared library.
    if kind != db_chats::ChatKind::Persona && !system_prompt.trim().is_empty() {
        crate::services::prompt_usage::note_use(
            state,
            user_id,
            kind.system_prompt_bucket(),
            &system_prompt,
        )
        .await;
    }

    // A turn with only attachments still needs non-empty user content so it
    // survives `build_offload_chat_messages` (and the agent has a turn to attach
    // the extracted text / images onto).
    let trimmed = content.trim();
    let stored_content = if trimmed.is_empty() && !parsed_attachment_ids.is_empty() {
        "Please review the attached file(s).".to_string()
    } else if trimmed.is_empty() {
        return Err(AppError::BadRequest("message cannot be empty".into()));
    } else {
        content.clone()
    };

    let user_msg_id = state.next_id();
    db_chats::add_message(
        &state.db,
        user_msg_id,
        chat_id,
        "user",
        &stored_content,
        "complete",
        Some(&capability),
    )
    .await?;

    // Link pre-uploaded attachments to this message and stage them into a
    // one-shot bucket for the agent (document text extraction + image attach).
    let attachments = db::chat_attachments::link_to_message(
        &state.db,
        &parsed_attachment_ids,
        user_id,
        user_msg_id,
        chat_id,
    )
    .await?;
    let file_bucket = chat_attachments::stage_into_bucket(state, &attachments).await?;

    db_chats::set_last_model(&state.db, chat_id, user_id, &capability).await?;

    if chat.title.is_empty() {
        let title = stored_content.chars().take(50).collect::<String>();
        db_chats::set_title(&state.db, chat_id, &title)
            .await
            .log_warn("set chat title");
    } else {
        db_chats::touch_chat(&state.db, chat_id)
            .await
            .log_warn("touch chat");
    }

    // Full persisted thread (including the message we just saved), chronological.
    let stored = db_chats::get_messages(&state.db, chat_id).await?;
    let messages = build_offload_chat_messages(&system_prompt, &stored);
    if messages.is_empty() {
        return Err(AppError::BadRequest("no messages to send".into()));
    }
    tracing::debug!(
        chat_id,
        offload_message_count = messages.len(),
        attachment_count = attachments.len(),
        "submitting chat task with full history"
    );

    let limits = resolve_timeouts(kind, timeout_secs, max_wait_secs, runtime_secs);
    let client = offload_factory::chat_client(state).await?;
    let task_id = client
        .submit_chat(
            &capability,
            messages,
            limits.timeout_secs,
            limits.max_wait_secs,
            Some(limits.runtime_secs),
            file_bucket.as_deref(),
        )
        .await?;

    // Persist the assistant reply as `pending` up front, carrying the offload
    // task id. This is the authoritative record: the live poll loop finalizes it
    // for connected clients, and the background chat worker reconciles it if the
    // WS drops or the pod restarts.
    let assistant_msg_id = state.next_id();
    db_chats::add_pending_assistant_message(
        &state.db,
        assistant_msg_id,
        chat_id,
        &capability,
        &task_id.cap,
        &task_id.id,
    )
    .await?;
    state.watch.track(&task_id.cap, &task_id.id).await;

    Ok(SubmittedTurn {
        chat_id,
        user_message_id: user_msg_id,
        assistant_message_id: assistant_msg_id,
        capability,
        task_id,
        client,
        deadline_secs: limits.deadline_secs,
    })
}

async fn poll_loop(
    ctx: PollContext,
    task_id: TaskId,
    client: OffloadClient,
    tx: UnboundedSender<ServerEvent>,
    state: Arc<AppState>,
    deadline_secs: Option<u64>,
) {
    let started_at = tokio::time::Instant::now();
    let mut first = true;
    let mut events = state.watch.subscribe();
    loop {
        if !first {
            // Whichever fires first: the fixed cadence, or the watch cache
            // reporting this task changed — either way the loop just retries
            // the poll immediately after, so this only ever makes it react
            // faster, never changes what happens.
            tokio::select! {
                _ = tokio::time::sleep(POLL_INTERVAL) => {}
                _ = events.recv() => {}
                _ = tx.closed(), if deadline_secs.is_none() => return,
            }
        }
        first = false;

        if let Some(limit) = deadline_secs
            && started_at.elapsed().as_secs() >= limit
        {
            client
                .cancel_task(&task_id)
                .await
                .log_warn("cancel chat task");
            finish_failure(
                &state,
                &tx,
                &ctx,
                "Task timed out waiting for result".to_string(),
                None,
            )
            .await;
            return;
        }

        let resp = match client.poll_task(&task_id).await {
            Ok(r) => r,
            Err(e) if deadline_secs.is_none() => {
                if let Some(reason) = task_status::offload_task_missing_message(&e) {
                    finish_failure(&state, &tx, &ctx, reason, None).await;
                    return;
                }
                // The persisted reply remains pending while MQ is unreachable.
                tracing::debug!(chat_id = ctx.chat_id, "studio task poll: {e}");
                continue;
            }
            Err(e) => {
                let _ = tx.send(ServerEvent::Error {
                    req_id: Some(ctx.req_id.clone()),
                    message: e.to_string(),
                });
                return;
            }
        };

        match resp.status.as_str() {
            "completed" => {
                finish_success(
                    &state,
                    &tx,
                    &ctx,
                    task_status::extract_llm_text(&resp.output),
                    resp.log,
                )
                .await;
                return;
            }
            "failed" => {
                let reason = task_status::describe_failure(
                    &resp.output,
                    resp.log.as_deref(),
                    resp.stage.as_deref(),
                );
                tracing::warn!(cap = %ctx.cap, task_id = %ctx.id, chat_id = ctx.chat_id, "chat task failed: {reason}");
                finish_failure(&state, &tx, &ctx, reason, resp.log).await;
                return;
            }
            "canceled" => {
                finish_failure(&state, &tx, &ctx, "Task was canceled".to_string(), resp.log).await;
                return;
            }
            "cancelRequested" => {
                client
                    .cancel_task(&task_id)
                    .await
                    .log_warn("cancel chat task");
                let stream_log = progress_stream_text(&resp);
                let _ = tx.send(ServerEvent::TaskProgress {
                    req_id: ctx.req_id.clone(),
                    cap: ctx.cap.clone(),
                    id: ctx.id.clone(),
                    status: "cancelRequested".to_string(),
                    stage: resp.stage.clone(),
                    log: stream_log,
                });
            }
            status => {
                let stream_log = progress_stream_text(&resp);
                let _ = tx.send(ServerEvent::TaskProgress {
                    req_id: ctx.req_id.clone(),
                    cap: ctx.cap.clone(),
                    id: ctx.id.clone(),
                    status: status.to_string(),
                    stage: resp.stage,
                    log: stream_log,
                });
            }
        }
    }
}

/// Finalizes the pending assistant reply (idempotent) and notifies the client.
///
/// A failed DB write is logged, not fatal: the row stays `pending`, so `chat_worker`
/// re-polls the (already finished) task and persists it on its next tick.
async fn finish_success(
    state: &AppState,
    tx: &UnboundedSender<ServerEvent>,
    ctx: &PollContext,
    text: String,
    log: Option<String>,
) {
    db_chats::finalize_message(&state.db, ctx.assistant_msg_id, &text, "complete")
        .await
        .log_warn("finalize chat reply (chat_worker will retry)");
    db_chats::touch_chat(&state.db, ctx.chat_id)
        .await
        .log_warn("touch chat");
    state.watch.untrack(&ctx.cap, &ctx.id).await;
    let _ = tx.send(ServerEvent::TaskResult {
        req_id: ctx.req_id.clone(),
        cap: ctx.cap.clone(),
        id: ctx.id.clone(),
        text,
        log,
    });
}

/// Finalizes a failed/canceled/timed-out assistant turn (idempotent) and notifies
/// the client.
async fn finish_failure(
    state: &AppState,
    tx: &UnboundedSender<ServerEvent>,
    ctx: &PollContext,
    error: String,
    log: Option<String>,
) {
    db_chats::finalize_message(&state.db, ctx.assistant_msg_id, &error, "failed")
        .await
        .log_warn("finalize failed chat reply (chat_worker will retry)");
    state.watch.untrack(&ctx.cap, &ctx.id).await;
    let _ = tx.send(ServerEvent::TaskFailed {
        req_id: ctx.req_id.clone(),
        cap: ctx.cap.clone(),
        id: ctx.id.clone(),
        error,
        log,
    });
}

// ── Background reconciliation (stateless / restart-safe) ─────────────────────

/// Age limit for interactive replies with no terminal offload result.
const RECONCILE_DEADLINE_SECS: i64 = DEFAULT_MAX_WAIT_SECS as i64 + DEFAULT_RUNTIME_SECS as i64;

/// Worker pass: reconcile every in-flight (`status="pending"`) assistant reply by
/// polling its offload task and persisting the result. Runs regardless of any WS,
/// so chats finish when the user leaves or the pod restarts.
pub async fn run_background_reconcile_pass(
    state: &AppState,
    batch_size: u64,
) -> Result<(), AppError> {
    let mut after_id = None;
    let mut pending =
        db_chats::list_pending_assistant_messages(&state.db, after_id, batch_size).await?;
    if pending.is_empty() {
        return Ok(());
    }
    let client = offload_factory::chat_client(state).await?;
    loop {
        for (msg, chat) in pending {
            after_id = Some(msg.id);
            let Some(chat) = chat else { continue };
            let kind = ChatKind::from_stored(&chat.kind);
            if let Err(e) = reconcile_pending_message(state, &client, &msg, kind).await {
                tracing::warn!(message_id = msg.id, "chat reconcile pass: {e}");
            }
        }
        // Long-lived queued turns must not block later replies from being reconciled.
        pending =
            db_chats::list_pending_assistant_messages(&state.db, after_id, batch_size).await?;
        if pending.is_empty() {
            break;
        }
    }
    Ok(())
}

/// Reads one message of the user's chat; a still-pending assistant reply is
/// reconciled against its offload task first (REST/CLI/MCP polling path).
pub async fn get_message_reconciled(
    state: &AppState,
    user_id: i64,
    chat_id: i64,
    message_id: i64,
) -> Result<db_chats::ChatMessage, AppError> {
    let chat = db_chats::get_chat(&state.db, chat_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let msg = db_chats::get_message(&state.db, chat_id, message_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if msg.status != "pending" {
        return Ok(msg);
    }
    let client = offload_factory::chat_client(state).await?;
    if let Err(e) =
        reconcile_pending_message(state, &client, &msg, ChatKind::from_stored(&chat.kind)).await
    {
        tracing::debug!(message_id, "chat message poll: {e}");
    }
    db_chats::get_message(&state.db, chat_id, message_id)
        .await?
        .ok_or(AppError::NotFound)
}

async fn reconcile_pending_message(
    state: &AppState,
    client: &OffloadClient,
    msg: &db_chats::ChatMessage,
    kind: ChatKind,
) -> Result<(), AppError> {
    let (cap, id) = match (msg.offload_cap.clone(), msg.offload_task_id.clone()) {
        (Some(cap), Some(id)) => (cap, id),
        _ => return Ok(()),
    };
    let task_id = TaskId { cap, id };
    let aged_out = kind != ChatKind::PromptStudio
        && chrono::Utc::now().fixed_offset() - msg.created_at
            > chrono::Duration::seconds(RECONCILE_DEADLINE_SECS);

    let resp = match client.poll_task(&task_id).await {
        Ok(r) => r,
        Err(e) => {
            let failure = if kind == ChatKind::PromptStudio {
                task_status::offload_task_missing_message(&e)
            } else {
                aged_out.then(|| "Task timed out waiting for result".to_string())
            };
            if let Some(reason) = failure {
                db_chats::finalize_message(&state.db, msg.id, &reason, "failed").await?;
                state.watch.untrack(&task_id.cap, &task_id.id).await;
            }
            return Err(e);
        }
    };

    match resp.status.as_str() {
        "completed" => {
            db_chats::finalize_message(
                &state.db,
                msg.id,
                &task_status::extract_llm_text(&resp.output),
                "complete",
            )
            .await?;
            db_chats::touch_chat(&state.db, msg.chat_id)
                .await
                .log_warn("touch chat");
            state.watch.untrack(&task_id.cap, &task_id.id).await;
        }
        "failed" => {
            let reason = task_status::describe_failure(
                &resp.output,
                resp.log.as_deref(),
                resp.stage.as_deref(),
            );
            tracing::warn!(cap = %task_id.cap, task_id = %task_id.id, chat_id = msg.chat_id, "chat task failed: {reason}");
            db_chats::finalize_message(&state.db, msg.id, &reason, "failed").await?;
            state.watch.untrack(&task_id.cap, &task_id.id).await;
        }
        "canceled" => {
            db_chats::finalize_message(&state.db, msg.id, "Task was canceled", "failed").await?;
            state.watch.untrack(&task_id.cap, &task_id.id).await;
        }
        "cancelRequested" => {
            client
                .cancel_task(&task_id)
                .await
                .log_warn("cancel chat task");
        }
        _ if aged_out => {
            client
                .cancel_task(&task_id)
                .await
                .log_warn("cancel chat task");
            db_chats::finalize_message(
                &state.db,
                msg.id,
                "Task timed out waiting for result",
                "failed",
            )
            .await?;
            state.watch.untrack(&task_id.cap, &task_id.id).await;
        }
        _ => {}
    }
    Ok(())
}

fn send_error(tx: &UnboundedSender<ServerEvent>, req_id: &str, message: &str) {
    let _ = tx.send(ServerEvent::Error {
        req_id: Some(req_id.to_string()),
        message: message.to_string(),
    });
}

/// Ollama-style message list: optional system prompt, then user + assistant turns.
///
/// A failed exchange (failed/canceled/timed-out reply *and* the user turn it
/// answered) is left out: the reply is an error message, not something the
/// model said, and Retry re-sends the question as a new user turn, so keeping
/// it would show the model the same question twice.
fn build_offload_chat_messages(
    system_prompt: &str,
    records: &[db_chats::ChatMessage],
) -> Vec<ChatMessage> {
    let mut out = Vec::new();
    let sys = system_prompt.trim();
    if !sys.is_empty() {
        out.push(ChatMessage {
            role: "system".to_string(),
            content: sys.to_string(),
        });
    }
    let dialog_start = out.len();
    for m in records {
        match (m.role.as_str(), m.status.as_str()) {
            ("assistant", "failed") => {
                // Drop the question this failed reply answered.
                if out.len() > dialog_start && out.last().is_some_and(|p| p.role == "user") {
                    out.pop();
                }
            }
            ("user", "complete") | ("assistant", "complete") if !m.content.trim().is_empty() => {
                out.push(ChatMessage {
                    role: m.role.clone(),
                    content: m.content.clone(),
                });
            }
            _ => {}
        }
    }
    out
}

/// Text to show while the task is still running: accumulated agent log, else partial output.
fn progress_stream_text(resp: &crate::offload::PollResponse) -> Option<String> {
    if let Some(log) = resp.log.as_ref()
        && !log.is_empty()
    {
        return Some(log.clone());
    }
    let partial = task_status::extract_llm_text(&resp.output);
    if partial.is_empty() {
        None
    } else {
        Some(partial)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn resolve_timeouts_defaults_to_day_queue_wait_plus_runtime() {
        let t = resolve_timeouts(ChatKind::Chat, None, None, None);
        assert_eq!(
            t,
            ResolvedTimeouts {
                timeout_secs: None,
                max_wait_secs: Some(24 * 3600),
                runtime_secs: 15 * 60,
                deadline_secs: Some(24 * 3600 + 15 * 60),
            }
        );
        assert_eq!(t.deadline_secs, Some(RECONCILE_DEADLINE_SECS as u64));
    }

    #[test]
    fn resolve_timeouts_explicit_values_win() {
        let t = resolve_timeouts(ChatKind::Chat, None, Some(30), Some(60));
        assert_eq!(
            (t.max_wait_secs, t.runtime_secs, t.deadline_secs),
            (Some(30), 60, Some(90))
        );

        // An explicit overall timeout overrides the derived deadline and is forwarded.
        let t = resolve_timeouts(ChatKind::Chat, Some(45), Some(30), Some(60));
        assert_eq!((t.timeout_secs, t.deadline_secs), (Some(45), Some(45)));
    }

    #[test]
    fn resolve_timeouts_cannot_overflow_with_max_u32_inputs() {
        let t = resolve_timeouts(ChatKind::Chat, None, Some(u32::MAX), Some(u32::MAX));
        assert_eq!(t.deadline_secs, Some(2 * u64::from(u32::MAX)));
    }

    #[test]
    fn studio_has_no_queue_or_overall_limit_by_default() {
        assert_eq!(
            resolve_timeouts(ChatKind::PromptStudio, None, None, None),
            ResolvedTimeouts {
                timeout_secs: None,
                max_wait_secs: None,
                runtime_secs: 15 * 60,
                deadline_secs: None,
            },
        );
        assert_eq!(
            resolve_timeouts(ChatKind::PromptStudio, Some(45), Some(30), Some(60)),
            ResolvedTimeouts {
                timeout_secs: Some(45),
                max_wait_secs: Some(30),
                runtime_secs: 60,
                deadline_secs: None,
            },
        );
    }

    use super::*;

    #[test]
    fn build_offload_chat_messages_full_thread() {
        let records = vec![
            db_chats::ChatMessage {
                id: 1,
                chat_id: 1,
                role: "user".to_string(),
                content: "hi".to_string(),
                status: "complete".to_string(),
                model: None,
                offload_cap: None,
                offload_task_id: None,
                created_at: chrono::Utc::now().fixed_offset(),
            },
            db_chats::ChatMessage {
                id: 2,
                chat_id: 1,
                role: "assistant".to_string(),
                content: "hello".to_string(),
                status: "complete".to_string(),
                model: Some("llm.qwen".to_string()),
                offload_cap: None,
                offload_task_id: None,
                created_at: chrono::Utc::now().fixed_offset(),
            },
            db_chats::ChatMessage {
                id: 3,
                chat_id: 1,
                role: "user".to_string(),
                content: "again".to_string(),
                status: "complete".to_string(),
                model: None,
                offload_cap: None,
                offload_task_id: None,
                created_at: chrono::Utc::now().fixed_offset(),
            },
        ];
        let msgs = build_offload_chat_messages("Be concise.", &records);
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0].role, "system");
        assert_eq!(msgs[1].content, "hi");
        assert_eq!(msgs[2].content, "hello");
        assert_eq!(msgs[3].content, "again");
    }

    #[test]
    fn build_offload_chat_messages_drops_failed_exchanges() {
        let records = vec![
            db_chats::ChatMessage {
                id: 1,
                chat_id: 1,
                role: "user".to_string(),
                content: "q".to_string(),
                status: "complete".to_string(),
                model: None,
                offload_cap: None,
                offload_task_id: None,
                created_at: chrono::Utc::now().fixed_offset(),
            },
            db_chats::ChatMessage {
                id: 2,
                chat_id: 1,
                role: "assistant".to_string(),
                content: "⚠ timeout".to_string(),
                status: "failed".to_string(),
                model: Some("llm.qwen".to_string()),
                offload_cap: None,
                offload_task_id: None,
                created_at: chrono::Utc::now().fixed_offset(),
            },
            db_chats::ChatMessage {
                id: 3,
                chat_id: 1,
                role: "user".to_string(),
                content: "retry".to_string(),
                status: "complete".to_string(),
                model: None,
                offload_cap: None,
                offload_task_id: None,
                created_at: chrono::Utc::now().fixed_offset(),
            },
        ];
        let msgs = build_offload_chat_messages("", &records);
        // The failed exchange (q + its error reply) is gone; only the retry remains.
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].content, "retry");
    }

    #[test]
    fn build_offload_chat_messages_skips_empty_and_non_dialog_roles() {
        let records = vec![
            db_chats::ChatMessage {
                id: 1,
                chat_id: 1,
                role: "system".to_string(),
                content: "you are helpful".to_string(),
                status: "complete".to_string(),
                model: None,
                offload_cap: None,
                offload_task_id: None,
                created_at: chrono::Utc::now().fixed_offset(),
            },
            db_chats::ChatMessage {
                id: 2,
                chat_id: 1,
                role: "user".to_string(),
                content: "   ".to_string(),
                status: "complete".to_string(),
                model: None,
                offload_cap: None,
                offload_task_id: None,
                created_at: chrono::Utc::now().fixed_offset(),
            },
            db_chats::ChatMessage {
                id: 3,
                chat_id: 1,
                role: "user".to_string(),
                content: "ok".to_string(),
                status: "complete".to_string(),
                model: None,
                offload_cap: None,
                offload_task_id: None,
                created_at: chrono::Utc::now().fixed_offset(),
            },
        ];
        let msgs = build_offload_chat_messages("From chat column.", &records);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "system");
        assert_eq!(msgs[0].content, "From chat column.");
        assert_eq!(msgs[1].content, "ok");
    }

    fn msg(id: i64, role: &str, content: &str, status: &str) -> db_chats::ChatMessage {
        db_chats::ChatMessage {
            id,
            chat_id: 1,
            role: role.to_string(),
            content: content.to_string(),
            status: status.to_string(),
            model: None,
            offload_cap: None,
            offload_task_id: None,
            created_at: chrono::Utc::now().fixed_offset(),
        }
    }

    #[test]
    fn build_offload_chat_messages_keeps_good_turns_around_failed_ones() {
        let records = vec![
            msg(1, "user", "q1", "complete"),
            msg(2, "assistant", "a1", "complete"),
            msg(3, "user", "q2", "complete"),
            msg(4, "assistant", "Task was canceled", "failed"),
            msg(5, "user", "q2", "complete"),
            msg(6, "assistant", "no agent picked it up", "failed"),
            msg(7, "user", "q2", "complete"),
            // The just-submitted turn's own reply is still pending.
            msg(8, "assistant", "", "pending"),
        ];
        let msgs = build_offload_chat_messages("sys", &records);
        let got: Vec<(&str, &str)> = msgs
            .iter()
            .map(|m| (m.role.as_str(), m.content.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("system", "sys"),
                ("user", "q1"),
                ("assistant", "a1"),
                ("user", "q2")
            ]
        );
    }

    #[test]
    fn build_offload_chat_messages_never_pops_the_system_prompt() {
        let records = vec![
            msg(1, "assistant", "orphan failure", "failed"),
            msg(2, "user", "hi", "complete"),
        ];
        let msgs = build_offload_chat_messages("sys", &records);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "system");
    }

    #[test]
    fn progress_stream_text_prefers_log() {
        let resp = crate::offload::PollResponse {
            status: "running".to_string(),
            stage: Some("running".to_string()),
            output: None,
            log: Some("partial tokens".to_string()),
            typical_runtime_seconds: None,
        };
        assert_eq!(
            progress_stream_text(&resp).as_deref(),
            Some("partial tokens")
        );
    }

    #[test]
    fn progress_stream_text_falls_back_to_output() {
        let resp = crate::offload::PollResponse {
            status: "running".to_string(),
            stage: None,
            output: Some(serde_json::json!({
                "message": { "role": "assistant", "content": "hi" }
            })),
            log: None,
            typical_runtime_seconds: None,
        };
        assert_eq!(progress_stream_text(&resp).as_deref(), Some("hi"));
    }
}
