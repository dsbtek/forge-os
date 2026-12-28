#!/bin/sh
set -eu

if [ "$#" -gt 0 ] && [ "$1" != "serve" ]; then
    exec forgeos-agent-cli "$@"
fi

mkdir -p "${XDG_DATA_HOME:-/data}/forgeos"
chmod 700 "${XDG_DATA_HOME:-/data}/forgeos"

forgeos-agent-cli service serve &
SERVICE_PID=$!

cleanup() {
    if [ -n "${UI_PID:-}" ]; then
        kill "$UI_PID" 2>/dev/null || true
    fi
    forgeos-agent-cli service stop >/dev/null 2>&1 || kill "$SERVICE_PID" 2>/dev/null || true
    wait "$SERVICE_PID" 2>/dev/null || true
}

trap cleanup INT TERM

# Wait for the background UDS service to become healthy before starting the UI bridge.
i=0
while [ "$i" -lt 40 ]; do
    if ! kill -0 "$SERVICE_PID" 2>/dev/null; then
        echo "ForgeOS background service exited unexpectedly." >&2
        wait "$SERVICE_PID"
        exit 1
    fi
    if forgeos-agent-cli service health >/dev/null 2>&1; then
        break
    fi
    i=$((i + 1))
    sleep 0.25
done

forgeos-agent-cli ui \
    --host "${FORGEOS_UI_HOST:-0.0.0.0}" \
    --port "${FORGEOS_UI_PORT:-4789}" &
UI_PID=$!

wait "$UI_PID"
STATUS=$?
cleanup
exit "$STATUS"
