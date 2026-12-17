use sea_orm::FromJsonQueryResult;
use serde::{Deserialize, Serialize};

use crate::error::AppError;

pub const FISH_AUDIO_CAPABILITY: &str = "tts.fishaudios2";

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize, FromJsonQueryResult)]
#[serde(deny_unknown_fields)]
pub struct FishAudioOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_tokens_before_end: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec_context_frames: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_decode_stride: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_file: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trim_silence: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normalize: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dynamic_normalize: Option<bool>,
}

impl FishAudioOptions {
    pub fn validate(&self) -> Result<(), AppError> {
        let max_tokens = self.max_tokens.unwrap_or(1024);
        for (field, value, min, max) in [
            ("max_tokens", self.max_tokens, 1, 1024),
            (
                "min_tokens_before_end",
                self.min_tokens_before_end,
                0,
                max_tokens,
            ),
            ("top_k", self.top_k, 0, i32::MAX as u32),
            ("threads", self.threads, 0, 256),
            ("codec_context_frames", self.codec_context_frames, 0, 1024),
            ("stream_decode_stride", self.stream_decode_stride, 0, 1024),
        ] {
            if value.is_some_and(|v| !(min..=max).contains(&v)) {
                return Err(AppError::BadRequest(format!(
                    "{field} must be an integer between {min} and {max}"
                )));
            }
        }
        for (field, value, max) in [
            ("temperature", self.temperature, 10.0),
            ("top_p", self.top_p, 1.0),
        ] {
            if value.is_some_and(|v| !(0.0..=max).contains(&v)) {
                return Err(AppError::BadRequest(format!(
                    "{field} must be a number between 0 and {max}"
                )));
            }
        }
        if self.stream_file == Some(true)
            && [self.trim_silence, self.normalize, self.dynamic_normalize].contains(&Some(true))
        {
            return Err(AppError::BadRequest(
                "stream_file cannot be combined with trimming or normalization".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub struct ReferencePrompt<'a> {
    pub reference_audio: &'a str,
    pub reference_text: &'a str,
}

#[derive(Serialize)]
pub struct TtsPayload<'a> {
    pub model: &'a str,
    pub voice: &'a str,
    pub input: &'a str,
    #[serde(flatten)]
    pub fishaudios2: Option<&'a FishAudioOptions>,
    #[serde(flatten)]
    pub reference: Option<ReferencePrompt<'a>>,
}
