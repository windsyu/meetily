# Meetily V1 能力图

**状态** 已确认（2026-12-01）

首版面向用 Mac 现场录音的中英文多人会议。按一路麦克风收录全场声音来验收，覆盖同一场会议中不同发言人使用不同语言、同一发言人切换语言的情况。

| 模块 ID | 职责 | 依赖 |
| --- | --- | --- |
| [`asr-adapters`](SPEC-asr-adapters.md) | 首接 Groq `whisper-large-v3`，输出统一识别结果。换模型走配置，接新协议新增并注册 Adapter。 | — |
| `live-transcription` | 录音时逐段显示所选模型实际返回的文字，保留中英文原文，并保存每段在录音中的起止时间。 | `asr-adapters` |
| `speaker-attribution` | 会后按录音时间为稿件标注发言人。同一人切换语言时沿用同一标签，例如「发言人 A」。归属不清的段落标为「待确认」。 | `live-transcription` |
| `transcript-export` | 导出带时间戳、发言人标签和正文的统一稿件。更换 ASR 后仍使用同一格式。 | `speaker-attribution` |

**开发顺序** `asr-adapters` → `live-transcription` → `speaker-attribution` → `transcript-export`

稿件拟用 Markdown。用户补上真实姓名后，手动把稿件交给 Codex，由它结合项目资料按发言人整理观点、决议和行动项。自动调用 Codex CLI 留到后续版本。
