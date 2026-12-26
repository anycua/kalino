"""Local-only supervisor regressions. No GPU, model files or third-party packages."""
import http.client
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import qwen3_torch_stt_server as server


class SupervisorTests(unittest.TestCase):
    def setUp(self):
        self.sup = server.QwenSupervisor(SimpleNamespace(
            idle_policy="ram", idle_mins=5, model_dir="unused", use_context=False))
        self.addCleanup(self.sup.shutdown)

    def serve(self):
        httpd = server._make_server(self.sup, 0)
        thread = threading.Thread(target=httpd.serve_forever, args=(0.02,), daemon=True)
        thread.start()
        self.addCleanup(httpd.server_close)
        self.addCleanup(thread.join, 2)
        self.addCleanup(httpd.shutdown)
        self.port = httpd.server_port

    def request(self, path, data=None, headers=None):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=1)
        try:
            conn.request("GET" if data is None else "POST", path, data, headers or {})
            resp = conn.getresponse()
            return resp.status, json.loads(resp.read())
        finally:
            conn.close()

    def test_control_plane_during_cold_wake(self):
        self.serve()
        entered, resume = threading.Event(), threading.Event()

        def loading():
            self.sup.model_state = "loading"
            entered.set()
            resume.wait(5)

        with patch.object(self.sup, "_spawn_worker_locked", loading), \
             patch.object(self.sup, "_http_worker", return_value=(400, b'{}')):
            t = threading.Thread(target=self.sup.transcribe, args=(b"", "audio"))
            t.start()
            try:
                self.assertTrue(entered.wait(1))
                self.assertEqual(self.request("/health")[1]["state"], "loading")
                status, reply = self.request("/config", b'{"idle_policy":"unload","idle_mins":3}')
                self.assertEqual((status, reply["idle_policy"], reply["idle_mins"]), (200, "unload", 3))
                self.assertTrue(t.is_alive())
            finally:
                resume.set()
                t.join(2)

    def test_http_boundaries_and_exclusive_port(self):
        self.serve()
        with self.assertRaises(OSError):
            with server._make_server(self.sup, self.port):
                pass
        for bad in [b'[]', b'null', b'{', b'{}', b'{"idle_mins":true}', b'{"idle_mins":NaN}',
                    b'{"idle_policy":"keep","idle_mins":0}', b'{"idle_policy":"bogus"}']:
            self.assertEqual(self.request("/config", bad)[0], 400)
        self.assertEqual(self.request("/health")[1]["idle_policy"], "ram")
        for length, status in [("-1", 400), ("a", 400), ("4097", 413)]:
            self.assertEqual(self.request("/config", b"", {"Content-Length": length})[0], status)
        self.assertEqual(self.request("/v1/audio/transcriptions", b"missing")[0], 400)
        self.assertIsNone(self.sup.worker_proc)

    def test_watchdog_offload_keep_unload_and_stop(self):
        proc = Mock()
        proc.poll.return_value = None
        self.sup.worker_proc = proc
        self.sup.model_state = "gpu"

        def move(path):
            self.sup.model_state = {"/warm": "gpu", "/offload": "ram"}[path]

        with patch.object(self.sup, "_move_locked", move):
            t = threading.Thread(target=self.sup.watchdog_loop, daemon=True)
            t.start()
            try:
                for policy, expected in [("ram", "ram"), ("keep", "gpu"), ("unload", "unloaded")]:
                    self.sup.update_config(dict(idle_policy=policy, idle_mins=0.001))
                    end = time.monotonic() + 2
                    while self.sup.health()["state"] != expected and time.monotonic() < end:
                        time.sleep(0.01)
                    self.assertEqual(self.sup.health()["state"], expected)
                proc.terminate.assert_called_once()
            finally:
                self.sup.shutdown()
                t.join(2)
            self.assertFalse(t.is_alive())
            with self.assertRaises(RuntimeError):
                self.sup.ensure_ready_gpu()

    def test_failed_worker_does_not_retain_process_or_port(self):
        child = Mock()
        child.poll.return_value = None
        with patch.object(subprocess, "Popen", return_value=child), \
             patch.object(self.sup, "_http_worker", return_value=(200, b'{"ok":true,"instance":"wrong"}')):
            with self.assertRaisesRegex(RuntimeError, "unexpected service"):
                self.sup.ensure_ready_gpu()
        child.terminate.assert_called_once()
        self.assertIsNone(self.sup.worker_port)
        self.assertIsNone(self.sup.job)

    @unittest.skipUnless(os.name == "nt", "Windows Job Object")
    def test_close_job_terminates_joined_interpreter(self):
        job = server._WinJobObject()
        self.addCleanup(job.close)
        code = ("import sys,time,qwen3_torch_stt_server as q; "
                "q._WinJobObject.join(sys.argv[1]); print('joined',flush=True); time.sleep(10)")
        with subprocess.Popen([sys.executable, "-B", "-c", code, job.name],
                              cwd=Path(__file__).parent, stdout=subprocess.PIPE,
                              creationflags=subprocess.CREATE_NO_WINDOW) as proc:
            try:
                self.assertEqual(proc.stdout.readline().strip(), b"joined")
                job.close()
                proc.wait(timeout=2)
            finally:
                if proc.poll() is None:
                    proc.kill()
        self.assertGreater(server._process_rss(), 0)
