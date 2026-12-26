# Windows 本地语音与工具

`skyvox start` 默认使用 Qwen3-ASR 0.6B。首次选择 1.7B 时会下载约 2.4 GB，包括外置解码权重。两个预设都支持 `--voice-model-dir PATH`，目录需包含 sherpa-onnx 格式的前端、编码器、解码器、配套外置权重和 tokenizer，或流式/离线 Zipformer2（X-ASR）ONNX 文件与 `tokens.txt`。

```powershell
skyvox start --voice-preset qwen3-1.7b --voice-device directml --voice-decoder-device cpu --hotwords GitHub,PowerShell,DirectML
skyvox start --voice-preset qwen3-0.6b --threads 6 --no-cua
```

默认 CPU 线程数取逻辑并行度，限制在 4 至 8。设置 `KALINO_VOICE_METRICS=1` 可在标准错误中查看模型实际后端与各阶段耗时。加速后端初始化失败会回退到 CPU。选择 CUDA 需要带 CUDA 特性的构建。

在 `providers.json` 顶层加入以下字段即可保存本机预设。更换模型后重新启动。

```json
{"stt":{"preset":"qwen3-1.7b","device":"directml","decoder_device":"cpu"}}
```

云端会在每段话结束后收到完整音频。Groq 和 OpenAI 还会收到热词，硅基流动官方端点只上传模型名和音频。选择前请确认允许发送这些内容。用 `--voice-preset groq` 或 `{"stt":{"preset":"groq"}}` 启用。密钥只放进相应环境变量。

| 预设 | 环境变量 | 默认模型 |
| --- | --- | --- |
| groq | GROQ_API_KEY | whisper-large-v3-turbo |
| openai | OPENAI_API_KEY | gpt-transcribe |
| siliconflow | SILICONFLOW_API_KEY | FunAudioLLM/SenseVoiceSmall |

自定义服务使用 `stt.url`、`stt.model`、`stt.key_env`，移除同一配置中的 `preset`。显式本地预设会覆盖已保存的云端选择。

自定义远程服务请使用 HTTPS，并填写最终地址。HTTP 转写不跟随重定向，也不会自动重发录音。每次请求最长等待 15 秒，响应正文上限为 1 MiB。超时后服务端可能已收到音频。单段 PCM16 上传最多 120 秒，连续麦克风按约 30 秒切段。本地模型还受解码器容量限制，1.7B 预设的 1024 个位置由上下文、音频和转写结果共用。

## 本机工具与审批

仅 Windows 本机启动的会话启用本机工具。PowerShell 只自动允许无参数的 `Get-ChildItem`、`Get-Process`、`Get-Date`、`Get-Location`。其他命令、访问剪贴板、打开网址、后台操作都要确认。命令输出可能交给当前模型，请先检查是否含私密信息。命令超时后请核实实际结果，避免重复操作。

启动时会探测 cua-driver 的服务。服务未运行或指定 `--no-cua` 时，隐藏语义工具。浏览器工具读取已授权窗口的标签信息，页面控件通过同一窗口的 UIA 树操作。不会自动申请浏览器权限。

每批后台操作最多 12 步，禁用前台回退。客户端最多等 12 秒，超时只表示没有拿到完整结果。驱动可能已执行部分步骤，重试前请重新读取窗口状态。

## MCP 外部工具接入（`mcp.json`）

Windows 本机的 `skyvox start` 启动时读取一次 `%USERPROFILE%\.config\skyvox\mcp.json`（首次访问时若尚无 `skyvox` 目录会自动无损复制旧 `kalino` 目录配置）。设置了 `XDG_CONFIG_HOME` 时使用其下的 `skyvox\mcp.json`。可用 `skyvox start --mcp-config "D:\SkyVox\mcp.json"` 指定文件，或用 `skyvox start --no-mcp` 完全禁用。远程桌面和 OSWorld 的 `skyvox live` 会话不会获得本机工具。

下面的命令和端口仅供示例。请先确认已安装的命令路径、实际工具名和本机服务监听地址。只加载自己信任的配置，发现工具时就可能启动其中的程序。

```json
{
  "mcpServers": {
    "anode": {
      "command": "anode",
      "args": ["mcp"],
      "env": {},
      "timeout_secs": 20,
      "readonly_tools": ["seat_status", "seat_windows"]
    },
    "cua-driver": {
      "command": "cua-driver",
      "args": ["mcp"],
      "disabled": false
    },
    "local-http": {
      "url": "http://127.0.0.1:8765/mcp",
      "headers": {},
      "timeout_secs": 20
    }
  }
}
```

- `command` 通过标准输入输出通信，`env` 只传给该子进程。按需启动并复用进程。配置缺失、空白、无效或全部设置了 `disabled: true` 时隐藏 MCP 工具。配置解析错误会打印警告。
- Streamable HTTP 也接受 `serverUrl`。仅直连回环、私网或链路本地地址，支持 IPv4、方括号包围的 IPv6 和主机名。HTTP 是明文传输，请优先使用回环地址。不会跟随重定向。HTTPS 服务可通过本机代理或 stdio 桥接。不要把凭据写进 URL。
- 模型先用 `mcp_list` 查询。空 `server` 只列服务名，指定服务后按 `query` 搜索名称和描述，最多返回 24 项。发现无需审批。工具结果会发给当前模型，敏感字段过滤无法识别自由文本中的所有秘密。
- `mcp_call` 默认显示与 PowerShell 相同的审批卡片。确认前请核对服务、工具和参数预览。切换前台窗口会使待审批失效。只有该服务的 `readonly_tools` 中大小写完全匹配的名称免审批，此授权覆盖该工具的所有参数。仅填写已核实为只读的工具。
- 首次握手和本次操作共享超时预算，默认 20 秒，范围 1 至 60 秒。HTTP 响应最多 1 MiB，stdio 单帧最多 4 MiB。结果中的图片、音频会被省略，返回文本最多 8192 字节。超时会丢弃会话并清理本地子进程，已发送的操作可能已经生效，请先核实再重试。
