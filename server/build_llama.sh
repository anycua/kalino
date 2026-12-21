#!/bin/bash
# Build llama.cpp (CUDA) for serving the 4-bit Qwen4 GGUF on this machine, inside the project (.tools/, ignored).
# Usage: server/build_llama.sh [commit]   (default: master as of now; the commit built is printed and kept in .tools/)
# The patches in server/llama_patches are made against ce8635e3e; on another commit they may not apply (the build stops).
set -euo pipefail
cd "$(dirname "$0")/.."
T=.tools/llama.cpp
if [ ! -d $T/.git ]; then
  git clone -q --filter=blob:none https://github.com/ggml-org/llama.cpp $T
fi
# our patches (server/llama_patches) go on top of the checkout: take them off first, put them back after
for p in server/llama_patches/*.patch; do
  git -C $T apply -R --check "$PWD/$p" 2>/dev/null && git -C $T apply -R "$PWD/$p"
done
git -C $T fetch -q origin
git -C $T checkout -q "${1:-origin/master}"
git -C $T log --oneline -1 | tee .tools/llama.commit
for p in server/llama_patches/*.patch; do
  git -C $T apply "$PWD/$p" && echo "applied $p"
done
cmake -S $T -B $T/build -DGGML_CUDA=ON -DCMAKE_CUDA_ARCHITECTURES=native -DCMAKE_BUILD_TYPE=Release \
      -DLLAMA_CURL=OFF -DLLAMA_BUILD_TESTS=OFF > .tools/cmake.log 2>&1
nice -n 10 cmake --build $T/build -j 8 --target llama-server llama-mtmd-cli 2>&1 | tail -5
ls -la $T/build/bin/llama-server
