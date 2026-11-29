use std::sync::Arc;

use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::{
    error::AppError,
    offload::{CancelTaskResponse, post_cancel, watch::TaskWatch},
};

#[derive(Debug, Clone)]
pub struct OffloadImageClient {
    http: Client,
    base_url: String,
    api_key: String,
    watch: Arc<TaskWatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OffloadTaskId {
    pub cap: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetTaskPriorityResponse {
    pub id: OffloadTaskId,
    pub priority: i32,
    pub previous_priority: i32,
    pub status: String,
    pub message: String,
}

#[derive(Debug, Deserialize)]
pub struct OffloadPollResponse {
    pub status: String,
    pub stage: Option<String>,
    pub output: Option<serde_json::Value>,
    pub log: Option<String>,
    /// Execution-time estimate computed by the OffloadMQ server from past runs
    /// of this capability, already scaled by this task's own effort (resolution,
    /// video length). Serialized as `{ secs, nanos }`. Used to drive the
    /// time-based progress bar. Absent when no history exists.
    #[serde(default, rename = "typicalRuntimeSeconds")]
    pub typical_runtime_seconds: Option<std::time::Duration>,
}

#[derive(Debug, Deserialize)]
pub struct CreateBucketResponse {
    pub bucket_uid: String,
}

#[derive(Debug, Deserialize)]
pub struct UploadFileResponse {
    pub file_uid: String,
}

impl OffloadImageClient {
    pub fn new(http: Client, base_url: String, api_key: String, watch: Arc<TaskWatch>) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            watch,
        }
    }

    pub async fn create_bucket(
        &self,
        rm_after_task: bool,
    ) -> Result<CreateBucketResponse, AppError> {
        let url = if rm_after_task {
            format!(
                "{}/api/storage/bucket/create?rm_after_task=true",
                self.base_url
            )
        } else {
            format!("{}/api/storage/bucket/create", self.base_url)
        };
        let resp = self
            .http
            .post(&url)
            .header("X-API-Key", &self.api_key)
            .send()
            .await
            .map_err(|e| AppError::ExternalService(e.to_string()))?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(AppError::ExternalService(format!(
                "create bucket failed: {text}"
            )));
        }
        resp.json()
            .await
            .map_err(|e| AppError::ExternalService(e.to_string()))
    }

    /// Drop a bucket and its files once the job that owns it is finished, so it
    /// does not sit on the server for its full TTL.
    pub async fn delete_bucket(&self, bucket_uid: &str) -> Result<(), AppError> {
        crate::offload::delete_bucket(&self.http, &self.base_url, &self.api_key, bucket_uid).await
    }

    pub async fn upload_bucket_file(
        &self,
        bucket_uid: &str,
        bytes: Vec<u8>,
        filename: &str,
        content_type: &str,
    ) -> Result<UploadFileResponse, AppError> {
        let url = format!("{}/api/storage/bucket/{}/upload", self.base_url, bucket_uid);
        let part = reqwest::multipart::Part::bytes(bytes)
            .file_name(filename.to_string())
            .mime_str(content_type)
            .map_err(|e| AppError::ExternalService(e.to_string()))?;
        let form = reqwest::multipart::Form::new().part("file", part);

        let resp = self
            .http
            .post(&url)
            .header("X-API-Key", &self.api_key)
            .multipart(form)
            .send()
            .await
            .map_err(|e| AppError::ExternalService(e.to_string()))?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(AppError::ExternalService(format!("upload failed: {text}")));
        }
        resp.json()
            .await
            .map_err(|e| AppError::ExternalService(e.to_string()))
    }

    pub async fn download_bucket_file(
        &self,
        bucket_uid: &str,
        file_uid: &str,
    ) -> Result<(Vec<u8>, String), AppError> {
        let url = format!(
            "{}/api/storage/bucket/{}/file/{}",
            self.base_url, bucket_uid, file_uid
        );
        let resp = self
            .http
            .get(&url)
            .header("X-API-Key", &self.api_key)
            .send()
            .await
            .map_err(|e| AppError::ExternalService(e.to_string()))?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(AppError::ExternalService(format!(
                "download failed: {text}"
            )));
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| AppError::ExternalService(e.to_string()))?;
        Ok((bytes.to_vec(), content_type))
    }

    pub async fn submit_img_task(
        &self,
        capability: &str,
        payload: serde_json::Value,
        input_bucket_uid: Option<&str>,
        output_bucket_uid: &str,
        data_preparation: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<(OffloadTaskId, serde_json::Value), AppError> {
        self.submit_img_task_with_priority(
            capability,
            payload,
            input_bucket_uid,
            output_bucket_uid,
            data_preparation,
            false,
        )
        .await
    }

    /// [`Self::submit_img_task`] with an explicit queue priority. `high_priority`
    /// submits at OffloadMQ priority 2 (high) — the non-urgent queue hands those
    /// out before regular (1) tasks.
    pub async fn submit_img_task_with_priority(
        &self,
        capability: &str,
        payload: serde_json::Value,
        input_bucket_uid: Option<&str>,
        output_bucket_uid: &str,
        data_preparation: Option<&serde_json::Map<String, serde_json::Value>>,
        high_priority: bool,
    ) -> Result<(OffloadTaskId, serde_json::Value), AppError> {
        self.submit_img_task_at_priority(
            capability,
            payload,
            input_bucket_uid,
            output_bucket_uid,
            data_preparation,
            ImageTaskPriority::Normal.with_legacy_high(high_priority),
        )
        .await
    }

    pub async fn submit_img_task_at_priority(
        &self,
        capability: &str,
        payload: serde_json::Value,
        input_bucket_uid: Option<&str>,
        output_bucket_uid: &str,
        data_preparation: Option<&serde_json::Map<String, serde_json::Value>>,
        priority: ImageTaskPriority,
    ) -> Result<(OffloadTaskId, serde_json::Value), AppError> {
        let body = img_task_body(
            &self.api_key,
            capability,
            payload,
            input_bucket_uid,
            output_bucket_uid,
            data_preparation,
            priority,
        );
        let url = format!("{}/api/task/submit", self.base_url);
        let resp = self
            .http
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::ExternalService(e.to_string()))?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(AppError::ExternalService(format!("submit failed: {text}")));
        }
        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| AppError::ExternalService(e.to_string()))?;
        let cap = val["id"]["cap"]
            .as_str()
            .ok_or_else(|| AppError::ExternalService("missing id.cap".into()))?
            .to_string();
        let id = val["id"]["id"]
            .as_str()
            .ok_or_else(|| AppError::ExternalService("missing id.id".into()))?
            .to_string();
        Ok((OffloadTaskId { cap, id }, body))
    }

    /// Reads the shared [`TaskWatch`] cache instead of hitting
    /// `POST /api/task/poll/{cap}/{id}` — see `offload::watch` for why. The
    /// error convention (`POLL_HTTP_404:` prefix, `offload_task_missing_message`)
    /// is preserved so every existing caller keeps working unmodified.
    pub async fn poll_task(
        &self,
        task_id: &OffloadTaskId,
    ) -> Result<OffloadPollResponse, AppError> {
        let f = crate::offload::watch::poll_via_watch(
            &self.watch,
            &self.http,
            &self.base_url,
            &self.api_key,
            &task_id.cap,
            &task_id.id,
        )
        .await?;
        Ok(OffloadPollResponse {
            status: f.status,
            stage: f.stage,
            output: f.output,
            log: f.log,
            typical_runtime_seconds: f.typical_runtime_seconds,
        })
    }

    pub async fn cancel_task(
        &self,
        task_id: &OffloadTaskId,
    ) -> Result<CancelTaskResponse, AppError> {
        post_cancel(
            &self.http,
            &self.base_url,
            &self.api_key,
            &task_id.cap,
            &task_id.id,
        )
        .await
    }

    /// Update the queue priority of an unassigned OffloadMQ task
    /// (`POST /api/task/priority/{cap}/{id}`).
    pub async fn set_task_priority(
        &self,
        task_id: &OffloadTaskId,
        priority: ImageTaskPriority,
    ) -> Result<SetTaskPriorityResponse, AppError> {
        let cap_encoded = urlencoding::encode(&task_id.cap);
        let url = format!(
            "{}/api/task/priority/{}/{}",
            self.base_url, cap_encoded, task_id.id
        );
        let body = serde_json::json!({
            "apiKey": self.api_key,
            "priority": priority.wire_value(),
        });
        let resp = self
            .http
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::ExternalService(e.to_string()))?;
        if resp.status().is_success() {
            return resp
                .json()
                .await
                .map_err(|e| AppError::ExternalService(e.to_string()));
        }
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        match status {
            409 => Err(AppError::Conflict(extract_offload_error_message(
                &text,
                "Task has already been assigned and its priority can no longer be changed",
            ))),
            404 | 410 => Err(AppError::Conflict(extract_offload_error_message(
                &text,
                "OffloadMQ task is no longer in the queue",
            ))),
            400 => Err(AppError::BadRequest(extract_offload_error_message(
                &text,
                "Invalid task priority request",
            ))),
            _ => Err(AppError::ExternalService(format!(
                "set priority failed (HTTP {status}): {text}"
            ))),
        }
    }
}

fn extract_offload_error_message(raw: &str, fallback: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
        if let Some(m) = v
            .get("error")
            .and_then(|e| {
                e.get("message")
                    .and_then(|m| m.as_str())
                    .or_else(|| e.as_str())
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return m.to_string();
        }
        if let Some(m) = v
            .get("message")
            .and_then(|m| m.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return m.to_string();
        }
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.chars().take(240).collect()
    }
}

/// User-selectable image queue priority. High remains admin-only in services.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageTaskPriority {
    Low,
    #[default]
    Normal,
    High,
}

impl ImageTaskPriority {
    pub fn wire_value(self) -> u8 {
        match self {
            Self::Low => 0,
            Self::Normal => 1,
            Self::High => 2,
        }
    }
    pub fn with_legacy_high(self, high: bool) -> Self {
        if high { Self::High } else { self }
    }
}

/// The `/api/task/submit` body for a non-urgent image-family task.
fn img_task_body(
    api_key: &str,
    capability: &str,
    payload: serde_json::Value,
    input_bucket_uid: Option<&str>,
    output_bucket_uid: &str,
    data_preparation: Option<&serde_json::Map<String, serde_json::Value>>,
    priority: ImageTaskPriority,
) -> serde_json::Value {
    // The agent uses runtimeSecs as its ComfyUI completion-wait budget.
    // Video generation is far slower than still images, so give video
    // workflows a 3-hour budget by default; images keep a 2-hour budget.
    let workflow = payload
        .get("workflow")
        .and_then(|w| w.as_str())
        .unwrap_or("");
    let is_video = matches!(workflow, "txt2video" | "img2video");
    let runtime_secs: u64 = if is_video { 3 * 3600 } else { 2 * 3600 };
    let mut body = serde_json::json!({
        "apiKey": api_key,
        "capability": capability,
        "urgent": false,
        "payload": payload,
        "output_bucket": output_bucket_uid,
        "timeoutSecs": 24 * 3600u64,
        "maxWaitSecs": 24 * 3600u64,
        "runtimeSecs": runtime_secs
    });
    if let Some(input_bucket) = input_bucket_uid {
        body["file_bucket"] = serde_json::json!([input_bucket]);
    }
    if let Some(prep) = data_preparation.filter(|m| !m.is_empty()) {
        body["dataPreparation"] = serde_json::Value::Object(prep.clone());
    }
    // Normal is OffloadMQ's default; preserve the existing default request body.
    if priority != ImageTaskPriority::Normal {
        body["priority"] = serde_json::json!(priority.wire_value());
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(high_priority: bool) -> serde_json::Value {
        img_task_body(
            "key",
            "imggen.flux",
            serde_json::json!({ "workflow": "txt2img" }),
            None,
            "out",
            None,
            ImageTaskPriority::Normal.with_legacy_high(high_priority),
        )
    }

    #[test]
    fn regular_priority_omits_the_field() {
        let b = body(false);
        assert!(b.get("priority").is_none());
        assert_eq!(b["urgent"], false);
    }

    #[test]
    fn low_priority_sends_zero() {
        let body = img_task_body(
            "key",
            "imggen.flux",
            serde_json::json!({}),
            None,
            "out",
            None,
            ImageTaskPriority::Low,
        );
        assert_eq!(body["priority"], 0);
    }

    #[test]
    fn priority_rejects_unknown_values() {
        for value in [
            serde_json::json!("critical"),
            serde_json::json!(3),
            serde_json::json!("urgent"),
        ] {
            assert!(serde_json::from_value::<ImageTaskPriority>(value).is_err());
        }
    }

    #[test]
    fn high_priority_sends_offloadmq_priority_two() {
        assert_eq!(body(true)["priority"], 2);
    }

    #[tokio::test]
    async fn set_task_priority_sends_wire_value_and_maps_conflicts() {
        use axum::{Json, Router, extract::Path, http::StatusCode, routing::post};

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new().route(
            "/api/task/priority/{cap}/{id}",
            post(
                move |Path((cap, id)): Path<(String, String)>,
                      Json(body): Json<serde_json::Value>| {
                    let tx = tx.clone();
                    async move {
                        tx.send((cap.clone(), id.clone(), body.clone())).unwrap();
                        if id == "assigned-1" {
                            return (
                                StatusCode::CONFLICT,
                                Json(serde_json::json!({
                                    "error": {
                                        "type": "conflict",
                                        "message": "Task is already assigned"
                                    }
                                })),
                            );
                        }
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "id": { "cap": cap, "id": id },
                                "priority": body["priority"],
                                "previousPriority": 1,
                                "status": "queued",
                                "message": "Priority updated"
                            })),
                        )
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = OffloadImageClient::new(
            Client::new(),
            format!("http://{addr}"),
            "client-key".into(),
            TaskWatch::for_test(),
        );

        let ok = client
            .set_task_priority(
                &OffloadTaskId {
                    cap: "imggen.qwen:latest".into(),
                    id: "queued-1".into(),
                },
                ImageTaskPriority::High,
            )
            .await
            .unwrap();
        assert_eq!(ok.priority, 2);
        assert_eq!(ok.previous_priority, 1);
        let (cap, id, sent) = rx.recv().await.unwrap();
        assert_eq!(cap, "imggen.qwen:latest");
        assert_eq!(id, "queued-1");
        assert_eq!(sent["apiKey"], "client-key");
        assert_eq!(sent["priority"], 2);

        let demoted = client
            .set_task_priority(
                &OffloadTaskId {
                    cap: "imggen.qwen:latest".into(),
                    id: "queued-1".into(),
                },
                ImageTaskPriority::Normal,
            )
            .await
            .unwrap();
        assert_eq!(demoted.priority, 1);
        let (_, _, sent_demote) = rx.recv().await.unwrap();
        assert_eq!(sent_demote["priority"], 1);

        let err = client
            .set_task_priority(
                &OffloadTaskId {
                    cap: "imggen.qwen:latest".into(),
                    id: "assigned-1".into(),
                },
                ImageTaskPriority::High,
            )
            .await
            .unwrap_err();
        assert!(matches!(&err, AppError::Conflict(m) if m == "Task is already assigned"));

        server.abort();
    }
}
