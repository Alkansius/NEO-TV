#!/usr/bin/env bash
# Rootless Podman wrapper to build NeoTV.iso inside a privileged Alpine 3.25 container.
# Keeps all rootfs build artifacts under /tmp/neotv-build inside the container overlay
# and writes NeoTV.iso + NeoTV.iso.sha256 straight to ./out/ (owned by the host user
# because rootless container UID 0 maps directly to the calling host UID).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
mkdir -p "${PROJECT_DIR}/out"

BUILD_ARGS=("$@")
if [ "${#BUILD_ARGS[@]}" -eq 0 ]; then
    BUILD_ARGS=(--clean)
fi

podman run --rm --privileged \
    -v "${PROJECT_DIR}:/workspace" \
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
    ' neotv-iso-builder "${BUILD_ARGS[@]}"

# Optional host-side GPG detached signing (never mounts ~/.gnupg into the container).
ISO_OUT="${PROJECT_DIR}/out/NeoTV.iso"
GPG_KEY="${NEOTV_GPG_KEY:-414C1CED1AFD8F22A46A5F4844112BC76C978871}"
if [ -f "$ISO_OUT" ] && command -v gpg >/dev/null 2>&1; then
    if gpg --list-secret-keys "$GPG_KEY" >/dev/null 2>&1; then
        echo "[neotv-sign] Signing NeoTV.iso and NeoTV.iso.sha256 with GPG key ${GPG_KEY}"
        if gpg --batch --yes --armor --detach-sign -u "$GPG_KEY" -o "${ISO_OUT}.asc" "$ISO_OUT" \
            && gpg --batch --yes --armor --detach-sign -u "$GPG_KEY" -o "${ISO_OUT}.sha256.asc" "${ISO_OUT}.sha256"; then
            gpg --verify "${ISO_OUT}.asc" "$ISO_OUT"
            gpg --verify "${ISO_OUT}.sha256.asc" "${ISO_OUT}.sha256"
        else
            echo "[neotv-sign] WARN: GPG signing failed (unlock key in gpg-agent and retry)." >&2
        fi
    else
        echo "[neotv-sign] Secret key ${GPG_KEY} not found on host; skipping ISO signature." >&2
    fi
fi
