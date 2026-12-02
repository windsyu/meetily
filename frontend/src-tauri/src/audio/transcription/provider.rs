// audio/transcription/provider.rs
//
// Defines the unified TranscriptionProvider trait and common types for all
// transcription engines (Whisper, Parakeet, future providers).

use async_trait::async_trait;

pub const TRANSCRIPTION_SAMPLE_RATE: u32 = 16_000;

// ============================================================================
// TRANSCRIPTION PROVIDER TRAIT & ERROR TYPES
// ============================================================================

/// Granular error types for transcription operations
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptionError {
    ModelNotLoaded,
    AudioTooShort { samples: usize, minimum: usize },
    Configuration(String),
    Authentication,
    RateLimited,
    Network,
    Timeout,
    InvalidResponse,
    EngineFailed(String),
    UnsupportedLanguage(String),
}

impl std::fmt::Display for TranscriptionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ModelNotLoaded => write!(f, "No transcription model is loaded"),
            Self::AudioTooShort { samples, minimum } => write!(
                f,
                "Audio too short: {} samples (minimum {})",
                samples, minimum
            ),
            Self::Configuration(message) => f.write_str(message),
            Self::Authentication => f.write_str("Transcription service rejected the API key"),
            Self::RateLimited => f.write_str("Transcription service rate limit reached"),
            Self::Network => f.write_str("Could not reach the transcription service"),
            Self::Timeout => f.write_str("Transcription service request timed out"),
            Self::InvalidResponse => {
                f.write_str("Transcription service returned an invalid response")
            }
            Self::EngineFailed(msg) => write!(f, "Transcription engine failed: {}", msg),
            Self::UnsupportedLanguage(lang) => {
                write!(f, "Language '{}' is not supported by this provider", lang)
            }
        }
    }
}

impl std::error::Error for TranscriptionError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingSource {
    ProviderSegment,
    InputChunk,
}

#[derive(Debug, Clone)]
pub struct TranscriptSegment {
    pub text: String,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub timing_source: TimingSource,
}

/// Unified transcription result across all providers
#[derive(Debug, Clone)]
pub struct TranscriptResult {
    pub provider: &'static str,
    pub model: String,
    pub text: String,
    pub segments: Vec<TranscriptSegment>,
    pub confidence: Option<f32>, // None if provider doesn't support confidence scores
    pub is_partial: bool,
}

impl TranscriptResult {
    pub fn from_chunk(
        provider: &'static str,
        model: String,
        text: String,
        duration_seconds: f64,
    ) -> Self {
        let (text, segments) = if text.trim().is_empty() {
            (String::new(), Vec::new())
        } else {
            let segment = TranscriptSegment {
                text: text.clone(),
                start_seconds: 0.0,
                end_seconds: duration_seconds,
                timing_source: TimingSource::InputChunk,
            };
            (text, vec![segment])
        };
        Self {
            provider,
            model,
            text,
            segments,
            confidence: None,
            is_partial: false,
        }
    }
}

/// Trait for transcription providers (Whisper, Parakeet, future providers)
#[async_trait]
pub trait TranscriptionProvider: Send + Sync {
    /// Transcribe audio samples to text
    ///
    /// # Arguments
    /// * `audio` - Audio samples (16kHz mono, f32 format)
    /// * `language` - Optional language hint (e.g., "en", "es", "fr")
    ///
    /// # Returns
    /// * `TranscriptResult` with text, optional confidence, and partial flag
    async fn transcribe(
        &self,
        audio: Vec<f32>,
        language: Option<String>,
    ) -> std::result::Result<TranscriptResult, TranscriptionError>;

    /// Check if a model is currently loaded
    async fn is_model_loaded(&self) -> bool;

    /// Get the name of the currently loaded model
    async fn get_current_model(&self) -> Option<String>;

    /// Get the provider name (for logging/debugging)
    fn provider_name(&self) -> &'static str;

    async fn unload_model(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_without_provider_timestamps_retains_plain_text_and_input_bounds() {
        let result = TranscriptResult::from_chunk(
            "parakeet",
            "fixture-model".to_string(),
            " 好，release checklist. ".to_string(),
            2.5,
        );

        assert_eq!(result.provider, "parakeet");
        assert_eq!(result.model, "fixture-model");
        assert_eq!(result.text, " 好，release checklist. ");
        assert_eq!(result.segments.len(), 1);
        let segment = &result.segments[0];
        assert_eq!(segment.text, result.text);
        assert_eq!(segment.start_seconds, 0.0);
        assert_eq!(segment.end_seconds, 2.5);
        assert_eq!(segment.timing_source, TimingSource::InputChunk);
        assert_eq!(result.confidence, None);
        assert!(!result.is_partial);
    }

    #[test]
    fn blank_result_has_no_segments() {
        let result = TranscriptResult::from_chunk(
            "parakeet",
            "fixture-model".to_string(),
            "  ".to_string(),
            1.0,
        );

        assert!(result.text.is_empty());
        assert!(result.segments.is_empty());
    }
}
