#!/usr/bin/env bash
# NeoTV Master Build Orchestrator (Alpine Linux 3.25 minirootfs -> Direct-Installer Hybrid ISO)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/common.sh
source "${SCRIPT_DIR}/lib/common.sh"

CLEAN_ROOTFS=0
SKIP_ISO=0
ISO_ONLY=0

usage() {
    cat <<EOF
Usage: sudo $0 [OPTIONS]

Build the NeoTV Direct-Installer hybrid BIOS/UEFI ISO based on Alpine Linux 3.25 minirootfs.
USB boot launches straight into neotv-installer (no live desktop mode). Installed systems
autologin passwordlessly as the single unprivileged user 'home' (no root login, no sudo).

Options:
  --clean            Wipe and re-extract ${ROOTFS_TARBALL} into ${ROOTFS}
  --skip-iso         Build base + NeoTV layer rootfs only; skip ISO packaging
  --iso-only         Skip stages 01 & 02; rebuild initramfs and ISO from existing ${ROOTFS}
  -h, --help         Show this help message and exit

Environment overrides:
  ISO_LABEL          ISO9660 volume label (default: NEOTV)
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --clean)
            CLEAN_ROOTFS=1
            ;;
        --skip-iso)
            SKIP_ISO=1
            ;;
        --iso-only)
            ISO_ONLY=1
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            die "Unknown argument: $1 (see --help)"
            ;;
    esac
    shift
done

if [ "$ISO_ONLY" -eq 1 ] && [ "$CLEAN_ROOTFS" -eq 1 ]; then
    die "--iso-only cannot be combined with --clean"
fi
if [ "$ISO_ONLY" -eq 1 ] && [ "$SKIP_ISO" -eq 1 ]; then
    die "--iso-only cannot be combined with --skip-iso"
fi

require_root "$@"

BASE_SCRIPT="${SCRIPTS_DIR}/01-base-core.sh"
LAYER_SCRIPT="${SCRIPTS_DIR}/02-neotv-layer.sh"
ISO_SCRIPT="${SCRIPTS_DIR}/03-build-iso.sh"

if [ "$ISO_ONLY" -eq 0 ]; then
    [ -f "$BASE_SCRIPT" ] || die "Stage 01 script not implemented yet: ${BASE_SCRIPT}"
    [ -f "$LAYER_SCRIPT" ] || die "Stage 02 script not implemented yet: ${LAYER_SCRIPT}"
fi
if [ "$SKIP_ISO" -eq 0 ]; then
    [ -f "$ISO_SCRIPT" ] || die "Stage 03 script not implemented yet: ${ISO_SCRIPT}"
fi

validate_host_dependencies() {
    local missing=()
    local cmd

    for cmd in tar chroot mount umount mountpoint find awk sed sha256sum; do
        command -v "$cmd" >/dev/null 2>&1 || missing+=("$cmd")
    done

    if [ "$SKIP_ISO" -eq 0 ]; then
        for cmd in mksquashfs xorriso; do
            command -v "$cmd" >/dev/null 2>&1 || missing+=("$cmd")
        done
    fi

    if [ "${#missing[@]}" -gt 0 ]; then
        die "Missing required host tools: ${missing[*]}. On Debian/Ubuntu install with: sudo apt install -y squashfs-tools xorriso"
    fi

    if [ "$SKIP_ISO" -eq 0 ] && ! command -v limine >/dev/null 2>&1; then
        log "Host 'limine' binary not found; stage 03 will use the chroot's Alpine Limine binary via musl loader."
    fi
}

prepare_workspace() {
    if [ "$CLEAN_ROOTFS" -eq 1 ] || [ ! -f "${ROOTFS}/etc/alpine-release" ]; then
        [ -f "$ROOTFS_TARBALL" ] || die "Minirootfs archive not found: ${ROOTFS_TARBALL}"
        step "Preparing clean Alpine 3.25 minirootfs in ${ROOTFS}"
        unmount_chroot "$ROOTFS"
        rm -rf "$ROOTFS" "$ISO_STAGE"
        mkdir -p "$ROOTFS"
        tar --numeric-owner -xzf "$ROOTFS_TARBALL" -C "$ROOTFS"
    else
        step "Reusing existing extracted rootfs in ${ROOTFS}"
    fi
}

cleanup() {
    local rc=$?
    unmount_chroot "$ROOTFS"
    if [ "$rc" -ne 0 ]; then
        warn "Build aborted with exit code ${rc}"
    fi
    exit "$rc"
}

trap cleanup EXIT INT TERM

step "Validating host dependencies"
validate_host_dependencies
if [ "$ISO_ONLY" -eq 1 ]; then
    [ -f "${ROOTFS}/etc/alpine-release" ] || die "Existing rootfs not found in ${ROOTFS}; run without --iso-only first."
    step "Using existing rootfs in ${ROOTFS} (--iso-only)"
else
    prepare_workspace
fi

step "Mounting chroot virtual filesystems"
mount_chroot "$ROOTFS"

if [ "$ISO_ONLY" -eq 0 ]; then
    step "Stage 01: Running base core layer (${BASE_SCRIPT})"
    bash "$BASE_SCRIPT"

    step "Stage 02: Running NeoTV layer (${LAYER_SCRIPT})"
    bash "$LAYER_SCRIPT"
fi

if [ "$SKIP_ISO" -eq 0 ]; then
    step "Stage 03: Running hybrid Live ISO packaging (${ISO_SCRIPT})"
    bash "$ISO_SCRIPT"

    ISO_OUT="${OUT_DIR}/NeoTV.iso"
    step "NeoTV build complete"
    if [ -f "$ISO_OUT" ]; then
        ISO_SIZE="$(du -h "$ISO_OUT" | awk '{print $1}')"
        ISO_SHA="$(awk '{print $1}' "${ISO_OUT}.sha256" 2>/dev/null || sha256sum "$ISO_OUT" | awk '{print $1}')"
        log "ISO Image : ${ISO_OUT} (${ISO_SIZE})"
        log "SHA256    : ${ISO_SHA}"
        log "BIOS test : qemu-system-x86_64 -enable-kvm -m 2048 -smp 2 -vga virtio -display gtk,gl=on -cdrom ${ISO_OUT} -boot d"
        log "UEFI test : qemu-system-x86_64 -enable-kvm -m 2048 -smp 2 -bios /usr/share/ovmf/OVMF.fd -vga virtio -display gtk,gl=on -cdrom ${ISO_OUT} -boot d"
    fi
else
    step "NeoTV rootfs build complete (--skip-iso)"
    log "Rootfs location: ${ROOTFS}"
fi
