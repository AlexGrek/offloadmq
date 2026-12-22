//! Shared OffloadMQ task-status plumbing used by every "submit → poll → persist"
//! job feature (tts, image analysis, nude detect, music generation, …).
//!
//! Two things live here:
//!   1. Pure helpers that were copy-pasted into every service: terminal-status
//!      checks, the "task missing" (404/410) detector, and output extractors.
//!   2. [`OffloadPoller`] — a thin normalization over the two concrete OffloadMQ
//!      clients (`OffloadClient` for chat/vision, `OffloadImageClient` for the
//!      image pipeline) so the generic job driver can poll/cancel either one
//!      without caring which it holds. Both clients hit the same upstream
//!      endpoints; only their Rust types differ.

use async_trait::async_trait;

use crate::{
    error::AppError,
    offload::{
        OffloadClient, TaskId,
        image_tasks::{OffloadImageClient, OffloadTaskId},
    },
};

/// Statuses from which a job never transitions again.
pub fn is_terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "canceled")
}

/// Statuses a background worker must still pick up. Covers the movie/debate-owned
/// `running` plus every non-terminal upstream OffloadMQ status, so a job whose
/// status was ever written straight from a poll response is never orphaned.
pub const WORKER_PICKUP_STATUSES: [&str; 7] = [
    "running",
    "submitted",
    "pending",
    "queued",
    "assigned",
    "starting",
    "cancelRequested",
];

pub const OFFLOAD_TASK_MISSING: &str =
    "OffloadMQ task not found (likely deleted or archived on the server)";

/// If `err` indicates the upstream task no longer exists (404/410, or a
/// not-found message), returns a user-facing reason string; otherwise `None`.
/// The caller marks the local job failed when this is `Some`.
///
/// For a 404/410 the server's own explanation (`{"error":{"type":"not_found",
/// "message":…}}` or `{"message":…}`) is preferred over the generic text.
pub fn offload_task_missing_message(err: &AppError) -> Option<String> {
    let AppError::ExternalService(msg) = err else {
        return None;
    };
    for prefix in ["POLL_HTTP_", "CANCEL_HTTP_"] {
        if let Some(rest) = msg.strip_prefix(prefix)
            && offload_http_is_task_missing(rest)
        {
            return Some(offload_missing_detail(rest, OFFLOAD_TASK_MISSING));
        }
    }
    if offload_message_indicates_missing(msg) {
        return Some(OFFLOAD_TASK_MISSING.to_string());
    }
    None
}

fn offload_http_is_task_missing(rest: &str) -> bool {
    matches!(
        rest.split_once(':').map(|(code, _)| code),
        Some("404") | Some("410")
    )
}

/// Longest slice of an upstream response body echoed into a failure reason.
const MAX_MISSING_DETAIL_CHARS: usize = 240;

fn offload_missing_detail(rest: &str, fallback: &str) -> String {
    let body = rest.split_once(':').map(|(_, b)| b).unwrap_or("");
    if body.is_empty() {
        return fallback.to_string();
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(err) = v.get("error") {
            let is_not_found = err.get("type").and_then(|t| t.as_str()) == Some("not_found");
            if is_not_found {
                if let Some(m) = err
                    .get("message")
                    .and_then(|m| m.as_str())
                    .filter(|s| !s.is_empty())
                {
                    return m.to_string();
                }
                return fallback.to_string();
            }
        }
        if let Some(m) = v
            .get("message")
            .and_then(|m| m.as_str())
            .filter(|s| !s.is_empty())
        {
            return m.to_string();
        }
    }
    let trimmed = body.trim();
    // Truncate by chars, not bytes: a byte slice panics if a multibyte character
    // straddles the cut, and this text comes from an upstream we don't control.
    let shown: String = trimmed.chars().take(MAX_MISSING_DETAIL_CHARS).collect();
    format!("{fallback} ({shown})")
}

fn offload_message_indicates_missing(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("not found")
        || lower.contains("not_found")
        || (lower.contains("poll failed:") || lower.contains("cancel failed:"))
            && lower.contains("404")
}

/// Extract an error string from a task output, falling back to `fallback`.
pub fn extract_error_text(output: &Option<serde_json::Value>, fallback: &str) -> String {
    output
        .as_ref()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.as_str())
                .or_else(|| v.as_str())
        })
        .unwrap_or(fallback)
        .to_string()
}

/// Longest slice of upstream output/log text kept in a failure reason.
const MAX_FAILURE_DETAIL_CHARS: usize = 600;

/// Shown when a failed task carries no reason at all (older OffloadMQ servers
/// fail queue timeouts and lost tasks with an empty result and no log line).
pub const FAILURE_WITHOUT_REASON: &str = "OffloadMQ marked the task failed without giving a reason. \
     Usually no agent for this model picked it up before its max wait ran out \
     (agents busy or offline), or its agent went offline mid-task.";

/// A human-readable reason for a failed task, digging past `output.error`:
/// a bare string output, other common error keys (`message`, `detail`,
/// `stderr`), the last `[server]` line of the log (where OffloadMQ explains
/// tasks it failed itself), then any remaining output as compact JSON. Never
/// collapses to a contentless "Unknown error".
pub fn describe_failure(
    output: &Option<serde_json::Value>,
    log: Option<&str>,
    stage: Option<&str>,
) -> String {
    let nonempty = |s: &str| {
        let t = s.trim();
        (!t.is_empty()).then(|| clip(t))
    };
    if let Some(v) = output {
        if let Some(s) = v.as_str().and_then(nonempty) {
            return s;
        }
        for key in ["error", "message", "detail", "stderr"] {
            if let Some(s) = v.get(key).and_then(|e| e.as_str()).and_then(nonempty) {
                return s;
            }
        }
    }
    if let Some(line) = log.and_then(|l| {
        l.lines()
            .rev()
            .find_map(|line| line.trim().strip_prefix("[server]").map(str::trim))
    }) && !line.is_empty()
    {
        return clip(line);
    }
    let detail = match output {
        Some(v @ serde_json::Value::Object(m)) if !m.is_empty() => {
            format!(" Task output: {}", clip(&v.to_string()))
        }
        _ => String::new(),
    };
    match stage.map(str::trim).filter(|s| !s.is_empty()) {
        Some(stage) => format!("{FAILURE_WITHOUT_REASON} Last stage: {stage}.{detail}"),
        None => format!("{FAILURE_WITHOUT_REASON}{detail}"),
    }
}

/// Char-safe truncation (upstream text may contain multibyte characters).
fn clip(s: &str) -> String {
    if s.chars().count() <= MAX_FAILURE_DETAIL_CHARS {
        return s.to_string();
    }
    let head: String = s.chars().take(MAX_FAILURE_DETAIL_CHARS).collect();
    format!("{head}…")
}

/// Extract the assistant text from an LLM/vision task output. Handles the Ollama
/// (`message.content`), OpenAI (`choices[0].message.content`), and bare
/// (`response` / `content`) shapes. Returns an empty string when none match.
pub fn extract_llm_text(output: &Option<serde_json::Value>) -> String {
    output
        .as_ref()
        .and_then(extract_llm_text_from_value)
        .unwrap_or_default()
        .to_string()
}

fn extract_llm_text_from_value(v: &serde_json::Value) -> Option<&str> {
    v.get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            v.get("choices")
                .and_then(|c| c.as_array())
                .and_then(|a| a.first())
                .and_then(|c0| c0.get("message"))
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_str())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            v.get("response")
                .and_then(|r| r.as_str())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            v.get("content")
                .and_then(|c| c.as_str())
                .filter(|s| !s.is_empty())
        })
}

/// Client-agnostic poll result.
pub struct NormalizedPoll {
    pub status: String,
    pub stage: Option<String>,
    pub output: Option<serde_json::Value>,
    /// Execution-time estimate from the OffloadMQ server, in seconds. `None` when
    /// the server has no history for the capability. Drives progress bars.
    pub typical_runtime_seconds: Option<f64>,
}

/// Statuses that mean the task is executing on an agent rather than waiting in
/// the queue — the point from which a run-time progress bar should measure.
pub fn is_executing(status: &str) -> bool {
    matches!(status, "starting" | "running")
}

/// Client-agnostic cancel result.
pub struct NormalizedCancel {
    pub status: String,
    pub message: String,
}

/// Poll/cancel an OffloadMQ task without knowing which concrete client backs it.
/// Implemented for both [`OffloadClient`] and [`OffloadImageClient`].
#[async_trait]
pub trait OffloadPoller: Send + Sync {
    async fn poll(&self, cap: &str, id: &str) -> Result<NormalizedPoll, AppError>;
    async fn cancel(&self, cap: &str, id: &str) -> Result<NormalizedCancel, AppError>;
    /// Release a bucket the finished job owned. Both clients speak the same
    /// storage API with the same key, so this is here rather than on the
    /// concrete client: bucket cleanup must work for chat-polled features
    /// (image analysis, nude detect) exactly as it does for image-polled ones.
    async fn delete_bucket(&self, bucket_uid: &str) -> Result<(), AppError>;
}

#[async_trait]
impl OffloadPoller for OffloadClient {
    async fn poll(&self, cap: &str, id: &str) -> Result<NormalizedPoll, AppError> {
        let resp = self
            .poll_task(&TaskId {
                cap: cap.to_string(),
                id: id.to_string(),
            })
            .await?;
        Ok(NormalizedPoll {
            status: resp.status,
            stage: resp.stage,
            output: resp.output,
            typical_runtime_seconds: resp.typical_runtime_seconds.map(|d| d.as_secs_f64()),
        })
    }

    async fn cancel(&self, cap: &str, id: &str) -> Result<NormalizedCancel, AppError> {
        let resp = self
            .cancel_task(&TaskId {
                cap: cap.to_string(),
                id: id.to_string(),
            })
            .await?;
        Ok(NormalizedCancel {
            status: resp.status,
            message: resp.message,
        })
    }

    async fn delete_bucket(&self, bucket_uid: &str) -> Result<(), AppError> {
        OffloadClient::delete_bucket(self, bucket_uid).await
    }
}

#[async_trait]
impl OffloadPoller for OffloadImageClient {
    async fn poll(&self, cap: &str, id: &str) -> Result<NormalizedPoll, AppError> {
        let resp = self
            .poll_task(&OffloadTaskId {
                cap: cap.to_string(),
                id: id.to_string(),
            })
            .await?;
        Ok(NormalizedPoll {
            status: resp.status,
            stage: resp.stage,
            output: resp.output,
            typical_runtime_seconds: resp.typical_runtime_seconds.map(|d| d.as_secs_f64()),
        })
    }

    async fn cancel(&self, cap: &str, id: &str) -> Result<NormalizedCancel, AppError> {
        let resp = self
            .cancel_task(&OffloadTaskId {
                cap: cap.to_string(),
                id: id.to_string(),
            })
            .await?;
        Ok(NormalizedCancel {
            status: resp.status,
            message: resp.message,
        })
    }

    async fn delete_bucket(&self, bucket_uid: &str) -> Result<(), AppError> {
        OffloadImageClient::delete_bucket(self, bucket_uid).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext(msg: &str) -> AppError {
        AppError::ExternalService(msg.to_string())
    }

    #[test]
    fn describe_failure_prefers_explicit_error_fields() {
        let out = Some(serde_json::json!({ "error": "Ollama error 500: oom" }));
        assert_eq!(
            describe_failure(&out, Some("[server] x"), None),
            "Ollama error 500: oom"
        );
        let out = Some(serde_json::json!("plain text failure"));
        assert_eq!(describe_failure(&out, None, None), "plain text failure");
        let out = Some(serde_json::json!({ "error": "", "stderr": "Traceback…" }));
        assert_eq!(describe_failure(&out, None, None), "Traceback…");
    }

    #[test]
    fn describe_failure_falls_back_to_last_server_log_line() {
        let log = "partial reply\n[server] Task failed: agent a1 went offline\n";
        assert_eq!(
            describe_failure(&None, Some(log), None),
            "Task failed: agent a1 went offline"
        );
    }

    #[test]
    fn describe_failure_without_any_reason_explains_the_usual_causes() {
        let msg = describe_failure(&None, Some("streamed tokens"), None);
        assert_eq!(msg, FAILURE_WITHOUT_REASON);
        let msg = describe_failure(
            &Some(serde_json::json!({ "code": 7 })),
            None,
            Some("loading_model"),
        );
        assert!(msg.starts_with(FAILURE_WITHOUT_REASON), "{msg}");
        assert!(msg.contains("Last stage: loading_model."), "{msg}");
        assert!(msg.contains(r#"Task output: {"code":7}"#), "{msg}");
    }

    #[test]
    fn describe_failure_clips_long_text_on_char_boundaries() {
        let long = "ж".repeat(MAX_FAILURE_DETAIL_CHARS + 50);
        let msg = describe_failure(&Some(serde_json::json!({ "error": long })), None, None);
        assert_eq!(msg.chars().count(), MAX_FAILURE_DETAIL_CHARS + 1);
        assert!(msg.ends_with('…'));
    }

    #[test]
    fn missing_message_ignores_other_error_kinds_and_unrelated_failures() {
        assert_eq!(offload_task_missing_message(&AppError::NotFound), None);
        assert_eq!(
            offload_task_missing_message(&ext("POLL_HTTP_500:boom")),
            None
        );
        assert_eq!(
            offload_task_missing_message(&ext("connection refused")),
            None
        );
    }

    #[test]
    fn missing_message_404_and_410_with_no_body_use_the_generic_text() {
        assert_eq!(
            offload_task_missing_message(&ext("POLL_HTTP_404:")),
            Some(OFFLOAD_TASK_MISSING.to_string())
        );
        assert_eq!(
            offload_task_missing_message(&ext("CANCEL_HTTP_410:")),
            Some(OFFLOAD_TASK_MISSING.to_string())
        );
    }

    #[test]
    fn missing_message_prefers_the_servers_own_explanation() {
        let typed =
            r#"POLL_HTTP_404:{"error":{"type":"not_found","message":"task 42 was archived"}}"#;
        assert_eq!(
            offload_task_missing_message(&ext(typed)),
            Some("task 42 was archived".into())
        );

        let flat = r#"POLL_HTTP_404:{"message":"gone for good"}"#;
        assert_eq!(
            offload_task_missing_message(&ext(flat)),
            Some("gone for good".into())
        );

        // A typed not_found with no message falls back rather than echoing raw JSON.
        let typed_empty = r#"POLL_HTTP_404:{"error":{"type":"not_found"}}"#;
        assert_eq!(
            offload_task_missing_message(&ext(typed_empty)),
            Some(OFFLOAD_TASK_MISSING.to_string())
        );
    }

    #[test]
    fn missing_message_echoes_plain_bodies_truncated_on_a_char_boundary() {
        let got = offload_task_missing_message(&ext("POLL_HTTP_404:  nope  ")).unwrap();
        assert_eq!(got, format!("{OFFLOAD_TASK_MISSING} (nope)"));

        // 300 two-byte chars: a byte slice at 240 would land mid-character and panic.
        let body = "é".repeat(300);
        let got = offload_task_missing_message(&ext(&format!("POLL_HTTP_404:{body}"))).unwrap();
        assert_eq!(
            got.chars().filter(|c| *c == 'é').count(),
            MAX_MISSING_DETAIL_CHARS
        );
    }

    #[test]
    fn missing_message_recognizes_not_found_wording_and_poll_404_text() {
        for msg in [
            "Task not found",
            "error: NOT_FOUND",
            "poll failed: status 404",
            "cancel failed: HTTP 404 from server",
        ] {
            assert!(offload_task_missing_message(&ext(msg)).is_some(), "{msg}");
        }
        assert_eq!(
            offload_task_missing_message(&ext("poll failed: status 500")),
            None
        );
    }

    #[test]
    fn extract_llm_text_ollama_message_content() {
        let output = Some(serde_json::json!({ "message": { "content": "hello" } }));
        assert_eq!(extract_llm_text(&output), "hello");
    }

    #[test]
    fn extract_llm_text_openai_choices() {
        let output = Some(serde_json::json!({
            "choices": [{ "message": { "content": "hi there" } }]
        }));
        assert_eq!(extract_llm_text(&output), "hi there");
    }

    #[test]
    fn extract_llm_text_legacy_response_field() {
        let output = Some(serde_json::json!({ "response": "legacy" }));
        assert_eq!(extract_llm_text(&output), "legacy");
    }

    #[test]
    fn extract_llm_text_missing_returns_empty() {
        let output = Some(serde_json::json!({ "nope": true }));
        assert_eq!(extract_llm_text(&output), "");
    }

    #[test]
    fn extract_error_text_uses_fallback() {
        assert_eq!(extract_error_text(&None, "boom"), "boom");
        let output = Some(serde_json::json!({ "error": "explicit" }));
        assert_eq!(extract_error_text(&output, "boom"), "explicit");
    }
}
