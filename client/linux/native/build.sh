#!/bin/bash
# Build client/linux/native/libosdshot-<arch>.so, the guest agent's C helper (client/linux/native/osdshot.c), for ARM64 and x86-64.
# The built files are committed: whoever runs the agent gets them ready made, and needs no compiler.
#
#     bash client/linux/native/build.sh   # both; on an ARM64 machine with docker
#
# The build runs in Debian 11, x86-64 by its cross compiler; the files ask glibc for 2.17 (ARM64) and 2.14 (x86-64)
# at most. libjpeg-turbo is built from its release (checked against its SHA-256) and linked in, its licence files
# copied beside the helpers; X11 is not linked at all (osdshot.c loads it when the agent opens the screen), so the
# files load on any Linux and need only an X desktop to be of use.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
JPEG=3.2.1
JPEG_SHA=${JPEG_SHA:-c27ad72a68da151177929aa969ae773a2da5ac2af9ce946079314fdac8cece7f}   # 3.2.1's
docker run --rm -i -v "$ROOT/client/linux/native:/out" -e JPEG=$JPEG -e JPEG_SHA=$JPEG_SHA -e HOST_UID=$(id -u) \
    debian:bullseye-slim bash -s <<'EOF'
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
# Debian 11 has left the main mirrors' security pool: its packages come from the archive.
printf 'deb http://archive.debian.org/debian bullseye main\ndeb http://archive.debian.org/debian-security bullseye-security main\n' \
    > /etc/apt/sources.list
rm -f /etc/apt/sources.list.d/*
echo 'Acquire::Check-Valid-Until "false";' > /etc/apt/apt.conf.d/99archive
apt-get update -qq
apt-get install -y -qq --no-install-recommends gcc libc6-dev gcc-x86-64-linux-gnu libc6-dev-amd64-cross make cmake nasm \
    libx11-dev libxext-dev libxfixes-dev curl ca-certificates > /dev/null
cd /tmp
curl -sSL -o jpeg.tar.gz https://github.com/libjpeg-turbo/libjpeg-turbo/releases/download/$JPEG/libjpeg-turbo-$JPEG.tar.gz
echo "libjpeg-turbo $JPEG sha256 $(sha256sum jpeg.tar.gz | cut -d' ' -f1)"
echo "$JPEG_SHA  jpeg.tar.gz" | sha256sum -c -
tar xzf jpeg.tar.gz
cp libjpeg-turbo-$JPEG/LICENSE.md /out/libjpeg-turbo-LICENSE.md
cp libjpeg-turbo-$JPEG/README.ijg /out/libjpeg-turbo-README.ijg
chown $HOST_UID /out/libjpeg-turbo-LICENSE.md /out/libjpeg-turbo-README.ijg
for arch in aarch64 x86_64; do
    if [ $arch = x86_64 ]; then
        CC=x86_64-linux-gnu-gcc; XINC="-idirafter /usr/include"   # the X headers, after the cross libc's
        printf 'set(CMAKE_SYSTEM_NAME Linux)\nset(CMAKE_SYSTEM_PROCESSOR x86_64)\nset(CMAKE_C_COMPILER %s)\n' $CC > /tmp/x64.cmake
        TC="-DCMAKE_TOOLCHAIN_FILE=/tmp/x64.cmake"
    else
        CC=gcc; TC=""; XINC=""
    fi
    rm -rf /tmp/b-$arch /tmp/p-$arch && mkdir -p /tmp/b-$arch && cd /tmp/b-$arch
    cmake -G"Unix Makefiles" $TC -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/tmp/p-$arch \
        -DCMAKE_POSITION_INDEPENDENT_CODE=ON -DENABLE_SHARED=OFF -DENABLE_STATIC=ON -DWITH_TURBOJPEG=OFF \
        /tmp/libjpeg-turbo-$JPEG > /tmp/cmake-$arch.log 2>&1 || { tail -40 /tmp/cmake-$arch.log; cat /tmp/b-$arch/CMakeFiles/CMakeError.log 2>/dev/null | tail -30; exit 1; }
    echo "$arch: $(grep -i 'SIMD extensions' /tmp/cmake-$arch.log | head -1)"
    make -j4 > /dev/null && make install > /dev/null
    LIB=$(ls -d /tmp/p-$arch/lib*)
    $CC -O2 -Wall -fPIC -shared -fvisibility=default -o /out/libosdshot-$arch.so /out/osdshot.c \
        -I/tmp/p-$arch/include $XINC $LIB/libjpeg.a -ldl -lpthread -Wl,--as-needed -s
    chown $HOST_UID /out/libosdshot-$arch.so
    echo "$arch: $(stat -c %s /out/libosdshot-$arch.so) bytes"
    cd /tmp
done
EOF
