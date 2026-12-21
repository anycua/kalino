<p align="center">
  <img alt="Kalino：以全双工语音实现语速级的电脑操作" src="banner_zh.svg" width="100%">
</p>

<p align="center"><a href="../../README.md">English</a> · <b>简体中文</b></p>

<p align="center">
  <a href="https://pypi.org/project/kalino/"><img alt="PyPI" src="https://img.shields.io/pypi/v/kalino?style=flat-square&logo=pypi&logoColor=white&color=3E7BFA"></a>
  <a href="https://heykalino.com/zh-cn/"><img alt="Website" src="https://img.shields.io/badge/Website-heykalino.com-47BDB2?style=flat-square&logo=googlechrome&logoColor=white"></a>
  <a href="https://heykalino.com/zh-cn/docs/"><img alt="Docs" src="https://img.shields.io/badge/Docs-latest-209D93?style=flat-square&logo=astro&logoColor=white"></a>
  <a href="../../LICENSE"><img alt="License" src="https://img.shields.io/badge/License-Apache_2.0-E5484D?style=flat-square&logo=apache&logoColor=white"></a>
  <a href="#快速开始"><img alt="Python" src="https://img.shields.io/badge/Python-3.11%2B-F28E2B?style=flat-square&logo=python&logoColor=white"></a>
  <br>
  <a href="#快速开始"><img alt="macOS" src="https://img.shields.io/badge/macOS-15%2B-7C5CFF?style=flat-square&logo=apple&logoColor=white"></a>
  <a href="#快速开始"><img alt="Linux" src="https://img.shields.io/badge/Linux-X11-FCC624?style=flat-square&logo=linux&logoColor=black"></a>
  <a href="../../client/win"><img alt="Windows" src="https://img.shields.io/badge/Windows-preview-0078D4?style=flat-square&logo=data:image%2Fsvg%2Bxml;base64,PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnIHZpZXdCb3g9JzAgMCAyNCAyNCc%2BPHBhdGggZmlsbD0nd2hpdGUnIGQ9J00wIDBoMTEuM3YxMS4zSDB6TTEyLjcgMEgyNHYxMS4zSDEyLjd6TTAgMTIuN2gxMS4zVjI0SDB6TTEyLjcgMTIuN0gyNFYyNEgxMi43eicvPjwvc3ZnPg%3D%3D"></a>
  <a href="#模型"><img alt="ChatGPT" src="https://img.shields.io/badge/ChatGPT-plan-10A37F?style=flat-square&logo=data:image%2Fsvg%2Bxml;base64,PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnIHZpZXdCb3g9JzAgMCAyNCAyNCc%2BPHBhdGggZmlsbD0nd2hpdGUnIGQ9J00xMiAyQzYuNSAyIDIgNS45IDIgMTAuN2MwIDIuNiAxLjMgNC45IDMuNCA2LjVMNC42IDIybDUtMi42Yy44LjIgMS42LjMgMi40LjMgNS41IDAgMTAtMy45IDEwLTguN1MxNy41IDIgMTIgMnonLz48L3N2Zz4%3D"></a>
  <a href="#模型"><img alt="Claude" src="https://img.shields.io/badge/Claude-API-D97757?style=flat-square&logo=claude&logoColor=white"></a>
  <a href="#模型"><img alt="DeepSeek" src="https://img.shields.io/badge/DeepSeek-API-4D6BFE?style=flat-square&logo=deepseek&logoColor=white"></a>
  <a href="#模型"><img alt="Qwen" src="https://img.shields.io/badge/Qwen4-local-615CED?style=flat-square&logo=qwen&logoColor=white"></a>
</p>

<p align="center"><a href="#快速开始">快速开始</a> · <a href="#模型">模型</a> · <a href="https://heykalino.com/zh-cn/docs/">文档</a></p>

Kalino 是开源版 Skydive，用语音操作电脑的桌面智能体。你说要做什么，它就在你眼前点击、打字、打开程序。

<p align="center">
  <img alt="每次响应 1.5 秒；全双工实时交互；本地部署，保护隐私" src="highlights_zh.svg" width="100%">
</p>

## 快速开始

Mac（macOS 15 及以上，Apple 芯片）或 Linux（X11 会话）上：

```bash
uv tool install kalino
kalino
```

第一次启动会让你选模型：ChatGPT 订阅、API key 或自己部署的服务。然后直接说。Mac 上单击右 Command 停止听，连按两下接着听。Esc 停下手上的事。中文界面：`KALINO_LANG=zh kalino`。

要切换登录方式或者退出：

```bash
kalino login
kalino logout
```

Windows 是预览版，要从源码编译：[client/win](../../client/win)。

### 从源码安装（macOS/Linux）

```bash
git clone https://github.com/anycua/kalino && cd kalino
uv tool install .
kalino
```

## 模型

<p align="center">
  <img alt="响应时间：Qwen4-35B-A3B 本地部署，说完到动手 1.5 秒，单次模型调用 1.5 秒；deepseek-flash 2.4 秒、1.6 秒；gpt-6.1-terra 3.8 秒、3.6 秒；gpt-6.3-astra 3.9 秒、2.9 秒；gpt-6.2-sol 4.8 秒、3.6 秒" src="models_zh.svg" width="100%">
</p>

Claude、Gemini 等其他 API，自己部署和全部设置见 [heykalino.com/zh-cn/docs](https://heykalino.com/zh-cn/docs/)。

## 许可证

Apache-2.0
