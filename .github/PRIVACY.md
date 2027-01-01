# Kalino Privacy Policy · Kalino 隐私政策

Kalino v0.2.5 · 2027-01-01 · [中文](#中文)

## English

Kalino runs on your computer. It does not require a Kalino account or send usage analytics to the Kalino project. Your choice of model and speech recognition service determines which services receive your requests.

### What Kalino can read

- To understand the desktop and act on your requests, Kalino can capture screenshots and read window controls through accessibility APIs. Controls can include labels, positions, text values and selection state. Kalino omits the values of recognized password controls from the control list. Screenshots and other fields may still show sensitive information.
- Kalino reads requests you type and detects input events so it can respond to shortcuts, stop on Esc and yield when you take over. On macOS it requests Screen Recording, Accessibility, Input Monitoring and Microphone permissions.
- In voice mode, **Always listen is on by default**. You can turn it off and use the listen shortcut or menu. While listening is paused, the microphone stream may stay open and pass silence to the recognizer. On supported systems, Kalino also reads audio playing on the computer to reduce echo locally. Quit Kalino to stop capture.

### Services that may receive data

| Purpose | Data and destination |
| --- | --- |
| Planning desktop actions | Your selected model endpoint (OpenAI, Anthropic, DeepSeek, Google Gemini or a configured server) may receive screenshots, window and control details, typed requests, transcripts, conversation history and previous actions. |
| Speech recognition | A remote speech service such as OpenAI, Google Gemini, Volcengine or your own server receives microphone audio and may receive language hints and recognition terms, including names of apps in the Mac Dock. By default, recognition runs locally on your computer. A remote planning model may still receive transcripts and screenshots. |
| Authentication and connection tests | Kalino may contact configured endpoints to verify credentials and list models. Requests can carry API keys or tokens. ChatGPT sign-in opens OpenAI in your browser and sends OpenAI a randomly generated installation identifier. |
| Updates and downloads | By default Kalino checks for updates at startup once a day. You can disable automatic checks. Updates and installation may contact GitHub or your package source. Voice components may download models from Hugging Face, a configured endpoint or a mirror such as hf-mirror.com, even with cloud recognition. |

Settings and environment variables can route requests and credentials to a gateway. Use trusted HTTPS or WSS addresses for remote servers. Network services may see connection information such as your IP address. When Kalino submits content in an app or website for you, that service receives the submitted content. Each service applies its own privacy and retention policies.

### Local storage and deletion

The default data folder is `~/.kalino` on macOS and Linux and `%LOCALAPPDATA%\Kalino` on Windows. `KALINO_HOME` can change it.

- Kalino keeps settings, spending estimates, logs and update state there. Saved API keys (`keys.json`) and ChatGPT sign-in data (`chatgpt.json`, including tokens and possibly email and account identifiers) are JSON files. Kalino also stores the random identifier in `chatgpt-host.json`. File access depends on operating system permissions. Kalino does not encrypt these files itself.
- Session records in `runs/` or your chosen data location can include typed requests, transcripts, actions, replies and screenshots. Normal session records do not include audio recordings. When starting a new standard session, Kalino tries to remove screenshots from all but the three most recent sessions (including the new session) and to delete sessions started more than 14 days ago. Cleanup covers recognized session folders at the current location. Files may remain longer if you stop using Kalino or cleanup fails.
- After quitting, you can remove saved files and session folders. Check previous or custom output locations separately. Speech models use a potentially shared Hugging Face cache. Removing the Kalino folder does not clear that cache, revoke credentials or erase data already sent to services. Use each service’s controls for revocation and deletion.

For questions, [open a public issue](https://github.com/anycua/kalino/issues). Keep credentials and private content out of issues. Updates to this policy will appear in this repository.

## 中文

Kalino 在你的电脑上运行。它不要求注册 Kalino 账号，也不向 Kalino 项目发送使用统计。你选择的模型和语音识别服务决定哪些服务会收到请求。

### Kalino 能读取什么

- 为了理解桌面并执行请求，Kalino 可以截屏，并通过辅助功能接口读取窗口控件的标签、位置、文本值和选中状态等。控件列表会略去已识别的密码框的值，但截图和其他字段仍可能包含敏感信息。
- Kalino 读取你输入的请求，并检测输入事件，以响应快捷键、在你按下 Esc 时停止、在你接管操作时让出控制。macOS 上会请求屏幕录制、辅助功能、输入监控和麦克风权限。
- 语音模式下，**「一直收听」默认开启**。你可以关闭它，改用快捷键或菜单控制收听。暂停收听时，麦克风音频流可能保持打开，传给识别程序的是静音。在支持的系统上，Kalino 还会读取电脑正在播放的声音，在本机消除回声。退出 Kalino 可停止采集。

### 哪些服务可能收到数据

| 用途 | 数据和接收方 |
| --- | --- |
| 规划桌面操作 | 你选择的模型服务（OpenAI、Anthropic、DeepSeek、Google Gemini 或配置的服务器）可能收到截图、窗口和控件信息、输入的请求、语音转写文字、对话历史和此前的操作。 |
| 语音识别 | 远程语音服务（如 OpenAI、Google Gemini、火山引擎或你的服务器）会收到麦克风音频，也可能收到语言提示和识别热词，其中可能包括 Mac 程序坞里的应用名称。语音识别默认在本机进行。若主模型在远端，它仍可能收到转写文字和截图。 |
| 登录和连接测试 | Kalino 可能向配置的服务验证凭据、查询模型列表。请求可能携带 API 密钥或令牌。使用 ChatGPT 登录时，浏览器会打开 OpenAI 登录页，Kalino 还会向 OpenAI 发送随机生成的安装标识。 |
| 检查更新和下载 | 默认每天首次启动时检查更新，可关闭自动检查。安装和更新可能访问 GitHub 或软件包来源。即使用云端识别，语音组件也可能从 Hugging Face、配置的地址或 hf-mirror.com 等镜像下载模型。 |

设置和环境变量可以将请求和凭据发往中转服务。远程服务器请使用可信的 HTTPS 或 WSS 地址。网络服务可能看到 IP 地址等连接信息。Kalino 代你在应用或网站提交内容时，相应服务会收到这些内容。各服务按自己的隐私和保留政策处理数据。

### 本机保存和删除

默认数据目录在 macOS 和 Linux 上是 `~/.kalino`，在 Windows 上是 `%LOCALAPPDATA%\Kalino`。可用 `KALINO_HOME` 更改。

- 目录内保存设置、费用估算、日志和更新状态。保存的 API 密钥（`keys.json`）和 ChatGPT 登录信息（`chatgpt.json`，含令牌，也可能含邮箱和账号标识）使用 JSON 文件。随机标识保存在 `chatgpt-host.json`。文件访问由操作系统权限控制，Kalino 自身未加密这些文件。
- 会话记录在 `runs/` 或你选择的数据位置，可能包含输入的请求、转写文字、操作步骤、回复和截图。常规会话记录不含录音。每次新建常规会话时，Kalino 会尝试清除最近三次会话（含本次）以外的截图，并删除开始时间距今超过 14 天的会话。清理仅覆盖当前位置中能识别的会话目录。停止使用或清理失败时，文件可能保留更久。
- 退出后可删除保存的文件和会话目录。请单独检查曾用的数据位置或自定义输出目录。语音模型使用可能与其他程序共用的 Hugging Face 缓存。删除 Kalino 目录不会清空该缓存、撤销凭据或删除已经发给服务商的数据。撤销授权或删除远端数据请使用相应服务的管理功能。

如有问题，可[提交公开 issue](https://github.com/anycua/kalino/issues)。请勿在其中贴出凭据或私人内容。本政策的更新会在本仓库公布。
