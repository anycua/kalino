<p align="center"><b>简体中文</b>　·　<a href="./README.md">English</a></p>

![SkyVox · Windows 11 原生语音桌面副驾](./assets/skyvox-banner.png)

**SkyVox** 是用 Rust 编写的 Windows 11 原生语音桌面副驾。浏览器正在外放视频时，说一句 **“暂停视频”**，SkyVox 就能直接控制当前媒体会话。即使播放器藏起了控制栏，鼠标也能留在原处。

[快速开始](#快速开始)　·　[识别引擎](#识别引擎)　·　[实测数据](#实测数据)　·　[架构](#架构)

## 从开口到执行

![五态交互示意，依次展示待机、实时听写、本地暂停、检查文件与拦截删除](./assets/skyvox-island-demo.gif)

*五态交互动图以 20 fps 演示。“切到 Edge”和“暂停视频”是两条口令，其中暂停动作命中本地媒体快路径。*

Direct2D 灵动岛用微粒和等宽字符显示实时字幕、执行进度与动作回执，设置中心沿用同一套点阵设计。原生渲染在活动时最高以 **120 fps** 为目标，静止时降低刷新频率。日常托盘模式无需常驻控制台黑框。

- **外放时也能说话。** WASAPI 以同一套 QPC 时钟对齐麦克风与系统回放。AEC3 区分学习中、消回声生效、耳机隔离、收敛失败四种状态。即使回声消除未能收敛，也会保留防护，降低把视频对白听成口令的概率。
- **常用动作在本机完成。** 收到完整、明确的单条指令后，SkyVox 可通过 WinRT GSMTC 控制媒体，通过 Core Audio 调音量，通过 Windows 输入接口滚屏。歧义句和多步任务交给规划模型。
- **日常直通，仅高危单次审批。** 日常发消息、打开网页、切换窗口和滚屏等操作零确认直通。仅在遇到不可逆删除、磁盘格式化、付款转账或破坏性系统命令时，高风险策略才会弹出单次审批确认。动图停在删除审批环节，没有执行删除。

## 快速开始

在 Windows 11 x64 上准备 Rust MSVC、Windows SDK 与 Visual Studio C++ 生成工具。在仓库根目录用 PowerShell 7 运行

```powershell
pwsh -File .\downstream\windows\build.ps1
.\crates\target\release\skyvox.exe start
```

构建脚本默认查找 `C:\BuildTools\VC\Auxiliary\Build\vcvars64.bat`，生成均已嵌入 SkyVox 图标的 `skyvox.exe`、`skyvox-agent.exe` 与 `skyvox-hear.exe`。如果生成工具安装在其他位置，可在 x64 开发者 PowerShell 中直接使用以下 Cargo 命令。

<details>
<summary>使用 Cargo 构建</summary>

```powershell
cargo build --locked --release --manifest-path client/win/Cargo.toml --bin skyvox-agent
cargo build --locked --release --manifest-path crates/voice/Cargo.toml --features directml,cuda --bin skyvox-hear
cargo build --locked --release --manifest-path crates/Cargo.toml -p kalino --bin skyvox --features kalino-voice/directml
```

</details>

首次启动时选择规划模型，允许麦克风访问，等待语音模型下载完成。在 Edge 中播放视频，试着说 **“暂停视频”**。从终端启动时，可按 `Ctrl+C` 结束会话。

## 识别引擎

SkyVox 提供三档本地语音识别引擎，可按延迟、准确率与显存负载自由选择：

| 档位 | 适用场景 | 工作方式 |
| --- | --- | --- |
| **X-ASR 流式** | 超低延迟短口令、中英混排、显卡正忙 | CPU 运行 Zipformer2 INT8 流式模型（0 MB 显存），边说边出字，说完约 36 ms 完成定稿；当前窗口自动提供动态热词，强化 Edge、T3、PR、VS Code、Cursor 和 GitHub 等专词识别。 |
| **X-ASR 离线** | 零显存高精度短中句识别 | CPU 运行 Zipformer2 INT8 离线模型（0 MB 显存），在说完后基于整句双向语境完成一次性解码。 |
| **PyTorch `qwen3-torch`（及 DirectML ONNX）** | 长口语、无预设热词的复杂表达 | `qwen3-torch` 在每句话结束后把音频与热词发往本机 PyTorch CUDA 服务（`http://127.0.0.1:18900/v1/audio/transcriptions`，模型名 `Qwen/Qwen3-ASR-0.6B`，无需 API 密钥）；亦可通过 `--voice-preset qwen3-0.6b --voice-device directml` 在本机直接走 ONNX DirectML 推理。 |

每次会话选择一条启动命令即可切换引擎。使用 X-ASR 时，将 `--voice-model-dir` 指向流式或离线 Zipformer2 模型目录（含 encoder、decoder、joiner 三份 ONNX 文件及 `tokens.txt`，自动识别模式）。

```powershell
# X-ASR（自动识别流式或离线 Zipformer2 ONNX 目录）
.\crates\target\release\skyvox.exe start --voice-model-dir "D:\Models\X-ASR" --hotwords "Edge,T3,PR,VS Code,Cursor,GitHub"

# Qwen3-ASR 通过 ONNX DirectML 运行
.\crates\target\release\skyvox.exe start --voice-preset qwen3-0.6b --voice-device directml

# Qwen3-ASR 连接已启动的本机 PyTorch 服务
.\crates\target\release\skyvox.exe start --voice-preset qwen3-torch
```

**隐私边界**　模型缓存完成后，三档本地引擎均在本机离线转写。若选用云端规划模型，转写文本和屏幕截图仍可能发往服务商。需要全程离线时，请搭配本地规划模型和本地工具。

## 实测数据

![Windows 11 下 X-ASR 流式尾延迟 36.1 毫秒，短句中位数 48 和 71.6 毫秒，本地快路径低于 200 毫秒，显存占用为零](./assets/skyvox-benchmark.png)

**36.1 ms** 是一段 **18.2 秒**长句说完后，流式识别完成定稿所需的时间。短句延迟中位数分别为流式 **48 ms**、离线 **71.6 ms**。CPU 方案占用 **312 MB 内存**和 **0 MB 显存**。

项目在本机测得，命中快路径的指令端到端耗时 **低于 200 ms**，调用大模型 **0 次**。另测的云端视觉点击耗时 **5,410–7,110 ms**。两组数据来自不同执行路径，实际耗时会随设备、指令和网络变化。

## 架构

| 模块 | 职责 |
| --- | --- |
| `client/win` | 原生桌面代理、WASAPI 采集、Direct2D 灵动岛、设置与托盘 |
| `crates/voice` | 回声抑制、断句、本地语音识别 |
| `crates/engine` 与 `crates/desktop` | 指令匹配、任务规划、权限检查、系统操作 |
| `crates/kalino` | 会话调度、模型选择、嵌入式识别 |

一条命令启动会话。Windows 构建产物包括 `skyvox.exe`（核心程序）、`skyvox-agent.exe`（桌面代理）和 `skyvox-hear.exe`（可选独立语音网关）。项目测试记录显示，**128 项以上回归测试通过**，覆盖音频对齐、流式与离线识别、异步定稿中止、快路径和安全审批。

## 许可与致谢

本项目采用 [Apache License 2.0](./LICENSE) 开源协议，衍生自 [anycua/kalino](https://github.com/anycua/kalino)（遵循协议保留上游版权与署名声明）。
