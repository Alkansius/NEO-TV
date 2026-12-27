#!/usr/bin/env bash
# Launch NeoTV (labwc + neotv-shell) nested inside your current Wayland desktop.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ ! -f /etc/alpine-release ]; then
    exec "${SCRIPT_DIR}/dev-shell.sh" /workspace/scripts/run-nested.sh "$@"
fi

FRAME_BIN="/workspace/build/bin/labwc"
if [ ! -x "${FRAME_BIN}" ] && command -v labwc >/dev/null 2>&1; then
    FRAME_BIN="$(command -v labwc)"
fi
if [ ! -x "${FRAME_BIN}" ]; then
    echo "[neotv] ERROR: labwc binary not found." >&2
    exit 1
fi

for mod in neotv-shell neotv-settings neotv-music neotv-video; do
    if [ ! -x "/workspace/build/bin/${mod}" ]; then
        echo "[neotv] ${mod} not built yet; building workspace..."
        /workspace/scripts/build-shell.sh
        break
    fi
done

export XDG_RUNTIME_DIR="/tmp/neotv-runtime"
mkdir -p -m 700 "${XDG_RUNTIME_DIR}"
export PATH="/workspace/build/bin:/workspace/scripts:${PATH}"
export NEOTV_DEV=1
export XDG_SESSION_TYPE="wayland"
export XDG_CURRENT_DESKTOP="NeoTV:wlroots"
export XDG_CONFIG_HOME="/workspace/config"
export XDG_DATA_DIRS="/workspace/share:/workspace/build/share:/usr/local/share:/usr/share"
unset GTK_THEME
export MOZ_ENABLE_WAYLAND=1
export GST_VAAPI_ALL_DRIVERS=1
export GST_PLUGIN_FEATURE_RANK="vaapidecodebin:MAX,vah264dec:MAX,vah265dec:MAX,vavp9dec:MAX,vaav1dec:MAX"

if [ -z "${TZ:-}" ]; then
    if [ -f /usr/share/zoneinfo/Europe/Kyiv ]; then
        export TZ="Europe/Kyiv"
    else
        export TZ="EET-2EEST,M3.5.0/3,M10.5.0/4"
    fi
fi

export WLR_BACKENDS="${WLR_BACKENDS:-wayland}"
export WLR_WL_OUTPUTS="${WLR_WL_OUTPUTS:-1}"

if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ] && command -v dbus-run-session >/dev/null 2>&1; then
    exec dbus-run-session -- "${FRAME_BIN}" -C /workspace/config/wayland -t "NeoTV (nested)" "$@"
fi

exec "${FRAME_BIN}" -C /workspace/config/wayland -t "NeoTV (nested)" "$@"
