#!/bin/bash
# Serve Qwen4-35B-A3B on this machine with Ollama, as a user would (the official qwen4:35b-a3b, 4-bit, 37G), behind
# a key. Ollama asks for none, and every account on this machine can reach 127.0.0.1, so it runs alone in a container
# listening only on the container's own loopback, and stock nginx (server/ollama_gate.py's config, a second container
# in the same network namespace) is the way in: 127.0.0.1:18073 of this machine leads to nginx, and a request passes
# only with the key written to runs/planner/ollama.json (0600, never printed; the config that holds it,
# runs/planner/ollama-gate.conf, is 0600 too and is written from the file, so the key shows on no command line).
# Plan against it with
#   --model-url http://127.0.0.1:18073/v1 --model qwen4:35b-a3b --key-file runs/planner/ollama.json
# Ollama 0.40.21 is the first to know Qwen4; the machine's own install is older, so the container runs a copy
# unpacked in .tools/ollama:
#   curl -fLO https://github.com/ollama/ollama/releases/download/v0.40.23/ollama-linux-arm64.tar.zst
#   mkdir -p .tools/ollama && tar --zstd -xf ollama-linux-arm64.tar.zst -C .tools/ollama
# The weights stay where Ollama keeps them (~/.ollama/models). Ollama sizes the context by the card's memory unless
# told; a step of ours is about 20 thousand tokens, so the server is started with 131072. The container runs as
# this account, so what Ollama writes stays ours; server/memguard.sh stops it if memory runs low.
# Usage: server/ollama_serve.sh up | pull | down | status
set -euo pipefail
cd "$(dirname "$0")/.."
NAME=osd-ollama
GATE=osd-ollama-gate
PORT=18073
MODEL=qwen4:35b-a3b
EP=runs/planner/ollama.json
CONF=runs/planner/ollama-gate.conf
NGINX=nginx:1.27-alpine

case "${1:-}" in
up)
    # 37G of weights plus the KV cache and compute buffers on the shared memory: start only with 40G available.
    avail=$(free -g | awk '/Mem:/{print $7}')
    [ "$avail" -ge 40 ] || { echo "available ${avail}G < 40G: not starting"; exit 1; }
    [ -z "$(docker ps -aq --filter "name=^${NAME}\$" --filter "name=^${GATE}\$")" ] \
        || { echo "$NAME or $GATE is there already: $0 down first"; exit 1; }
    mkdir -p runs/planner
    python3 - "$EP" "$PORT" "$MODEL" <<'EOF'
import json, os, secrets, sys
path, port, model = sys.argv[1:]
try:
    key = json.load(open(path)).get("key") or ""
except (OSError, ValueError):
    key = ""
key = key if len(key) >= 16 else secrets.token_hex(16)
with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as f:
    json.dump({"url": f"http://127.0.0.1:{port}/v1", "key": key, "model": model}, f, indent=1)
os.chmod(path, 0o600)
EOF
    python3 server/ollama_gate.py --listen 8080 --upstream 127.0.0.1:11434 --key-file "$EP" --out "$CONF"
    # Ollama's own build carries its CUDA libraries; any image with glibc runs it, and the vLLM one is here already.
    docker run -d --name $NAME --init --gpus all --user "$(id -u):$(id -g)" -p 127.0.0.1:$PORT:8080 \
        -v "$PWD/.tools/ollama:/opt/ollama:ro" -v "$HOME/.ollama:/home/ollama/.ollama" \
        -e HOME=/home/ollama -e OLLAMA_HOST=127.0.0.1:11434 -e OLLAMA_CONTEXT_LENGTH=131072 \
        --entrypoint /opt/ollama/bin/ollama vllm/vllm-openai:qwen4 serve > /dev/null
    docker run -d --name $GATE --network container:$NAME --user "$(id -u):$(id -g)" \
        -v "$PWD/$CONF:/etc/nginx/osd.conf:ro" $NGINX nginx -c /etc/nginx/osd.conf -g 'daemon off;' > /dev/null
    setsid nohup server/memguard.sh $NAME > /dev/null 2>&1 < /dev/null &
    echo "started $NAME behind $GATE at http://127.0.0.1:$PORT/v1, key in $EP; logs: docker logs -f $NAME"
    ;;
pull)
    docker exec $NAME /opt/ollama/bin/ollama pull $MODEL
    ;;
down)
    for c in $GATE $NAME; do
        [ -n "$(docker ps -aq --filter "name=^${c}\$")" ] && docker stop $c > /dev/null && docker rm $c > /dev/null \
            && echo "stopped $c"
    done
    true
    ;;
status)
    docker ps -a --filter "name=^${NAME}\$" --filter "name=^${GATE}\$" --format '{{.Names}} {{.Status}}'
    python3 - "$EP" <<'EOF'
import json, sys, urllib.request
ep = json.load(open(sys.argv[1]))
for path in ("/api/version", "/api/ps"):
    req = urllib.request.Request(ep["url"].removesuffix("/v1") + path, headers={"Authorization": "Bearer " + ep["key"]})
    try:
        print(path, urllib.request.urlopen(req, timeout=5).read().decode()[:400])
    except Exception as e:
        print(path, "no answer:", e)
EOF
    ;;
*) echo "usage: $0 up | pull | down | status"; exit 2 ;;
esac
