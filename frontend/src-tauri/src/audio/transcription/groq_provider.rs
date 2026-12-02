use super::provider::{
    TimingSource, TranscriptResult, TranscriptSegment, TranscriptionError, TranscriptionProvider,
    TRANSCRIPTION_SAMPLE_RATE,
};
use async_trait::async_trait;
use reqwest::header::{HeaderValue, AUTHORIZATION};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use std::time::Duration;

pub(super) const GROQ_PROVIDER: &str = "groq";
const GROQ_ENDPOINT: &str = "https://api.groq.com/openai/v1/audio/transcriptions";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MINIMUM_AUDIO_SAMPLES: usize = TRANSCRIPTION_SAMPLE_RATE as usize / 100;
const MAXIMUM_WAV_BYTES: usize = 25_000_000;
const WAV_HEADER_BYTES: usize = 44;

pub struct GroqProvider {
    client: Client,
    endpoint: String,
    model: String,
    authorization: HeaderValue,
}

impl GroqProvider {
    pub fn new(model: String, api_key: &str) -> Result<Self, TranscriptionError> {
        Self::with_endpoint(model, api_key, GROQ_ENDPOINT.to_string(), REQUEST_TIMEOUT)
    }

    fn with_endpoint(
        model: String,
        api_key: &str,
        endpoint: String,
        timeout: Duration,
    ) -> Result<Self, TranscriptionError> {
        if model.trim().is_empty() || api_key.trim().is_empty() {
            return Err(TranscriptionError::Configuration(
                "Enter a Groq transcription model and API key in Transcription settings".into(),
            ));
        }

        let mut authorization = HeaderValue::from_str(&format!("Bearer {}", api_key.trim()))
            .map_err(|_| TranscriptionError::Configuration("Enter a valid Groq API key".into()))?;
        authorization.set_sensitive(true);

        let client = Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| {
                TranscriptionError::EngineFailed("Could not initialize the Groq HTTP client".into())
            })?;

        Ok(Self {
            client,
            endpoint,
            model,
            authorization,
        })
    }
}

#[async_trait]
impl TranscriptionProvider for GroqProvider {
    async fn transcribe(
        &self,
        audio: Vec<f32>,
        language: Option<String>,
    ) -> Result<TranscriptResult, TranscriptionError> {
        let language = language.as_deref().map(str::trim);
        let language = match language {
            None | Some("" | "auto" | "auto-translate") => None,
            Some(language)
                if language.len() == 2
                    && language.bytes().all(|byte| byte.is_ascii_lowercase()) =>
            {
                Some(language)
            }
            Some(language) => {
                return Err(TranscriptionError::UnsupportedLanguage(
                    language.to_string(),
                ));
            }
        };

        let duration_seconds = audio.len() as f64 / f64::from(TRANSCRIPTION_SAMPLE_RATE);
        let file = Part::bytes(encode_wav(&audio)?)
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(request_error)?;
        let mut form = Form::new()
            .part("file", file)
            .text("model", self.model.clone())
            .text("response_format", "verbose_json")
            .text("timestamp_granularities[]", "segment");
        if let Some(language) = language {
            form = form.text("language", language.to_string());
        }

        let response = self
            .client
            .post(&self.endpoint)
            .header(AUTHORIZATION, self.authorization.clone())
            .multipart(form)
            .send()
            .await
            .map_err(request_error)?;
        if !response.status().is_success() {
            return Err(match response.status() {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    TranscriptionError::Authentication
                }
                StatusCode::TOO_MANY_REQUESTS => TranscriptionError::RateLimited,
                StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => {
                    TranscriptionError::Timeout
                }
                StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND => {
                    TranscriptionError::Configuration(
                        "Groq rejected the request. Check the transcription model ID".into(),
                    )
                }
                status => TranscriptionError::EngineFailed(format!(
                    "Groq returned HTTP {}",
                    status.as_u16()
                )),
            });
        }

        let response: GroqResponse = response.json().await.map_err(request_error)?;
        Ok(response.into_result(self.model.clone(), duration_seconds))
    }

    async fn is_model_loaded(&self) -> bool {
        true
    }

    async fn get_current_model(&self) -> Option<String> {
        Some(self.model.clone())
    }

    fn provider_name(&self) -> &'static str {
        GROQ_PROVIDER
    }
}

fn request_error(error: reqwest::Error) -> TranscriptionError {
    if error.is_timeout() {
        TranscriptionError::Timeout
    } else if error.is_decode() {
        TranscriptionError::InvalidResponse
    } else {
        TranscriptionError::Network
    }
}

#[derive(Deserialize)]
struct GroqResponse {
    text: String,
    #[serde(default)]
    segments: serde_json::Value,
}

#[derive(Deserialize)]
struct GroqSegment {
    text: String,
    start: f64,
    end: f64,
}

impl GroqResponse {
    fn into_result(self, model: String, duration_seconds: f64) -> TranscriptResult {
        let mut result =
            TranscriptResult::from_chunk(GROQ_PROVIDER, model, self.text, duration_seconds);
        if result.text.is_empty() {
            return result;
        }

        if let Ok(segments) = serde_json::from_value::<Vec<GroqSegment>>(self.segments) {
            let timed_segments: Option<Vec<_>> = segments
                .into_iter()
                .filter(|segment| !segment.text.trim().is_empty())
                .map(|segment| {
                    (segment.start >= 0.0
                        && segment.start < segment.end
                        && segment.end <= duration_seconds)
                        .then_some(TranscriptSegment {
                            text: segment.text,
                            start_seconds: segment.start,
                            end_seconds: segment.end,
                            timing_source: TimingSource::ProviderSegment,
                        })
                })
                .collect();
            if let Some(mut timed_segments) = timed_segments.filter(|segments| !segments.is_empty())
            {
                timed_segments
                    .sort_by(|left, right| left.start_seconds.total_cmp(&right.start_seconds));
                result.segments = timed_segments;
            }
        }
        result
    }
}

fn encode_wav(audio: &[f32]) -> Result<Vec<u8>, TranscriptionError> {
    if audio.len() < MINIMUM_AUDIO_SAMPLES {
        return Err(TranscriptionError::AudioTooShort {
            samples: audio.len(),
            minimum: MINIMUM_AUDIO_SAMPLES,
        });
    }
    if audio.len() > (MAXIMUM_WAV_BYTES - WAV_HEADER_BYTES) / 2 {
        return Err(TranscriptionError::EngineFailed(
            "Audio block exceeds Groq's upload limit".into(),
        ));
    }

    let data_bytes = (audio.len() * 2) as u32;
    let mut wav = Vec::with_capacity(WAV_HEADER_BYTES + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&TRANSCRIPTION_SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&(TRANSCRIPTION_SAMPLE_RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for sample in audio {
        wav.extend_from_slice(&((sample * 32_768.0).round() as i16).to_le_bytes());
    }
    Ok(wav)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    async fn mock_endpoint(
        status: &'static str,
        body: &'static str,
        delay: Duration,
    ) -> (String, JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 2048];
            loop {
                let count = stream.read(&mut buffer).await.unwrap();
                assert!(count > 0, "request ended early");
                request.extend_from_slice(&buffer[..count]);
                if let Some(header_end) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                    let headers = std::str::from_utf8(&request[..header_end]).unwrap();
                    let length: usize = headers
                        .lines()
                        .filter_map(|line| line.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("Content-Length"))
                        .unwrap()
                        .1
                        .trim()
                        .parse()
                        .unwrap();
                    if request.len() >= header_end + 4 + length {
                        break;
                    }
                }
            }

            tokio::time::sleep(delay).await;
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            request
        });
        (format!("http://{address}/audio/transcriptions"), server)
    }

    #[tokio::test]
    async fn transcribes_wav_with_configured_model_and_keeps_bilingual_segments() {
        let (endpoint, server) = mock_endpoint(
            "200 OK",
            r#"{"text":"好。 Release checklist.","segments":[{"text":" Release checklist.","start":0.5,"end":1.0},{"text":"好。","start":0.0,"end":0.4}]}"#,
            Duration::ZERO,
        )
        .await;
        let provider = GroqProvider::with_endpoint(
            "configured-model-id".to_string(),
            "fixture-key",
            endpoint,
            Duration::from_secs(5),
        )
        .unwrap();

        let result = provider
            .transcribe(
                vec![0.125; TRANSCRIPTION_SAMPLE_RATE as usize],
                Some("auto-translate".to_string()),
            )
            .await
            .unwrap();
        let request = server.await.unwrap();
        let request_text = String::from_utf8_lossy(&request);
        assert!(request_text.starts_with("POST /audio/transcriptions HTTP/1.1"));
        assert!(request_text
            .to_ascii_lowercase()
            .contains("authorization: bearer fixture-key"));
        assert!(request_text.contains("name=\"model\"\r\n\r\nconfigured-model-id"));
        assert!(request_text.contains("name=\"response_format\"\r\n\r\nverbose_json"));
        assert!(request_text.contains("name=\"timestamp_granularities[]\"\r\n\r\nsegment"));
        assert!(!request_text.contains("name=\"language\""));
        let wav_start = request.windows(4).position(|part| part == b"RIFF").unwrap();
        let wav = &request[wav_start..wav_start + 44];
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(&wav[22..24], &1u16.to_le_bytes());
        assert_eq!(&wav[24..28], &TRANSCRIPTION_SAMPLE_RATE.to_le_bytes());
        assert_eq!(&wav[40..44], &(TRANSCRIPTION_SAMPLE_RATE * 2).to_le_bytes());

        assert_eq!(result.provider, "groq");
        assert_eq!(result.model, "configured-model-id");
        assert_eq!(result.text, "好。 Release checklist.");
        assert_eq!(result.segments[0].text, "好。");
        assert_eq!(
            result.segments[0].timing_source,
            TimingSource::ProviderSegment
        );
        assert_eq!(result.segments[1].text, " Release checklist.");
        assert_eq!(result.segments[1].start_seconds, 0.5);
        assert_eq!(result.segments[1].end_seconds, 1.0);
    }

    #[test]
    fn preserves_text_when_segments_are_missing_or_have_invalid_times() {
        for response in [
            r#"{"text":"可以"}"#,
            r#"{"text":"可以","segments":[{"text":"可以","start":1.0,"end":4.0}]}"#,
            r#"{"text":"可以","segments":[{"text":"可以","start":"unavailable"}]}"#,
        ] {
            let response: GroqResponse = serde_json::from_str(response).unwrap();
            let result = response.into_result("fixture-model".to_string(), 2.0);
            assert_eq!(result.text, "可以");
            assert_eq!(result.segments.len(), 1);
            assert_eq!(result.segments[0].timing_source, TimingSource::InputChunk);
            assert_eq!(result.segments[0].end_seconds, 2.0);
        }
        let response: GroqResponse = serde_json::from_str(r#"{"text":" "}"#).unwrap();
        assert!(response
            .into_result("fixture-model".to_string(), 1.0)
            .segments
            .is_empty());
    }

    #[tokio::test]
    async fn maps_http_and_response_errors_without_returning_the_response_body() {
        for (status, expected) in [
            ("401 Unauthorized", TranscriptionError::Authentication),
            ("429 Too Many Requests", TranscriptionError::RateLimited),
            ("200 OK", TranscriptionError::InvalidResponse),
        ] {
            let (endpoint, server) =
                mock_endpoint(status, "invalid response body", Duration::ZERO).await;
            let provider = GroqProvider::with_endpoint(
                "fixture-model".to_string(),
                "fixture-key",
                endpoint,
                Duration::from_secs(5),
            )
            .unwrap();

            let error = provider
                .transcribe(vec![0.0; 3_200], None)
                .await
                .unwrap_err();
            assert_eq!(error, expected);
            assert!(!error.to_string().contains("invalid response body"));
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn slow_response_returns_a_timeout() {
        let (endpoint, server) =
            mock_endpoint("200 OK", r#"{"text":"ok"}"#, Duration::from_secs(2)).await;
        let provider = GroqProvider::with_endpoint(
            "fixture-model".to_string(),
            "fixture-key",
            endpoint,
            Duration::from_millis(100),
        )
        .unwrap();

        let error = provider
            .transcribe(vec![0.0; 3_200], None)
            .await
            .unwrap_err();
        assert_eq!(error, TranscriptionError::Timeout);
        server.abort();
    }
}
