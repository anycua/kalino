<p align="center">
  <a href="./README.md"><img src="https://img.shields.io/badge/Language-English-1F2430?style=for-the-badge" alt="English" /></a>
  <a href="./README_ZH.md"><img src="https://img.shields.io/badge/%E5%BD%93%E5%89%8D%E8%AF%AD%E8%A8%80-%E7%AE%80%E4%BD%93%E4%B8%AD%E6%96%87-7C5CFF?style=for-the-badge" alt="简体中文" /></a>
</p>

<p align="center">
  <img src="./assets/skyvox-banner.png" alt="SkyVox · Windows 11 原生 Rust 语音桌面副驾" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/zjc1772665101-source/SkyVox/releases/latest"><img src="https://img.shields.io/badge/Release-v1.0.0-7C5CFF?style=flat-square&logo=github" alt="Release v1.0.0" /></a>
  <img src="https://img.shields.io/badge/Platform-Windows%2011%20x64-0078D4?style=flat-square&logo=windows11&logoColor=white" alt="Windows 11 x64" />
  <img src="https://img.shields.io/badge/Written%20in-Rust%20Native-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Rust Native" />
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-Apache--2.0-2EA043?style=flat-square" alt="License Apache-2.0" /></a>
  <img src="https://img.shields.io/badge/Tests-170%2B%20Passing-F59E0B?style=flat-square" alt="Tests 170+ Passing" />
</p>

<h3 align="center">
  纯 Rust 编写的 Windows 11 原生语音桌面副驾 —— 36.1 ms 流式语音尾延迟、0 显存占用、&lt; 200 ms 本地秒达操控与 120 fps Direct2D 现代 ASCII 灵动岛。
</h3>

<p align="center">
  <a href="#快速上手">快速上手</a>　·　
  <a href="#核心功能">核心功能</a>　·　
  <a href="#界面与交互">界面与交互</a>　·　
  <a href="#语音引擎对比">语音引擎对比</a>　·　
  <a href="#性能实测">性能实测</a>　·　
  <a href="#系统架构">系统架构</a>　·　
  <a href="#隐私与许可">隐私与许可</a>
</p>

---

**SkyVox** 是一款面向 Windows 11 的开源、本地优先语音桌面代理 —— 类似 **OpenAI Skydive** 的纯 Rust 原生开源替代，具备 **0 MB 显存**本地流式听写、**&lt; 200 ms** 原生系统快路径，并支持自由接入 **ChatGPT / Claude / DeepSeek / Gemini** 或本地模型服务端。

当浏览器正在外放视频时，只需随口说一句 **“暂停视频”**。SkyVox 会实时消除扬声器回声，在 CPU 上完成流式转写，并在 **200 ms 内**直连 Windows 原生 **WinRT GSMTC** 暂停当前媒体 —— **0 次 LLM 调用**、不抢占焦点、鼠标纹丝不动。遇到复杂或多步桌面任务时，再无缝交由你选定的规划模型接管，仅对真正不可逆的高危操作触发审批护栏。

---

## 核心功能

| 核心模块 | 设计亮点与实测表现 |
| --- | --- |
| **120 fps Direct2D 现代 ASCII 全端界面** | 大圆角顶部灵动岛、柔化现代黑曜石控制中心、全 ASCII 对话记录侧边栏、快捷文字输入栏与 7 档 HiDPI 雕塑托盘图标；Direct2D 预热后达到 **0 Rust 堆分配 / 帧**。 |
| **四档语音引擎 · 一键切换** | 在控制中心直接切换 **X-ASR 流式 INT8**（0 显存）、**X-ASR 离线 INT8**（默认主力，0 显存高精度）、**Qwen3-ASR-0.6B GPU**（PyTorch BF16 / ONNX `IoBinding`）与 **自定义 OpenAI 兼容 API**。 |
| **外放视频不误触（QPC + 四态 AEC3）** | 双路 WASAPI 共享 **QPC 硬件时钟**对齐 + **四态 AEC3 回声消除**，边外放看 B 站 / YouTube 边喊指令也不会自激或把旁白听成口令。 |
| **高频桌面动作 &lt; 200 ms 本地秒达** | 播放/暂停、上一首/下一首、静音/调音量、上下滚屏直达 **WinRT GSMTC**、**Core Audio** 与原生输入接口，**0 次 LLM 调用**，鼠标不动、不抢焦点。 |
| **低打扰护栏 + 鼠标防误触 + 全局热键** | 日常打开网页、切窗、滚屏与**发送消息/提交**零确认直通；仅对不可逆删除、磁盘格式化、破坏性系统命令与付款转账弹出 **600 ms 蓄力审批卡**；内置三档鼠标防误触与 5 组可录制全局热键。 |
| **SHA-256 强制校验自动更新** | 启动后台静默检查 `zjc1772665101-source/SkyVox` Releases，在「更多设置」一键下载、强校验 `SHA256SUMS.txt` 并原子替换重启，保留本地模型与配置。 |

---

## 界面与交互

<p align="center">
  <img src="./assets/skyvox-island-demo.gif" alt="SkyVox 五态灵动岛交互演示" width="100%" />
</p>

<p align="center">
  <em>顶部灵动岛五态交互示意（20 fps 录制）：待命呼吸 → 实时声波与边说边跳字 → &lt; 200 ms 本地快路径秒达 → 思考/执行矩阵 → 600 ms 蓄力高危审批卡。</em>
</p>

### 1. 大圆角 120 fps Direct2D 顶部灵动岛（五态联动）

SkyVox 拒绝臃肿的 Electron 悬浮壳，采用纯 Rust + **Direct2D** 自研渲染，结合确定性 SDF 微粒边界与等宽 ASCII 字符矩阵。动效期间最高以 **120 fps** 丝滑响应，静止时自动降频节能，并在自动化测试中验证预热后全 10 种界面状态均为 **0 Rust 堆分配 / 帧**：

1. **待命呼吸（Standby）**：极简微粒胶囊，默认吸附屏幕顶部居中（支持拖拽停靠与一键归位），最大化窗口下同样清晰可见且绝不抢夺焦点。
2. **实时听写（Listening）**：琥珀金到星云紫的 ASCII 声波喷射随人声能量实时跳动，X-ASR 边说边逐字浮现实时字幕。
3. **本地快路径秒达（&lt; 200 ms）**：命中媒体、音量或滚屏等本地指令时，跳过云端大模型，瞬间弹出翠绿完成回执。
4. **思考与执行矩阵（Thinking / Acting）**：复杂任务交由规划模型处理时，展示旋转星云 ASCII 涡旋与简明执行步骤。
5. **600 ms 蓄力高危审批卡（Guard）**：遇到不可逆风险时锁定执行流，弹出高密度充能条（`░▒▓█`）单次确认卡，彻底杜绝误点。

### 2. 统一视觉语言的全端原生界面

- **柔化现代大圆角控制中心**：点击灵动岛展开（绝不因鼠标划过误弹），一站式切换四档语音引擎、选择规划模型与推理档位（`关闭 / 低 / 中 / 超高` 与 `Fast` 优先速度）、开关「一直听」、调整鼠标防误触、录制全局热键与检查版本更新。
- **全 ASCII 对话记录侧边栏**：按 `Ctrl+Alt+K` 随时呼出/收起右侧会话日志，内置高对比度语义色标：`[ YOU ]`、`[ SKYVOX ]`、`[ TOOL ]`、`[ STEP ]`、`[ WAIT ]`、`[ OK ]`、`[ ! GUARD ]`。
- **快捷文字输入栏**：不便开口时，随时按 `Ctrl+Alt+Enter` 呼出轻量文字栏，键入指令直接执行。
- **7 档 HiDPI 雕塑图标（`skyvox.ico`）**：原生嵌入 `skyvox.exe`、`skyvox-agent.exe`、`skyvox-hear.exe`、Windows 任务栏、窗口标题栏与系统托盘；日常通过 `Launch-SkyVox.vbs` 启动，全程无黑框控制台。

### 3. 外放视频不误触：双路 QPC 硬件对齐 + 四态 AEC3

边用音箱看视频边喊语音助手，常见痛点是自激回声或把视频对白当成指令。SkyVox 从音频驱动层彻底治理：

- **双路 QPC 硬件时间戳对齐**：WASAPI 使用同一套 Windows 单调 QPC 时钟为麦克风采集与系统回放环回流打标（`120 ms` 时间戳对齐缓冲 = `80 ms` 参考超前 + `40 ms` 抖动吸收），自动适应声卡时钟漂移与设备切换。
- **四态 AEC3 状态机**：精确追踪 **学习中 → 消回声生效 → 耳机隔离 → 收敛失败保护** 四种状态。即便在强混响环境回声滤波器尚未完全收敛，也会维持防护门限，大幅压低把视频旁白误判为口令的概率。

### 4. 低打扰权限护栏 · 鼠标防误触 · 5 组可录制全局热键

- **日常操作零确认直通**：打开网页、切换窗口、滚屏、读取剪贴板，以及**发送消息 / 提交表单**均直接执行，不弹窗打断节奏。
- **高危边界严格把关**：默认护栏（`DEFAULT_ASKS = ["delete", "pay"]`）仅拦截真正不可逆的风险操作 —— 包括文件/记录删除（UI 删除按钮、`Shift+Delete`、`rm`、`Remove-Item`、`git reset --hard`、`git clean -f`）、磁盘格式化（`format`、`Clear-Disk`、`Format-Volume`、`diskpart`）、破坏性系统命令（`shutdown`、`reg delete`、`bcdedit`、`icacls`、`Invoke-Expression`）、高危/支付类 MCP 工具以及付款转账；同时可智能识别计算器与数字键盘的退格键，避免误拦。
- **三档鼠标防误触**：
  - **舒适（Relaxed，默认）**：忽略手部轻微误碰，大幅移动鼠标或点击时立刻交还控制权。
  - **仅点击（Click Only）**：忽略鼠标移动，仅在点击或按键时接管。
  - **严格（Strict）**：鼠标一动即刻暂停执行并交还控制权。
- **5 组可录制的全局热键**。每项功能可绑定主键和副键。功能键、组合键和左右 Ctrl、Alt、Shift、Win 都支持双击或三击，例如 `2x Right Ctrl`、`2x Left Shift`、`3x Left Ctrl`。松开后 380 毫秒内再按算作连击。多击修饰键在最后一次松开时确认，按住说话在最后一次按满 280 毫秒后启动。相同按键和修饰键组合只能选一种击数，避免短绑定抢先触发。

| 功能 | 默认热键 | 说明 |
| --- | --- | --- |
| **说话（Talk）** | `Ctrl+Alt+Space` | 短按切换监听，或长按说话（Push-to-Talk） |
| **一直听（Always listen）** | `Ctrl+Alt+L` | 开关全双工免唤醒持续监听 |
| **急停（Stop）** | `Ctrl+Alt+Esc` | 立即中止当前语音定稿或桌面执行动作 |
| **快捷文字栏（Text input）** | `Ctrl+Alt+Enter` | 全局呼出轻量文字输入条 |
| **对话记录窗（Chat panel）** | `Ctrl+Alt+K` | 显示/隐藏右侧全 ASCII 对话记录侧边栏 |

---

## 语音引擎对比

无需手改配置文件，在 **控制中心 → 更多设置（`更多`）** 即可一键切换四档语音识别后端。安装程序默认内置准确度更高的 **`X-ASR 离线 INT8`**（短句仅 **71.6 ms**、**0 显存**、整句双向纠错）；其余本地后端（**`X-ASR 流式 INT8`**、**`Qwen3-ASR-0.6B GPU`**）**绝不会在后台偷偷下载**，仅在你需要使用并点击确认后才单独按需下载并校验 SHA-256：

| 语音后端 | 硬件与资源占用 | 同机实测速度 | 适用场景与核心优势 |
| --- | --- | --- | --- |
| **`X-ASR 离线 INT8`** *(默认主力)* | 纯 Rust CPU · **~310 MB RAM** · **0 MB VRAM** | 短句 P50 **71.6 ms** · 18.2 s 长句 **635 ms** | 日常主力首选：71 ms 体感几乎瞬时、不占显存，同时基于整句双向语境一次性纠错解码，中英混排准确率显著高于流式。内置当前窗口动态热词偏置（`Edge`、`T3`、`PR`、`VS Code`、`Cursor`、`GitHub`）。 |
| **`X-ASR 流式 INT8`** | 纯 Rust CPU · **~295–312 MB RAM** · **0 MB VRAM** | 18.2 s 长句尾延迟 **36.1 ms** · 短句 P50 **48 ms** | 追求边说边跳字的实时字幕体验，或十几秒长句极低尾延迟时按需切换。 |
| **`Qwen3-ASR-0.6B GPU`** | 本机 GPU（官方 `PyTorch CUDA BF16` 服务或纯 Rust `ONNX DirectML/CUDA` + `IoBinding` 显存常驻 KV Cache） | 本地大模型级识别（18.2 s 长句流式尾延迟 `3,720 ms` / 批处理 `6,141 ms`） | 长段口语听写与开放词表表达。PyTorch 服务支持 **三档空闲显存管理**（`常驻显存` / `卸回内存` 归零 PyTorch 显存并 **~627 ms** 热唤醒 / `彻底卸载` 销毁 GPU Worker 归还 **100% 显存与模型内存，常驻仅 ~38 MB**），支持 `3 / 5 / 10 分钟` 空闲倒计时且点击实时生效。DirectML 回退模式不提供这三档设置。 |
| **`自定义 OpenAI 兼容 API`** | 远程或自建 `/v1/audio/transcriptions` 接口 | 取决于所选服务商（Groq / OpenAI / 硅基流动 / 自建 Whisper 等） | 需要云端多语种模型或复用自建转写集群。直接在控制中心填写 URL、模型名与 API Key —— 界面**自动脱敏**，运行时通过**进程级环境变量**（`SKYVOX_CUSTOM_STT_KEY`）注入，绝不落盘到进程命令行。 |

### 支持的规划模型

高频媒体/音量/滚屏指令直走本地快路径（**0 次 LLM 调用**），其余复杂多步桌面任务支持通过 `skyvox login` 或控制中心 **更多设置 → 模型与服务商** 自由接入：

- **ChatGPT 套餐账号登录**（支持在控制中心实时调节思考强度 `关闭 / 低 / 中 / 超高` 与 `Fast` 优先速度）
- **API 密钥接入（支持美元消费上限保护）**：Claude、DeepSeek、Gemini、OpenAI
- **本地 / 自建 OpenAI 兼容模型服务端**：vLLM、llama.cpp、Ollama、LM Studio 或任意兼容 Chat Completions 协议的接口

---

## 性能实测

<p align="center">
  <img src="./assets/skyvox-benchmark.png" alt="SkyVox Windows 11 同机性能实测：X-ASR 流式尾延迟 36.1 ms，本地快路径低于 200 ms，0 MB 显存" width="100%" />
</p>

以下数据均采集自同一台 Windows 11 实测主机（**Intel Core i9-13900HX · NVIDIA RTX 5060 Laptop GPU 8 GB · Windows 11 原生环境**，12 条 WAV 基准语料）：

### 语音识别延迟与资源占用

| 识别引擎 / 模式 | 运行方式 | 短句 P50 | 18.2 s 长句尾延迟 / 总耗时 | 内存与显存占用 |
| --- | --- | --- | --- | --- |
| **SkyVox X-ASR 流式 INT8** | 纯 Rust Zipformer2（CPU） | **48 ms** | **36.1 ms** 尾延迟 *(比实时流快 103×)* | **~295–312 MB RAM · 0 MB VRAM** |
| **SkyVox X-ASR 离线 INT8** | 纯 Rust Zipformer2 双向整句（CPU） | **71.6 ms** | **635 ms** 整句解码 | **0 MB VRAM** |
| **SenseVoice-Small INT8** *(对照组)* | CPU 8 线程 | — | 350 ms | CPU 内存 |
| **Qwen3-ASR-0.6B · 流式尾延迟** | 本机 GPU（ONNX CUDA `IoBinding` KV / PyTorch BF16） | — | 3,720 ms 尾延迟 | ~1,500 MB+ RAM 及显存 |
| **Qwen3-ASR-0.6B · 批处理** | 本机 GPU 整句批处理 | — | 6,141 ms | ~1,500 MB+ RAM 及显存 |

### 高频桌面指令端到端延迟

| 执行路径 | 测试场景 | 端到端实测耗时 | LLM 调用次数 | 鼠标与焦点 |
| --- | --- | --- | --- | --- |
| **SkyVox 原生快路径** | 流式 ASR + WinRT GSMTC / Core Audio / 原生滚屏 | **&lt; 200 ms** | **0 次** | 完全不打扰 |
| **云端视觉点击** *(完成点击)* | 截屏 → 云端多模态模型 → 模拟点击 | 5,410 ms | 1+ 次 | 移动鼠标并抢焦点 |
| **云端视觉点击** *(最终回复)* | 截屏 → 云端多模态模型 → 点击 → 文本回执 | 7,110 ms | 1+ 次 | 移动鼠标并抢焦点 |

> [!NOTE]
> 本地快路径与云端视觉点击对应两套完全不同的执行路径，实测数值基于上述测试机记录，实际耗时会随设备配置、指令复杂度与网络条件而变化。

---

## 快速上手

### 方式 A：开箱即用 Release 下载（推荐）

1. 前往 [**Releases 最新版本**](https://github.com/zjc1772665101-source/SkyVox/releases/latest)，按需任选以下安装包：
   - **一键安装程序 · 内置 X-ASR 离线模型（推荐）**：下载 **`SkyVox-v1.0.1-Setup.exe`** 双击安装。已内置 **X-ASR 离线 INT8** 模型（`models\zipformer-offline`，**71.6 ms / 0 显存双向高精度开箱即用**），免管理员权限，自动创建带 SkyVox 图标的桌面与开始菜单快捷方式、可选开机自启、默认零黑框静默启动。
   - **轻量绿色便携包（不含模型）**：下载 **`SkyVox-v1.0.1-windows-x64.zip`**，解压至任意目录（例如 `%LOCALAPPDATA%\Programs\SkyVox`），双击 **`Launch-SkyVox.vbs`** 零黑框启动到系统托盘（同时也是内置自动更新器用于原地快速升级程序的轻量包，不会覆盖你已有的本地模型）。
2. *(可选)* 对照 **`SkyVox-v1.0.1-SHA256SUMS.txt`** 核验安装包哈希：
   ```powershell
   Get-FileHash .\SkyVox-v1.0.1-Setup.exe -Algorithm SHA256
   ```
3. 运行 `.\skyvox.exe login`（或在 **顶部灵动岛 → 更多设置 → 模型与服务商** 中）登录 ChatGPT 套餐，或配置 Claude / DeepSeek / Gemini / OpenAI / 本地大模型服务。
4. 随时在 **更多设置** 中一键切换 `X-ASR 离线` / `X-ASR 流式` / `Qwen3 GPU` / `自定义 API`，或点击 **检查更新** 体验内置的 **SHA-256 强校验一键升级**。

> **立即体验：** 在 Edge 或 Chrome 里外放任意视频，直接说一句 **“暂停视频”**。*（注：无黑框托盘脚本依赖 PowerShell 7 `pwsh.exe`；若本机未安装，可执行 `winget install Microsoft.PowerShell` 或直接运行 `skyvox.exe start`。）*

### 方式 B：从源码编译

<details>
<summary>展开 Windows 11 x64 源码构建与命令行语音配置示例</summary>

#### 环境要求

- Windows 11 x64
- Rust MSVC 工具链（`stable-x86_64-pc-windows-msvc`）
- Windows 10/11 SDK 与 Visual Studio C++ 生成工具

#### 一键构建

在仓库根目录用 PowerShell 7 运行：

```powershell
pwsh -File .\downstream\windows\build.ps1
.\crates\target\release\skyvox.exe start
```

构建脚本默认查找 `C:\BuildTools\VC\Auxiliary\Build\vcvars64.bat`，编译并产出已嵌入 `assets/skyvox.ico` 的 `skyvox.exe`、`skyvox-agent.exe` 与 `skyvox-hear.exe`。若你的生成工具安装在其他路径，请在 **x64 开发者 PowerShell** 中直接运行 Cargo：

```powershell
cargo build --locked --release --manifest-path client/win/Cargo.toml --bin skyvox-agent
cargo build --locked --release --manifest-path crates/voice/Cargo.toml --features directml,cuda --bin skyvox-hear
cargo build --locked --release --manifest-path crates/Cargo.toml -p kalino --bin skyvox --features kalino-voice/directml
```

#### 命令行指定语音识别档位

使用 X-ASR 时，将 `--voice-model-dir` 指向流式或离线 Zipformer2 ONNX 模型目录（含 `encoder` / `decoder` / `joiner` ONNX 及 `tokens.txt`，自动识别流式/离线模式）；也可直接启用 Qwen3 GPU 预设：

```powershell
# X-ASR（自动识别流式或离线 Zipformer2 ONNX 目录）
.\crates\target\release\skyvox.exe start --voice-model-dir "D:\Models\X-ASR" --hotwords "Edge,T3,PR,VS Code,Cursor,GitHub"

# Qwen3-ASR 通过 ONNX DirectML 运行
.\crates\target\release\skyvox.exe start --voice-preset qwen3-0.6b --voice-device directml

# Qwen3-ASR 连接已启动的本机 PyTorch 服务
.\crates\target\release\skyvox.exe start --voice-preset qwen3-torch
```

如需从命令行直连自定义 OpenAI 兼容语音转写接口（API Key 经环境变量读取，不暴露在命令行参数中）：

```powershell
$env:SKYVOX_CUSTOM_STT_KEY = "sk-..."
.\skyvox.exe start --stt-url "https://api.openai.com/v1/audio/transcriptions" --stt-model "whisper-1" --stt-key-env SKYVOX_CUSTOM_STT_KEY
```

</details>

---

## 系统架构

```mermaid
flowchart LR
    MIC["WASAPI 麦克风 + 系统回放环回"] --> QPC["QPC 硬件时钟对齐 + 四态 AEC3"]
    QPC --> ASR["四档语音引擎<br/>X-ASR 流式 / 离线 · Qwen3 GPU · 自定义 API"]
    ASR --> PARSE{"是否命中确定性<br/>高频短指令？"}
    PARSE -- "是 (< 200 ms · 0 次 LLM)" --> FAST["WinRT GSMTC / Core Audio / 原生滚屏"]
    PARSE -- "否 (复杂 / 多步任务)" --> PLAN["规划模型<br/>ChatGPT · Claude · DeepSeek · Gemini · 本地 LLM"]
    PLAN --> GUARD{"是否触发高危<br/>权限护栏？"}
    GUARD -- "日常动作直通" --> EXEC["原生桌面操控 / MCP / 后台 CUA"]
    GUARD -- "删除 / 格式化 / 付款" --> CARD["600 ms 蓄力单次审批卡"]
    CARD -- "单次放行" --> EXEC
    FAST --> UI["120 fps Direct2D 现代 ASCII 灵动岛与侧边栏"]
    EXEC --> UI
```

### 核心模块与产物总览

| 模块 | 核心职责 |
| --- | --- |
| `client/win`（`skyvox-agent.exe`） | Windows 11 原生桌面代理、WASAPI 双路音频采集、120 fps Direct2D 现代 ASCII 灵动岛、控制中心、对话侧边栏、快捷文字栏、全局热键与 7 档 HiDPI 托盘。 |
| `crates/voice`（`skyvox-hear.exe`） | 四态 AEC3 回声消除、端点断句、纯 Rust Zipformer2 INT8 流式与离线解码、Qwen3-ASR ONNX CUDA/DirectML `IoBinding` 显存常驻 KV Cache 引擎与异步定稿中止。 |
| `crates/engine` + `crates/desktop` | `< 200 ms` 确定性短指令解析器（`fast_cmd`）、WinRT GSMTC 与 Core Audio 控制（`media`）、MCP 与后台 CUA 工具执行及会话调度。 |
| `crates/judge` | 低打扰高危安全护栏（`safety.rs`）—— 日常直通、高危命令行/UI/MCP/付款识别与计算器数字键盘防误拦。 |
| `crates/kalino`（`skyvox.exe`） | CLI 入口、模型服务商与语音配置管理、账号登录、嵌入式语音识别与会话生命周期控制。 |
| `downstream/windows/` | 零黑框启动脚本（`Launch-SkyVox.vbs`）、四档 ASR 切换与显存自动清理脚本（`Switch-SkyVox-ASR.ps1`）、SHA-256 强制校验自动更新脚本（`Update-SkyVox.ps1`）。 |

### 质量与回归验证

- **170+ 项自动化测试全部通过**（`0 warnings`、`0 failures`）：
  - `client/win`：**71 项通过**（含 10 态预热后 Direct2D 0 堆分配验证、ASCII 粒子几何与控制中心命中测试）
  - 核心 workspace：**67 项通过**（`fast_cmd`、`hybrid`、`skyvox_cli`、`remote_stt`、`safety`、`places`）
  - `crates/voice`：**26 项通过**（Zipformer2 流式/离线、Qwen3 CUDA `IoBinding` KV 常驻、AEC3 状态机、异步定稿取消）
  - `crates/agent`：**6 项通过**（QPC 硬件时钟双工对齐与菜单交互）

---

## 隐私与许可

### 隐私边界

- **本地离线转写**：语音模型缓存完成后，`X-ASR 流式`、`X-ASR 离线` 与本地 `Qwen3-ASR` 均在你的 PC 本机完成语音识别，音频不离开本机。
- **密钥安全隔离**：自定义语音 API 密钥在控制中心界面全程脱敏展示，运行时仅通过进程级环境变量（`SKYVOX_CUSTOM_STT_KEY`）传递，绝不出现在命令行参数中。
- **规划模型可控**：选用云端规划模型（ChatGPT / Claude / DeepSeek / Gemini / OpenAI）时，复杂任务的转写文本与屏幕上下文会按需发往对应服务商；如需全程离线闭环，可将本地 X-ASR 搭配本地 OpenAI 兼容服务端（`Ollama` / `llama.cpp` / `vLLM` / `LM Studio`）使用。

### 开源许可与致谢

本项目基于 [**Apache License, Version 2.0**](./LICENSE) 开源协议发布。

SkyVox 是面向 Windows 11 原生体验打造的衍生演进项目，致谢上游开源项目 [**anycua/kalino**](https://github.com/anycua/kalino)，并严格遵循 Apache-2.0 协议保留全部上游版权与署名声明。
