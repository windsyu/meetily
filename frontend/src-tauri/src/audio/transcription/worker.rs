// audio/transcription/worker.rs
//
// Parallel transcription worker pool and chunk processing logic.

use super::engine::PreparedAdapter;
use super::provider::{
    TimingSource, TranscriptResult, TranscriptionError, TranscriptionProvider,
    TRANSCRIPTION_SAMPLE_RATE,
};
use crate::audio::pipeline::TranscriptionReceiver;
use crate::audio::recording_saver::{RecordingTranscripts, TranscriptSegment};
use crate::audio::AudioChunk;
use log::{debug, error, info, warn};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Runtime};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

// Sequence counter for transcript updates
pub(super) static SEQUENCE_COUNTER: AtomicU64 = AtomicU64::new(0);

// Speech detection flag - reset per recording session
pub(super) static SPEECH_DETECTED_EMITTED: AtomicBool = AtomicBool::new(false);

/// Reset the speech detected flag for a new recording session
pub fn reset_speech_detected_flag() {
    SPEECH_DETECTED_EMITTED.store(false, Ordering::SeqCst);
}

/// Returns true if the transcript text is non-trivial and should be emitted.
/// Filters empty/whitespace-only text; no confidence gating is applied.
fn should_emit_transcript(text: &str) -> bool {
    !text.trim().is_empty()
}

#[derive(Default)]
struct WorkerLogStats {
    queued: u64,
    completed: u64,
    emitted: u64,
    empty: u64,
    too_short: u64,
    failed: u64,
    model_not_loaded_failures: u64,
    engine_failures: u64,
    unsupported_language_failures: u64,
    speech_detected_emit_failures: u64,
    transcript_update_emit_failures: u64,
    max_queue_depth: u64,
    total_processing_duration: Duration,
    confidence_total: f64,
    confidence_count: u64,
}

enum WorkerFailureCategory {
    ModelNotLoaded,
    EngineFailed,
    UnsupportedLanguage,
    SpeechDetectedEmit,
    TranscriptUpdateEmit,
}

impl WorkerLogStats {
    fn record_failure(&mut self, category: WorkerFailureCategory) {
        self.failed += 1;
        match category {
            WorkerFailureCategory::ModelNotLoaded => self.model_not_loaded_failures += 1,
            WorkerFailureCategory::EngineFailed => self.engine_failures += 1,
            WorkerFailureCategory::UnsupportedLanguage => self.unsupported_language_failures += 1,
            WorkerFailureCategory::SpeechDetectedEmit => self.speech_detected_emit_failures += 1,
            WorkerFailureCategory::TranscriptUpdateEmit => {
                self.transcript_update_emit_failures += 1
            }
        }
    }

    fn snapshot_and_reset(&mut self) -> Self {
        std::mem::take(self)
    }
}

fn emit_worker_log_snapshot(stats: WorkerLogStats, final_summary: bool) {
    let confidence_average = if stats.confidence_count == 0 {
        0.0
    } else {
        stats.confidence_total / stats.confidence_count as f64
    };

    if final_summary {
        info!(
            "transcription worker final summary queued={} completed={} emitted={} empty={} too_short={} failed={} model_not_loaded_failures={} engine_failures={} unsupported_language_failures={} speech_detected_emit_failures={} transcript_update_emit_failures={} max_queue_depth={} processing_ms={} confidence_average={:.2} confidence_count={}",
            stats.queued,
            stats.completed,
            stats.emitted,
            stats.empty,
            stats.too_short,
            stats.failed,
            stats.model_not_loaded_failures,
            stats.engine_failures,
            stats.unsupported_language_failures,
            stats.speech_detected_emit_failures,
            stats.transcript_update_emit_failures,
            stats.max_queue_depth,
            stats.total_processing_duration.as_millis(),
            confidence_average,
            stats.confidence_count
        );
        if stats.failed > 0 {
            warn!(
                "transcription worker final failures={} model_not_loaded_failures={} engine_failures={} unsupported_language_failures={} speech_detected_emit_failures={} transcript_update_emit_failures={} queued={} completed={}",
                stats.failed,
                stats.model_not_loaded_failures,
                stats.engine_failures,
                stats.unsupported_language_failures,
                stats.speech_detected_emit_failures,
                stats.transcript_update_emit_failures,
                stats.queued,
                stats.completed
            );
        }
    } else if stats.failed > 0 {
        warn!(
            "transcription worker summary queued={} completed={} emitted={} empty={} too_short={} failed={} model_not_loaded_failures={} engine_failures={} unsupported_language_failures={} speech_detected_emit_failures={} transcript_update_emit_failures={} max_queue_depth={} processing_ms={} confidence_average={:.2} confidence_count={}",
            stats.queued,
            stats.completed,
            stats.emitted,
            stats.empty,
            stats.too_short,
            stats.failed,
            stats.model_not_loaded_failures,
            stats.engine_failures,
            stats.unsupported_language_failures,
            stats.speech_detected_emit_failures,
            stats.transcript_update_emit_failures,
            stats.max_queue_depth,
            stats.total_processing_duration.as_millis(),
            confidence_average,
            stats.confidence_count
        );
    } else {
        debug!(
            "transcription worker summary queued={} completed={} emitted={} empty={} too_short={} failed={} model_not_loaded_failures={} engine_failures={} unsupported_language_failures={} speech_detected_emit_failures={} transcript_update_emit_failures={} max_queue_depth={} processing_ms={} confidence_average={:.2} confidence_count={}",
            stats.queued,
            stats.completed,
            stats.emitted,
            stats.empty,
            stats.too_short,
            stats.failed,
            stats.model_not_loaded_failures,
            stats.engine_failures,
            stats.unsupported_language_failures,
            stats.speech_detected_emit_failures,
            stats.transcript_update_emit_failures,
            stats.max_queue_depth,
            stats.total_processing_duration.as_millis(),
            confidence_average,
            stats.confidence_count
        );
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TranscriptUpdate {
    pub text: String,
    pub timestamp: String, // Wall-clock time for reference (e.g., "14:30:05")
    pub source: String,
    pub sequence_id: u64,
    pub chunk_start_time: f64, // Legacy field, kept for compatibility
    pub is_partial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    // NEW: Recording-relative timestamps for playback sync
    pub audio_start_time: f64, // Seconds from recording start (e.g., 125.3)
    pub audio_end_time: f64,   // Seconds from recording start (e.g., 128.6)
    pub duration: f64,         // Segment duration in seconds (e.g., 3.3)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_source: Option<TimingSource>,
}

pub struct TranscriptionTask {
    pub(crate) adapter: PreparedAdapter,
    worker: JoinHandle<()>,
    cancel: CancellationToken,
}

impl TranscriptionTask {
    pub(crate) async fn drain(&mut self, wait: Duration) -> Result<(), String> {
        match tokio::time::timeout(wait, &mut self.worker).await {
            Ok(result) => result.map_err(|error| error.to_string()),
            Err(_) => {
                self.cancel.cancel();
                (&mut self.worker)
                    .await
                    .map_err(|error| error.to_string())?;
                Err("Transcription drain timed out; remaining requests were cancelled".into())
            }
        }
    }
}

impl Drop for TranscriptionTask {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.worker.abort();
    }
}

// NOTE: get_transcript_history and get_recording_meeting_name functions
// have been moved to recording_commands.rs where they have access to RECORDING_MANAGER

/// Optimized parallel transcription task ensuring ZERO chunk loss
pub(in crate::audio) fn start_transcription_task<R: Runtime>(
    app: AppHandle<R>,
    receiver: TranscriptionReceiver,
    adapter: PreparedAdapter,
    transcripts: RecordingTranscripts,
    recording_id: String,
    wait_for_start: oneshot::Receiver<()>,
) -> TranscriptionTask {
    match (receiver, adapter) {
        (TranscriptionReceiver::Segments(receiver), PreparedAdapter::Segmented(adapter)) => {
            start_segmented_worker(
                app,
                receiver,
                adapter,
                transcripts,
                recording_id,
                wait_for_start,
            )
        }
        (
            TranscriptionReceiver::Stream { receiver, overflow },
            PreparedAdapter::Streaming(provider),
        ) => {
            let cancel = CancellationToken::new();
            let worker_provider = provider.clone();
            let worker_cancel = cancel.clone();
            let language = crate::get_language_preference_internal();
            let worker = tokio::spawn(async move {
                if wait_for_start.await.is_ok() {
                    super::streaming_worker::run(
                        app,
                        worker_provider,
                        receiver,
                        transcripts,
                        worker_cancel,
                        overflow,
                        language,
                        recording_id,
                    )
                    .await;
                }
            });
            TranscriptionTask {
                adapter: PreparedAdapter::Streaming(provider),
                worker,
                cancel,
            }
        }
        _ => unreachable!("transcription input must match the prepared adapter"),
    }
}

fn start_segmented_worker<R: Runtime>(
    app: AppHandle<R>,
    transcription_receiver: tokio::sync::mpsc::UnboundedReceiver<AudioChunk>,
    adapter: Arc<dyn TranscriptionProvider>,
    transcripts: RecordingTranscripts,
    recording_id: String,
    wait_for_start: oneshot::Receiver<()>,
) -> TranscriptionTask {
    let cancel = CancellationToken::new();
    let worker_cancel = cancel.clone();
    let worker_adapter = Arc::clone(&adapter);
    let language = crate::get_language_preference_internal();
    let worker = tokio::spawn(async move {
        if wait_for_start.await.is_err() {
            return;
        }
        info!(
            "Starting transcription worker for {}",
            worker_adapter.provider_name()
        );

        const NUM_WORKERS: usize = 1;
        let (work_sender, work_receiver) = tokio::sync::mpsc::unbounded_channel::<AudioChunk>();
        let work_receiver = Arc::new(tokio::sync::Mutex::new(work_receiver));
        let chunks_queued = Arc::new(AtomicU64::new(0));
        let chunks_completed = Arc::new(AtomicU64::new(0));
        let mut workers = JoinSet::new();

        for worker_id in 0..NUM_WORKERS {
            let adapter = Arc::clone(&worker_adapter);
            let language = language.clone();
            let cancel = worker_cancel.clone();
            let app_clone = app.clone();
            let work_receiver_clone = work_receiver.clone();
            let chunks_completed_clone = chunks_completed.clone();
            let chunks_queued_clone = chunks_queued.clone();
            let transcripts = transcripts.clone();
            let recording_id = recording_id.clone();

            workers.spawn(async move {
                let mut stats = WorkerLogStats::default();
                let mut last_summary = Instant::now();

                while let Some(chunk) = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => None,
                    chunk = async {
                        let mut receiver = work_receiver_clone.lock().await;
                        receiver.recv().await
                    } => chunk,
                } {
                    stats.queued += 1;
                    let queued = chunks_queued_clone.load(Ordering::SeqCst);
                    let completed_before = chunks_completed_clone.load(Ordering::SeqCst);
                    stats.max_queue_depth = stats
                        .max_queue_depth
                        .max(queued.saturating_sub(completed_before));

                    let chunk_timestamp = chunk.timestamp;
                    let chunk_duration = chunk.data.len() as f64 / chunk.sample_rate as f64;
                    let processing_started = Instant::now();

                    let result = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => break,
                        result = async {
                            if !adapter.is_model_loaded().await {
                                return Err(TranscriptionError::ModelNotLoaded);
                            }
                            transcribe_chunk(adapter.as_ref(), chunk, language.clone()).await
                        } => result,
                    };

                    match result {
                        Ok(result) => {
                            if let Some(confidence) = result.confidence {
                                stats.confidence_total += confidence as f64;
                                stats.confidence_count += 1;
                            }

                            if should_emit_transcript(&result.text) {
                                if SPEECH_DETECTED_EMITTED
                                    .compare_exchange(
                                        false,
                                        true,
                                        Ordering::SeqCst,
                                        Ordering::SeqCst,
                                    )
                                    .is_ok()
                                    && app_clone
                                        .emit(
                                            "speech-detected",
                                            serde_json::json!({
                                                "message": "Speech activity detected"
                                            }),
                                        )
                                        .is_err()
                                {
                                    stats.record_failure(WorkerFailureCategory::SpeechDetectedEmit);
                                }

                                let sequence_id = SEQUENCE_COUNTER.fetch_add(1, Ordering::SeqCst);
                                let update = TranscriptUpdate {
                                    text: result.text,
                                    timestamp: format_current_timestamp(),
                                    source: "Audio".to_string(),
                                    sequence_id,
                                    chunk_start_time: chunk_timestamp,
                                    is_partial: result.is_partial,
                                    confidence: Some(result.confidence.unwrap_or(0.85)),
                                    audio_start_time: chunk_timestamp,
                                    audio_end_time: chunk_timestamp + chunk_duration,
                                    duration: chunk_duration,
                                    recording_id: Some(recording_id.clone()),
                                    draft_id: None,
                                    timing_source: None,
                                };

                                if app_clone.emit("transcript-update", &update).is_ok() {
                                    stats.emitted += 1;
                                } else {
                                    stats.record_failure(WorkerFailureCategory::TranscriptUpdateEmit);
                                }

                                transcripts
                                    .persist(TranscriptSegment {
                                        id: format!("seg_{sequence_id}"),
                                        text: update.text,
                                        audio_start_time: update.audio_start_time,
                                        audio_end_time: update.audio_end_time,
                                        duration: update.duration,
                                        display_time: update.timestamp,
                                        confidence: update.confidence,
                                        sequence_id,
                                        timing_source: None,
                                    })
                                    .await;
                            } else {
                                stats.empty += 1;
                            }
                        }
                        Err(TranscriptionError::AudioTooShort { .. }) => {
                            stats.too_short += 1;
                        }
                        Err(error @ TranscriptionError::ModelNotLoaded) => {
                            stats.record_failure(WorkerFailureCategory::ModelNotLoaded);
                            emit_transcription_failure(&app_clone, &error);
                        }
                        Err(error @ TranscriptionError::UnsupportedLanguage(_)) => {
                            stats.record_failure(WorkerFailureCategory::UnsupportedLanguage);
                            emit_transcription_failure(&app_clone, &error);
                        }
                        Err(error) => {
                            stats.record_failure(WorkerFailureCategory::EngineFailed);
                            emit_transcription_failure(&app_clone, &error);
                        }
                    }

                    stats.total_processing_duration += processing_started.elapsed();
                    stats.completed += 1;
                    let completed = chunks_completed_clone.fetch_add(1, Ordering::SeqCst) + 1;
                    let progress_percentage = if queued > 0 {
                        (completed as f64 / queued as f64 * 100.0) as u32
                    } else {
                        100
                    };
                    let _ = app_clone.emit("transcription-progress", serde_json::json!({
                        "worker_id": worker_id,
                        "chunks_completed": completed,
                        "chunks_queued": queued,
                        "progress_percentage": progress_percentage,
                        "message": format!("Worker {} processing... ({}/{})", worker_id, completed, queued)
                    }));

                    if last_summary.elapsed() >= Duration::from_secs(60) {
                        emit_worker_log_snapshot(stats.snapshot_and_reset(), false);
                        last_summary = Instant::now();
                    }
                }

                emit_worker_log_snapshot(stats.snapshot_and_reset(), true);
            });
        }

        let mut receiver = transcription_receiver;
        while let Some(chunk) = tokio::select! {
            biased;
            _ = worker_cancel.cancelled() => None,
            chunk = receiver.recv() => chunk,
        } {
            chunks_queued.fetch_add(1, Ordering::SeqCst);
            if work_sender.send(chunk).is_err() {
                error!("Failed to send transcription chunk to worker");
                break;
            }
        }
        drop(work_sender);

        let total_chunks_queued = chunks_queued.load(Ordering::SeqCst);
        let _ = app.emit("transcription-queue-complete", serde_json::json!({
            "total_chunks": total_chunks_queued,
            "message": format!("{} chunks queued for processing - waiting for completion", total_chunks_queued)
        }));

        while let Some(result) = workers.join_next().await {
            if result.is_err() {
                error!("Transcription worker panicked");
            }
        }

        const MAX_VERIFICATION_ATTEMPTS: u32 = 10;
        for _ in 0..MAX_VERIFICATION_ATTEMPTS {
            if worker_cancel.is_cancelled() {
                break;
            }
            if chunks_queued.load(Ordering::SeqCst) == chunks_completed.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let final_queued = chunks_queued.load(Ordering::SeqCst);
        let final_completed = chunks_completed.load(Ordering::SeqCst);
        if final_queued != final_completed {
            error!(
                "Transcription chunk loss detected queued={} completed={}",
                final_queued, final_completed
            );
            let _ = app.emit(
                "transcript-chunk-loss-detected",
                serde_json::json!({
                    "chunks_queued": final_queued,
                    "chunks_completed": final_completed,
                    "chunks_lost": final_queued - final_completed,
                    "message": "Some transcript chunks may have been lost during shutdown"
                }),
            );
        }

        info!(
            "Transcription worker task completed queued={} completed={}",
            final_queued, final_completed
        );
    });
    TranscriptionTask {
        adapter: PreparedAdapter::Segmented(adapter),
        worker,
        cancel,
    }
}

pub(super) fn emit_transcription_failure<R: Runtime>(
    app: &AppHandle<R>,
    error: &TranscriptionError,
) {
    let message = error.to_string();
    let _ = app.emit("transcription-warning", &message);
    let _ = app.emit(
        "transcription-error",
        serde_json::json!({
            "error": message,
            "userMessage": format!("Transcription failed: {message}"),
            "actionable": false,
            "phase": "active"
        }),
    );
}

async fn transcribe_chunk(
    adapter: &dyn TranscriptionProvider,
    chunk: AudioChunk,
    language: Option<String>,
) -> Result<TranscriptResult, TranscriptionError> {
    let speech_samples = if chunk.sample_rate != TRANSCRIPTION_SAMPLE_RATE {
        crate::audio::audio_processing::resample_audio(
            &chunk.data,
            chunk.sample_rate,
            TRANSCRIPTION_SAMPLE_RATE,
        )
    } else {
        chunk.data
    };

    if speech_samples.is_empty() {
        return Err(TranscriptionError::AudioTooShort {
            samples: 0,
            minimum: 1600,
        });
    }

    adapter.transcribe(speech_samples, language).await
}

/// Format current timestamp (wall-clock time)
pub(super) fn format_current_timestamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();

    let hours = (now.as_secs() / 3600) % 24;
    let minutes = (now.as_secs() / 60) % 60;
    let seconds = now.as_secs() % 60;

    format!("{:02}:{:02}:{:02}", hours, minutes, seconds)
}

/// Format recording-relative time as [MM:SS]
#[allow(dead_code)]
fn format_recording_time(seconds: f64) -> String {
    let total_seconds = seconds.floor() as u64;
    let minutes = total_seconds / 60;
    let secs = total_seconds % 60;

    format!("[{:02}:{:02}]", minutes, secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_short_acknowledgements() {
        assert!(should_emit_transcript("Yes"));
        assert!(should_emit_transcript("ok"));
        assert!(should_emit_transcript("好"));
    }

    #[test]
    fn drops_empty_and_whitespace_only() {
        assert!(!should_emit_transcript(""));
        assert!(!should_emit_transcript("   "));
    }

    #[test]
    fn diagnostic_counts_are_reset_after_each_snapshot() {
        let mut stats = WorkerLogStats::default();
        for category in [
            WorkerFailureCategory::ModelNotLoaded,
            WorkerFailureCategory::EngineFailed,
            WorkerFailureCategory::UnsupportedLanguage,
            WorkerFailureCategory::SpeechDetectedEmit,
            WorkerFailureCategory::TranscriptUpdateEmit,
        ] {
            stats.record_failure(category);
        }
        let snapshot = stats.snapshot_and_reset();
        assert_eq!(snapshot.failed, 5);
        assert_eq!(snapshot.model_not_loaded_failures, 1);
        assert_eq!(snapshot.engine_failures, 1);
        assert_eq!(snapshot.unsupported_language_failures, 1);
        assert_eq!(snapshot.speech_detected_emit_failures, 1);
        assert_eq!(snapshot.transcript_update_emit_failures, 1);
        assert_eq!(stats.failed, 0);
        assert_eq!(stats.model_not_loaded_failures, 0);
        assert_eq!(stats.engine_failures, 0);
        assert_eq!(stats.unsupported_language_failures, 0);
        assert_eq!(stats.speech_detected_emit_failures, 0);
        assert_eq!(stats.transcript_update_emit_failures, 0);
    }

    #[tokio::test]
    async fn drain_cancels_and_joins_the_worker_on_timeout() {
        let cancel = CancellationToken::new();
        let worker_cancel = cancel.clone();
        let (finished, mut completed) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn(async move {
            worker_cancel.cancelled().await;
            finished.send(()).unwrap();
        });
        let adapter = crate::audio::transcription::groq_provider::GroqProvider::new(
            "fixture-model".into(),
            "fixture-key",
        )
        .unwrap();
        let mut task = TranscriptionTask {
            adapter: PreparedAdapter::Segmented(Arc::new(adapter)),
            worker,
            cancel,
        };

        assert!(task.drain(Duration::from_millis(5)).await.is_err());
        assert!(task.worker.is_finished());
        assert_eq!(completed.try_recv(), Ok(()));
    }
}
