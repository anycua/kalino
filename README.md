<p align="center">
  <img alt="Kalino: computer use at the speed of speech, with full-duplex voice" src=".github/assets/banner.svg" width="100%">
</p>

<p align="center"><b>English</b> · <a href=".github/assets/README_zh.md">简体中文</a></p>

<p align="center">
  <a href="https://pypi.org/project/kalino/"><img alt="PyPI" src="https://img.shields.io/pypi/v/kalino?style=flat-square&logo=pypi&logoColor=white&color=3E7BFA"></a>
  <a href="https://heykalino.com"><img alt="Website" src="https://img.shields.io/badge/Website-heykalino.com-47BDB2?style=flat-square&logo=googlechrome&logoColor=white"></a>
  <a href="https://heykalino.com/docs/"><img alt="Docs" src="https://img.shields.io/badge/Docs-latest-209D93?style=flat-square&logo=astro&logoColor=white"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/License-Apache_2.0-E5484D?style=flat-square&logo=apache&logoColor=white"></a>
  <a href="#quick-start"><img alt="Python" src="https://img.shields.io/badge/Python-3.11%2B-F28E2B?style=flat-square&logo=python&logoColor=white"></a>
  <br>
  <a href="#quick-start"><img alt="macOS" src="https://img.shields.io/badge/macOS-15%2B-7C5CFF?style=flat-square&logo=apple&logoColor=white"></a>
  <a href="#quick-start"><img alt="Linux" src="https://img.shields.io/badge/Linux-X11-FCC624?style=flat-square&logo=linux&logoColor=black"></a>
  <a href="client/win"><img alt="Windows" src="https://img.shields.io/badge/Windows-preview-0078D4?style=flat-square&logo=data:image%2Fsvg%2Bxml;base64,PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnIHZpZXdCb3g9JzAgMCAyNCAyNCc%2BPHBhdGggZmlsbD0nd2hpdGUnIGQ9J00wIDBoMTEuM3YxMS4zSDB6TTEyLjcgMEgyNHYxMS4zSDEyLjd6TTAgMTIuN2gxMS4zVjI0SDB6TTEyLjcgMTIuN0gyNFYyNEgxMi43eicvPjwvc3ZnPg%3D%3D"></a>
  <a href="#models"><img alt="ChatGPT" src="https://img.shields.io/badge/ChatGPT-plan-10A37F?style=flat-square&logo=data:image%2Fsvg%2Bxml;base64,PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnIHZpZXdCb3g9JzAgMCAyNCAyNCc%2BPHBhdGggZmlsbD0nd2hpdGUnIGQ9J00xMiAyQzYuNSAyIDIgNS45IDIgMTAuN2MwIDIuNiAxLjMgNC45IDMuNCA2LjVMNC42IDIybDUtMi42Yy44LjIgMS42LjMgMi40LjMgNS41IDAgMTAtMy45IDEwLTguN1MxNy41IDIgMTIgMnonLz48L3N2Zz4%3D"></a>
  <a href="#models"><img alt="Claude" src="https://img.shields.io/badge/Claude-API-D97757?style=flat-square&logo=claude&logoColor=white"></a>
  <a href="#models"><img alt="DeepSeek" src="https://img.shields.io/badge/DeepSeek-API-4D6BFE?style=flat-square&logo=deepseek&logoColor=white"></a>
  <a href="#models"><img alt="Qwen" src="https://img.shields.io/badge/Qwen4-local-615CED?style=flat-square&logo=qwen&logoColor=white"></a>
</p>

<p align="center"><a href="#quick-start">Quick start</a> · <a href="#models">Models</a> · <a href="https://heykalino.com/docs/">Docs</a></p>

Kalino is the open-source Skydive: a voice agent for your computer. Say what you want, and it clicks, types and opens things while you watch.

<p align="center">
  <img alt="1.5 s every response; full-duplex, in real time; self-hosted and private" src=".github/assets/highlights.svg" width="100%">
</p>

## Quick start

On a Mac (macOS 15+, Apple silicon) or Linux (an X11 session):

```bash
uv tool install kalino
kalino
```

The first start asks which model to use: your ChatGPT plan, an API key or your own server. Then just speak. On a Mac, tap Right Command to stop listening, twice to listen again. Esc stops what it is doing.

To switch how you sign in, or to log out:

```bash
kalino login
kalino logout
```

Windows is a preview, built from source: [client/win](client/win).

### From source (macOS/Linux)

```bash
git clone https://github.com/anycua/kalino && cd kalino
uv tool install .
kalino
```

## Models

<p align="center">
  <img alt="Response times: Qwen4-35B-A3B self-hosted 1.5 s from last word to action, 1.5 s a model call; deepseek-flash 2.4 s, 1.6 s; gpt-6.1-terra 3.8 s, 3.6 s; gpt-6.3-astra 3.9 s, 2.9 s; gpt-6.2-sol 4.8 s, 3.6 s" src=".github/assets/models.svg" width="100%">
</p>

Claude, Gemini and other APIs, your own GPU and every setting: [heykalino.com/docs](https://heykalino.com/docs/).

## License

Apache-2.0
