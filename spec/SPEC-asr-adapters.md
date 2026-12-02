# Meetily 可插拔 ASR 规格 — V1

**状态** 已通过评审（2026-12-01）

**模块** [`asr-adapters`](capability-map.md)

## 目标

让 Mac 现场录音可以选用 Groq `whisper-large-v3` 识别中英文对话。用户能通过转写配置切换同一协议下的模型。新的 ASR 协议通过新增并注册 Adapter 接入，会中界面和会后稿从统一结果取文本，Codex 以会后稿为输入。

## 首版假设

- 每场录音使用开录时确定的 ASR 配置。设置变更在下一场生效。
- 中英文混说场景使用自动语言识别。验收覆盖一路麦克风收录的多人对话，包括同一发言人在同一句中混用中英文。

## 配置与 Adapter 注册

- 通过现有转写设置保存 `provider`、`model` 和提供方凭据。Groq 的首个配置为 `provider=groq`、`model=whisper-large-v3`，凭据复用 `transcript_settings` 的 `groqApiKey`。仅修改模型时沿用已保存的凭据。摘要配置独立于转写配置。
- 由 `provider` 查找注册项，由 Adapter 使用 `model`。注册项提供相应的配置校验、凭据读取和 Adapter 创建能力。新协议的传输与响应解析留在 Adapter 内。设置入口、录音预检和转写 worker 使用同一套注册与解析规则。
- 开录预检和该场转写使用同一份已解析的配置。用户明确选用 Groq 后，界面标明这是云端 ASR，原生层将收到的语音片段发给 Groq。Groq 的预检至少校验提供方已注册、模型 ID 和凭据已填写，适用于尚未下载本地模型的 Mac。
- Mac 首次启动可跳过本地转写模型下载，完成权限设置后在「设置 → 转写」配置 Groq。
- 已选配置无效、配置读取失败或选定服务失败时，返回对应错误，以所选提供方为准。转写配置尚未创建时，沿用现有的默认 Parakeet 路径。

## 统一识别结果

Adapter 异步接收现有 VAD 转写路径提供的 `16 kHz` 单声道音频块，输入采样为 `f32`。语言提示为可选项。

| 字段 | 语义 |
| --- | --- |
| `provider`、`model` | 本次请求实际使用的提供方和模型。 |
| `text`、`segments` | 模型实际返回的正文及按起始时间排序的转写段。每段包含 `text`、`start_seconds`、`end_seconds` 和 `timing_source`。保留模型返回的中英文内容、大小写和标点。 |
| `start_seconds`、`end_seconds` | 相对输入音频块起点的秒数。有效区间满足 `0 ≤ start_seconds < end_seconds ≤ 音频块时长`。有模型分段时间时使用该时间。只有正文或分段时间不可用时，保留正文并采用整个音频块的区间。 |
| `timing_source` | `provider_segment` 表示模型提供的分段时间，`input_chunk` 表示整个音频块的区间。 |
| `confidence`、`is_partial` | 沿用现有语义。置信度在提供方未给出时为空。Groq 的一次文件请求完成后返回完整结果。 |

`live-transcription` 用录音时间轴将区间转换为现有的 `audio_start_time` 和 `audio_end_time`，并保留时间来源供发言人标注使用。例如音频块在录音第 `12.0` 秒开始，模型返回相对区间 `[0.5, 2.0]`，对应录音区间 `[12.5, 14.0]`。

合法的空识别结果返回空正文和空段列表。响应无法解码、正文结构无效、凭据无效、限流、网络失败和超时返回可区分的错误。网络请求设有限超时，在原生转写任务中异步完成。单次云端识别失败交给转写调用方处理，录音继续保存。

## Groq 请求

Groq Adapter 将音频块作为 `16 kHz` 单声道 WAV，通过 `multipart/form-data` 调用 `POST https://api.groq.com/openai/v1/audio/transcriptions`。请求使用配置中的 `model` 和 Groq Bearer 凭据，设置 `response_format=verbose_json` 及 `timestamp_granularities[]=segment`。自动识别时省略 `language`，显式单语提示使用相应的语言代码。响应分段正文使用 `segments[].text`。 [Groq Speech to Text](https://console.groq.com/docs/speech-to-text)

## 技术栈与代码约定

使用仓库现有的 Rust 2021、Tokio、Tauri 2 和 `reqwest` 0.11 multipart 客户端。转写设置和开录入口使用 Next.js 14、React 18 和 pnpm 9.15.9。

现有 [TranscriptionProvider](../frontend/src-tauri/src/audio/transcription/provider.rs) 定义异步转写边界。复用 `TranscriptResult` 和 `TranscriptionError`，按 Rust 约定使用 `snake_case` 字段与函数和 `UpperCamelCase` 类型。

```rust
async fn transcribe(
    &self,
    audio: Vec<f32>,
    language: Option<String>,
) -> std::result::Result<TranscriptResult, TranscriptionError>;
```

| 位置 | 职责 |
| --- | --- |
| [原生转写模块](../frontend/src-tauri/src/audio/transcription) | Adapter、统一结果、注册、模型解析与 worker。原生单元测试放在对应模块内。 |
| [Tauri API](../frontend/src-tauri/src/api/api.rs) 和[设置仓库](../frontend/src-tauri/src/database/repositories/setting.rs) | 现有转写配置命令与持久化。 |
| [侧栏设置](../frontend/src/components/Sidebar/index.tsx) 和[开录入口](../frontend/src/hooks/useRecordingStart.ts) | 提供方和模型选择，录音启动前的就绪检查。 |

## 开发与验证命令

桌面命令先完成 [构建指南中的 sidecar 准备](../docs/BUILDING.md#first-run-sidecar-setup)。

| 用途 | 运行目录 | 命令 |
| --- | --- | --- |
| 安装依赖 | `frontend/` | `pnpm install --frozen-lockfile` |
| 转写模块测试 | 仓库根目录 | `cargo test --locked -p meetily --lib audio::transcription::` |
| 音频回归测试 | 仓库根目录 | `cargo test --locked -p meetily --lib audio::` |
| Rust 格式检查 | 仓库根目录 | `cargo fmt --check -p meetily` |
| 前端 lint | `frontend/` | `pnpm run lint` |
| Mac 实机开发 | `frontend/` | `pnpm run tauri:dev` |
| 桌面构建 | `frontend/` | `pnpm run tauri:build` |

## 测试策略与验收

| 层级 | 验收条件 |
| --- | --- |
| 配置与注册测试 | 保存 Groq 配置后，开录预检和 worker 解析到同一个 Adapter、模型和凭据。仅变更模型，下一场请求携带新模型 ID，当前场保留开录时的配置。新增测试 Adapter 并注册后，由相同转写入口拿到统一结果，无需修改调用方。 |
| 模拟 HTTP 测试 | 校验模型 ID、WAV 输入、自动识别时的 `language` 处理和分段参数。模拟返回中英混说、单字回答和多个转写段，验证结果保留正文及时间。覆盖合法空结果、只有正文的回退、无效区间和无法解码的响应。 |
| 错误与回归测试 | 覆盖未注册提供方、缺少凭据、无效凭据、限流和超时。选定 Groq 的错误应明确可见，调用仍归属于 Groq。确认本地 Whisper 和 Parakeet 仍能从原入口录音转写。 |
| Mac Tauri 实机验收 | 从录音按钮开录，使用一路麦克风和两名说话人，选定 Groq `whisper-large-v3`。按中文、英文、同一句内中英混说三个场景，事先为每种涉及的语言选定至少一个关键词。检查 Groq 返回对应语言的关键词及有效分段时间，核对统一结果保留实际返回的原文。用模拟响应验证文本传递是否精确，用实录记录模型识别的错漏。 |

自动化测试使用模拟 HTTP 和合成样本。实机验收用事先编写的测试对话。

## 边界

- **始终** 使用现有的 VAD 语音分流和录音保存路径，保留采样率转换以及停录时的 drain 和 flush。
- **先确认** 数据库结构、公开 Tauri 命令或事件契约、音频发送范围的变更。
- **禁止** 在日志、诊断事件或转写稿中写入凭据，或在日志和诊断事件中附带录音及转写正文。

## 后续模块与延期项

界面逐段刷新、切片策略和可见延迟由 `live-transcription` 规格定义。发言人标注和文件格式分别由 `speaker-attribution`、`transcript-export` 定义。接入 Codex 的首版流程为手动交接稿件，自动调用 Codex CLI 延期。

## 待确认事项

实机验收暂以三个语言场景的关键词和分段时间为通过条件，并记录其余错漏。若首版需要覆盖特定项目术语，可在评审时加入测试对话。
