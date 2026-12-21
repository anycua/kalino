"""The key gate in front of Ollama, which asks for no key of its own: stock nginx (BSD-2-Clause, the nginx:1.27-alpine
image) with the config below. Only a request that carries the key gets through, the key goes no further, answers
stream back as they come, and a client that goes away drops its request at Ollama: nginx closes the upstream
connection at the first write to the client that fails, and before the answer starts (a long prompt still being read)
because proxy_ignore_client_abort is off.

    python3 server/ollama_gate.py --listen 8080 --upstream 127.0.0.1:11434 --key-file runs/planner/ollama.json \
        --out runs/planner/ollama-gate.conf

The key is read from the key file, so it shows on no command line, and the config holding it is written 0600. nginx
runs as this account: its pid and temporary files go to /tmp, its errors to stderr, and nothing is logged per request.
"""
import argparse
import json
import os

CONF = """worker_processes 1;
pid /tmp/nginx.pid;
error_log stderr warn;
events { worker_connections 512; }
http {
    access_log off;
    client_body_temp_path /tmp/client_body;
    proxy_temp_path /tmp/proxy;
    fastcgi_temp_path /tmp/fastcgi;
    uwsgi_temp_path /tmp/uwsgi;
    scgi_temp_path /tmp/scgi;
    map $http_authorization $gate_open {
        default 0;
        "~^Bearer {key}$" 1;                  # a regular expression: plain strings are matched ignoring case
    }
    server {
        listen {listen};
        client_max_body_size 0;               # a request with pictures runs to several MB
        location / {
            if ($gate_open = 0) { return 401; }
            proxy_pass http://{upstream};
            proxy_http_version 1.1;
            proxy_set_header Authorization "";
            proxy_buffering off;              # each token goes on as it comes
            proxy_request_buffering off;
            proxy_read_timeout 1h;            # a long prompt on a small card is read for minutes before a word
            proxy_send_timeout 1h;
        }
    }
}
"""


def gate_conf(listen: str, upstream: str, key: str) -> str:
    """nginx's whole config: listen on `listen` (a port, or address:port), pass to `upstream` (host:port)."""
    if len(key) < 16 or not (key.isascii() and key.isalnum()):
        raise ValueError("the key must be at least 16 ASCII letters or digits")
    return CONF.replace("{listen}", listen).replace("{upstream}", upstream).replace("{key}", key)


def write_gate_conf(path: str, listen: str, upstream: str, key: str) -> None:
    with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as f:
        f.write(gate_conf(listen, upstream, key))
    os.chmod(path, 0o600)


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--listen", required=True)
    ap.add_argument("--upstream", required=True)
    ap.add_argument("--key-file", required=True, help='JSON with "key", as runs/planner/ollama.json')
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    with open(a.key_file) as f:
        write_gate_conf(a.out, a.listen, a.upstream, json.load(f)["key"])
