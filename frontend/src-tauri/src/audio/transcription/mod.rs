// audio/transcription/mod.rs
//
// Transcription module: Provider abstraction, engine management, and worker pool.

mod dashscope_provider;
pub mod engine;
pub mod groq_provider;
pub mod parakeet_provider;
pub mod provider;
mod streaming_worker;
pub mod whisper_provider;
pub mod worker;

// Re-export commonly used types
pub(crate) use engine::{
    default_transcript_config, load_transcript_config, prepare_transcription,
    public_transcript_config, registered_provider, store_transcript_config, PreparedAdapter,
};
pub use parakeet_provider::ParakeetProvider;
pub use provider::{TranscriptResult, TranscriptionError, TranscriptionProvider};
pub use whisper_provider::WhisperProvider;
pub(super) use worker::start_transcription_task;
pub use worker::{reset_speech_detected_flag, TranscriptUpdate, TranscriptionTask};
