"""Client for a System One decision endpoint (`POST /v1/systemone`): a state and
typed questions go in, one probability per question comes out. Any server that
speaks it works, for example `qev serve` running a OneJev model on this machine.

Answers are kept on disk per served model, keyed by the request, so a rerun asks
nothing twice and gets the same numbers.
"""
from __future__ import annotations

import hashlib
import json
import time
import urllib.request
from pathlib import Path


class SystemOne:
    def __init__(self, url: str, cache_dir: Path | None = None, timeout: float = 300.0):
        self.url = url.rstrip("/")
        self.timeout = timeout
        self.model = self._get("/v1/models")["models"][0]["name"]
        self.cache_path = cache_dir / f"{self.model}.json" if cache_dir else None
        self.cache: dict[str, dict] = (json.loads(self.cache_path.read_text(encoding="utf-8"))
                                       if self.cache_path and self.cache_path.exists() else {})
        self.asked = 0                   # requests that reached the server in this process
        self.seconds: list[float] = []   # how long the caller waited for each of them

    def ask(self, state: dict, questions: dict, media: list[dict] | None = None) -> dict:
        """The answers to `questions` about `state`. `media` are pictures the state shows where it says <image:N>,
        each {"type": "image", "data": a data URL}, as OneJev reads them."""
        body = {"model": self.model, "state": state, "questions": questions}
        if media:
            body["media"] = media
        key = hashlib.sha256(json.dumps(body, ensure_ascii=False, sort_keys=True).encode()).hexdigest()
        if key not in self.cache:
            start = time.perf_counter()
            reply = self._post("/v1/systemone", body)
            self.seconds.append(time.perf_counter() - start)
            self.asked += 1
            self.cache[key] = reply
        return self.cache[key]

    def save(self) -> None:
        if self.cache_path:
            self.cache_path.parent.mkdir(parents=True, exist_ok=True)
            self.cache_path.write_text(json.dumps(self.cache, ensure_ascii=False), encoding="utf-8")

    def _get(self, path: str) -> dict:
        with urllib.request.urlopen(self.url + path, timeout=self.timeout) as r:
            return json.loads(r.read())

    def _post(self, path: str, body: dict) -> dict:
        req = urllib.request.Request(self.url + path, data=json.dumps(body, ensure_ascii=False).encode(),
                                     headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=self.timeout) as r:
            return json.loads(r.read())
