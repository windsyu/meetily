# Meetily 可插拔 ASR 实施计划

**状态** 已通过评审，代码已实现，待 Mac 实机验收

**依据** [已评审的 `asr-adapters` V1 规格](../spec/SPEC-asr-adapters.md)

## 现有链路

录音的两个原生命令入口先校验模型，worker 启动后再读取设置。停录时也会重新读取设置，用于卸载模型和记录提供方信息。当前前端开录检查只识别本地模型，设置页已有云端字段雏形。 [录音命令](../frontend/src-tauri/src/audio/recording_commands.rs) · [转写 worker](../frontend/src-tauri/src/audio/transcription/worker.rs) · [开录入口](../frontend/src/hooks/useRecordingStart.ts) · [转写设置](../frontend/src/components/TranscriptSettings.tsx)

## 技术决策

- **统一识别边界** 扩展现有 `TranscriptionProvider`、`TranscriptResult` 和 `TranscriptionError`。先让本地 Whisper 和 Parakeet 通过这个边界完成转写，再接 Groq。worker 接收统一结果并沿用现有 `transcript-update` 事件契约。模型分段时间和 `timing_source` 在统一结果中验证，由 `live-transcription` 后续接入录音时间轴。 [提供方接口](../frontend/src-tauri/src/audio/transcription/provider.rs) · [现有本地适配器](../frontend/src-tauri/src/audio/transcription)
- **注册和配置** 在原生转写模块集中注册 `provider` 对应的配置校验、凭据操作和 Adapter 创建方式。沿用 `api_get_transcript_config`、`api_save_transcript_config` 及现有凭据命令。Groq 复用 `transcript_settings.groqApiKey`，同时提交的模型与凭据在同一事务中生效，仅换模型时保留已有凭据。用注册的测试 Adapter 走一遍同样的配置和开录链路，验证扩展协议时调用方无需加分支。 [Tauri 配置命令](../frontend/src-tauri/src/api/api.rs) · [设置仓库](../frontend/src-tauri/src/database/repositories/setting.rs)
- **会话所有权** 两个原生开录入口在引擎生命周期锁下各准备一次 Adapter。设置变更在下一场读取。停录由本场 Adapter 清理，并等待本场 worker 写完已返回的转写。导入和重转写也持有生命周期锁，录音与本地批处理有冲突时返回忙碌提示。 [录音命令](../frontend/src-tauri/src/audio/recording_commands.rs) · [引擎准备](../frontend/src-tauri/src/audio/transcription/engine.rs) · [模型互斥](../frontend/src-tauri/src/audio/common.rs)
- **Groq 传输** 在异步 worker 中使用现有 `reqwest` multipart 客户端，内存编码 WAV。生产请求发送到规格指定的 Groq 端点，模拟测试在本机验证实际请求与响应解析。按规格保留原文及时间，区分空响应、凭据错误、限流和超时。单次请求有截止时间，使用现有转写错误通道报告失败。 [ASR 规格](../spec/SPEC-asr-adapters.md) · [依赖配置](../frontend/src-tauri/Cargo.toml)
- **正常使用入口** 在共用转写设置中提供云端识别选项，默认填入 `whisper-large-v3`。云端表单接受提供方 ID、模型 ID 和凭据，原生注册表判断提供方是否可用。Mac 首次启动可跳过本地 ASR 下载，完成权限设置后在设置里选用云端 ASR。保留本地模型下载提示，云端开录由原生侧判断就绪。设置和录音日志记录操作状态。 [转写设置](../frontend/src/components/TranscriptSettings.tsx) · [首次启动](../frontend/src/components/onboarding/steps/SetupOverviewStep.tsx)

## 开发顺序

```mermaid
flowchart LR
    Contract["统一 ASR 结果"] --> Session["本地录音会话"]
    Contract --> Groq["Groq Adapter"]
    Session --> Settings["配置和录音入口联通"]
    Groq --> Settings
    Settings --> Acceptance["Mac 实录与本地回归"]
```

统一接口确定后，Groq 请求解析与本地会话改造可并行验证，前者使用模拟 HTTP，后者使用现有本地适配器和测试 Adapter。原生配置、两个开录入口和停录收尾按依赖顺序集成，由同一技术负责人检查。

## 风险与验证

| 风险 | 处理和验收 |
| --- | --- |
| 预检、worker 和停录获取不同模型 | 用同一会话实例贯穿三处。测试本场开录后保存下一场配置，并核对实际请求模型与停录清理对象。 |
| 网络变慢拖住停录，或旧任务结果串入下一场 | 保留采集停止、VAD flush、转写队列 drain 和录音保存顺序。在单次请求设置超时。现有停录等待转写的上限为 600 秒，超限时终止本场剩余子任务。用慢响应和紧接着再开录的用例检查隔离与落盘。 |
| 中英原文被过滤，或片段时间无法用于标注 | 用模型返回的单字、中英混说及多段结果覆盖原文和时间来源映射。响应时间不可用时按规格使用输入块区间。用实录核对两个语种的关键词及分段时间。 |
| 配置切到 Groq 影响既有本地路径 | 验证无设置时的默认 Parakeet，以及已有 Whisper／Parakeet 设置下的开录、转写和停录。确认本地批处理入口仍取得本地模型选择，避免把 Groq 模型 ID 交给本地模型加载器。 |

从仓库根目录先运行 `cargo test --locked -p meetily --lib audio::transcription::`，集成后运行 `cargo test --locked -p meetily --lib audio::` 和 `cargo fmt --check -p meetily`。从 `frontend/` 运行 `pnpm run lint`。准备 [sidecar](../docs/BUILDING.md#first-run-sidecar-setup) 后，用 `pnpm run tauri:dev` 做实机验收，并用 `pnpm run tauri:build` 验证桌面构建。

Mac 验收使用可用的 Groq 测试凭据、一路麦克风和两名说话人。按已评审规格走纯中文、纯英文、同一句内中英混说三段预写对话，同时检查应用传递的正文与本次响应一致。记录识别错漏、失败恢复和本地回归结果。
