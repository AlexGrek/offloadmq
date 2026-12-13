//! Static guidance for the model — `model_choice_guide`. The text lives in a markdown file
//! next to this module and is compiled into the binary with `include_str!`, so a deploy
//! ships the guide with the code and there is nothing to mount or fetch at runtime.

use serde_json::{Value, json};

use crate::error::AppError;

use super::{super::content::ToolOutput, READ_ONLY, ToolContext, tool};

const MODEL_CHOICE_GUIDE: &str = include_str!("model_choice_guide.md");

const TOOLS: &[&str] = &["model_choice_guide"];

pub fn handles(name: &str) -> bool {
    TOOLS.contains(&name)
}

pub fn definitions() -> Vec<Value> {
    vec![tool(
        "model_choice_guide",
        "Image model choice guide",
        "Read this before picking a model for generate_images. Benchmark-based guide to \
         choosing between imggen.krea2_turbo_no_refine (the recommended default: about 2.35× \
         faster, best for photography, selfies, macro, logos, game assets and art styles) and \
         imggen.krea2_turbo_qwen (Refine: better for abstract emotional concepts, cinematic \
         storytelling and underspecified creative prompts), with per-task results, timings and \
         routing recommendations. Takes no arguments.",
        json!({ "type": "object", "properties": {} }),
        READ_ONLY,
    )]
}

pub async fn call(_ctx: &ToolContext, name: &str, _args: Value) -> Result<ToolOutput, AppError> {
    match name {
        "model_choice_guide" => Ok(ToolOutput::text(MODEL_CHOICE_GUIDE)),
        _ => Err(AppError::BadRequest(format!("unknown tool {name}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guide_is_embedded_and_names_both_models() {
        assert!(MODEL_CHOICE_GUIDE.starts_with("# Model choice guide"));
        assert!(MODEL_CHOICE_GUIDE.contains("imggen.krea2_turbo_no_refine"));
        assert!(MODEL_CHOICE_GUIDE.contains("imggen.krea2_turbo_qwen"));
    }

    #[test]
    fn guide_fits_comfortably_in_a_tool_result() {
        // Claude caps a tool result at ~150k chars; the guide must stay far below that.
        assert!(MODEL_CHOICE_GUIDE.len() < 30_000);
    }
}
