<p align="center">
  <img alt="Kalino：以全双工语音实现语速级的电脑操作" src="banner_zh.svg" width="100%">
</p>

<p align="center"><a href="../../README.md">English</a> · <b>简体中文</b></p>

<p align="center">
  <a href="https://pypi.org/project/kalino/"><img alt="PyPI" src="https://img.shields.io/pypi/v/kalino?style=flat-square&logo=pypi&logoColor=white&color=3E7BFA"></a>
  <a href="https://heykalino.com/zh-cn/"><img alt="Website" src="https://img.shields.io/badge/Website-heykalino.com-47BDB2?style=flat-square&logo=googlechrome&logoColor=white"></a>
  <a href="https://heykalino.com/zh-cn/docs/"><img alt="Docs" src="https://img.shields.io/badge/Docs-latest-209D93?style=flat-square&logo=astro&logoColor=white"></a>
  <a href="../../LICENSE"><img alt="License" src="https://img.shields.io/badge/License-Apache_2.0-E5484D?style=flat-square&logo=apache&logoColor=white"></a>
  <br>
  <a href="#快速开始"><img alt="macOS" src="https://img.shields.io/badge/macOS-15%2B-7C5CFF?style=flat-square&logo=apple&logoColor=white"></a>
  <a href="#快速开始"><img alt="Linux" src="https://img.shields.io/badge/Linux-X11-FCC624?style=flat-square&logo=linux&logoColor=black"></a>
  <a href="#快速开始"><img alt="Windows" src="https://img.shields.io/badge/Windows-x64-0078D4?style=flat-square&logo=data:image%2Fsvg%2Bxml;base64,PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnIHZpZXdCb3g9JzAgMCAyNCAyNCc%2BPHBhdGggZmlsbD0nd2hpdGUnIGQ9J00wIDBoMTEuM3YxMS4zSDB6TTEyLjcgMEgyNHYxMS4zSDEyLjd6TTAgMTIuN2gxMS4zVjI0SDB6TTEyLjcgMTIuN0gyNFYyNEgxMi43eicvPjwvc3ZnPg%3D%3D"></a>
  <a href="#模型"><img alt="ChatGPT" src="https://img.shields.io/badge/ChatGPT-plan-10A37F?style=flat-square&logo=data:image%2Fsvg%2Bxml;base64,PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnIHZpZXdCb3g9JzAgMCAyNCAyNCc%2BPHBhdGggZmlsbD0nd2hpdGUnIGQ9J00xMiAyQzYuNSAyIDIgNS45IDIgMTAuN2MwIDIuNiAxLjMgNC45IDMuNCA2LjVMNC42IDIybDUtMi42Yy44LjIgMS42LjMgMi40LjMgNS41IDAgMTAtMy45IDEwLTguN1MxNy41IDIgMTIgMnonLz48L3N2Zz4%3D"></a>
  <a href="#模型"><img alt="Claude" src="https://img.shields.io/badge/Claude-API-D97757?style=flat-square&logo=claude&logoColor=white"></a>
  <a href="#模型"><img alt="DeepSeek" src="https://img.shields.io/badge/DeepSeek-API-4D6BFE?style=flat-square&logo=deepseek&logoColor=white"></a>
  <a href="#模型"><img alt="Qwen" src="https://img.shields.io/badge/Qwen4-local-615CED?style=flat-square&logo=qwen&logoColor=white"></a>
</p>

<p align="center"><a href="#-动态">动态</a> · <a href="#快速开始">快速开始</a> · <a href="#应用场景">应用场景</a> · <a href="#模型">模型</a> · <a href="#选项">选项</a></p>

<p align="center">
  <img alt="Kalino：一套内核，任意桌面，任意模型" src="poster_zh.svg" width="100%">
</p>

[Kalino](https://heykalino.com/zh-cn/docs/) 是开源版 Skydive，用语音操作电脑的桌面智能体。你说要做什么，它就在你眼前点击、打字、打开程序。每次响应 1.5 秒，全双工实时交互，也可以本地部署、保护隐私。

## 🔥 动态

- 🎉 **2026-12-25** 我们发布了 [Kalino 0.2.1](https://github.com/anycua/kalino/releases/tag/v0.2.1)，速度更快，操作更准，一次能连续执行更多步骤。
- 🎬 **2026-12-25** 我们在 YouTube 上传了实测视频，👉 [看看实操表现](https://www.youtube.com/watch?v=A-lNqd_bwKo)。
- 🎉 **2026-12-23** 我们发布了 [Kalino 0.2.0](https://github.com/anycua/kalino/releases/tag/v0.2.0)，核心用 Rust 重写，新增 Windows 支持。
- 🎉 **2026-12-21** Kalino 0.1.0 发布到 [PyPI](https://pypi.org/project/kalino/)，支持 macOS 和 Linux，可用 ChatGPT 订阅、API key 或自己部署的服务。
- 🌐 **2026-12-21** 官网 [heykalino.com](https://heykalino.com/zh-cn/) 上线，附[文档](https://heykalino.com/zh-cn/docs/)。

## 快速开始

Kalino 可以在 Linux（x86_64 和 arm64，X11 会话）、macOS（15 及以上，Apple 芯片）和 Windows（x64）上运行。它是一个编译好的程序，操作桌面的部分和语音识别都随它一起装好。

用 [uv](https://docs.astral.sh/uv/) 安装并启动：

```bash
uv tool install kalino
kalino
```

没有 uv 的话，一行命令也能装好，装完运行 `kalino`。Linux 或 macOS 上：

```bash
curl -LsSf https://heykalino.com/install.sh | sh
kalino
```

提示找不到 `kalino` 的话，重开一个终端窗口再运行。

Windows 上，在 PowerShell 或 cmd 里运行：

```powershell
powershell -ExecutionPolicy ByPass -c "irm https://heykalino.com/install.ps1 | iex"
```

装完打开一个新的终端窗口，运行：

```powershell
kalino
```

第一次启动会让你选模型：ChatGPT 订阅、API key 或自己部署的服务，还会下载语音模型（约 1 GB，只下一次）。Mac 上另要给终端打开四项权限：屏幕录制、辅助功能、输入监控、麦克风，给齐后自动继续。然后直接说。Mac 上单击右 Command 停止听，连按两下接着听。中文界面：`kalino --lang zh`，设一次就记住。

你的 API key 和 ChatGPT 登录信息分别存在 `keys.json` 和 `chatgpt.json` 两个文件里，都在 Kalino 的设置文件夹 `~/.config/kalino` 中（Windows 上是 `%USERPROFILE%\.config\kalino`），只有你自己能读。

要切换登录方式或者退出：

```bash
kalino login
kalino logout
```

## 应用场景

<p align="center">
  <img alt="四个应用场景：桌面文件按月份归档，三张收据录进表格并求和，买咖啡豆时先问过你再付款，打开深色模式" src="stories_zh.svg" width="100%">
</p>

Kalino 像人一样在你的应用里点击、打字。中途改口，它马上重新规划。说「等一下」，它就停下。发送、删除、付款之前，它会先问你。

## 模型

<p align="center">
  <img alt="响应时间：Qwen4-35B-A3B 本地部署，说完到动手 1.5 秒，单次模型调用 1.5 秒；deepseek-flash 2.4 秒、1.6 秒；gpt-6.1-terra 3.8 秒、3.6 秒；gpt-6.3-astra 3.9 秒、2.9 秒；gpt-6.2-sol 4.8 秒、3.6 秒" src="models_zh.svg" width="100%">
</p>

在自己的 GPU 上，Qwen4-35B-A3B 在你说完 1.5 秒后动手。走 API 的 deepseek-flash 要 2.4 秒。Claude、Gemini 等其他 API，自己部署和全部设置见 [heykalino.com/zh-cn/docs](https://heykalino.com/zh-cn/docs/)。

<p align="center">
  <img alt="你让 Kalino 约 Lisa 周二三点开会、再发邮件告诉她，接着说等等改到周三；它边听边干活，马上停下、回应，把会挪到周三，写好邮件，问过你再发，最后说好了" src="duplex_zh.svg" width="100%">
</p>
<p align="center"><em>Kalino 边做边听，中途改主意也来得及。</em></p>

<p align="center">
  <img alt="自己部署时：你说话，电脑把语音识别成文字，自己服务器上的模型发回操作，什么都不上传到云端" src="private_zh.svg" width="100%">
</p>

无论用哪个模型，语音都在你的电脑上识别，声音不会离开它。模型也自己部署时（自己的 GPU 或服务器），截图和你说的话同样留在你手里；走 API 时，这些会发给对应的服务商。每次使用的记录留在本机 `~/.local/share/kalino/runs`，保存 14 天。

## 选项

| 选项 | 作用 |
|---|---|
| `kalino "打开计算器"` | 启动后先办这一件；加 `--no-mic` 只办它，办完退出 |
| `kalino login chatgpt` | 在浏览器里登录 ChatGPT 订阅 |
| `kalino login deepseek --cap 5` | 用你的 key 走 API（claude、deepseek、gemini 或 openai），总共最多花 5 美元 |
| `kalino --server http://127.0.0.1:8000/v1` | 仅本次使用自己部署的模型服务，任何兼容 OpenAI 的接口，比如 vLLM（长期使用：`kalino login server`） |
| `kalino --lang zh` | 界面改用中文，以后都用（`en` 换回英文） |
| `kalino --dangerously-skip-approvals send` | 发送前不再询问；也可以是 delete、pay 或 all |

## Friendly Links

- [LINUX DO](https://linux.do)

## 许可证

Apache-2.0
