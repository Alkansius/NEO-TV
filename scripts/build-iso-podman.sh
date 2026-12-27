#!/usr/bin/env bash
# Rootless Podman wrapper to build NeoTV.iso inside a privileged Alpine 3.25 container.
# Keeps all rootfs build artifacts under /tmp/neotv-build inside the container overlay
# and writes NeoTV.iso + NeoTV.iso.sha256 straight to ./out/.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
mkdir -p "${PROJECT_DIR}/out"

BUILD_ARGS=("$@")
if [ "${#BUILD_ARGS[@]}" -eq 0 ]; then
    BUILD_ARGS=(--clean)
fi

HOST_UID="$(id -u)"
HOST_GID="$(id -g)"

podman run --rm --privileged \
    -v "${PROJECT_DIR}:/workspace" \
    -e HOST_UID="${HOST_UID}" \
    -e HOST_GID="${HOST_GID}" \
    docker.io/library/alpine:3.25 \
    /bin/sh -ec '
        printf "%s\n" \
            "https://cdn.alpinelinux.org/v3.25/main" \
            "https://cdn.alpinelinux.org/v3.25/community" \
            > /etc/apk/repositories
        apk update -q
        apk add --no-cache bash coreutils findutils sed gawk squashfs-tools xorriso util-linux tar git >/dev/null
        git config --global --add safe.directory /workspace
        export PROJECT_DIR=/workspace
        export BUILD_DIR=/tmp/neotv-build
        export OUT_DIR=/workspace/out
        bash /workspace/scripts/build.sh "$@"
        chown -R "${HOST_UID}:${HOST_GID}" /workspace/out 2>/dev/null || true
    ' -- "${BUILD_ARGS[@]}"
