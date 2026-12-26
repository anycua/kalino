# Windows 本地语音与工具

`kalino start` 默认使用 Qwen3-ASR 0.6B。首次选择 1.7B 时会下载约 2.4 GB，包括外置解码权重。两个预设都支持 `--voice-model-dir PATH`，目录需包含 sherpa-onnx 格式的前端、编码器、解码器、配套外置权重和 tokenizer。

```powershell
kalino start --voice-preset qwen3-1.7b --voice-device directml --voice-decoder-device cpu --hotwords GitHub,PowerShell,DirectML
kalino start --voice-preset qwen3-0.6b --threads 6 --no-cua
```

默认 CPU 线程数取逻辑并行度，限制在 4 至 8。设置 `KALINO_VOICE_METRICS=1` 可在标准错误中查看模型实际后端与各阶段耗时。加速后端初始化失败会回退到 CPU。选择 CUDA 需要带 CUDA 特性的构建。

在 `providers.json` 顶层加入以下字段即可保存本机预设。更换模型后重新启动。

```json
{"stt":{"preset":"qwen3-1.7b","device":"directml","decoder_device":"cpu"}}
```

云端会接收每段完整音频和热词。选择前请确认允许发送这些内容。用 `--voice-preset groq` 或 `{"stt":{"preset":"groq"}}` 启用。密钥只放进相应环境变量。

| 预设 | 环境变量 | 默认模型 |
| --- | --- | --- |
| groq | GROQ_API_KEY | whisper-large-v3-turbo |
| openai | OPENAI_API_KEY | gpt-transcribe |
| siliconflow | SILICONFLOW_API_KEY | FunAudioLLM/SenseVoiceSmall |

自定义服务使用 `stt.url`、`stt.model`、`stt.key_env`，移除同一配置中的 `preset`。显式本地预设会覆盖已保存的云端选择。

## 本机工具与审批

仅 Windows 本机启动的会话启用本机工具。PowerShell 只自动允许无参数的 `Get-ChildItem`、`Get-Process`、`Get-Date`、`Get-Location`。其他命令、访问剪贴板、打开网址、后台操作都要确认。命令输出可能交给当前模型，请先检查是否含私密信息。命令超时后请核实实际结果，避免重复操作。

启动时会探测 cua-driver 的服务。服务未运行或指定 `--no-cua` 时，隐藏语义工具。浏览器工具读取已授权窗口的标签信息，页面控件通过同一窗口的 UIA 树操作。不会自动申请浏览器权限。
