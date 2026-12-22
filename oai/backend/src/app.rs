use std::sync::Arc;

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::{
        HeaderName, HeaderValue, Method,
        header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE},
    },
    middleware::from_fn_with_state,
    routing::{get, post},
};
use tower_http::{
    cors::{AllowOrigin, CorsLayer},
    services::{ServeDir, ServeFile},
    trace::TraceLayer,
};

use crate::{middleware, routes, services::image_processing, state::AppState};

pub fn create_app(state: Arc<AppState>, static_dir: &str) -> Router {
    // All unmatched paths fall back to index.html for SPA client-side routing.
    let spa_fallback =
        ServeDir::new(static_dir).fallback(ServeFile::new(format!("{static_dir}/index.html")));

    // Hashed Vite assets — no fallback so a missing chunk returns 404.
    let assets_dir = format!("{static_dir}/assets");

    // Credential endpoints run bcrypt, so they get a per-IP rate limit.
    let credential_routes = middleware::rate_limit::limit(
        Router::new()
            .route("/api/auth/register", post(routes::auth::register))
            .route("/api/auth/login", post(routes::auth::login)),
    );
    let change_password_route = middleware::rate_limit::limit(Router::new().route(
        "/api/auth/change_password",
        post(routes::auth::change_password),
    ));

    // MCP server + its OAuth authorization server (see docs/mcp.md). Claude calls the
    // token/registration endpoints and /mcp from a shared egress range, so those must
    // not sit behind the per-IP limiter; only the consent form (bcrypt) does.
    let oauth_public = Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(routes::oauth::protected_resource_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(routes::oauth::protected_resource_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(routes::oauth::authorization_server_metadata),
        )
        .route("/oauth/register", post(routes::oauth::register))
        .route("/oauth/token", post(routes::oauth::token))
        .route("/oauth/revoke", post(routes::oauth::revoke))
        .route("/oauth/authorize", get(routes::oauth::authorize_page))
        .route("/mcp/files/{image_id}", get(crate::mcp::files::get_file));
    let oauth_consent = middleware::rate_limit::limit(
        Router::new().route("/oauth/authorize", post(routes::oauth::authorize_submit)),
    );
    let mcp = Router::new()
        .route(
            "/mcp",
            post(crate::mcp::post_mcp)
                .get(crate::mcp::method_not_allowed)
                .delete(crate::mcp::method_not_allowed),
        )
        .layer(from_fn_with_state(
            state.clone(),
            crate::mcp::auth::mcp_auth_middleware,
        ));

    let public = Router::new()
        .route("/api/health", get(routes::health::health))
        .route("/api/version", get(routes::health::version))
        // VR Worlds share links: authorized by an HMAC signature, no login (headset).
        .route(
            "/api/worlds/public/{id}/scene.ply",
            get(routes::worlds::public_scene),
        )
        .route(
            "/api/worlds/public/{id}/preview.png",
            get(routes::worlds::public_preview),
        )
        .merge(credential_routes);

    let authenticated = Router::new()
        .route("/api/me", get(routes::auth::me))
        .route(
            "/api/me/prompt-defaults",
            get(routes::user_settings::get_prompt_defaults)
                .put(routes::user_settings::save_prompt_defaults),
        )
        .route(
            "/api/me/reverse-exclusions",
            get(routes::user_settings::get_reverse_exclusions)
                .put(routes::user_settings::save_reverse_exclusions),
        )
        .merge(change_password_route)
        .route("/api/admin/am_i_admin", get(routes::admin::am_i_admin))
        .route("/api/ws/chat", get(crate::ws::chat::ws_chat))
        .route("/api/ws/promptgen", get(crate::ws::promptgen::ws_promptgen))
        .route("/api/ws/debate", get(crate::ws::debate::ws_debate))
        .route("/api/ws/movie", get(crate::ws::movie::ws_movie))
        .route("/api/chats", get(routes::chats::list_chats))
        .route("/api/chats", post(routes::chats::create_chat))
        .route(
            "/api/chats/{id}",
            axum::routing::delete(routes::chats::delete_chat),
        )
        .route(
            "/api/chats/{id}/system-prompt",
            axum::routing::patch(routes::chats::update_system_prompt),
        )
        .route(
            "/api/chats/{id}/last-model",
            axum::routing::patch(routes::chats::update_last_model),
        )
        .route(
            "/api/chats/{id}/messages",
            get(routes::chats::get_messages).post(routes::chats::send_message),
        )
        .route(
            "/api/chats/{id}/messages/{message_id}",
            get(routes::chats::get_message),
        )
        .route(
            "/api/chat/attachments/upload",
            post(routes::chat_attachments::upload_document).layer(DefaultBodyLimit::max(
                crate::services::chat_attachments::MAX_DOCUMENT_BYTES,
            )),
        )
        .route(
            "/api/chat/attachments/image",
            post(routes::chat_attachments::create_image_attachment),
        )
        .route(
            "/api/chat/attachments/reference",
            post(routes::chat_attachments::reference_document),
        )
        .route(
            "/api/chat/attachments/documents",
            get(routes::chat_attachments::list_documents),
        )
        .route(
            "/api/chat/attachments/{id}/download",
            get(routes::chat_attachments::download_document),
        )
        .route("/api/prompts/{bucket}", get(routes::prompts::list_library))
        .route(
            "/api/prompts/{bucket}/entries",
            get(routes::prompts::list_entries),
        )
        .route("/api/prompts/{bucket}/star", post(routes::prompts::star))
        .route(
            "/api/prompts/{bucket}/recent",
            post(routes::prompts::record_recent),
        )
        .route(
            "/api/prompt-entries/{id}",
            axum::routing::patch(routes::prompts::update_entry)
                .delete(routes::prompts::delete_entry),
        )
        .route(
            "/api/prompt-entries/{id}/preview",
            get(routes::prompts::get_preview),
        )
        .route(
            "/api/prompt-placeholders",
            get(routes::prompt_placeholders::list_placeholders)
                .post(routes::prompt_placeholders::create_placeholder),
        )
        .route(
            "/api/prompt-placeholders/{id}",
            axum::routing::patch(routes::prompt_placeholders::update_placeholder)
                .delete(routes::prompt_placeholders::delete_placeholder),
        )
        .route("/api/files", get(routes::files::list_files))
        .route("/api/files/images", get(routes::files::list_image_library))
        .route(
            "/api/files/properties",
            get(routes::files::get_file_properties),
        )
        .route("/api/files/cleanup", post(routes::files::cleanup_files))
        .route(
            "/api/images/upload",
            post(routes::images::upload_input_image)
                .layer(DefaultBodyLimit::max(image_processing::MAX_UPLOAD_BYTES)),
        )
        .route("/api/images/jobs", post(routes::images::start_job))
        .route("/api/images/jobs", get(routes::images::list_jobs))
        .route(
            "/api/images/capabilities",
            get(routes::images::list_imggen_capabilities),
        )
        .route(
            "/api/images/rewrite-prompt",
            post(routes::prompt_rewrite::rewrite),
        )
        .route(
            "/api/images/rewrite-prompt/capabilities",
            get(routes::prompt_rewrite::capabilities),
        )
        .route(
            "/api/images/external-resize",
            get(routes::images::external_resize_info),
        )
        .route(
            "/api/images/jobs/{id}",
            get(routes::images::get_job).delete(routes::images::delete_job),
        )
        .route("/api/images/jobs/{id}/poll", post(routes::images::poll_job))
        .route(
            "/api/images/jobs/{id}/cancel",
            post(routes::images::cancel_job),
        )
        .route(
            "/api/images/jobs/{id}/retry",
            post(routes::images::retry_job),
        )
        .route(
            "/api/images/jobs/{id}/priority",
            post(routes::images::set_job_priority),
        )
        .route(
            "/api/images/stash",
            get(routes::image_stash::list).post(routes::image_stash::create),
        )
        .route(
            "/api/images/stash/{id}",
            axum::routing::delete(routes::image_stash::delete),
        )
        .route(
            "/api/images/stash/{id}/start",
            post(routes::image_stash::start),
        )
        .route(
            "/api/images/files/{id}",
            get(routes::images::get_image).delete(routes::images::delete_image),
        )
        .route(
            "/api/images/files/{id}/thumbnail",
            get(routes::images::get_image_thumbnail),
        )
        .route(
            "/api/images/files/{id}/starred",
            get(routes::images::get_image_starred).patch(routes::images::set_image_starred),
        )
        .route("/api/progress/running", get(routes::progress::running_jobs))
        .route("/api/names/random", get(routes::names::random_names))
        .route("/api/wiki/random", get(routes::wiki::random_wiki))
        .route("/api/runners/online", get(routes::runners::list_online))
        .route(
            "/api/capability-details",
            get(routes::capability_details::list),
        )
        .route(
            "/api/tasks/cancel/{cap}/{id}",
            post(routes::tasks::cancel_offload_task),
        )
        .route("/api/debug/offload_poll", post(routes::debug::offload_poll))
        .route(
            "/api/describe/capabilities",
            get(routes::describe::list_capabilities),
        )
        .nest(
            "/api/image-cycles",
            routes::image_cycles::router("image-cycles"),
        )
        .nest(
            "/api/generator-improver",
            routes::image_cycles::router("generator-improver"),
        )
        .nest("/api/img-model-wars", routes::img_model_wars::router())
        .nest("/api/personas", routes::personas::router())
        .nest("/api/persona-photos", routes::personas::photos_router())
        .route("/api/describe/jobs", post(routes::describe::start_job))
        .route("/api/describe/jobs", get(routes::describe::list_jobs))
        .route(
            "/api/describe/jobs/{id}",
            get(routes::describe::get_job).delete(routes::describe::delete_job),
        )
        .route(
            "/api/describe/jobs/{id}/poll",
            post(routes::describe::poll_job),
        )
        .route(
            "/api/describe/jobs/{id}/cancel",
            post(routes::describe::cancel_job),
        )
        .route(
            "/api/describe/jobs/{id}/retry",
            post(routes::describe::retry_job),
        )
        .route(
            "/api/nude-detect/availability",
            get(routes::nude_detect::availability),
        )
        .route(
            "/api/nude-detect/jobs",
            post(routes::nude_detect::start_job),
        )
        .route("/api/nude-detect/jobs", get(routes::nude_detect::list_jobs))
        .route(
            "/api/nude-detect/jobs/{id}",
            get(routes::nude_detect::get_job).delete(routes::nude_detect::delete_job),
        )
        .route(
            "/api/nude-detect/jobs/{id}/poll",
            post(routes::nude_detect::poll_job),
        )
        .route(
            "/api/nude-detect/jobs/{id}/cancel",
            post(routes::nude_detect::cancel_job),
        )
        .route(
            "/api/nude-detect/jobs/{id}/retry",
            post(routes::nude_detect::retry_job),
        )
        .route(
            "/api/langgraph/capabilities",
            get(routes::langgraph::list_capabilities),
        )
        .route(
            "/api/langgraph/jobs",
            get(routes::langgraph::list_jobs).post(routes::langgraph::start_job),
        )
        .route(
            "/api/langgraph/jobs/{id}",
            get(routes::langgraph::get_job).delete(routes::langgraph::delete_job),
        )
        .route(
            "/api/langgraph/jobs/{id}/poll",
            post(routes::langgraph::poll_job),
        )
        .route(
            "/api/langgraph/jobs/{id}/cancel",
            post(routes::langgraph::cancel_job),
        )
        .route(
            "/api/langgraph/jobs/{id}/retry",
            post(routes::langgraph::retry_job),
        )
        .route(
            "/api/langgraph/jobs/{id}/artifacts/{index}",
            get(routes::langgraph::get_artifact),
        )
        .route("/api/tts/capabilities", get(routes::tts::list_capabilities))
        .route(
            "/api/tts/jobs",
            post(routes::tts::start_job)
                .layer(DefaultBodyLimit::max(routes::tts::START_JOB_BODY_LIMIT)),
        )
        .route("/api/tts/jobs", get(routes::tts::list_jobs))
        .route(
            "/api/tts/jobs/{id}",
            get(routes::tts::get_job).delete(routes::tts::delete_job),
        )
        .route("/api/tts/jobs/{id}/poll", post(routes::tts::poll_job))
        .route("/api/tts/jobs/{id}/cancel", post(routes::tts::cancel_job))
        .route("/api/tts/jobs/{id}/retry", post(routes::tts::retry_job))
        .route("/api/tts/jobs/{id}/audio", get(routes::tts::get_audio))
        .route(
            "/api/music-gen/capabilities",
            get(routes::music_generation::list_capabilities),
        )
        .route(
            "/api/music-gen/jobs",
            post(routes::music_generation::start_job),
        )
        .route(
            "/api/music-gen/jobs",
            get(routes::music_generation::list_jobs),
        )
        .route(
            "/api/music-gen/jobs/{id}",
            get(routes::music_generation::get_job).delete(routes::music_generation::delete_job),
        )
        .route(
            "/api/music-gen/jobs/{id}/poll",
            post(routes::music_generation::poll_job),
        )
        .route(
            "/api/music-gen/jobs/{id}/cancel",
            post(routes::music_generation::cancel_job),
        )
        .route(
            "/api/music-gen/jobs/{id}/retry",
            post(routes::music_generation::retry_job),
        )
        .route(
            "/api/music-gen/jobs/{id}/audio/{track}",
            get(routes::music_generation::get_audio),
        )
        .route(
            "/api/img-utils/capabilities",
            get(routes::img_utils::list_capabilities),
        )
        .route("/api/img-utils/jobs", post(routes::img_utils::start_job))
        .route("/api/img-utils/jobs", get(routes::img_utils::list_jobs))
        .route(
            "/api/img-utils/jobs/{id}",
            get(routes::img_utils::get_job).delete(routes::img_utils::delete_job),
        )
        .route(
            "/api/img-utils/jobs/{id}/poll",
            post(routes::img_utils::poll_job),
        )
        .route(
            "/api/img-utils/jobs/{id}/cancel",
            post(routes::img_utils::cancel_job),
        )
        .route(
            "/api/img-utils/jobs/{id}/retry",
            post(routes::img_utils::retry_job),
        )
        .route(
            "/api/bg-remover/capabilities",
            get(routes::bg_remover::list_capabilities),
        )
        .route(
            "/api/bg-remover/jobs",
            post(routes::bg_remover::start_job).get(routes::bg_remover::list_jobs),
        )
        .route(
            "/api/bg-remover/jobs/{id}",
            get(routes::bg_remover::get_job).delete(routes::bg_remover::delete_job),
        )
        .route(
            "/api/bg-remover/jobs/{id}/poll",
            post(routes::bg_remover::poll_job),
        )
        .route(
            "/api/bg-remover/jobs/{id}/cancel",
            post(routes::bg_remover::cancel_job),
        )
        .route(
            "/api/bg-remover/jobs/{id}/retry",
            post(routes::bg_remover::retry_job),
        )
        .route(
            "/api/worlds/capabilities",
            get(routes::worlds::list_capabilities),
        )
        .route(
            "/api/worlds/jobs",
            post(routes::worlds::start_job).get(routes::worlds::list_jobs),
        )
        .route(
            "/api/worlds/jobs/{id}",
            get(routes::worlds::get_job).delete(routes::worlds::delete_job),
        )
        .route("/api/worlds/jobs/{id}/poll", post(routes::worlds::poll_job))
        .route(
            "/api/worlds/jobs/{id}/cancel",
            post(routes::worlds::cancel_job),
        )
        .route(
            "/api/worlds/jobs/{id}/retry",
            post(routes::worlds::retry_job),
        )
        .route("/api/worlds/jobs/{id}/share", post(routes::worlds::share))
        .route(
            "/api/worlds/jobs/{id}/scene.ply",
            get(routes::worlds::get_scene),
        )
        .route(
            "/api/worlds/jobs/{id}/preview.png",
            get(routes::worlds::get_preview),
        )
        .route(
            "/api/llm-compare/capabilities",
            get(routes::llm_compare::list_capabilities),
        )
        .route(
            "/api/llm-compare/jobs",
            post(routes::llm_compare::start_job),
        )
        .route("/api/llm-compare/jobs", get(routes::llm_compare::list_jobs))
        .route(
            "/api/llm-compare/jobs/{id}",
            get(routes::llm_compare::get_job).delete(routes::llm_compare::delete_job),
        )
        .route(
            "/api/llm-compare/jobs/{id}/poll",
            post(routes::llm_compare::poll_job),
        )
        .route(
            "/api/llm-compare/jobs/{id}/cancel",
            post(routes::llm_compare::cancel_job),
        )
        .route(
            "/api/llm-compare/jobs/{id}/retry",
            post(routes::llm_compare::retry_job),
        )
        .route(
            "/api/llm-debate/capabilities",
            get(routes::llm_debate::list_capabilities),
        )
        .route("/api/llm-debate/jobs", post(routes::llm_debate::start_job))
        .route("/api/llm-debate/jobs", get(routes::llm_debate::list_jobs))
        .route(
            "/api/llm-debate/jobs/{id}",
            get(routes::llm_debate::get_job).delete(routes::llm_debate::delete_job),
        )
        .route(
            "/api/llm-debate/jobs/{id}/poll",
            post(routes::llm_debate::poll_job),
        )
        .route(
            "/api/llm-debate/jobs/{id}/cancel",
            post(routes::llm_debate::cancel_job),
        )
        .route(
            "/api/llm-debate/jobs/{id}/retry",
            post(routes::llm_debate::retry_job),
        )
        .route(
            "/api/movie/capabilities",
            get(routes::movie::list_capabilities),
        )
        .route("/api/movie/jobs", post(routes::movie::start_job))
        .route("/api/movie/jobs", get(routes::movie::list_jobs))
        .route(
            "/api/movie/jobs/{id}",
            get(routes::movie::get_job).delete(routes::movie::delete_job),
        )
        .route("/api/movie/jobs/{id}/poll", post(routes::movie::poll_job))
        .route("/api/movie/jobs/{id}/approve", post(routes::movie::approve))
        .route("/api/movie/jobs/{id}/stop", post(routes::movie::stop))
        .route("/api/movie/jobs/{id}/resume", post(routes::movie::resume))
        .route("/api/movie/jobs/{id}/retry", post(routes::movie::retry))
        .route(
            "/api/movie/jobs/{id}/cancel",
            post(routes::movie::cancel_job),
        )
        .layer(from_fn_with_state(
            state.clone(),
            middleware::jwt_auth_middleware,
        ));

    let admin = Router::new()
        .route("/api/admin/settings", get(routes::admin::get_settings))
        .route("/api/admin/settings", post(routes::admin::update_settings))
        .route(
            "/api/admin/check_connection",
            post(routes::admin::check_connection),
        )
        .route(
            "/api/admin/images/jobs",
            get(routes::admin::admin_list_image_jobs),
        )
        .route(
            "/api/admin/images/jobs/{id}",
            get(routes::admin::admin_get_image_job),
        )
        .route(
            "/api/admin/images/jobs/{id}/reconcile",
            post(routes::admin::admin_reconcile_image_job),
        )
        .route(
            "/api/admin/images/files",
            get(routes::admin::admin_list_image_files),
        )
        .route(
            "/api/admin/images/events",
            get(routes::admin::admin_list_image_events),
        )
        .route(
            "/api/admin/images/offload_tasks",
            get(routes::admin::admin_list_image_offload_tasks),
        )
        .route(
            "/api/admin/images/worker_logs",
            get(routes::admin::admin_list_image_worker_logs),
        )
        .route(
            "/api/admin/k8s/self/pod",
            get(routes::admin::admin_k8s_self_pod),
        )
        .route(
            "/api/admin/k8s/self/logs",
            get(routes::admin::admin_k8s_self_logs),
        )
        .layer(from_fn_with_state(
            state.clone(),
            middleware::admin_auth_middleware,
        ));

    Router::new()
        .merge(public)
        .merge(authenticated)
        .merge(admin)
        .merge(oauth_public)
        .merge(oauth_consent)
        .merge(mcp)
        .nest_service("/assets", ServeDir::new(&assets_dir))
        .fallback_service(spa_fallback)
        .with_state(state.clone())
        .layer(axum::middleware::from_fn(middleware::cache::cache_control))
        .layer(TraceLayer::new_for_http())
        .layer(
            CorsLayer::new()
                .allow_origin(cors_allow_origin())
                .allow_methods([
                    Method::GET,
                    Method::POST,
                    Method::PUT,
                    Method::PATCH,
                    Method::DELETE,
                    Method::OPTIONS,
                ])
                .allow_headers([
                    CONTENT_TYPE,
                    AUTHORIZATION,
                    HeaderName::from_static("mcp-protocol-version"),
                    HeaderName::from_static("mcp-method"),
                    HeaderName::from_static("mcp-name"),
                    HeaderName::from_static("mcp-session-id"),
                    HeaderName::from_static("last-event-id"),
                ])
                .expose_headers([WWW_AUTHENTICATE])
                .allow_credentials(true),
        )
}

/// The listed origins (`CORS_ALLOWED_ORIGINS`) everywhere; any origin on the MCP and
/// OAuth endpoints, which browser-based MCP clients (e.g. MCP Inspector) call
/// cross-origin. Safe: `/mcp` authenticates by `Authorization` header only, never by
/// cookie, and the OAuth endpoints carry no ambient credentials.
fn cors_allow_origin() -> AllowOrigin {
    let listed = configured_cors_origins_headers();
    AllowOrigin::predicate(move |origin, parts| {
        listed.contains(origin) || is_open_cors_path(parts.uri.path())
    })
}

fn is_open_cors_path(path: &str) -> bool {
    path == "/mcp"
        || path.starts_with("/.well-known/")
        || matches!(path, "/oauth/token" | "/oauth/register" | "/oauth/revoke")
}

fn configured_cors_origins_headers() -> Vec<HeaderValue> {
    cors_allowed_origins(std::env::var("CORS_ALLOWED_ORIGINS").ok().as_deref())
}

/// The configured CORS origins as strings (also trusted as MCP `Origin`s).
pub fn configured_cors_origins() -> Vec<String> {
    configured_cors_origins_headers()
        .into_iter()
        .filter_map(|h| h.to_str().ok().map(str::to_string))
        .collect()
}

/// Origins allowed to make credentialed cross-origin requests when `CORS_ALLOWED_ORIGINS`
/// is unset: the local Vite dev servers and the production host.
const DEFAULT_CORS_ORIGINS: &[&str] = &[
    "http://localhost:5173",
    "http://127.0.0.1:5173",
    "http://localhost:5174",
    "http://127.0.0.1:5174",
    "https://oai.alexgr.space",
];

/// Parses a comma-separated `CORS_ALLOWED_ORIGINS` value (blank/unset → the defaults).
/// Entries that aren't valid header values are skipped with a warning rather than
/// taking the server down over a typo.
fn cors_allowed_origins(raw: Option<&str>) -> Vec<HeaderValue> {
    let configured: Vec<&str> = raw
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|o| !o.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let origins = if configured.is_empty() {
        DEFAULT_CORS_ORIGINS.to_vec()
    } else {
        configured
    };

    origins
        .into_iter()
        .filter_map(|origin| match HeaderValue::from_str(origin) {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!("ignoring invalid CORS origin {origin:?}: {e}");
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(v: Vec<HeaderValue>) -> Vec<String> {
        v.into_iter()
            .map(|h| h.to_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn unset_or_blank_uses_the_defaults() {
        let defaults: Vec<String> = DEFAULT_CORS_ORIGINS.iter().map(|s| s.to_string()).collect();
        assert_eq!(strs(cors_allowed_origins(None)), defaults);
        assert_eq!(strs(cors_allowed_origins(Some(""))), defaults);
        assert_eq!(strs(cors_allowed_origins(Some(" , ,"))), defaults);
    }

    #[test]
    fn configured_list_replaces_the_defaults() {
        let got = strs(cors_allowed_origins(Some(
            "https://a.example, https://b.example ,",
        )));
        assert_eq!(got, vec!["https://a.example", "https://b.example"]);
    }

    #[test]
    fn invalid_entries_are_skipped_not_fatal() {
        let got = strs(cors_allowed_origins(Some(
            "https://ok.example,bad\u{7f}origin",
        )));
        assert_eq!(got, vec!["https://ok.example"]);
    }
}
