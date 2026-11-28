//! Pure MiniMax H3 logic: resolution, timing, token math, settings, scene inputs and shot prompts. No IO.

pub mod abspath;
pub mod chunk_plan;
pub mod continuity;
pub mod error;
pub mod fresh_context;
pub mod overlay_layers;
pub mod prompt;
pub mod pyjson;
pub mod pyval;
pub mod refmod;
pub mod refpack;
pub mod resolution;
pub mod scene;
pub mod scene_card;
pub mod scene_defaults;
pub mod seedance;
pub mod settings;
pub mod speaking;
pub mod story;
pub mod style;
pub mod theatrical;
pub mod tiles;
pub mod lyric_scenes;
pub mod timed_lines;
pub mod timeline;
pub mod timeline_markers;
pub mod timing;
pub mod tokens;

pub use error::CoreError;
