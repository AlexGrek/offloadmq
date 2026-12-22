pub mod app_settings;
pub mod chat_attachments;
pub mod chats;
pub mod entities;
pub mod generation_parameters;
pub mod image_analysis;
pub mod image_generation;
pub mod image_worker_logs;
pub mod img_utils;
pub mod imggen_capabilities;
pub mod llm_capabilities;
pub mod llm_compare;
pub mod llm_debate;
pub mod migrator;
pub mod movie;
pub mod music_generation;
pub mod nude_detect;
pub mod oauth;
pub mod offload_jobs;
pub mod prompt_placeholders;
pub mod prompts;
pub mod tts;
pub mod users;

use anyhow::Result;
use sea_orm::{Database, DatabaseConnection};
use sea_orm_migration::MigratorTrait;

pub async fn connect(database_url: &str) -> Result<DatabaseConnection> {
    let db = Database::connect(database_url).await?;
    migrator::Migrator::up(&db, None).await?;
    Ok(db)
}

pub mod image_cycles;
pub mod img_model_wars;

pub mod prompt_defaults;
pub mod reverse_exclusions;

pub mod bg_remover;

pub mod image_stash;

pub mod persona_photos;
pub mod personas;

pub mod langgraph;
pub mod worlds;
