//! API route handlers

pub(crate) mod access;
pub mod audio;
pub mod chat;
pub mod completions;
pub mod decisions;
pub(crate) mod dispatch;
pub mod embeddings;
pub mod events_watch;
pub mod files;
pub mod finalize;
pub mod gateway_json;
pub mod generation;
pub mod helpers;
pub mod images;
pub mod mcp;
pub mod mcp_ws;
pub mod messages;
pub(crate) mod messages_stream;
pub mod models;
pub mod moderations;
pub mod monitor_helpers;
pub mod oauth;
pub mod ocr;
pub mod pipeline;
pub mod rerank;
pub mod responses;
pub mod search;
pub(crate) mod stream_usage;
pub mod systemone;

pub use audio::{audio_speech, audio_transcriptions, audio_translations};
pub use chat::chat_completions;
pub use completions::completions;
pub use embeddings::embeddings;
pub use events_watch::events_watch_handler;
pub use generation::get_generation;
pub use images::{image_edits, image_generations};
pub use mcp::{
    elicitation_response_handler, mcp_gateway_delete_handler, mcp_gateway_get_handler,
    mcp_gateway_handler,
};
pub use mcp_ws::mcp_websocket_handler;
pub use models::{get_model, get_model_pricing, list_models};
pub use moderations::moderations;
pub use oauth::token_endpoint;
pub use responses::create_response;
pub use systemone::systemone;
