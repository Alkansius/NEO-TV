#!/usr/bin/env bash
# Run an interactive shell (or command) inside the Alpine 3.25 musl dev container for NeoTV.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IMAGE_NAME="${NEOTV_IMAGE:-}"

if ! command -v podman >/dev/null 2>&1; then
    echo "[neotv] ERROR: podman is not installed." >&2
    exit 1
fi

if [ -z "${IMAGE_NAME}" ]; then
    if podman image exists "localhost/eon-de-dev:alpine3.25" 2>/dev/null; then
        IMAGE_NAME="localhost/eon-de-dev:alpine3.25"
    elif podman image exists "eon-de-dev:alpine3.25" 2>/dev/null; then
        IMAGE_NAME="eon-de-dev:alpine3.25"
    else
        IMAGE_NAME="neotv-dev:alpine3.25"
    fi
fi

if ! podman image exists "${IMAGE_NAME}" 2>/dev/null; then
    echo "[neotv] Image ${IMAGE_NAME} not found; building from Containerfile..."
    podman build -t "${IMAGE_NAME}" -f "${ROOT_DIR}/Containerfile" "${ROOT_DIR}"
fi

ARGS=(
    --rm
    --userns=keep-id
    --security-opt label=disable
    -v "${ROOT_DIR}:/workspace"
    -v "eon-de-cargo:/cache/cargo"
    -v "neotv-target:/cache/target"
    -v "neotv-ccache:/cache/ccache"
    -w /workspace
    -e "TERM=${TERM:-xterm-256color}"
)

if [ -t 0 ] && [ -t 1 ]; then
    ARGS+=(-it)
fi

if [ -n "${XDG_RUNTIME_DIR:-}" ] && [ -n "${WAYLAND_DISPLAY:-}" ] \
    && [ -S "${XDG_RUNTIME_DIR}/${WAYLAND_DISPLAY}" ]; then
    ARGS+=(
        -e "WAYLAND_DISPLAY=/run/host-user/${WAYLAND_DISPLAY}"
        -v "${XDG_RUNTIME_DIR}/${WAYLAND_DISPLAY}:/run/host-user/${WAYLAND_DISPLAY}"
    )
fi

if [ -d /dev/dri ]; then
    ARGS+=(--device /dev/dri --group-add keep-groups)
fi

if [ -d /usr/share/zoneinfo ]; then
    ARGS+=(-v "/usr/share/zoneinfo:/usr/share/zoneinfo:ro")
fi
if [ -r /etc/localtime ]; then
    ARGS+=(-v "/etc/localtime:/etc/localtime:ro")
fi

if [ -d "${HOME}/Музика" ]; then
    ARGS+=(-v "${HOME}/Музика:/mnt/hdd/Media/Music:ro")
elif [ -d "${HOME}/Music" ]; then
    ARGS+=(-v "${HOME}/Music:/mnt/hdd/Media/Music:ro")
fi

if [ -d "${HOME}/Відео" ]; then
    ARGS+=(-v "${HOME}/Відео:/mnt/hdd/Media/Videos:ro")
elif [ -d "${HOME}/Videos" ]; then
    ARGS+=(-v "${HOME}/Videos:/mnt/hdd/Media/Videos:ro")
fi

if [ -d "${HOME}/Зображення" ]; then
    ARGS+=(-v "${HOME}/Зображення:/mnt/hdd/Media/Pictures:ro")
elif [ -d "${HOME}/Pictures" ]; then
    ARGS+=(-v "${HOME}/Pictures:/mnt/hdd/Media/Pictures:ro")
fi

if [ "$#" -eq 0 ]; then
    exec podman run "${ARGS[@]}" "${IMAGE_NAME}" /bin/bash
else
    exec podman run "${ARGS[@]}" "${IMAGE_NAME}" "$@"
fi
