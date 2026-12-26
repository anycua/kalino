"""SkyVox local Qwen3-ASR server with real idle VRAM offload (RAM) & full process unload.

Architecture (single script, two roles):
  - Supervisor (default): pure-stdlib HTTP proxy (~18 MiB RAM, 0 MiB VRAM). Never imports torch.
    Owns the GPU worker child inside a Windows Job Object (KILL_ON_JOB_CLOSE) so no orphan VRAM
    process can ever survive if the supervisor is terminated.
  - Worker (--worker): loads Qwen3-ASR-0.6B on CUDA BF16 and handles /offload (moving model +
    non-buffer CUDA tensors to CPU + clearing cuBLAS workspaces so torch allocated/reserved = 0 MiB)
    and ~225 ms RAM -> GPU hot-wake.
  - Full unload policy ("unload"): supervisor terminates the GPU worker process completely,
    reclaiming 100% VRAM (including CUDA Driver context) and ~2.2+ GiB RAM. Next transcription
    automatically respawns the worker and completes the request.
"""
import argparse
import ctypes
from ctypes import wintypes
import http.client
import http.server
import json
import os
import secrets
import socket
import subprocess
import sys
import threading
import time
from pathlib import Path

os.environ.setdefault("HF_HUB_OFFLINE", "1")

MODEL = "Qwen3-ASR-0.6B"
DEFAULT_MODEL_DIR = str(Path(__file__).resolve().parent / "models" / MODEL)


# =====================================================================
# Windows Job Object helper (ensures worker dies if supervisor is killed)
# =====================================================================

class _WinJobObject:
    def __init__(self):
        self._handle = None
        if os.name != "nt":
            return
        k32 = ctypes.WinDLL("kernel32", use_last_error=True)
        self.k32 = k32
        k32.CloseHandle.argtypes = [wintypes.HANDLE]
        k32.CloseHandle.restype = wintypes.BOOL
        k32.CreateJobObjectW.restype = wintypes.HANDLE
        k32.CreateJobObjectW.argtypes = [wintypes.LPVOID, wintypes.LPCWSTR]
        self.name = "SkyVox-" + secrets.token_hex(16)
        h = k32.CreateJobObjectW(None, self.name)
        if not h:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            class IO_COUNTERS(ctypes.Structure):
                _fields_ = [
                    ("ReadOperationCount", ctypes.c_uint64),
                    ("WriteOperationCount", ctypes.c_uint64),
                    ("OtherOperationCount", ctypes.c_uint64),
                    ("ReadTransferCount", ctypes.c_uint64),
                    ("WriteTransferCount", ctypes.c_uint64),
                    ("OtherTransferCount", ctypes.c_uint64),
                ]

            class JOBOBJECT_BASIC_LIMIT_INFORMATION(ctypes.Structure):
                _fields_ = [
                    ("PerProcessUserTimeLimit", ctypes.c_int64),
                    ("PerJobUserTimeLimit", ctypes.c_int64),
                    ("LimitFlags", wintypes.DWORD),
                    ("MinimumWorkingSetSize", ctypes.c_size_t),
                    ("MaximumWorkingSetSize", ctypes.c_size_t),
                    ("ActiveProcessLimit", wintypes.DWORD),
                    ("Affinity", ctypes.c_size_t),
                    ("PriorityClass", wintypes.DWORD),
                    ("SchedulingClass", wintypes.DWORD),
                ]

            class JOBOBJECT_EXTENDED_LIMIT_INFORMATION(ctypes.Structure):
                _fields_ = [
                    ("BasicLimitInformation", JOBOBJECT_BASIC_LIMIT_INFORMATION),
                    ("IoInfo", IO_COUNTERS),
                    ("ProcessMemoryLimit", ctypes.c_size_t),
                    ("JobMemoryLimit", ctypes.c_size_t),
                    ("PeakProcessMemoryUsed", ctypes.c_size_t),
                    ("PeakJobMemoryUsed", ctypes.c_size_t),
                ]

            info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION()
            # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x2000
            info.BasicLimitInformation.LimitFlags = 0x2000
            JobObjectExtendedLimitInformation = 9
            k32.SetInformationJobObject.argtypes = [
                wintypes.HANDLE,
                ctypes.c_int,
                wintypes.LPVOID,
                wintypes.DWORD,
            ]
            k32.SetInformationJobObject.restype = wintypes.BOOL
            if not k32.SetInformationJobObject(
                h, JobObjectExtendedLimitInformation, ctypes.byref(info), ctypes.sizeof(info)
            ):
                raise ctypes.WinError(ctypes.get_last_error())
            self._handle = h
        except BaseException:
            k32.CloseHandle(h)
            raise

    @staticmethod
    def join(name):
        # A Windows venv launcher may be a different PID from the interpreter.
        # Join from the actual worker before importing torch, then drop our copy.
        k32 = ctypes.WinDLL("kernel32", use_last_error=True)
        k32.OpenJobObjectW.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.LPCWSTR]
        k32.OpenJobObjectW.restype = wintypes.HANDLE
        k32.GetCurrentProcess.restype = wintypes.HANDLE
        k32.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
        k32.CloseHandle.argtypes = [wintypes.HANDLE]
        h = k32.OpenJobObjectW(0x0001, False, name)  # JOB_OBJECT_ASSIGN_PROCESS
        if not h:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            if not k32.AssignProcessToJobObject(h, k32.GetCurrentProcess()):
                raise ctypes.WinError(ctypes.get_last_error())
        finally:
            k32.CloseHandle(h)

    def close(self):
        if self._handle:
            if not self.k32.CloseHandle(self._handle):
                raise ctypes.WinError(ctypes.get_last_error())
            self._handle = None


def _process_rss():
    if os.name != "nt":
        return 0
    class Counters(ctypes.Structure):
        _fields_ = [("size", wintypes.DWORD), ("faults", wintypes.DWORD),
                    ("peak", ctypes.c_size_t), ("working_set", ctypes.c_size_t),
                    ("other", ctypes.c_size_t * 6)]
    counters = Counters()
    k32 = ctypes.windll.kernel32
    k32.GetCurrentProcess.restype = wintypes.HANDLE
    get_memory = k32.K32GetProcessMemoryInfo
    get_memory.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD]
    if get_memory(k32.GetCurrentProcess(), ctypes.byref(counters), ctypes.sizeof(counters)):
        return counters.working_set
    return 0


def _pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


# =====================================================================
# GPU Worker Role (--worker): owns PyTorch & CUDA context
# =====================================================================

def run_worker(args):
    instance = os.environ.pop("SKYVOX_WORKER_INSTANCE")
    if os.name == "nt":
        _WinJobObject.join(instance)
    import gc
    import io
    import numpy as np
    import psutil
    import soundfile as sf
    import torch
    from flask import Flask, request
    from qwen_asr import Qwen3ASRModel
    from werkzeug.serving import make_server

    app = Flask(__name__)
    app.config["MAX_CONTENT_LENGTH"] = 32 * 1024**2

    lock = threading.Lock()
    state = "gpu"
    moved_extra_tensors = []

    torch.set_num_threads(2)
    if not torch.cuda.is_available() or not torch.cuda.is_bf16_supported():
        raise RuntimeError("Qwen3 requires a CUDA device with BF16 support")

    t0 = time.perf_counter()
    recognizer = Qwen3ASRModel.from_pretrained(
        args.model_dir,
        dtype=torch.bfloat16,
        device_map="cuda:0",
        attn_implementation="sdpa",
        max_inference_batch_size=1,
        max_new_tokens=1024,
    )
    recognizer.model.eval()
    recognizer.model.thinker.generation_config.pad_token_id = 151645
    with torch.inference_mode():
        recognizer.transcribe(audio=(np.zeros(16000, dtype=np.float32), 16000), context="")
    torch.cuda.synchronize()
    print(
        f"[qwen3-worker] loaded to cuda:0 in {(time.perf_counter() - t0) * 1000:.0f} ms (pid={os.getpid()})",
        flush=True,
    )

    def ensure_on_gpu_locked():
        nonlocal state
        if state == "gpu":
            return
        t_w = time.perf_counter()
        recognizer.model.to("cuda:0")
        for owner, attr in moved_extra_tensors:
            val = getattr(owner, attr, None)
            if torch.is_tensor(val) and not val.is_cuda:
                setattr(owner, attr, val.to("cuda:0"))
        moved_extra_tensors.clear()
        torch.cuda.synchronize()
        state = "gpu"
        print(
            f"[qwen3-worker] hot-woke RAM -> cuda:0 in {(time.perf_counter() - t_w) * 1000:.0f} ms",
            flush=True,
        )

    def offload_to_ram_locked():
        nonlocal state
        if state == "ram":
            return
        t_o = time.perf_counter()
        recognizer.model.to("cpu")
        moved_extra_tensors.clear()
        for mod in recognizer.model.modules():
            for attr, val in list(vars(mod).items()):
                if torch.is_tensor(val) and val.is_cuda:
                    setattr(mod, attr, val.to("cpu"))
                    moved_extra_tensors.append((mod, attr))
        for attr, val in list(vars(recognizer).items()):
            if torch.is_tensor(val) and val.is_cuda:
                setattr(recognizer, attr, val.to("cpu"))
                moved_extra_tensors.append((recognizer, attr))
        # The loop variable may still own the final CUDA tensor.
        val = None
        gc.collect()
        torch.cuda.synchronize()
        if hasattr(torch._C, "_cuda_clearCublasWorkspaces"):
            torch._C._cuda_clearCublasWorkspaces()
        torch.cuda.empty_cache()
        if hasattr(torch.cuda, "ipc_collect"):
            torch.cuda.ipc_collect()
        state = "ram"
        print(
            f"[qwen3-worker] offloaded cuda:0 -> RAM in {(time.perf_counter() - t_o) * 1000:.0f} ms "
            f"(alloc={torch.cuda.memory_allocated() / 1048576:.1f} MiB, "
            f"resv={torch.cuda.memory_reserved() / 1048576:.1f} MiB)",
            flush=True,
        )

    @app.get("/health")
    def health():
        mem = psutil.Process().memory_info()
        return dict(
            ok=True,
            pid=os.getpid(),
            instance=instance,
            state=state,
            rss=mem.rss,
            peak_rss=getattr(mem, "peak_wset", mem.rss),
            allocated=torch.cuda.memory_allocated(),
            reserved=torch.cuda.memory_reserved(),
            peak_allocated=torch.cuda.max_memory_allocated(),
            peak_reserved=torch.cuda.max_memory_reserved(),
        )

    @app.post("/offload")
    def offload():
        with lock:
            offload_to_ram_locked()
        return dict(
            ok=True,
            state=state,
            allocated=torch.cuda.memory_allocated(),
            reserved=torch.cuda.memory_reserved(),
        )

    @app.post("/warm")
    def warm():
        with lock:
            ensure_on_gpu_locked()
        return dict(
            ok=True,
            state=state,
            allocated=torch.cuda.memory_allocated(),
            reserved=torch.cuda.memory_reserved(),
        )

    @app.post("/v1/audio/transcriptions")
    def transcribe():
        upload = request.files.get("file")
        prompt = request.form.get("prompt", "")
        if upload is None:
            return dict(error="missing file"), 400
        try:
            with sf.SoundFile(io.BytesIO(upload.read())) as audio:
                if (
                    audio.format not in ("WAV", "WAVEX")
                    or not 0 < audio.frames <= audio.samplerate * 300
                    or audio.channels > 2
                ):
                    raise ValueError
                samples = audio.read(dtype="float32", always_2d=True).mean(axis=1)
                rate = audio.samplerate
                if not samples.size or not np.isfinite(samples).all():
                    raise ValueError
        except (sf.SoundFileError, ValueError):
            return dict(error="expected mono/stereo WAV up to 300 seconds"), 400
        context = prompt if args.use_context and len(prompt) <= 512 else ""
        with lock:
            ensure_on_gpu_locked()
            with torch.inference_mode():
                text = recognizer.transcribe(audio=(samples, rate), context=context)[0].text.strip()
        return dict(text=text)

    with make_server("127.0.0.1", args.port, app, threaded=True) as srv:
        srv.serve_forever()


# =====================================================================
# Supervisor Proxy Role (default): 0 MiB VRAM, ~18 MiB RAM
# =====================================================================

class QwenSupervisor:
    def __init__(self, args):
        self.args = args
        # Only the data path takes worker_lock. Never wait for it under lock.
        self.worker_lock = threading.Lock()
        self.lock = threading.Lock()
        self.job = None
        self.worker_proc = None
        self.worker_port = None
        self.worker_pid = None
        self.model_state = "unloaded"
        self.metrics = {}
        self.idle_policy = args.idle_policy
        self.idle_secs_limit = args.idle_mins * 60.0
        self.last_used_at = time.monotonic()
        self.stopping = threading.Event()
        self.changed = threading.Event()

    def _worker_alive(self):
        return self.worker_proc is not None and self.worker_proc.poll() is None

    def _http_worker(self, method, path, body=None, headers=None, timeout=60.0):
        # Direct loopback only. Never proxy or follow redirects carrying audio.
        conn = http.client.HTTPConnection("127.0.0.1", self.worker_port, timeout=timeout)
        try:
            conn.request(method, path, body=body, headers=headers or {})
            response = conn.getresponse()
            data = response.read(1024 * 1024 + 1)
            if len(data) > 1024 * 1024 or (response.status != 200 and not (
                path == "/v1/audio/transcriptions" and 400 <= response.status < 500
            )):
                raise RuntimeError(f"worker returned HTTP {response.status}")
            return response.status, data
        finally:
            conn.close()

    def _snapshot_worker(self, instance=None):
        _, raw = self._http_worker("GET", "/health", timeout=0.5)
        data = json.loads(raw)
        if not data.get("ok") or (instance is not None and data.get("instance") != instance):
            raise RuntimeError("unexpected service on worker port")
        if self.worker_pid is not None and data["pid"] != self.worker_pid:
            raise RuntimeError("worker PID changed")
        with self.lock:
            self.worker_pid = data["pid"]
            self.model_state = data["state"]
            self.metrics = {k: data.get(k, 0) for k in
                            ("rss", "allocated", "reserved", "peak_allocated", "peak_reserved")}

    def _spawn_worker_locked(self):
        if self._worker_alive():
            return
        self._kill_worker_locked()
        if self.stopping.is_set():
            raise RuntimeError("server stopping")
        self.job = _WinJobObject()
        instance = self.job.name if os.name == "nt" else secrets.token_hex(16)
        self.worker_port = _pick_free_port()
        cmd = [sys.executable, str(Path(__file__).resolve()), "--worker",
               "--port", str(self.worker_port), "--model-dir", self.args.model_dir]
        if self.args.use_context:
            cmd.append("--use-context")
        with self.lock:
            self.model_state = "loading"
        start = time.monotonic()
        try:
            proc = subprocess.Popen(cmd, env=dict(os.environ, SKYVOX_WORKER_INSTANCE=instance),
                                    creationflags=0x08000000 if os.name == "nt" else 0)
            self.worker_proc = proc
            while time.monotonic() - start < 90 and not self.stopping.is_set():
                if proc.poll() is not None:
                    raise RuntimeError(f"worker exited during startup ({proc.returncode})")
                try:
                    self._snapshot_worker(instance)
                    print(f"[qwen3-torch] worker {self.worker_pid} ready in {time.monotonic()-start:.2f}s", flush=True)
                    return
                except (OSError, http.client.HTTPException):
                    self.stopping.wait(0.2)
            raise TimeoutError("worker startup timed out or cancelled")
        except BaseException:
            self._kill_worker_locked()
            raise

    def _kill_worker_locked(self):
        if self.job is not None:
            self.job.close()
            self.job = None
        proc = self.worker_proc
        if proc is not None and proc.poll() is None:
            try:
                proc.terminate()
            except OSError:
                if proc.poll() is None:
                    raise
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=3)
        with self.lock:
            self.worker_proc = self.worker_port = self.worker_pid = None
            self.model_state = "unloaded"
            self.metrics = {}

    def _move_locked(self, path):
        try:
            self._http_worker("POST", path, body=b"", timeout=30)
            self._snapshot_worker()
        except Exception:
            # A failed .to() can leave the model split across devices.
            self._kill_worker_locked()
            raise

    def ensure_ready_gpu(self):
        with self.worker_lock:
            self._spawn_worker_locked()
            if self.model_state == "ram":
                self._move_locked("/warm")
            with self.lock:
                self.last_used_at = time.monotonic()

    def transcribe(self, raw_body, content_type):
        with self.worker_lock:
            self._spawn_worker_locked()
            try:
                result = self._http_worker("POST", "/v1/audio/transcriptions", raw_body,
                                           {"Content-Type": content_type}, timeout=90)
                if result[0] == 200:
                    with self.lock:
                        self.model_state = "gpu"
                    try:
                        self._snapshot_worker()
                    except (OSError, http.client.HTTPException, ValueError, RuntimeError, KeyError):
                        pass  # A metrics failure must not discard a completed utterance.
                return result
            except Exception:
                self._kill_worker_locked()
                raise
            finally:
                with self.lock:
                    self.last_used_at = time.monotonic()

    def update_config(self, body):
        if not isinstance(body, dict) or not body or body.keys() - {"idle_policy", "idle_mins"}:
            raise ValueError("expected idle_policy and/or idle_mins")
        with self.lock:
            policy = body.get("idle_policy", self.idle_policy)
            mins = body.get("idle_mins", self.idle_secs_limit / 60)
            if policy not in ("keep", "ram", "unload"):
                raise ValueError("invalid idle_policy")
            if type(mins) not in (int, float) or not 0 < mins <= 120:
                raise ValueError("invalid idle_mins")
            self.idle_policy = policy
            self.idle_secs_limit = mins * 60
            self.last_used_at = time.monotonic()
            self.changed.set()
            return dict(ok=True, state=self.model_state, idle_policy=policy, idle_mins=mins)

    def health(self):
        sup_rss = _process_rss()
        with self.lock:
            alive = self._worker_alive()
            state = self.model_state if alive or self.model_state == "loading" else "unloaded"
            metrics = self.metrics if alive else {}
            worker_rss = metrics.get("rss", 0)
            return dict(ok=not self.stopping.is_set(), model=MODEL, pid=os.getpid(),
                        instance=os.getenv("SKYVOX_QWEN_INSTANCE", ""),
                        worker_pid=self.worker_pid if alive else None, state=state,
                        idle_policy=self.idle_policy, idle_mins=round(self.idle_secs_limit / 60, 3),
                        idle_secs=round(time.monotonic() - self.last_used_at, 1),
                        supervisor_rss=sup_rss, worker_rss=worker_rss, rss=sup_rss + worker_rss,
                        **{k: metrics.get(k, 0) for k in
                           ("allocated", "reserved", "peak_allocated", "peak_reserved")})

    def watchdog_loop(self):
        while not self.stopping.is_set():
            self.changed.wait(min(2.0, max(0.1, self.idle_secs_limit * 0.25)))
            self.changed.clear()
            try:
                with self.worker_lock:
                    if self.stopping.is_set():
                        break
                    with self.lock:
                        policy = self.idle_policy
                        idle = time.monotonic() - self.last_used_at >= self.idle_secs_limit
                    if policy == "keep":
                        if not self._worker_alive():
                            self._spawn_worker_locked()
                        elif self.model_state == "ram":
                            self._move_locked("/warm")
                    elif idle and self.worker_proc is not None:
                        if policy == "unload" or not self._worker_alive():
                            self._kill_worker_locked()
                        elif self.model_state == "gpu":
                            self._move_locked("/offload")
            except Exception as exc:
                print(f"[qwen3-torch] idle transition failed: {exc}", flush=True)
                self.stopping.wait(2)

    def shutdown(self):
        self.stopping.set()
        self.changed.set()
        with self.worker_lock:
            self._kill_worker_locked()


def _make_server(sup, port):
    slots = threading.BoundedSemaphore(2)

    class Handler(http.server.BaseHTTPRequestHandler):
        timeout = 10

        def log_message(self, fmt, *args):
            pass

        def _send_json(self, status, payload):
            self._send_raw(status, json.dumps(payload, ensure_ascii=False).encode("utf-8"))

        def _send_raw(self, status, raw):
            try:
                self.send_response(status)
                self.send_header("Content-Type", "application/json; charset=utf-8")
                self.send_header("Content-Length", str(len(raw)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(raw)
            except (ConnectionError, TimeoutError):
                pass

        def do_GET(self):
            if self.path == "/health":
                self._send_json(200, sup.health())
            elif self.path == "/v1/models":
                self._send_json(200, dict(object="list", data=[dict(id=MODEL, object="model", owned_by="Qwen")]))
            else:
                self._send_json(404, dict(error="not found"))

        def do_POST(self):
            config = self.path == "/config"
            if not config and self.path != "/v1/audio/transcriptions":
                return self._send_json(404, dict(error="not found"))
            lengths = self.headers.get_all("Content-Length", [])
            if (len(lengths) != 1 or not lengths[0].isascii() or not lengths[0].isdigit()
                    or len(lengths[0]) > 10 or "Transfer-Encoding" in self.headers):
                return self._send_json(400, dict(error="invalid Content-Length"))
            length = int(lengths[0])
            if length > (4096 if config else 32 * 1024**2):
                return self._send_json(413, dict(error="payload too large"))
            if not config and not slots.acquire(blocking=False):
                return self._send_json(503, dict(error="transcriber busy"))
            try:
                try:
                    raw = self.rfile.read(length)
                except TimeoutError:
                    return self._send_json(408, dict(error="request timeout"))
                if len(raw) != length:
                    return self._send_json(400, dict(error="incomplete request"))
                if config:
                    try:
                        reply = sup.update_config(json.loads(raw))
                    except (ValueError, RecursionError):
                        return self._send_json(400, dict(error="invalid idle configuration"))
                    return self._send_json(200, reply)
                if self.headers.get_content_type() != "multipart/form-data" or not self.headers.get_boundary():
                    return self._send_json(400, dict(error="expected multipart audio"))
                try:
                    status, data = sup.transcribe(raw, self.headers["Content-Type"])
                except Exception as exc:
                    print(f"[qwen3-torch] transcription failed: {exc}", flush=True)
                    return self._send_json(503, dict(error="transcription worker unavailable"))
                self._send_raw(status, data)
            finally:
                if not config:
                    slots.release()

    class ThreadingHTTPServer(http.server.ThreadingHTTPServer):
        allow_reuse_address = False

        def server_bind(self):
            if os.name == "nt":
                self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
            super().server_bind()

    return ThreadingHTTPServer(("127.0.0.1", port), Handler)


def run_supervisor(args):
    sup = QwenSupervisor(args)
    # Claim the port before allocating GPU resources. Keep health and config
    # responsive throughout the initial load, just as during a later cold wake.
    with _make_server(sup, args.port) as server:
        http_thread = threading.Thread(target=server.serve_forever, name="qwen3-http", daemon=True)
        watchdog = threading.Thread(target=sup.watchdog_loop, name="qwen3-idle-watchdog", daemon=True)
        http_thread.start()
        try:
            sup.ensure_ready_gpu()
            watchdog.start()
            while http_thread.is_alive():
                http_thread.join(1)
        except KeyboardInterrupt:
            pass
        finally:
            server.shutdown()
            sup.shutdown()
            http_thread.join()
            if watchdog.is_alive():
                watchdog.join()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--use-context", action="store_true", help="Only for trusted, tested hotword lists")
    parser.add_argument("--port", type=int, default=int(os.getenv("SKYVOX_QWEN_PORT", "18900")))
    parser.add_argument("--model-dir", default=DEFAULT_MODEL_DIR, help="Path to local Qwen3-ASR model directory")
    parser.add_argument(
        "--idle-policy",
        choices=("keep", "ram", "unload"),
        default=os.getenv("SKYVOX_QWEN_IDLE_POLICY", "ram").strip().lower(),
        help="keep=always in VRAM, ram=offload to RAM after idle, unload=terminate GPU worker (0 VRAM & ~18 MiB RAM)",
    )
    parser.add_argument(
        "--idle-mins",
        type=float,
        default=float(os.getenv("SKYVOX_QWEN_IDLE_MINS", "5")),
        help="Minutes of inactivity before applying --idle-policy",
    )
    args = parser.parse_args()
    if not 1 <= args.port <= 65535 or not 0 < args.idle_mins <= 120 or args.idle_policy not in ("keep", "ram", "unload"):
        parser.error("invalid port or idle configuration")
    if args.worker:
        run_worker(args)
    else:
        run_supervisor(args)
