#!/bin/bash
set -e

MODE="${FINPLOT_MODE:-auto}"
KASM_PORT="${KASM_PORT:-6901}"
VNC_GEOMETRY="${VNC_GEOMETRY:-3440x1440}"

start_kasmvnc() {
    local DEPTH="${XVFB_DEPTH:-24}"
    local DISPLAY_NUM=1
    local LOG="/tmp/kasmvnc.log"

    echo "[entrypoint] Starting KasmVNC Xvnc on :${DISPLAY_NUM}, geometry ${VNC_GEOMETRY}, web port ${KASM_PORT}…"

    Xvnc ":${DISPLAY_NUM}" \
        -geometry "$VNC_GEOMETRY" \
        -depth "$DEPTH" \
        -websocketPort "$KASM_PORT" \
        -httpd /usr/share/kasmvnc/www \
        -interface 0.0.0.0 \
        -SecurityTypes None \
        -disableBasicAuth \
        -AlwaysShared \
        -AcceptSetDesktopSize \
        -BlacklistTimeout 0 \
        -FreeKeyMappings \
        -FrameRate "${KASM_MAX_FRAME_RATE:-24}" \
        2>"$LOG" &

    export DISPLAY=":${DISPLAY_NUM}"

    tail -f "$LOG" 2>/dev/null &

    echo "[entrypoint] Waiting for KasmVNC…"
    for i in $(seq 1 30); do
        if xdpyinfo -display "$DISPLAY" >/dev/null 2>&1; then
            echo "[entrypoint] ✅ KasmVNC is ready"
            break
        fi
        sleep 0.3
    done

    # Lightweight window manager (uses DISPLAY env var, not --display flag)
    openbox --sm-disable &
    sleep 0.3

    echo ""
    echo "[entrypoint] ══════════════════════════════════════════════════"
    echo "[entrypoint]  Open http://localhost:${KASM_PORT} in your browser"
    echo "[entrypoint] ══════════════════════════════════════════════════"
    echo ""
}

case "$MODE" in
    x11)
        echo "[entrypoint] Mode: x11 — using DISPLAY=$DISPLAY"
        ;;
    vnc|kasmvnc)
        start_kasmvnc
        ;;
    offscreen)
        echo "[entrypoint] Mode: offscreen — no GUI window"
        export QT_QPA_PLATFORM=offscreen
        ;;
    auto|*)
        if [ -n "$DISPLAY" ] && xdpyinfo -display "$DISPLAY" >/dev/null 2>&1; then
            echo "[entrypoint] Mode: auto → host X11 detected (DISPLAY=$DISPLAY)"
        else
            echo "[entrypoint] Mode: auto → no host X11, starting KasmVNC"
            start_kasmvnc
        fi
        ;;
esac

echo "[entrypoint] Launching finplot app (DISPLAY=$DISPLAY)…"
exec python src/app.py "$@"