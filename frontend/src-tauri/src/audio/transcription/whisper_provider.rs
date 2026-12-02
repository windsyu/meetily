// audio/transcription/whisper_provider.rs
//
// Whisper transcription provider implementation.

use super::provider::{
    TranscriptResult, TranscriptionError, TranscriptionProvider, TRANSCRIPTION_SAMPLE_RATE,
};
use async_trait::async_trait;
use std::sync::Arc;

/// Whisper transcription provider (wraps WhisperEngine)
pub struct WhisperProvider {
    engine: Arc<crate::whisper_engine::WhisperEngine>,
    model: String,
}

impl WhisperProvider {
    pub fn new(engine: Arc<crate::whisper_engine::WhisperEngine>, model: String) -> Self {
        Self { engine, model }
    }
}

#[async_trait]
impl TranscriptionProvider for WhisperProvider {
    async fn transcribe(
        &self,
        audio: Vec<f32>,
        language: Option<String>,
    ) -> std::result::Result<TranscriptResult, TranscriptionError> {
        let duration_seconds = audio.len() as f64 / f64::from(TRANSCRIPTION_SAMPLE_RATE);
        match self
            .engine
            .transcribe_audio_with_confidence(audio, language)
            .await
        {
            Ok((text, confidence, is_partial)) => {
                let mut result = TranscriptResult::from_chunk(
                    self.provider_name(),
                    self.model.clone(),
                    text,
                    duration_seconds,
                );
                result.confidence = Some(confidence);
                result.is_partial = is_partial;
                Ok(result)
            }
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
        "localWhisper"
    }

    async fn unload_model(&self) {
        if self.is_model_loaded().await {
            self.engine.unload_model().await;
        }
    }
}
