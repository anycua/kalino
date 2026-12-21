#!/bin/bash
# Stop one of our docker containers when shared memory runs low, before the kernel's OOM killer picks a victim.
# On GB10 the GPU's memory is system memory and shows in no process's RSS, so the OOM killer cannot see the real user.
# Exits when the container stops. Usage: server/memguard.sh CONTAINER [MIN_GIB]   (default 6)
cd "$(dirname "$0")/.." && mkdir -p logs || exit 1
NAME=$1
MIN=${2:-6}
while [ -n "$(docker ps -q --filter "name=^${NAME}\$")" ]; do
    a=$(awk '/MemAvailable/{print int($2/1048576)}' /proc/meminfo)
    if [ "$a" -lt "$MIN" ]; then
        echo "$(date +%T) available ${a}G < ${MIN}G: stopping $NAME" >> logs/memguard.log
        docker stop "$NAME" >> logs/memguard.log 2>&1
        break
    fi
    sleep 2
done
