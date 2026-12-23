"""Which kind of OpenAI-compatible server answers at a URL: vLLM, llama.cpp's llama-server or Ollama (LM Studio and
any other as one of none of these); the models one serves, best first; and which to start on this machine.

The planner asks once, at the start, because they keep pictures differently: vLLM holds each picture it has read by
its uuid, so a picture goes out once and later requests name it; llama-server and Ollama take no uuid, so every
picture goes out whole in every request (their prompt cache still finds the shared prefix)."""
from __future__ import annotations

import subprocess
from dataclasses import dataclass

from .api import get

VLLM, LLAMA_CPP, OLLAMA = "vllm", "llama.cpp", "ollama"
SERVER_KINDS = (VLLM, LLAMA_CPP, OLLAMA)
SERVER_NAMES = {VLLM: "vLLM", LLAMA_CPP: "llama.cpp", OLLAMA: "Ollama"}     # each as its makers write it
RESENDS = frozenset({LLAMA_CPP, OLLAMA, ""})  # the kinds that need every picture in every request: all but vLLM
# Where each listens when started with its defaults: vllm serve, llama-server, ollama serve, LM Studio's server.
DEFAULT_URLS = ("http://127.0.0.1:8000/v1", "http://127.0.0.1:8080/v1", "http://127.0.0.1:11434/v1",
                "http://127.0.0.1:1234/v1")


def _get(url: str, key: str, timeout: float) -> dict:
    return get(url, {"Authorization": f"Bearer {key}"} if key else {}, timeout, retries=0)


def server_kind(url: str, key: str = "", timeout: float = 5.0) -> str:
    """vllm, llama.cpp or ollama for the server at this .../v1 URL, read off who its model list says owns the
    models (vLLM writes "vllm", llama-server "llamacpp") or off Ollama's own /api/version; "" for any other server,
    or one that does not answer."""
    try:
        models = _get(url.rstrip("/") + "/models", key, timeout).get("data") or []
    except Exception:
        models = []
    owners = {str(m.get("owned_by", "")).lower() for m in models if isinstance(m, dict)}
    if "vllm" in owners:
        return VLLM
    if "llamacpp" in owners:
        return LLAMA_CPP
    try:
        if "version" in _get(url.rstrip("/").removesuffix("/v1") + "/api/version", key, timeout):
            return OLLAMA
    except Exception:
        pass
    return ""


def local_models(urls: tuple[str, ...] = DEFAULT_URLS, timeout: float = 0.5,
                 key: str = "") -> list[tuple[str, str, str]]:
    """The models served at these addresses (this machine's servers' default ones unless given), as (url, model,
    kind): what a user who started vllm serve, llama-server or ollama serve with its defaults has running. A server
    that asks for a key other than `key` is passed over (its key is the user's to give)."""
    out = []
    for url in urls:
        try:
            models = _get(url.rstrip("/") + "/models", key, timeout).get("data") or []
        except Exception:
            continue
        kind = server_kind(url, key, timeout=timeout)
        out += [(url, str(m["id"]), kind) for m in models if isinstance(m, dict) and m.get("id")]
    return out


def qwen_form(model: str) -> bool:
    """Whether a model served this way is planned in Qwen's own computer-use form (planner/vlm.py): a Qwen. Any other
    is planned as an API's model is (planner/chatgpt.py)."""
    return "qwen" in model.lower()


def ranked(models: list[str]) -> list[str]:
    """A server's models, the one to start with first: a Qwen4, then an older Qwen (an Ollama may hold a small
    text-only Qwen3 beside it), then the others, each in the server's own order."""
    return sorted(models, key=lambda m: (not qwen_form(m), "qwen4" not in m.lower()))


@dataclass(frozen=True)
class GPU:
    name: str
    gib: float           # its memory; for one that shares the machine's memory (GB10), the machine's
    shared: bool         # shares the machine's memory with the CPU
    cc: float            # compute capability: 8.0 Ampere, 8.9 Ada, 9.0 Hopper, 12.1 GB10


def parse_gpus(smi: str, machine_gib: float) -> list[GPU]:
    """The GPUs in nvidia-smi --query-gpu=name,memory.total,compute_cap --format=csv,noheader,nounits output; a GPU
    that reports no memory of its own ([N/A]) shares the machine's."""
    out = []
    for line in smi.strip().splitlines():
        parts = [p.strip() for p in line.rsplit(",", 2)]
        if len(parts) != 3:
            continue
        name, mib, cc = parts
        try:
            shared, gib = (False, float(mib) / 1024) if mib.replace(".", "", 1).isdigit() else (True, machine_gib)
            out.append(GPU(name, round(gib, 1), shared, float(cc)))
        except ValueError:
            continue
    return out


def gpus() -> list[GPU]:
    """This machine's NVIDIA GPUs; empty when it has none (or no nvidia-smi)."""
    try:
        smi = subprocess.run(["nvidia-smi", "--query-gpu=name,memory.total,compute_cap",
                              "--format=csv,noheader,nounits"], capture_output=True, text=True, timeout=10).stdout
        kib = next(int(ln.split()[1]) for ln in open("/proc/meminfo") if ln.startswith("MemTotal:"))
    except (OSError, subprocess.SubprocessError, StopIteration, ValueError):
        return []
    return parse_gpus(smi, kib / 1024 ** 2)


@dataclass(frozen=True)
class Serving:
    backend: str         # VLLM or LLAMA_CPP
    weights: str         # the Hugging Face repository it serves
    command: str         # starts it at the backend's default address (DEFAULT_URLS), where kalino start finds it


FP8, INT4, NVFP4 = ("Qwen/Qwen4-35B-A3B-FP8", "ultimaterex/Qwen4-35B-A3B-W4A16-AutoRound",
                    "kenwaylabs/Qwen4-35B-A3B-NVFP4")
GGUF = "unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS"
# vLLM serves Qwen4 from its CUDA 13 image; the flags are the ones our measured servers run with (an H200 and a
# GB10): prefix caching, MTP with 3 draft tokens, up to
# 24 pictures, the model's own tool and reasoning parsers.
VLLM_SERVE = ("docker run --gpus all --ipc=host -p 127.0.0.1:8000:8000 -v ~/.cache/huggingface:/root/.cache/huggingface"
              " vllm/vllm-openai:qwen4 {weights} --served-model-name qwen4-35b-a3b --trust-remote-code"
              " --max-model-len {context} --limit-mm-per-prompt '{{\"image\": 24, \"video\": 0}}'"
              " --mm-processor-cache-gb 16 --enable-prefix-caching --enable-auto-tool-choice --tool-call-parser qwen4"
              " --reasoning-parser qwen4 --speculative-config '{{\"method\": \"mtp\", \"num_speculative_tokens\": 3}}'"
              "{extra}")
# On memory shared with the CPU: the 20.5G n-gram table stays in the checkpoint files, the KV cache gets 6G, and
# vLLM takes about 40G in all.
SHARED_EXTRA = (" --engram-config '{\"disk_offload\": true}' --kv-cache-memory-bytes 6G"
                " --gpu-memory-utilization 0.35")
# One slot, so a request has the whole context; past thinking kept as Qwen4's own encoder keeps it; MTP drafts.
LLAMA_SERVE = f"llama-server -hf {GGUF} --jinja -ngl 999 -fa on -c 131072 -np 1 --spec-type draft-mtp"


def servings(gpu: GPU | None) -> list[Serving]:
    """How to serve Qwen4-35B-A3B on a machine whose biggest NVIDIA GPU is this one, the better choice first; empty
    when the GPU holds too little (or there is none) and the model is better served elsewhere."""
    if gpu is None or gpu.gib < 22:                      # the 4-bit weights a GPU holds are about 19G
        return []
    llama = Serving(LLAMA_CPP, GGUF, LLAMA_SERVE)
    if gpu.cc < 8.9:                                     # vLLM's Qwen4 kernels start at Ada
        return [llama]
    if gpu.shared:
        return [Serving(VLLM, NVFP4, VLLM_SERVE.format(weights=NVFP4, context=65536, extra=SHARED_EXTRA)), llama]
    if gpu.gib >= 70:
        return [Serving(VLLM, FP8, VLLM_SERVE.format(weights=FP8, context=131072, extra="")), llama]
    if gpu.gib >= 40:     # INT4 on an H200: 20.6G of weights, 2.4G more, 3.4G of activations, graphs, then the cache
        return [Serving(VLLM, INT4, VLLM_SERVE.format(weights=INT4, context=65536, extra="")), llama]
    return [llama]
