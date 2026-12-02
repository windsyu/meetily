use super::dashscope_provider::{
    DashscopeConnection, DashscopeEvent, DashscopeProvider, DashscopeSentence,
};
use super::provider::{TimingSource, TranscriptionError, TRANSCRIPTION_SAMPLE_RATE};
use super::worker::{
    emit_transcription_failure, format_current_timestamp, TranscriptUpdate, SEQUENCE_COUNTER,
    SPEECH_DETECTED_EMITTED,
};
use crate::audio::recording_saver::{RecordingTranscripts, TranscriptSegment};
use crate::audio::vad::SpeechStreamEvent;
use serde_json::json;
use std::{
    future::{pending, Future},
    sync::atomic::Ordering,
    time::Duration,
};
use tauri::{AppHandle, Emitter, Runtime};
use tokio::{
    sync::mpsc,
    time::{sleep_until, Instant},
};
use tokio_util::sync::CancellationToken;

const FINISH_TIMEOUT: Duration = Duration::from_secs(8);

pub(super) async fn run<R: Runtime>(
    app: AppHandle<R>,
    provider: DashscopeProvider,
    mut receiver: mpsc::Receiver<SpeechStreamEvent>,
    transcripts: RecordingTranscripts,
    cancel: CancellationToken,
    overflow: CancellationToken,
    language: Option<String>,
    recording_id: String,
) {
    let writer = SentenceWriter {
        app,
        transcripts,
        recording_id,
    };
    let stop = StreamStop { cancel, overflow };
    let language = language.as_deref();
    let mut connection = None;

    while let Some(event) = stop.next_frame(&mut receiver).await {
        let SpeechStreamEvent::Audio {
            start_sample,
            samples,
        } = event
        else {
            continue;
        };
        let mut input_ended = false;
        let result = async {
            let (mut socket, task_id) = stop
                .wait(open_task(&provider, connection.take(), language))
                .await?;
            let mut task = SpeechTask {
                task_id,
                start_sample,
                sent_samples: 0,
                final_sentence: 0,
            };
            task.send(&stop, &mut socket, start_sample, &samples)
                .await?;
            task.receive(&mut socket, &mut receiver, &stop, &writer, &mut input_ended)
                .await?;
            connection = Some(socket);
            Ok(())
        }
        .await;
        writer.clear_draft();
        if let Err(error) = result {
            if stop.is_stopped() {
                break;
            }
            emit_transcription_failure(&writer.app, &error);
            if matches!(
                error,
                TranscriptionError::Authentication | TranscriptionError::RateLimited
            ) {
                break;
            }
            if !input_ended {
                while matches!(
                    stop.next_frame(&mut receiver).await,
                    Some(SpeechStreamEvent::Audio { .. })
                ) {}
            }
        }
    }

    if stop.is_stopped() {
        let error = if stop.overflow.is_cancelled() {
            TranscriptionError::EngineFailed("百炼转录队列已满，录音继续保存".into())
        } else {
            TranscriptionError::Timeout
        };
        emit_transcription_failure(&writer.app, &error);
    }
}

async fn open_task(
    provider: &DashscopeProvider,
    previous: Option<DashscopeConnection>,
    language: Option<&str>,
) -> Result<(DashscopeConnection, String), TranscriptionError> {
    if let Some(mut socket) = previous {
        match socket.start(language).await {
            Ok(task_id) => return Ok((socket, task_id)),
            Err(TranscriptionError::Network | TranscriptionError::Timeout) => {}
            Err(error) => return Err(error),
        }
    }
    let mut socket = provider.connect().await?;
    let task_id = socket.start(language).await?;
    Ok((socket, task_id))
}

struct StreamStop {
    cancel: CancellationToken,
    overflow: CancellationToken,
}

impl StreamStop {
    fn is_stopped(&self) -> bool {
        self.cancel.is_cancelled() || self.overflow.is_cancelled()
    }

    async fn cancelled(&self) {
        tokio::select! {
            _ = self.cancel.cancelled() => {}
            _ = self.overflow.cancelled() => {}
        }
    }

    async fn next_frame(
        &self,
        frames: &mut mpsc::Receiver<SpeechStreamEvent>,
    ) -> Option<SpeechStreamEvent> {
        tokio::select! {
            biased;
            _ = self.cancelled() => None,
            frame = frames.recv() => frame,
        }
    }

    async fn wait<T>(
        &self,
        operation: impl Future<Output = Result<T, TranscriptionError>>,
    ) -> Result<T, TranscriptionError> {
        tokio::select! {
            biased;
            _ = self.cancelled() => Err(TranscriptionError::Timeout),
            result = operation => result,
        }
    }
}

struct SpeechTask {
    task_id: String,
    start_sample: usize,
    sent_samples: usize,
    final_sentence: u64,
}

impl SpeechTask {
    async fn send(
        &mut self,
        stop: &StreamStop,
        socket: &mut DashscopeConnection,
        start_sample: usize,
        samples: &[f32],
    ) -> Result<(), TranscriptionError> {
        if start_sample != self.start_sample + self.sent_samples {
            return Err(TranscriptionError::EngineFailed(
                "百炼收到不连续的语音帧".into(),
            ));
        }
        stop.wait(socket.send_audio(samples)).await?;
        self.sent_samples += samples.len();
        Ok(())
    }

    async fn receive<R: Runtime>(
        &mut self,
        socket: &mut DashscopeConnection,
        receiver: &mut mpsc::Receiver<SpeechStreamEvent>,
        stop: &StreamStop,
        writer: &SentenceWriter<R>,
        input_ended: &mut bool,
    ) -> Result<(), TranscriptionError> {
        let mut finish_by = None;
        loop {
            tokio::select! {
                biased;
                _ = stop.cancelled() => return Err(TranscriptionError::Timeout),
                _ = async {
                    match finish_by {
                        Some(deadline) => sleep_until(deadline).await,
                        None => pending::<()>().await,
                    }
                } => return Err(TranscriptionError::Timeout),
                event = socket.receive(&self.task_id) => match event? {
                    DashscopeEvent::Sentence(sentence) if self.accept(&sentence) => {
                        writer.publish(self, sentence).await;
                    }
                    DashscopeEvent::Finished if *input_ended => return Ok(()),
                    DashscopeEvent::Finished => return Err(TranscriptionError::InvalidResponse),
                    _ => {}
                },
                frame = receiver.recv(), if !*input_ended => {
                    match frame {
                        Some(SpeechStreamEvent::Audio { start_sample, samples }) => {
                            self.send(stop, socket, start_sample, &samples).await?;
                        }
                        _ => {
                            *input_ended = true;
                            stop.wait(socket.finish(&self.task_id)).await?;
                            finish_by = Some(Instant::now() + FINISH_TIMEOUT);
                        }
                    }
                }
            }
        }
    }

    fn accept(&mut self, sentence: &DashscopeSentence) -> bool {
        if sentence.sentence_id <= self.final_sentence {
            return false;
        }
        if sentence.sentence_end {
            self.final_sentence = sentence.sentence_id;
        }
        true
    }

    fn bounds(&self, begin_time: Option<i64>, end_time: Option<i64>) -> (f64, f64, TimingSource) {
        let rate = f64::from(TRANSCRIPTION_SAMPLE_RATE);
        let start = self.start_sample as f64 / rate;
        let duration = self.sent_samples as f64 / rate;
        if let Some((begin, end)) = begin_time.zip(end_time) {
            let end_seconds = end as f64 / 1000.0;
            if 0 <= begin && begin < end && end_seconds <= duration {
                return (
                    start + begin as f64 / 1000.0,
                    start + end_seconds,
                    TimingSource::ProviderSegment,
                );
            }
        }
        (start, start + duration, TimingSource::InputChunk)
    }
}

struct SentenceWriter<R: Runtime> {
    app: AppHandle<R>,
    transcripts: RecordingTranscripts,
    recording_id: String,
}

impl<R: Runtime> SentenceWriter<R> {
    fn clear_draft(&self) {
        let _ = self.app.emit(
            "transcript-draft-update",
            json!({
                "status": "clear",
                "recording_id": self.recording_id,
            }),
        );
    }

    async fn publish(&self, task: &SpeechTask, sentence: DashscopeSentence) {
        if !SPEECH_DETECTED_EMITTED.swap(true, Ordering::SeqCst) {
            let _ = self.app.emit(
                "speech-detected",
                json!({"message": "Speech activity detected"}),
            );
        }
        let draft_id = format!("{}:{}", task.task_id, sentence.sentence_id);
        if !sentence.sentence_end {
            let _ = self.app.emit(
                "transcript-draft-update",
                json!({
                    "status": "updated",
                    "recording_id": self.recording_id,
                    "draft_id": draft_id,
                    "text": sentence.text,
                }),
            );
            return;
        }
        let (audio_start_time, audio_end_time, timing_source) =
            task.bounds(sentence.begin_time, sentence.end_time);
        let sequence_id = SEQUENCE_COUNTER.fetch_add(1, Ordering::SeqCst);
        let update = TranscriptUpdate {
            text: sentence.text,
            timestamp: format_current_timestamp(),
            source: "Audio".into(),
            sequence_id,
            chunk_start_time: audio_start_time,
            is_partial: false,
            confidence: None,
            audio_start_time,
            audio_end_time,
            duration: audio_end_time - audio_start_time,
            recording_id: Some(self.recording_id.clone()),
            draft_id: Some(draft_id),
            timing_source: Some(timing_source),
        };
        let _ = self.app.emit("transcript-update", &update);
        self.transcripts
            .persist(TranscriptSegment {
                id: format!("seg_{sequence_id}"),
                text: update.text,
                audio_start_time,
                audio_end_time,
                duration: update.duration,
                display_time: update.timestamp,
                confidence: update.confidence,
                sequence_id,
                timing_source: Some(timing_source),
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio::{net::TcpListener, time::timeout};
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    #[test]
    fn timestamps_follow_task_audio_and_preserve_fallback_source() {
        let task = SpeechTask {
            task_id: "test-task".into(),
            start_sample: 12 * 16_000,
            sent_samples: 3 * 16_000,
            final_sentence: 0,
        };
        assert_eq!(
            task.bounds(Some(500), Some(2000)),
            (12.5, 14.0, TimingSource::ProviderSegment)
        );
        assert_eq!(
            task.bounds(Some(500), Some(3001)),
            (12.0, 15.0, TimingSource::InputChunk)
        );
        assert_eq!(
            task.bounds(None, None),
            (12.0, 15.0, TimingSource::InputChunk)
        );
    }

    #[test]
    fn a_new_task_can_finalize_the_same_sentence_number_again() {
        let mut task = SpeechTask {
            task_id: "first".into(),
            start_sample: 0,
            sent_samples: 16_000,
            final_sentence: 0,
        };
        let mut sentence = serde_json::from_value::<DashscopeSentence>(json!({
            "sentence_id": 1, "text": "fixture", "sentence_end": false,
        }))
        .unwrap();
        assert!(task.accept(&sentence));
        assert!(task.accept(&sentence));
        sentence.sentence_end = true;
        assert!(task.accept(&sentence));
        assert!(!task.accept(&sentence));
        sentence.sentence_end = false;
        assert!(!task.accept(&sentence));

        let mut resumed = SpeechTask {
            task_id: "resumed".into(),
            start_sample: 96_000,
            sent_samples: 16_000,
            final_sentence: 0,
        };
        sentence.sentence_end = true;
        assert!(resumed.accept(&sentence));
        assert_eq!(
            resumed.bounds(Some(200), Some(900)),
            (6.2, 6.9, TimingSource::ProviderSegment)
        );
    }

    #[tokio::test]
    async fn a_new_speech_task_reconnects_after_the_server_closes_the_socket() {
        timeout(Duration::from_secs(3), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let provider = DashscopeProvider::at_endpoint(
                format!("ws://{}", listener.local_addr().unwrap()),
                "fixture-key",
            )
            .unwrap();
            let server = tokio::spawn(async move {
                for attempt in 0..2 {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut socket = accept_async(stream).await.unwrap();
                    let request = socket.next().await.unwrap().unwrap();
                    let request: serde_json::Value =
                        serde_json::from_str(request.to_text().unwrap()).unwrap();
                    assert_eq!(request["header"]["action"], "run-task");
                    assert_eq!(
                        request["payload"]["parameters"]["language_hints"],
                        json!(["zh"])
                    );
                    let task_id = &request["header"]["task_id"];
                    socket
                        .send(Message::Text(
                            json!({
                                "header": {"task_id": task_id, "event": "task-started"}
                            })
                            .to_string()
                            .into(),
                        ))
                        .await
                        .unwrap();
                    if attempt == 0 {
                        let finish = socket.next().await.unwrap().unwrap();
                        let finish: serde_json::Value =
                            serde_json::from_str(finish.to_text().unwrap()).unwrap();
                        assert_eq!(finish["header"]["action"], "finish-task");
                        socket
                            .send(Message::Text(
                                json!({
                                    "header": {"task_id": task_id, "event": "task-finished"}
                                })
                                .to_string()
                                .into(),
                            ))
                            .await
                            .unwrap();
                        socket.close(None).await.unwrap();
                    }
                }
            });

            let (mut first, first_id) = open_task(&provider, None, Some("zh")).await.unwrap();
            first.finish(&first_id).await.unwrap();
            assert!(matches!(
                first.receive(&first_id).await.unwrap(),
                DashscopeEvent::Finished
            ));
            let (_resumed, resumed_id) =
                open_task(&provider, Some(first), Some("zh")).await.unwrap();
            assert_ne!(first_id, resumed_id);
            server.await.unwrap();
        })
        .await
        .unwrap();
    }
}
