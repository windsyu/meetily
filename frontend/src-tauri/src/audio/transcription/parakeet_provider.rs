// audio/transcription/parakeet_provider.rs
//
// Parakeet transcription provider implementation.

use super::provider::{
    TranscriptResult, TranscriptionError, TranscriptionProvider, TRANSCRIPTION_SAMPLE_RATE,
};
use async_trait::async_trait;
use std::sync::Arc;

/// Parakeet transcription provider (wraps ParakeetEngine)
pub struct ParakeetProvider {
    engine: Arc<crate::parakeet_engine::ParakeetEngine>,
    model: String,
}

impl ParakeetProvider {
    pub fn new(engine: Arc<crate::parakeet_engine::ParakeetEngine>, model: String) -> Self {
        Self { engine, model }
    }
}

#[async_trait]
impl TranscriptionProvider for ParakeetProvider {
    async fn transcribe(
        &self,
        audio: Vec<f32>,
        _language: Option<String>,
    ) -> std::result::Result<TranscriptResult, TranscriptionError> {
        let duration_seconds = audio.len() as f64 / f64::from(TRANSCRIPTION_SAMPLE_RATE);
        match self.engine.transcribe_audio(audio).await {
            Ok(text) => Ok(TranscriptResult::from_chunk(
                self.provider_name(),
                self.model.clone(),
                text,
                duration_seconds,
            )),
            Err(e) => Err(TranscriptionError::EngineFailed(e.to_string())),
        }
    }

    async fn is_model_loaded(&self) -> bool {
        self.engine.get_current_model().await.as_deref() == Some(self.model.as_str())
    }

    async fn get_current_model(&self) -> Option<String> {
        Some(self.model.clone())
    }

    fn provider_name(&self) -> &'static str {
        "parakeet"
    }

    async fn unload_model(&self) {
        if self.is_model_loaded().await {
            self.engine.unload_model().await;
        }
    }
}
