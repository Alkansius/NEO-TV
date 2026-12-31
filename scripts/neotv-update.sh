#!/bin/sh
# NeoTV GitHub OTA & Alpine Package Updater (ported from OneOS, zero Flatpak).
# Runs as root via periodic cron / NetworkManager dispatcher on installed systems
# (user `home` has no root/sudo privileges).

set -eu

REPO_SLUG="${NEOTV_REPO_SLUG:-Alkansius/NEO-TV}"
BRANCH="main"
STATE_DIR="/var/lib/neotv-update"
STATE_FILE="${STATE_DIR}/state"
LOG_FILE="/var/log/neotv-update.log"
LOCK_FILE="/run/neotv-update.lock"
APK_BIN="/sbin/apk"

AUTO_MODE=0
CHECK_ONLY=0
SKIP_APK=0
SKIP_BINS=0
NO_RESTART=0
FORCE=0
FROM_DIR=""

usage() {
    cat <<'EOF'
Usage: neotv-update [OPTIONS]

Check for and install NeoTV updates from GitHub (configs, scripts, Plymouth
splash, prebuilt Alpine 3.25 musl binaries) and Alpine /sbin/apk packages.

Options:
  --check            Check for available updates without installing
  --auto             Background OTA mode (installed systems only)
  --from-dir <DIR>   Install prebuilt musl binaries from local directory DIR
  --no-apk           Skip Alpine /sbin/apk system package upgrade
  --no-bins          Skip updating NeoTV native binaries
  --no-restart       Do not reload neotv-shell after updating
  --force            Re-sync snapshot even if commit matches state
  -h, --help         Show this help message and exit
EOF
}

log() {
    msg="[neotv-update] $(date '+%Y-%m-%d %H:%M:%S' 2>/dev/null || echo 'now') $*"
    printf '%s\n' "$msg"
    if [ "$AUTO_MODE" -eq 1 ] && [ -w "$(dirname "$LOG_FILE")" ] 2>/dev/null; then
        printf '%s\n' "$msg" >> "$LOG_FILE" 2>/dev/null || true
    fi
}

die() {
    printf '[neotv-update] ERROR: %s\n' "$*" >&2
    exit 1
}

while [ $# -gt 0 ]; do
    case "$1" in
        --check) CHECK_ONLY=1; shift ;;
        --auto) AUTO_MODE=1; shift ;;
        --from-dir)
            [ $# -ge 2 ] || die "--from-dir requires a directory path"
            FROM_DIR="$2"
            shift 2
            ;;
        --no-apk) SKIP_APK=1; shift ;;
        --no-bins) SKIP_BINS=1; shift ;;
        --no-restart) NO_RESTART=1; shift ;;
        --force) FORCE=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) die "Unknown option: $1 (see --help)" ;;
    esac
done

load_state() {
    NEOTV_REPO_SHA=""
    NEOTV_BINS_SHA=""
    NEOTV_LOGO_HASH=""
    NEOTV_LAST_SYNC=""
    if [ -f "$STATE_FILE" ]; then
        # shellcheck disable=SC1090
        . "$STATE_FILE" 2>/dev/null || true
    fi
}

save_state() {
    now_utc="$(date -u '+%Y-%m-%dT%H:%M:%SZ' 2>/dev/null || echo unknown)"
    mkdir -p "$STATE_DIR"
    cat > "${STATE_FILE}.tmp" <<EOF
NEOTV_REPO_SHA='${NEOTV_REPO_SHA}'
NEOTV_BINS_SHA='${NEOTV_BINS_SHA}'
NEOTV_LOGO_HASH='${NEOTV_LOGO_HASH}'
NEOTV_LAST_SYNC='${now_utc}'
EOF
    chmod 0644 "${STATE_FILE}.tmp"
    mv "${STATE_FILE}.tmp" "$STATE_FILE"
}

LAST_NET_ERR=""
fetch_repo_sha() {
    sha=""
    LAST_NET_ERR=""
    if command -v curl >/dev/null 2>&1; then
        err_file="/tmp/neotv-curl-err.$$"
        sha="$(curl -fsSL --connect-timeout 6 --max-time 15 \
            -H 'Accept: application/vnd.github.sha' \
            -H 'User-Agent: neotv-update' \
            "https://api.github.com/repos/${REPO_SLUG}/commits/${BRANCH}" 2>"$err_file" | tr -dc '0-9a-fA-F' | cut -c1-40 || true)"
        if [ "${#sha}" -ne 40 ]; then
            sha="$(curl -4 -fsSL --connect-timeout 6 --max-time 15 \
                -H 'Accept: application/vnd.github.sha' \
                -H 'User-Agent: neotv-update' \
                "https://api.github.com/repos/${REPO_SLUG}/commits/${BRANCH}" 2>"$err_file" | tr -dc '0-9a-fA-F' | cut -c1-40 || true)"
        fi
        if [ "${#sha}" -ne 40 ] && [ -s "$err_file" ]; then
            LAST_NET_ERR="$(head -n 1 "$err_file" | tr -d '\r')"
        fi
        rm -f "$err_file" 2>/dev/null || true
    fi
    if [ "${#sha}" -ne 40 ] && command -v git >/dev/null 2>&1; then
        sha="$(git ls-remote "https://github.com/${REPO_SLUG}.git" "refs/heads/${BRANCH}" 2>/dev/null | awk 'NR==1{print $1}' | cut -c1-40 || true)"
    fi
    [ "${#sha}" -eq 40 ] && { printf '%s\n' "$sha"; return 0; }
    return 1
}

check_not_glibc_binary() {
    ! LC_ALL=C tr -cd '\n -~' < "$1" | grep -Fq 'ld-linux-x86-64.so.2'
}

atomic_install_bin() {
    src_bin="$1"
    dst_bin="$2"
    [ -f "$src_bin" ] || return 1
    check_not_glibc_binary "$src_bin" || { log "Rejected non-musl binary: $(basename "$src_bin")"; return 1; }
    if [ -f "$dst_bin" ] && cmp -s "$src_bin" "$dst_bin" 2>/dev/null; then
        return 2
    fi
    mkdir -p "$(dirname "$dst_bin")"
    cp -f "$src_bin" "${dst_bin}.new"
    chmod 0755 "${dst_bin}.new"
    mv -f "${dst_bin}.new" "$dst_bin"
}

check_pending_migration() {
    [ -f /etc/neotv-installed ] || return 1
    if [ ! -x /usr/libexec/neotv-support ] \
        || [ ! -x /etc/init.d/neotv-support ] \
        || [ ! -x /usr/libexec/neotv-bt-remote ] \
        || [ ! -x /etc/init.d/neotv-bt-remote ] \
        || [ ! -f /etc/udev/hwdb.d/90-neotv-bt-remote.hwdb ] \
        || ! grep -q '^HandlePowerKey=ignore' /etc/elogind/logind.conf 2>/dev/null \
        || grep -q 'global-dns-domain' /etc/NetworkManager/conf.d/90-adguard-dns.conf 2>/dev/null; then
        return 0
    fi
    return 1
}

load_state
PENDING_MIGRATION=0
if check_pending_migration; then
    PENDING_MIGRATION=1
fi
REMOTE_SHA="$(fetch_repo_sha || true)"

if [ "$CHECK_ONLY" -eq 1 ]; then
    UPGRADABLE_PKGS=0
    if [ -x "$APK_BIN" ]; then
        UPGRADABLE_PKGS="$("$APK_BIN" list --upgradable 2>/dev/null | awk 'NF{c++} END{print c+0}')"
    fi
    if [ "$PENDING_MIGRATION" -eq 1 ]; then
        log "Update available: remote support & Bluetooth profiles"
    elif [ -n "$REMOTE_SHA" ] && [ "$REMOTE_SHA" != "$NEOTV_REPO_SHA" ]; then
        log "Update available: ${NEOTV_REPO_SHA:-none} -> ${REMOTE_SHA}"
    elif [ "$UPGRADABLE_PKGS" -gt 0 ]; then
        log "Update available: ${UPGRADABLE_PKGS} Alpine package(s)"
    elif [ -z "$REMOTE_SHA" ]; then
        if [ -n "$LAST_NET_ERR" ]; then
            log "GitHub unreachable (${REPO_SLUG}@${BRANCH}: ${LAST_NET_ERR}); Alpine updates checked automatically by background OTA."
        else
            log "GitHub unreachable (${REPO_SLUG}@${BRANCH}); Alpine updates checked automatically by background OTA."
        fi
    else
        log "Up to date (${REPO_SLUG}@${BRANCH} ${REMOTE_SHA})."
    fi
    exit 0
fi

[ "$FORCE" -eq 1 ] || [ -f /etc/alpine-release ] || die "Targets installed NeoTV / Alpine systems."
if [ "$AUTO_MODE" -eq 1 ] && [ "$FORCE" -ne 1 ] && [ ! -f /etc/neotv-installed ]; then
    exit 0
fi
[ "$(id -u)" -eq 0 ] || die "Root privileges required for applying updates."

if [ -e "$LOCK_FILE" ]; then
    old_pid="$(cat "$LOCK_FILE" 2>/dev/null || true)"
    if [ -n "$old_pid" ] && kill -0 "$old_pid" 2>/dev/null; then
        exit 0
    fi
fi
printf '%s\n' "$$" > "$LOCK_FILE"
WORK_DIR="$(mktemp -d /tmp/neotv-ota.XXXXXX)"
trap 'rm -rf "$WORK_DIR" "$LOCK_FILE"' EXIT INT TERM

NEED_INITRAMFS=0
NEED_RELOAD="${NEOTV_PENDING_RELOAD:-0}"
NEED_BT_RESTART=0
NEED_SUPPORT_RESTART=0
NEED_BT_REMOTE_RESTART=0
NEED_LABWC_RECONF=0

# 1. Install prebuilt musl binaries (local dir or GitHub ota-latest release)
if [ "$SKIP_BINS" -eq 0 ]; then
    BIN_SRC=""
    if [ -n "$FROM_DIR" ] && [ -d "$FROM_DIR" ]; then
        BIN_SRC="$FROM_DIR"
    elif command -v curl >/dev/null 2>&1; then
        BASE_DL="https://github.com/${REPO_SLUG}/releases/download/ota-latest"
        TARBALL="neotv-bins-musl-x86_64.tar.gz"
        if curl -fsSL --max-time 30 "${BASE_DL}/${TARBALL}.sha256" -o "${WORK_DIR}/${TARBALL}.sha256" 2>/dev/null; then
            exp="$(awk 'NR==1{print $1}' "${WORK_DIR}/${TARBALL}.sha256")"
            if [ -n "$exp" ] && [ "$FORCE" -ne 1 ] && [ "$exp" = "$NEOTV_BINS_SHA" ]; then
                log "Prebuilt binaries already match ota-latest (${exp})."
            elif [ -n "$exp" ] && curl -fsSL --max-time 180 "${BASE_DL}/${TARBALL}" -o "${WORK_DIR}/${TARBALL}" 2>/dev/null; then
                act="$(sha256sum "${WORK_DIR}/${TARBALL}" | awk '{print $1}')"
                if [ "$exp" = "$act" ]; then
                    mkdir -p "${WORK_DIR}/bins"
                    if tar -xzf "${WORK_DIR}/${TARBALL}" -C "${WORK_DIR}/bins"; then
                        BIN_SRC="${WORK_DIR}/bins"
                        NEOTV_BINS_SHA="$exp"
                    fi
                else
                    log "SHA-256 verification failed for ${TARBALL}"
                fi
            fi
        fi
    fi

    if [ -n "$BIN_SRC" ]; then
        for b in neotv-shell neotv-settings neotv-music neotv-video neotv-connect neotv-cast; do
            if [ -f "${BIN_SRC}/${b}" ]; then
                rc=0
                atomic_install_bin "${BIN_SRC}/${b}" "/usr/bin/${b}" || rc=$?
                if [ "$rc" -eq 0 ]; then
                    [ "$b" = "neotv-shell" ] && NEED_RELOAD=1
                    log "Updated binary: ${b}"
                fi
            fi
        done
    fi
fi

# 2. Sync configs, Bluetooth profiles, Remote Support & Plymouth splash from GitHub tarball
if [ -n "$REMOTE_SHA" ] && { [ "$FORCE" -eq 1 ] || [ "$PENDING_MIGRATION" -eq 1 ] || [ "$REMOTE_SHA" != "$NEOTV_REPO_SHA" ]; }; then
    if curl -fsSL --max-time 120 "https://github.com/${REPO_SLUG}/archive/${REMOTE_SHA}.tar.gz" -o "${WORK_DIR}/repo.tar.gz" 2>/dev/null; then
        mkdir -p "${WORK_DIR}/repo"
        tar -xzf "${WORK_DIR}/repo.tar.gz" --strip-components=1 -C "${WORK_DIR}/repo"
        SRC="${WORK_DIR}/repo"

        if [ -f "${SRC}/scripts/neotv-update.sh" ]; then
            UPDATER_CHANGED=0
            if [ ! -f /usr/bin/neotv-update ] || ! cmp -s "${SRC}/scripts/neotv-update.sh" /usr/bin/neotv-update 2>/dev/null; then
                UPDATER_CHANGED=1
            fi
            install -m 0755 "${SRC}/scripts/neotv-update.sh" /usr/bin/neotv-update
            if [ "$UPDATER_CHANGED" -eq 1 ] && [ "${NEOTV_UPDATE_REEXEC:-0}" -eq 0 ]; then
                log "Updater updated; re-executing new neotv-update to apply migrations..."
                save_state
                trap - EXIT INT TERM
                rm -rf "$WORK_DIR" "$LOCK_FILE"
                set -- --force --no-bins
                [ "$AUTO_MODE" -eq 1 ] && set -- "$@" --auto
                [ "$SKIP_APK" -eq 1 ] && set -- "$@" --no-apk
                [ "$NO_RESTART" -eq 1 ] && set -- "$@" --no-restart
                NEOTV_UPDATE_REEXEC=1 NEOTV_PENDING_RELOAD="$NEED_RELOAD" exec /usr/bin/neotv-update "$@"
            fi
        fi
        [ -f "${SRC}/scripts/neotv-hdd-automount" ] && install -m 0755 "${SRC}/scripts/neotv-hdd-automount" /usr/libexec/neotv-hdd-automount
        [ -f "${SRC}/scripts/neotv-audio-tv-init" ] && install -m 0755 "${SRC}/scripts/neotv-audio-tv-init" /usr/libexec/neotv-audio-tv-init
        [ -f "${SRC}/scripts/neotv-start" ] && install -m 0755 "${SRC}/scripts/neotv-start" /usr/libexec/neotv-start
        if [ -f "${SRC}/config/system/99-neotv-performance.conf" ]; then
            mkdir -p /etc/sysctl.d
            install -m 0644 "${SRC}/config/system/99-neotv-performance.conf" /etc/sysctl.d/99-neotv-performance.conf
            command -v sysctl >/dev/null 2>&1 && sysctl -p /etc/sysctl.d/99-neotv-performance.conf >/dev/null 2>&1 || true
        fi
        pkill -x localsearch-3 2>/dev/null || true
        if [ -f "${SRC}/scripts/neotv-support" ]; then
            if [ ! -f /usr/libexec/neotv-support ] || ! cmp -s "${SRC}/scripts/neotv-support" /usr/libexec/neotv-support 2>/dev/null; then
                NEED_SUPPORT_RESTART=1
            fi
            install -m 0755 "${SRC}/scripts/neotv-support" /usr/libexec/neotv-support
        fi
        if [ -f "${SRC}/scripts/neotv-bt-remote" ]; then
            if [ ! -f /usr/libexec/neotv-bt-remote ] || ! cmp -s "${SRC}/scripts/neotv-bt-remote" /usr/libexec/neotv-bt-remote 2>/dev/null; then
                NEED_BT_REMOTE_RESTART=1
            fi
            install -m 0755 "${SRC}/scripts/neotv-bt-remote" /usr/libexec/neotv-bt-remote
        fi
        [ -f "${SRC}/config/openrc/neotv-hdd-automount" ] && install -m 0755 "${SRC}/config/openrc/neotv-hdd-automount" /etc/init.d/neotv-hdd-automount
        if [ -f "${SRC}/config/openrc/neotv-support" ]; then
            if [ ! -f /etc/init.d/neotv-support ] || ! cmp -s "${SRC}/config/openrc/neotv-support" /etc/init.d/neotv-support 2>/dev/null; then
                NEED_SUPPORT_RESTART=1
            fi
            install -m 0755 "${SRC}/config/openrc/neotv-support" /etc/init.d/neotv-support
        fi
        if [ -f "${SRC}/config/openrc/neotv-bt-remote" ]; then
            if [ ! -f /etc/init.d/neotv-bt-remote ] || ! cmp -s "${SRC}/config/openrc/neotv-bt-remote" /etc/init.d/neotv-bt-remote 2>/dev/null; then
                NEED_BT_REMOTE_RESTART=1
            fi
            install -m 0755 "${SRC}/config/openrc/neotv-bt-remote" /etc/init.d/neotv-bt-remote
        fi
        if [ -f "${SRC}/config/avahi/neotv-support.service" ]; then
            mkdir -p /etc/avahi/services
            install -m 0644 "${SRC}/config/avahi/neotv-support.service" /etc/avahi/services/neotv-support.service
        fi
        if [ -d "${SRC}/config/wireplumber/wireplumber.conf.d" ]; then
            mkdir -p /etc/wireplumber/wireplumber.conf.d
            cp -af "${SRC}/config/wireplumber/wireplumber.conf.d/." /etc/wireplumber/wireplumber.conf.d/
            NEED_BT_RESTART=1
        fi
        if [ -d "${SRC}/config/bluetooth" ]; then
            mkdir -p /etc/bluetooth
            for bf in "${SRC}/config/bluetooth/"*; do
                [ -f "$bf" ] || continue
                dst_bf="/etc/bluetooth/$(basename "$bf")"
                if [ ! -f "$dst_bf" ] || ! cmp -s "$bf" "$dst_bf" 2>/dev/null; then
                    install -m 0644 "$bf" "$dst_bf"
                    NEED_BT_RESTART=1
                fi
            done
        fi
        if [ -f "${SRC}/config/udev/90-neotv-bt-remote.hwdb" ]; then
            mkdir -p /etc/udev/hwdb.d
            if [ ! -f /etc/udev/hwdb.d/90-neotv-bt-remote.hwdb ] || ! cmp -s "${SRC}/config/udev/90-neotv-bt-remote.hwdb" /etc/udev/hwdb.d/90-neotv-bt-remote.hwdb 2>/dev/null; then
                install -m 0644 "${SRC}/config/udev/90-neotv-bt-remote.hwdb" /etc/udev/hwdb.d/90-neotv-bt-remote.hwdb
                NEED_BT_RESTART=1
            fi
        fi
        if [ -f "${SRC}/config/udev/87-neotv-bt-remote.rules" ]; then
            mkdir -p /etc/udev/rules.d
            if [ ! -f /etc/udev/rules.d/87-neotv-bt-remote.rules ] || ! cmp -s "${SRC}/config/udev/87-neotv-bt-remote.rules" /etc/udev/rules.d/87-neotv-bt-remote.rules 2>/dev/null; then
                install -m 0644 "${SRC}/config/udev/87-neotv-bt-remote.rules" /etc/udev/rules.d/87-neotv-bt-remote.rules
                NEED_BT_RESTART=1
            fi
        fi
        if [ -f "${SRC}/config/system/logind.conf" ]; then
            mkdir -p /etc/elogind
            install -m 0644 "${SRC}/config/system/logind.conf" /etc/elogind/logind.conf
            pkill -HUP elogind 2>/dev/null || true
        fi
        for kmod in hid-generic uhid hidp uinput fuse; do
            if [ -f /etc/modules ] && ! grep -qx "$kmod" /etc/modules 2>/dev/null; then
                printf '%s\n' "$kmod" >> /etc/modules
            fi
            command -v modprobe >/dev/null 2>&1 && modprobe -q "$kmod" 2>/dev/null || true
        done
        if [ "$NEED_BT_RESTART" -eq 1 ] && command -v udevadm >/dev/null 2>&1; then
            udevadm hwdb --update 2>/dev/null || true
            udevadm control --reload-rules 2>/dev/null || true
            udevadm trigger --subsystem-match=input 2>/dev/null || true
        fi
        [ -d "${SRC}/config/wayland" ] && mkdir -p /etc/neotv/wayland && cp -af "${SRC}/config/wayland/." /etc/neotv/wayland/
        if [ -f "${SRC}/config/wayland/rc.xml" ]; then
            [ -d /etc/skel/.config/labwc ] && install -m 0644 "${SRC}/config/wayland/rc.xml" /etc/skel/.config/labwc/rc.xml
            if [ -d /home/home ]; then
                mkdir -p /home/home/.config/labwc
                if [ ! -f /home/home/.config/labwc/rc.xml ] || ! cmp -s "${SRC}/config/wayland/rc.xml" /home/home/.config/labwc/rc.xml 2>/dev/null; then
                    NEED_LABWC_RECONF=1
                fi
                install -m 0644 "${SRC}/config/wayland/rc.xml" /home/home/.config/labwc/rc.xml
                chown home:home /home/home/.config/labwc /home/home/.config/labwc/rc.xml 2>/dev/null || true
            fi
        fi
        if [ -f "${SRC}/config/wayland/autostart" ]; then
            [ -d /etc/skel/.config/labwc ] && install -m 0755 "${SRC}/config/wayland/autostart" /etc/skel/.config/labwc/autostart
            if [ -d /home/home ]; then
                mkdir -p /home/home/.config/labwc
                install -m 0755 "${SRC}/config/wayland/autostart" /home/home/.config/labwc/autostart
                chown home:home /home/home/.config/labwc /home/home/.config/labwc/autostart 2>/dev/null || true
            fi
        fi
        if [ -f "${SRC}/config/gtk-4.0/gtk.css" ]; then
            [ -d /etc/skel/.config/gtk-4.0 ] && install -m 0644 "${SRC}/config/gtk-4.0/gtk.css" /etc/skel/.config/gtk-4.0/gtk.css
            if [ -d /home/home ]; then
                mkdir -p /home/home/.config/gtk-4.0
                install -m 0644 "${SRC}/config/gtk-4.0/gtk.css" /home/home/.config/gtk-4.0/gtk.css
                chown home:home /home/home/.config/gtk-4.0 /home/home/.config/gtk-4.0/gtk.css 2>/dev/null || true
            fi
        fi
        [ -d "${SRC}/config/pipewire" ] && mkdir -p /etc/neotv/pipewire && cp -af "${SRC}/config/pipewire/." /etc/neotv/pipewire/
        [ -d "${SRC}/config/mpv" ] && mkdir -p /etc/mpv && cp -af "${SRC}/config/mpv/." /etc/mpv/
        [ -d "${SRC}/config/epiphany" ] && mkdir -p /etc/neotv/epiphany && cp -af "${SRC}/config/epiphany/." /etc/neotv/epiphany/
        if [ -d "${SRC}/config/network" ]; then
            mkdir -p /etc/NetworkManager/conf.d
            cp -af "${SRC}/config/network/." /etc/NetworkManager/conf.d/
            if command -v nmcli >/dev/null 2>&1; then
                nmcli general reload 2>/dev/null || true
            elif [ -x /etc/init.d/networkmanager ] && command -v rc-service >/dev/null 2>&1; then
                rc-service networkmanager reload 2>/dev/null || true
            fi
        fi
        [ -d "${SRC}/share/applications" ] && cp -af "${SRC}/share/applications/." /usr/share/applications/
        [ -f "${SRC}/config/polkit/org.neotv.update.policy" ] && install -m 0644 "${SRC}/config/polkit/org.neotv.update.policy" /usr/share/polkit-1/actions/org.neotv.update.policy
        [ -f "${SRC}/config/polkit/53-neotv-update.rules" ] && install -m 0644 "${SRC}/config/polkit/53-neotv-update.rules" /etc/polkit-1/rules.d/53-neotv-update.rules

        if [ -f "${SRC}/assets/plymouth/neotv/logo.png" ]; then
            new_hash="$(sha256sum "${SRC}/assets/plymouth/neotv/logo.png" | awk '{print $1}')"
            if [ "$FORCE" -eq 1 ] || [ "$new_hash" != "$NEOTV_LOGO_HASH" ]; then
                mkdir -p /usr/share/plymouth/themes/neotv
                cp -af "${SRC}/assets/plymouth/neotv/." /usr/share/plymouth/themes/neotv/
                NEOTV_LOGO_HASH="$new_hash"
                NEED_INITRAMFS=1
            fi
        fi

        NEOTV_REPO_SHA="$REMOTE_SHA"
        log "Synced configs from ${REPO_SLUG}@${REMOTE_SHA}"
    fi
fi

# 3. Upgrade Alpine packages (pure Alpine repos — zero Flatpak)
if [ "$SKIP_APK" -eq 0 ] && [ -x "$APK_BIN" ]; then
    "$APK_BIN" update >/dev/null 2>&1 || true
    "$APK_BIN" upgrade --no-cache >/dev/null 2>&1 || true
fi

if [ "$NEED_INITRAMFS" -eq 1 ] && command -v mkinitfs >/dev/null 2>&1 && [ -f /etc/mkinitfs/mkinitfs.conf ]; then
    KVER="$(basename "$(find /lib/modules -mindepth 1 -maxdepth 1 -type d | head -n1)")"
    [ -n "$KVER" ] && mkinitfs -C zstd -c /etc/mkinitfs/mkinitfs.conf -o /boot/initramfs-lts "$KVER" >/dev/null 2>&1 || true
fi

# Ensure background OTA hooks remain installed on disk systems
if [ -f /etc/neotv-installed ]; then
    mkdir -p /etc/periodic/hourly /etc/NetworkManager/dispatcher.d
    cat > /etc/periodic/hourly/neotv-ota-sync <<'EOF_CRON'
#!/bin/sh
[ -x /usr/bin/neotv-update ] || exit 0
exec /usr/bin/neotv-update --auto
EOF_CRON
    chmod 0755 /etc/periodic/hourly/neotv-ota-sync

    cat > /etc/NetworkManager/dispatcher.d/90-neotv-ota <<'EOF_NM'
#!/bin/sh
case "${2:-}" in
    up|connectivity-change)
        [ -x /usr/bin/neotv-update ] || exit 0
        (sleep 5; exec /usr/bin/neotv-update --auto) >/dev/null 2>&1 &
        ;;
esac
EOF_NM
    chmod 0755 /etc/NetworkManager/dispatcher.d/90-neotv-ota

    if [ "$NEED_BT_RESTART" -eq 1 ] && [ -x /etc/init.d/bluetooth ] && command -v rc-service >/dev/null 2>&1; then
        rc-service bluetooth restart >/dev/null 2>&1 || true
    fi
    if [ -x /etc/init.d/neotv-bt-remote ] && command -v rc-update >/dev/null 2>&1; then
        rc-update add neotv-bt-remote default >/dev/null 2>&1 || true
    fi
    if [ -x /etc/init.d/neotv-bt-remote ] && command -v rc-service >/dev/null 2>&1; then
        if [ "$NEED_BT_REMOTE_RESTART" -eq 1 ] || [ "$PENDING_MIGRATION" -eq 1 ] || ! rc-service neotv-bt-remote status >/dev/null 2>&1; then
            rc-service neotv-bt-remote restart >/dev/null 2>&1 || rc-service neotv-bt-remote start >/dev/null 2>&1 || true
        fi
    fi
    if [ -x /etc/init.d/neotv-support ] && command -v rc-update >/dev/null 2>&1; then
        rc-update add neotv-support default >/dev/null 2>&1 || true
    fi
    if [ -x /etc/init.d/neotv-support ] && command -v rc-service >/dev/null 2>&1; then
        if [ "$NEED_SUPPORT_RESTART" -eq 1 ] || [ "$PENDING_MIGRATION" -eq 1 ] || ! rc-service neotv-support status >/dev/null 2>&1; then
            rc-service neotv-support restart >/dev/null 2>&1 || rc-service neotv-support start >/dev/null 2>&1 || true
        fi
    fi
    if [ -f /etc/avahi/services/neotv-support.service ] && [ -x /etc/init.d/avahi-daemon ] && command -v rc-service >/dev/null 2>&1; then
        rc-service avahi-daemon reload >/dev/null 2>&1 || rc-service avahi-daemon start >/dev/null 2>&1 || true
    fi
fi

save_state

if [ "$NEED_LABWC_RECONF" -eq 1 ] && [ "$NO_RESTART" -eq 0 ] && command -v pkill >/dev/null 2>&1; then
    pkill -HUP -x labwc 2>/dev/null || true
fi
if [ "$NEED_RELOAD" -eq 1 ] && [ "$NO_RESTART" -eq 0 ] && command -v pkill >/dev/null 2>&1; then
    pkill -TERM -x neotv-shell 2>/dev/null || true
fi

log "Update check/sync complete."
