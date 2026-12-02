// audio/transcription/mod.rs
//
// Transcription module: Provider abstraction, engine management, and worker pool.

pub mod engine;
pub mod groq_provider;
pub mod parakeet_provider;
pub mod provider;
pub mod whisper_provider;
pub mod worker;

// Re-export commonly used types
pub use engine::prepare_transcription;
pub(crate) use engine::{
    default_transcript_config, load_transcript_config, registered_provider, store_transcript_config,
};
pub use parakeet_provider::ParakeetProvider;
pub use provider::{TranscriptResult, TranscriptionError, TranscriptionProvider};
pub use whisper_provider::WhisperProvider;
pub(super) use worker::start_transcription_task;
pub use worker::{reset_speech_detected_flag, TranscriptUpdate, TranscriptionTask};
