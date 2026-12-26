# SkyVox — Agent Engineering Guide (`AGENTS.md`)

> 本文件供后续接手本仓库的任意 AI 代理或开发者快速建立准确上下文。本机专属路径与实测台账另见 `docs/LOCAL_HANDOFF.md`（已加入 `.gitignore`，不随公开代码提交）。

## 1. 项目定位与代码结构

**SkyVox** 是面向 Windows 11 的纯 Rust 原生语音桌面副驾（Apache-2.0，基于 `anycua/kalino` 深度演进重构）。

| 目录 | 职责 | 关键产物 |
| :--- | :--- | :--- |
| `client/win/` | Windows 11 原生桌面代理：120 fps Direct2D 大圆角现代 ASCII 灵动岛、控制中心、对话侧边栏、快捷输入、原生弹窗、托盘、WASAPI 双路采集、全局热键、鼠标防误触 | `skyvox-agent.exe` |
| `crates/voice/` | 本地语音识别与声学前端：纯 Rust `Zipformer2`（流式 + 离线 INT8 + 动态窗口热词 `fbank.rs`/`zipformer.rs`）、`Qwen3-ASR` CUDA `IoBinding` GPU-KV（`asr.rs`/`onnx.rs`）、四态 AEC3（`echo.rs`）、异步解码秒停（`gateway.rs`） | `skyvox-hear.exe` |
| `crates/agent/` | 跨端代理核心与双路 QPC 硬件时间戳对齐（`duplex.rs`） | 内部 crate `kalino-agent-core` |
| `crates/desktop/` | Windows 桌面控制、WinRT GSMTC / Core Audio 原生媒体控制（`media.rs`）、CUA/MCP 接入、子进程拉起（`own.rs` 优先 `skyvox-agent.exe`） | 内部 crate `kalino-desktop` |
| `crates/engine/` | 本地确定性短命令快路径（`fast_cmd.rs`）、状态机（`machine.rs`）、实时编排（`live.rs`） | 内部 crate `kalino-engine` |
| `crates/judge/` | 安全与权限护栏（`safety.rs`） | 内部 crate `kalino-judge` |
| `crates/kalino/` | 主程序 CLI（`skyvox`）、模型会话、OpenAI 兼容本地/远程 STT（`stt.rs`） | `skyvox.exe` |
| `crates/base/` | 配置/数据目录（`places.rs`，自动从旧 `kalino` 无损迁移至 `skyvox`）、双语翻译表（`crates/languages.json`） | 内部 crate `kalino-base` |
| `assets/` | SkyVox V2/V2.1 品牌资产（`skyvox.ico`、`skyvox-icon.png`、`skyvox-banner.png`、`skyvox-island-demo.gif`、`skyvox-benchmark.png`） | 图标被 3 个 `build.rs` 嵌入 EXE |
| `downstream/windows/` | Windows 构建、四档语音引擎切换脚本（`Switch-SkyVox-ASR.ps1`）、SHA-256 自动更新脚本（`Update-SkyVox.ps1`）、零黑框启动器（`Launch-SkyVox.vbs`） | 打包进 Release ZIP |

## 2. 不可违背的架构与设计红线

1. **视觉与交互红线（`client/win/`）**：
   - **动静分区配色**：顶部紧凑灵动岛保持活力语义多彩（冰青/翡翠/琥珀/炽橙，不局限于单一黑白，也**禁止大面积俗套 AI 紫**）；持久阅读面（控制中心、设置页、对话侧边栏 `chat.rs`）使用 `tokens::reading` 低饱和温润深炭黑与骨白文字，护眼现代不刺眼。
   - **大圆角规范**：`capsule_radius(height)` 上限 `30.0 dp`（紧凑胶囊全圆角 `h/2`），内层主卡片 `18 dp`，按钮/输入/分段槽 `12 dp` / `10 dp`，徽章全圆角；对话框与原生弹窗启用 Win11 `DWMWCP_ROUND`。
   - **120 fps 零堆分配**：`client/win` 中的 `warmed_direct2d_frames_reuse_rust_storage` 真实 Direct2D 绘制测试必须持续保持 **0 次 Rust 堆分配**，严禁在每帧绘制热路径引入临时 `Vec` / `String` 分配。
   - **全端图标与命名**：面向用户的文本、窗口标题、托盘、CLI、`languages.json` 译文必须统一为 **`SkyVox` / `skyvox`**（受 `crates/kalino/tests/skyvox_cli.rs` 自动化断言守护）。内部 crate 名与只读迁移兜底路径保持稳定兼容，不破坏跨端 wire MIME。
2. **权限与安全红线（`crates/judge/src/safety.rs`）**：
   - 默认审批列表为 `DEFAULT_ASKS = ["delete", "pay"]`：日常导航、打开网页、切窗、滚屏与**发送消息/提交**零确认直通；仅对不可逆删除、磁盘格式化、破坏性系统命令、破坏性/支付类 MCP 工具与付款转账弹窗审批（带 600 ms 长按蓄力保护）。
3. **四档语音识别后端与 Qwen3 空闲显存三档管理（v1.0.1）**：
   - 控制中心「更多设置 → `// 语音识别后端`」支持 4 档：`xasr-offline`（默认主力，0 VRAM，71.6 ms 双向高精度）、`xasr-stream`（0 VRAM，36.1 ms 边说边跳字）、`qwen3-torch`（PyTorch BF16 / DirectML ONNX 按需拉起，切回 X-ASR 100% 释放 VRAM）、`custom-api`（自定义 OpenAI 兼容端点，Key 界面脱敏并通过进程级环境变量 `SKYVOX_CUSTOM_STT_KEY` 注入，绝不落命令行）。
   - `downstream/windows/qwen3_torch_stt_server.py` 采用单文件**「零显存轻代理父进程 + Windows Job Object 托管 GPU Worker 子进程」**架构：支持 `keep`（常驻显存）、`ram`（空闲搬回内存并清非 buffer CUDA 张量 + `clearCublasWorkspaces()`，PyTorch `alloc=0/resv=0`，~627 ms 热唤醒）与 `unload`（直接终止 GPU Worker，归还 100% 显存与模型内存，常驻仅 ~38 MiB RAM），支持 `/config` 实时热生效。
4. **双槽位全局热键与多击触发（v1.0.1）**：
   - `client/win/src/hotkey.rs` 与 `dispatch.rs` 支持每项功能绑定 **Primary + Secondary 双快捷键**（`Bindings` 10×16-bit SeqLock 原子无锁快照，`settings.json` 保留 `hotkeys` 并按需写入 `hotkeys_alt`），且支持 **2× / 3× 短时间多击触发**（380 ms 连击窗口，覆盖全部 8 个左右独立修饰键如 `2x Right Ctrl` / `2x Left Shift` / `3x Left Ctrl` 及组合/功能键；组合键中途按其他键立刻作废连击，绝不干扰 `Ctrl+C`）。
5. **文档与 CLI 一致性**：
   - `README.md` 与 `README_ZH.md` 中的三条 `.\crates\target\release\skyvox.exe start --voice-...` 示例命令受 `skyvox_cli::both_readmes_use_launchable_speech_profiles` 单测校验，修改 README 时必须跑通该测试。
   - `README.md` 保持全英文（仅顶部留切换中文按钮），`README_ZH.md` 保持全中文，末尾合规保留 Apache-2.0 对 `anycua/kalino` 的致谢。
6. **自动更新协议**：
   - 版本号统一维护在 `crates/Cargo.toml` (`[workspace.package].version`) 与 `client/win/Cargo.toml` (`[package].version`)。
   - GitHub Release 资产命名必须包含 `windows-x64.zip` 与 `SHA256SUMS` 文件（格式 `<64位小写sha256>  <文件名>`），以保证 `Update-SkyVox.ps1` 的 SHA-256 强制校验一键升级畅通。

## 3. 标准构建与全量验证命令

```powershell
# 1. 全量单元测试（目标：170+ passed, 0 warning, 0 failure）
cargo test --manifest-path client/win/Cargo.toml
cargo test --manifest-path crates/Cargo.toml --workspace
cargo test --manifest-path crates/voice/Cargo.toml
cargo test --manifest-path crates/agent/Cargo.toml

# 2. Release 三件套构建（自动嵌入 assets/skyvox.ico）
cargo build --release --manifest-path client/win/Cargo.toml --bin skyvox-agent
cargo build --release --manifest-path crates/Cargo.toml -p kalino --bin skyvox --features kalino-voice/directml
cargo build --release --manifest-path crates/voice/Cargo.toml --features directml,cuda --bin skyvox-hear
```
