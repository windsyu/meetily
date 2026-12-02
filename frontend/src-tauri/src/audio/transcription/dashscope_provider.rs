use super::provider::{TranscriptionError, TRANSCRIPTION_SAMPLE_RATE};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{net::TcpStream, time::timeout};
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest,
    http::{header::AUTHORIZATION, HeaderValue},
    Error as WebSocketError, Message,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use uuid::Uuid;

pub(super) const DASHSCOPE_PROVIDER: &str = "dashscope";
pub(super) const DASHSCOPE_MODEL: &str = "qwen-audio-3.1-asr-flash-streaming";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const SUPPORTED_LANGUAGE_HINTS: &[&str] = &[
    "zh", "en", "ja", "ko", "vi", "th", "id", "ms", "tl", "hi", "ar", "fr", "de", "es", "pt", "ru",
    "it", "nl", "sv", "da", "fi", "no", "el", "pl", "cs", "hu", "ro", "bg", "hr", "sk",
];

#[derive(Clone)]
pub(crate) struct DashscopeProvider {
    endpoint: String,
    authorization: HeaderValue,
}

impl DashscopeProvider {
    pub(super) fn new(workspace_id: &str, api_key: &str) -> Result<Self, TranscriptionError> {
        Self::at_endpoint(workspace_endpoint(workspace_id)?, api_key)
    }

    pub(super) fn at_endpoint(endpoint: String, api_key: &str) -> Result<Self, TranscriptionError> {
        let api_key = api_key.trim();
        if api_key.is_empty() {
            return Err(TranscriptionError::Configuration(
                "请输入百炼 API Key".into(),
            ));
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {api_key}"))
            .map_err(|_| TranscriptionError::Configuration("百炼 API Key 格式不正确".into()))?;
        authorization.set_sensitive(true);
        Ok(Self {
            endpoint,
            authorization,
        })
    }

    pub(super) async fn connect(&self) -> Result<DashscopeConnection, TranscriptionError> {
        let mut request = self
            .endpoint
            .as_str()
            .into_client_request()
            .map_err(|_| TranscriptionError::Configuration("无效的百炼连接地址".into()))?;
        request
            .headers_mut()
            .insert(AUTHORIZATION, self.authorization.clone());
        let (socket, _) = timeout(REQUEST_TIMEOUT, tokio_tungstenite::connect_async(request))
            .await
            .map_err(|_| TranscriptionError::Timeout)?
            .map_err(socket_error)?;
        Ok(DashscopeConnection { socket })
    }
}

pub(super) fn workspace_endpoint(workspace_id: &str) -> Result<String, TranscriptionError> {
    let workspace_id = workspace_id.trim();
    if workspace_id.is_empty()
        || workspace_id.len() > 63
        || workspace_id.starts_with('-')
        || workspace_id.ends_with('-')
        || !workspace_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(TranscriptionError::Configuration(
            "请输入有效的北京百炼 Workspace ID".into(),
        ));
    }
    Ok(format!(
        "wss://{workspace_id}.cn-beijing.maas.aliyuncs.com/api-ws/v1/inference"
    ))
}

pub(super) struct DashscopeConnection {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

#[derive(Deserialize)]
pub(super) struct DashscopeSentence {
    #[serde(default)]
    pub(super) sentence_id: u64,
    #[serde(default)]
    pub(super) text: String,
    pub(super) begin_time: Option<i64>,
    pub(super) end_time: Option<i64>,
    #[serde(default)]
    pub(super) sentence_end: bool,
    #[serde(default)]
    heartbeat: bool,
}

pub(super) enum DashscopeEvent {
    Started,
    Sentence(DashscopeSentence),
    Finished,
}

#[derive(Deserialize)]
struct EventHeader {
    task_id: String,
    event: String,
    error_code: Option<String>,
    error_message: Option<String>,
}

#[derive(Deserialize)]
struct WireEvent {
    header: EventHeader,
    #[serde(default)]
    payload: Value,
}

impl DashscopeConnection {
    pub(super) async fn start(
        &mut self,
        language: Option<&str>,
    ) -> Result<String, TranscriptionError> {
        let task_id = Uuid::new_v4().simple().to_string();
        let mut parameters = json!({"format": "pcm", "sample_rate": TRANSCRIPTION_SAMPLE_RATE});
        if let Some(language) =
            language.filter(|language| SUPPORTED_LANGUAGE_HINTS.contains(language))
        {
            parameters["language_hints"] = json!([language]);
        }
        self.command(
            "run-task",
            &task_id,
            json!({
                "task_group": "audio",
                "task": "asr",
                "function": "recognition",
                "model": DASHSCOPE_MODEL,
                "parameters": parameters,
                "input": {}
            }),
        )
        .await?;
        match timeout(REQUEST_TIMEOUT, self.receive(&task_id)).await {
            Ok(Ok(DashscopeEvent::Started)) => Ok(task_id),
            Ok(Ok(_)) => Err(TranscriptionError::InvalidResponse),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(TranscriptionError::Timeout),
        }
    }

    pub(super) async fn send_audio(&mut self, samples: &[f32]) -> Result<(), TranscriptionError> {
        let pcm: Vec<u8> = samples
            .iter()
            .flat_map(|sample| {
                let scaled = (sample * 32768.0).clamp(-32768.0, 32767.0);
                (scaled.round() as i16).to_le_bytes()
            })
            .collect();
        self.send(Message::Binary(pcm.into())).await
    }

    pub(super) async fn finish(&mut self, task_id: &str) -> Result<(), TranscriptionError> {
        self.command("finish-task", task_id, json!({"input": {}}))
            .await
    }

    pub(super) async fn receive(
        &mut self,
        task_id: &str,
    ) -> Result<DashscopeEvent, TranscriptionError> {
        loop {
            let message = self
                .socket
                .next()
                .await
                .ok_or(TranscriptionError::Network)?
                .map_err(socket_error)?;
            let Message::Text(text) = message else {
                if message.is_close() {
                    return Err(TranscriptionError::Network);
                }
                continue;
            };
            let event: WireEvent =
                serde_json::from_str(&text).map_err(|_| TranscriptionError::InvalidResponse)?;
            if event.header.task_id != task_id {
                continue;
            }
            match event.header.event.as_str() {
                "task-started" => return Ok(DashscopeEvent::Started),
                "task-finished" => return Ok(DashscopeEvent::Finished),
                "task-failed" => return Err(task_error(event.header)),
                "result-generated" => {
                    let sentence: DashscopeSentence =
                        serde_json::from_value(event.payload["output"]["sentence"].clone())
                            .map_err(|_| TranscriptionError::InvalidResponse)?;
                    if sentence.heartbeat || sentence.text.trim().is_empty() {
                        continue;
                    }
                    if sentence.sentence_id == 0 {
                        return Err(TranscriptionError::InvalidResponse);
                    }
                    return Ok(DashscopeEvent::Sentence(sentence));
                }
                _ => {}
            }
        }
    }

    async fn command(
        &mut self,
        action: &str,
        task_id: &str,
        payload: Value,
    ) -> Result<(), TranscriptionError> {
        self.send(Message::Text(
            json!({
                "header": {"action": action, "task_id": task_id, "streaming": "duplex"},
                "payload": payload
            })
            .to_string()
            .into(),
        ))
        .await
    }

    async fn send(&mut self, message: Message) -> Result<(), TranscriptionError> {
        timeout(REQUEST_TIMEOUT, self.socket.send(message))
            .await
            .map_err(|_| TranscriptionError::Timeout)?
            .map_err(socket_error)
    }
}

fn socket_error(error: WebSocketError) -> TranscriptionError {
    if let WebSocketError::Http(response) = error {
        match response.status().as_u16() {
            401 | 403 => return TranscriptionError::Authentication,
            429 => return TranscriptionError::RateLimited,
            408 | 504 => return TranscriptionError::Timeout,
            _ => {}
        }
    }
    TranscriptionError::Network
}

fn task_error(header: EventHeader) -> TranscriptionError {
    let description = format!(
        "{} {}",
        header.error_code.unwrap_or_default(),
        header.error_message.unwrap_or_default()
    )
    .to_ascii_lowercase();
    if description.contains("rate_limit")
        || description.contains("throttl")
        || description.contains("too_many_requests")
        || description.contains("rate limit")
    {
        TranscriptionError::RateLimited
    } else if description.contains("timeout") {
        TranscriptionError::Timeout
    } else if description.contains("auth")
        || description.contains("api key")
        || description.contains("apikey")
    {
        TranscriptionError::Authentication
    } else {
        TranscriptionError::EngineFailed("百炼流式识别任务失败".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{
        accept_hdr_async,
        tungstenite::{handshake::server::Response, Message},
    };

    #[tokio::test]
    async fn receives_interim_results_before_finish_and_drains_final_sentence() {
        let result = timeout(Duration::from_secs(3), exchange_with_server()).await;
        assert!(result.is_ok(), "WebSocket test did not complete");
    }

    async fn exchange_with_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let check = |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                         response| {
                assert_eq!(request.headers()["authorization"], "Bearer fixture-key");
                Ok(response)
            };
            let mut socket = accept_hdr_async(stream, check).await.unwrap();
            let request = socket.next().await.unwrap().unwrap();
            let request: Value = serde_json::from_str(request.to_text().unwrap()).unwrap();
            let task_id = request["header"]["task_id"].clone();
            assert_eq!(request["header"]["action"], "run-task");
            assert_eq!(request["payload"]["model"], DASHSCOPE_MODEL);
            assert_eq!(
                request["payload"]["parameters"],
                json!({
                    "format": "pcm",
                    "sample_rate": 16000
                })
            );
            socket
                .send(Message::Text(
                    json!({
                        "header": {"task_id": task_id, "event": "task-started"},
                        "payload": {}
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
            for text in ["今天", "今天推 staging"] {
                let frame = socket.next().await.unwrap().unwrap();
                assert_eq!(&frame.into_data()[..], &[255, 127, 0, 128, 0, 0]);
                socket
                    .send(Message::Text(
                        json!({
                            "header": {"task_id": task_id, "event": "result-generated"},
                            "payload": {"output": {"sentence": {
                                "sentence_id": 1, "text": text, "begin_time": 0,
                                "end_time": null, "sentence_end": false
                            }}}
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .unwrap();
            }
            let request = socket.next().await.unwrap().unwrap();
            let request: Value = serde_json::from_str(request.to_text().unwrap()).unwrap();
            assert_eq!(request["header"]["action"], "finish-task");
            assert_eq!(request["header"]["task_id"], task_id);
            socket
                .send(Message::Text(
                    json!({
                        "header": {"task_id": task_id, "event": "result-generated"},
                        "payload": {"output": {"sentence": {
                            "sentence_id": 1, "text": "今天推 staging。", "begin_time": 0,
                            "end_time": 1, "sentence_end": true
                        }}}
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
            socket
                .send(Message::Text(
                    json!({
                        "header": {"task_id": task_id, "event": "task-finished"},
                        "payload": {}
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
        });

        let provider = DashscopeProvider::at_endpoint(endpoint, "fixture-key").unwrap();
        let mut connection = provider.connect().await.unwrap();
        let task_id = connection.start(None).await.unwrap();
        for expected in ["今天", "今天推 staging"] {
            connection.send_audio(&[1.0, -1.0, 0.0]).await.unwrap();
            let DashscopeEvent::Sentence(sentence) = connection.receive(&task_id).await.unwrap()
            else {
                panic!("expected an interim sentence");
            };
            assert_eq!(sentence.text, expected);
            assert!(!sentence.sentence_end);
        }
        connection.finish(&task_id).await.unwrap();
        let DashscopeEvent::Sentence(sentence) = connection.receive(&task_id).await.unwrap() else {
            panic!("expected the final sentence");
        };
        assert!(sentence.sentence_end);
        assert_eq!(sentence.text, "今天推 staging。");
        assert!(matches!(
            connection.receive(&task_id).await.unwrap(),
            DashscopeEvent::Finished
        ));
        server.await.unwrap();
    }

    #[test]
    fn invalid_workspace_cannot_change_the_credential_destination() {
        assert!(workspace_endpoint("llm-fixture")
            .unwrap()
            .starts_with("wss://llm-fixture.cn-beijing."));
        for workspace in ["", "host.example", "other/path", "host@other", "-workspace"] {
            assert!(workspace_endpoint(workspace).is_err());
        }
    }

    #[tokio::test]
    async fn handshake_failure_does_not_expose_response_bodies() {
        for (status, expected) in [
            (401, TranscriptionError::Authentication),
            (403, TranscriptionError::Authentication),
            (429, TranscriptionError::RateLimited),
            (504, TranscriptionError::Timeout),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let provider = DashscopeProvider::at_endpoint(
                format!("ws://{}", listener.local_addr().unwrap()),
                "fixture-key",
            )
            .unwrap();
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let result = accept_hdr_async(stream, |_: &_, _: Response| {
                    Err(Response::builder()
                        .status(status)
                        .body(Some("private fixture body".into()))
                        .unwrap())
                })
                .await;
                assert!(result.is_err());
            });
            assert!(matches!(provider.connect().await, Err(error) if error == expected));
            server.await.unwrap();
        }
    }

    #[tokio::test]
    #[ignore = "requires authorized Bailian credentials and synthetic PCM"]
    async fn live_bailian_protocol() {
        let workspace =
            std::env::var("DASHSCOPE_WORKSPACE_ID").expect("DASHSCOPE_WORKSPACE_ID is required");
        let key = std::env::var("DASHSCOPE_API_KEY").expect("DASHSCOPE_API_KEY is required");
        let pcm_path = std::env::var_os("MEETILY_BAILIAN_TEST_PCM")
            .expect("MEETILY_BAILIAN_TEST_PCM is required");
        let pcm = std::fs::read(pcm_path).expect("read synthetic mono PCM");
        assert!(pcm.len() >= 3 * 2 * TRANSCRIPTION_SAMPLE_RATE as usize && pcm.len() % 2 == 0);
        let samples: Vec<f32> = pcm
            .chunks_exact(2)
            .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]) as f32 / 32768.0)
            .collect();
        let provider = DashscopeProvider::new(&workspace, &key).unwrap();
        let mut connection = provider.connect().await.unwrap();
        let task_id = connection.start(None).await.unwrap();
        let start = tokio::time::Instant::now();
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        let mut frames = samples.chunks((TRANSCRIPTION_SAMPLE_RATE / 10) as usize);
        let mut interim_count = 0;
        let mut revisions = 0;
        let mut previous_interim = None;
        let mut final_sentences = Vec::new();
        let mut first_interim_ms = None;
        loop {
            tokio::select! {
                _ = tick.tick() => match frames.next() {
                    Some(frame) => connection.send_audio(frame).await.unwrap(),
                    None => break,
                },
                event = connection.receive(&task_id) => match event.unwrap() {
                    DashscopeEvent::Sentence(sentence) if !sentence.sentence_end => {
                        interim_count += 1;
                        first_interim_ms.get_or_insert(start.elapsed().as_millis());
                        if previous_interim.as_ref().is_some_and(|previous: &DashscopeSentence| {
                            previous.sentence_id == sentence.sentence_id && previous.text != sentence.text
                        }) {
                            revisions += 1;
                        }
                        previous_interim = Some(sentence);
                    }
                    DashscopeEvent::Sentence(sentence) => final_sentences.push(sentence),
                    _ => panic!("unexpected live event"),
                }
            }
        }
        let finals_before_finish = final_sentences.len();
        connection.finish(&task_id).await.unwrap();
        let mut first_tail_ms = None;
        let finish_time = tokio::time::Instant::now();
        timeout(REQUEST_TIMEOUT, async {
            loop {
                match connection.receive(&task_id).await.unwrap() {
                    DashscopeEvent::Finished => break,
                    DashscopeEvent::Sentence(sentence) if sentence.sentence_end => {
                        first_tail_ms.get_or_insert(finish_time.elapsed().as_millis());
                        final_sentences.push(sentence);
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        assert!(interim_count >= 2 && revisions > 0 && !final_sentences.is_empty());
        assert!(final_sentences.iter().all(|sentence| {
            sentence
                .begin_time
                .zip(sentence.end_time)
                .is_some_and(|(begin, end)| end > begin)
        }));
        let final_count = final_sentences.len();
        let final_text = final_sentences
            .iter()
            .fold(String::new(), |mut text, sentence| {
                text.push_str(&sentence.text.to_lowercase());
                text.push(' ');
                text
            });
        let reference = std::env::var("MEETILY_BAILIAN_TEST_KEYWORDS").unwrap_or_default();
        let keywords: Vec<_> = reference
            .split('|')
            .filter(|keyword| !keyword.is_empty())
            .collect();
        let matched_keywords = keywords
            .iter()
            .filter(|keyword| final_text.contains(&keyword.to_lowercase()))
            .count();
        println!(
            "Bailian protocol passed: first_interim_ms={first_interim_ms:?}, revisions={revisions}, final_count={final_count}, finals_after_finish={}, first_tail_ms={first_tail_ms:?}, keywords={matched_keywords}/{}",
            final_count - finals_before_finish,
            keywords.len(),
        );
    }
}
