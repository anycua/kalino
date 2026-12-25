<p align="center">
  <img alt="Kalino: computer use at the speed of speech, with full-duplex voice" src=".github/assets/banner.svg" width="100%">
</p>

<p align="center"><b>English</b> · <a href=".github/assets/README_zh.md">简体中文</a></p>

<p align="center">
  <a href="https://pypi.org/project/kalino/"><img alt="PyPI" src="https://img.shields.io/pypi/v/kalino?style=flat-square&logo=pypi&logoColor=white&color=3E7BFA"></a>
  <a href="https://heykalino.com"><img alt="Website" src="https://img.shields.io/badge/Website-heykalino.com-47BDB2?style=flat-square&logo=googlechrome&logoColor=white"></a>
  <a href="https://heykalino.com/docs/"><img alt="Docs" src="https://img.shields.io/badge/Docs-latest-209D93?style=flat-square&logo=astro&logoColor=white"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/License-Apache_2.0-E5484D?style=flat-square&logo=apache&logoColor=white"></a>
  <br>
  <a href="#quick-start"><img alt="macOS" src="https://img.shields.io/badge/macOS-15%2B-7C5CFF?style=flat-square&logo=apple&logoColor=white"></a>
  <a href="#quick-start"><img alt="Linux" src="https://img.shields.io/badge/Linux-X11-FCC624?style=flat-square&logo=linux&logoColor=black"></a>
  <a href="#quick-start"><img alt="Windows" src="https://img.shields.io/badge/Windows-x64-0078D4?style=flat-square&logo=data:image%2Fsvg%2Bxml;base64,PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnIHZpZXdCb3g9JzAgMCAyNCAyNCc%2BPHBhdGggZmlsbD0nd2hpdGUnIGQ9J00wIDBoMTEuM3YxMS4zSDB6TTEyLjcgMEgyNHYxMS4zSDEyLjd6TTAgMTIuN2gxMS4zVjI0SDB6TTEyLjcgMTIuN0gyNFYyNEgxMi43eicvPjwvc3ZnPg%3D%3D"></a>
  <a href="#models"><img alt="ChatGPT" src="https://img.shields.io/badge/ChatGPT-plan-10A37F?style=flat-square&logo=data:image%2Fsvg%2Bxml;base64,PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnIHZpZXdCb3g9JzAgMCAyNCAyNCc%2BPHBhdGggZmlsbD0nd2hpdGUnIGQ9J00xMiAyQzYuNSAyIDIgNS45IDIgMTAuN2MwIDIuNiAxLjMgNC45IDMuNCA2LjVMNC42IDIybDUtMi42Yy44LjIgMS42LjMgMi40LjMgNS41IDAgMTAtMy45IDEwLTguN1MxNy41IDIgMTIgMnonLz48L3N2Zz4%3D"></a>
  <a href="#models"><img alt="Claude" src="https://img.shields.io/badge/Claude-API-D97757?style=flat-square&logo=claude&logoColor=white"></a>
  <a href="#models"><img alt="DeepSeek" src="https://img.shields.io/badge/DeepSeek-API-4D6BFE?style=flat-square&logo=deepseek&logoColor=white"></a>
  <a href="#models"><img alt="Qwen" src="https://img.shields.io/badge/Qwen4-local-615CED?style=flat-square&logo=qwen&logoColor=white"></a>
</p>

<p align="center"><a href="#-news">News</a> · <a href="#quick-start">Quick start</a> · <a href="#use-cases">Use cases</a> · <a href="#models">Models</a> · <a href="#options">Options</a></p>

<p align="center">
  <img alt="Kalino: one core, any desktop, any model" src=".github/assets/poster.svg" width="100%">
</p>

[Kalino](https://heykalino.com/docs/) is the open-source Skydive: a voice agent for your computer. Say what you want, and it clicks, types and opens things while you watch. It answers in 1.5 s, keeps listening while it works, and can run self-hosted and private.

## 🔥 News

- 🎉 **2026-12-25** Introducing [Kalino 0.2.1](https://github.com/anycua/kalino/releases/tag/v0.2.1): batched execution, up to 12 actions per turn, with target verification before every click.
- 🎬 **2026-12-25** Our [demo video](https://www.youtube.com/watch?v=VuxPY-w-cfQ) is on YouTube: Kalino looks up two years and works out the gap on a calculator, all by voice (90 s).
- 🎉 **2026-12-23** Kalino 0.2.0 is one compiled program on Linux, macOS and Windows.
- 🎉 **2026-12-21** We released Kalino 0.1.0 on [PyPI](https://pypi.org/project/kalino/) for macOS and Linux, with your ChatGPT plan, an API key or your own server.
- 🌐 **2026-12-21** We opened [heykalino.com](https://heykalino.com), with the [docs](https://heykalino.com/docs/).

## Quick start

Kalino runs on Linux (x86_64 and arm64, in an X11 session), on macOS 15+ with Apple silicon, and on Windows (x64). It is one compiled program, with its desktop agent and its speech recognition beside it.

Install it with [uv](https://docs.astral.sh/uv/) and start it:

```bash
uv tool install kalino
kalino
```

Without uv, one line installs it, and then you run `kalino`. On Linux or macOS:

```bash
curl -LsSf https://heykalino.com/install.sh | sh
kalino
```

If the terminal cannot find `kalino`, open a new one and run it there.

On Windows, in PowerShell or cmd:

```powershell
powershell -ExecutionPolicy ByPass -c "irm https://heykalino.com/install.ps1 | iex"
```

Then, in a new terminal:

```powershell
kalino
```

The first start asks which model to use: your ChatGPT plan, an API key or your own server. It also downloads the voice models (about 1 GB, once), and on a Mac it waits while you grant your terminal four permissions: Screen Recording, Accessibility, Input Monitoring and Microphone. Then just speak. On a Mac, tap Right Command to stop listening, twice to listen again.

Your API keys and your ChatGPT sign-in are kept in two files in Kalino's settings folder, `keys.json` and `chatgpt.json` in `~/.config/kalino` (on Windows `%USERPROFILE%\.config\kalino`), and only you can read them.

To switch how you sign in, or to log out:

```bash
kalino login
kalino logout
```

## Use cases

<p align="center">
  <img alt="Four use cases: the files on the desktop filed by month, three receipts entered in a spreadsheet and summed, coffee beans bought after it asks before paying, and Dark Mode turned on" src=".github/assets/stories.svg" width="100%">
</p>

Kalino works in your apps as you would, by clicking and typing. Change the request halfway and it re-plans at once. Say "wait" and it stops. It asks before it sends, deletes or pays.

## Models

<p align="center">
  <img alt="Response times: Qwen4-35B-A3B self-hosted 1.5 s from last word to action, 1.5 s a model call; deepseek-flash 2.4 s, 1.6 s; gpt-6.1-terra 3.8 s, 3.6 s; gpt-6.3-astra 3.9 s, 2.9 s; gpt-6.2-sol 4.8 s, 3.6 s" src=".github/assets/models.svg" width="100%">
</p>

On your own GPU, Qwen4-35B-A3B acts 1.5 s after your last word. Through APIs, deepseek-flash takes 2.4 s. Claude, Gemini and other APIs, your own GPU and every setting: [heykalino.com/docs](https://heykalino.com/docs/).

<p align="center">
  <img alt="You ask Kalino to book Lisa for Tuesday at 3 and email her, then say wait, make it Wednesday; it works while you speak, stops at once, answers, moves the meeting, writes the mail, asks before sending it and says when it is done" src=".github/assets/duplex.svg" width="100%">
</p>
<p align="center"><em>Kalino listens while it works, so you can change your mind halfway.</em></p>

<p align="center">
  <img alt="Self-hosted: you speak, your computer turns the speech into words, the model on your own server sends back actions, and nothing is uploaded to the cloud" src=".github/assets/private.svg" width="100%">
</p>

Speech is always recognized on your computer, whichever model you use, so your voice never leaves it. When you also run the model yourself, on your own GPU or server, the screenshots and your words stay with you too; through an API, they go to that provider. A record of each session stays on your computer for 14 days, in `~/.local/share/kalino/runs`.

## Options

| Option | What it does |
|---|---|
| `kalino "open the calculator"` | starts with a request you type; with `--no-mic`, does just that and quits |
| `kalino login chatgpt` | signs in with your ChatGPT plan in the browser |
| `kalino login deepseek --cap 5` | an API with your key (claude, deepseek, gemini or openai), spending at most 5 USD in all |
| `kalino --server http://127.0.0.1:8000/v1` | this time, your own model server, any OpenAI-compatible endpoint such as vLLM (`kalino login server` keeps one) |
| `kalino --lang zh` | speaks Chinese from now on (`en` for English) |
| `kalino --dangerously-skip-approvals send` | sends without asking first; also delete, pay or all |

## Friendly Links

- [LINUX DO](https://linux.do)

## License

Apache-2.0
