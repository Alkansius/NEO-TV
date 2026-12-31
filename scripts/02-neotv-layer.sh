#!/usr/bin/env bash
# Stage 02: NeoTV Application & Direct-Installer Layer (Alpine 3.25 / pure Alpine repos — ZERO Flatpak)
#   - Wayland/labwc + greetd passwordless autologin straight into neotv-installer-session on USB
#   - Native Rust/GTK4 apps: neotv-shell, neotv-settings, neotv-music, neotv-video
#   - Stock Alpine apps + -lang packs: Epiphany (AdGuard + Video Bridge), Shotwell, mpv + yt-dlp
#   - Nautilus with full external drive / filesystem / thumbnail / archive stack (gvfs, udisks2, udiskie, NTFS/exFAT/FAT/ext4/Btrfs/XFS/LUKS)
#   - Background GitHub OTA updater (`Alkansius/NEO-TV`)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/common.sh
source "${SCRIPT_DIR}/lib/common.sh"

require_root "$@"

for req_bin in neotv-shell neotv-settings neotv-music neotv-video neotv-connect neotv-cast; do
    [ -x "${PROJECT_DIR}/build/bin/${req_bin}" ] || die \
        "Missing built NeoTV binary: ${PROJECT_DIR}/build/bin/${req_bin}. Build first with ./scripts/build-shell.sh --release"
done

add_rc_service() {
    local svc="$1"
    local runlevel="$2"
    if [ -x "${ROOTFS}/etc/init.d/${svc}" ]; then
        chroot_exec rc-update add "$svc" "$runlevel" >/dev/null 2>&1 || chroot_exec rc-update add "$svc" "$runlevel"
    else
        warn "OpenRC service '${svc}' not present in /etc/init.d; skipping runlevel '${runlevel}'"
    fi
}

del_rc_service() {
    local svc="$1"
    local rl
    for rl in sysinit boot default shutdown nonetwork; do
        chroot_exec rc-update del "$svc" "$rl" >/dev/null 2>&1 || true
    done
}

# ---------------------------------------------------------------------------
# 1. Wayland, GTK4, Stock Apps (-lang), Nautilus External-Drive Stack
# ---------------------------------------------------------------------------
step "02.1: Installing Wayland, Epiphany, Shotwell, mpv/yt-dlp, Nautilus & external drive tools"

chroot_exec apk add --no-cache \
    labwc \
    xwayland \
    greetd \
    gtk4.0 \
    gtk4.0-lang \
    libadwaita \
    libadwaita-lang \
    gtk4-layer-shell \
    py3-gobject3 \
    dbus-x11 \
    openrc-settingsd \
    openrc-settingsd-openrc \
    xdg-desktop-portal-wlr \
    polkit-gnome \
    gnome-keyring \
    gnome-keyring-pam \
    xdg-user-dirs \
    xdg-utils \
    desktop-file-utils \
    wl-clipboard \
    sound-theme-freedesktop \
    swayidle \
    wlopm \
    breeze-cursors \
    gsettings-desktop-schemas \
    wlr-randr \
    epiphany \
    epiphany-lang \
    shotwell \
    shotwell-lang \
    mpv \
    mpv-libs \
    yt-dlp \
    nautilus \
    nautilus-lang \
    file-roller \
    gnome-disk-utility \
    gvfs \
    gvfs-lang \
    gvfs-fuse \
    gvfs-mtp \
    gvfs-gphoto2 \
    gvfs-afc \
    gvfs-smb \
    udisks2 \
    udisks2-lang \
    udiskie \
    ntfs-3g \
    ntfs-3g-progs \
    exfatprogs \
    dosfstools \
    e2fsprogs \
    e2fsprogs-extra \
    btrfs-progs \
    xfsprogs \
    cryptsetup \
    gptfdisk \
    smartmontools \
    fuse3 \
    glycin-thumbnailer \
    glycin-heif \
    glycin-jxl \
    ffmpegthumbnailer \
    bubblewrap \
    avahi \
    avahi-openrc \
    avahi-tools

# Keep only the 5 NeoTV-supported locales to keep the ISO compact.
if [ -d "${ROOTFS}/usr/share/locale" ]; then
    for loc_dir in "${ROOTFS}/usr/share/locale"/*; do
        [ -d "$loc_dir" ] || continue
        loc_name="$(basename "$loc_dir")"
        case "$loc_name" in
            C|en|en_*|uk|uk_*|pl|pl_*|de|de_*|fr|fr_*)
                ;;
            *)
                rm -rf "$loc_dir"
                ;;
        esac
    done
fi

# ---------------------------------------------------------------------------
# 2. Install NeoTV Binaries, Helpers, Configs & Wallpapers
# ---------------------------------------------------------------------------
step "02.2: Installing NeoTV native binaries, configs, AdGuard & Video Bridge extensions"

mkdir -p \
    "${ROOTFS}/usr/bin" \
    "${ROOTFS}/usr/libexec" \
    "${ROOTFS}/usr/share/applications" \
    "${ROOTFS}/usr/share/backgrounds/neotv" \
    "${ROOTFS}/usr/share/xdg-desktop-portal" \
    "${ROOTFS}/etc/neotv/wayland" \
    "${ROOTFS}/etc/neotv/pipewire" \
    "${ROOTFS}/etc/neotv/epiphany" \
    "${ROOTFS}/etc/neotv/installer-labwc" \
    "${ROOTFS}/etc/mpv" \
    "${ROOTFS}/etc/wireplumber/wireplumber.conf.d" \
    "${ROOTFS}/etc/greetd" \
    "${ROOTFS}/etc/pam.d" \
    "${ROOTFS}/etc/init.d" \
    "${ROOTFS}/etc/conf.d"

for bin in neotv-shell neotv-settings neotv-music neotv-video neotv-connect neotv-cast; do
    install -m 0755 "${PROJECT_DIR}/build/bin/${bin}" "${ROOTFS}/usr/bin/${bin}"
done

install -m 0755 "${PROJECT_DIR}/scripts/neotv-update.sh" "${ROOTFS}/usr/bin/neotv-update"
install -m 0755 "${PROJECT_DIR}/scripts/neotv-start" "${ROOTFS}/usr/libexec/neotv-start"
install -m 0755 "${PROJECT_DIR}/scripts/neotv-hdd-automount" "${ROOTFS}/usr/libexec/neotv-hdd-automount"
install -m 0755 "${PROJECT_DIR}/scripts/neotv-audio-tv-init" "${ROOTFS}/usr/libexec/neotv-audio-tv-init"
install -m 0755 "${PROJECT_DIR}/scripts/neotv-support" "${ROOTFS}/usr/libexec/neotv-support"
install -m 0755 "${PROJECT_DIR}/scripts/neotv-bt-remote" "${ROOTFS}/usr/libexec/neotv-bt-remote"
mkdir -p "${ROOTFS}/etc/avahi/services" "${ROOTFS}/var/log/neotv-support"
install -m 0644 "${PROJECT_DIR}/config/avahi/neotv-support.service" "${ROOTFS}/etc/avahi/services/neotv-support.service"

install -m 0644 "${PROJECT_DIR}/share/applications/org.neotv.Video.desktop" \
    "${ROOTFS}/usr/share/applications/org.neotv.Video.desktop"

cp -af "${PROJECT_DIR}/config/wayland/." "${ROOTFS}/etc/neotv/wayland/"
chmod 0755 "${ROOTFS}/etc/neotv/wayland/autostart"
cp -af "${PROJECT_DIR}/config/pipewire/." "${ROOTFS}/etc/neotv/pipewire/"
chmod 0755 "${ROOTFS}/etc/neotv/pipewire/neotv-pipewire-start"
cp -af "${PROJECT_DIR}/config/epiphany/." "${ROOTFS}/etc/neotv/epiphany/"
install -m 0644 "${PROJECT_DIR}/config/installer-labwc/rc.xml" "${ROOTFS}/etc/neotv/installer-labwc/rc.xml"
cp -af "${PROJECT_DIR}/config/mpv/." "${ROOTFS}/etc/mpv/"
install -m 0644 "${PROJECT_DIR}/config/wireplumber/wireplumber.conf.d/51-neotv-bluetooth-hfp.conf" \
    "${ROOTFS}/etc/wireplumber/wireplumber.conf.d/51-neotv-bluetooth-hfp.conf"
install -m 0644 "${PROJECT_DIR}/config/wireplumber/wireplumber.conf.d/50-neotv-hdmi-tv.conf" \
    "${ROOTFS}/etc/wireplumber/wireplumber.conf.d/50-neotv-hdmi-tv.conf"
install -m 0644 "${PROJECT_DIR}/config/xdg-desktop-portal/portals.conf" \
    "${ROOTFS}/usr/share/xdg-desktop-portal/neotv-portals.conf"
install -m 0644 "${PROJECT_DIR}/config/xdg-desktop-portal/portals.conf" \
    "${ROOTFS}/usr/share/xdg-desktop-portal/portals.conf"
cp -af "${PROJECT_DIR}/assets/wallpapers/." "${ROOTFS}/usr/share/backgrounds/neotv/"

if [ -f "${PROJECT_DIR}/config/wayland/neotv-env.sh" ]; then
    install -m 0644 "${PROJECT_DIR}/config/wayland/neotv-env.sh" "${ROOTFS}/etc/profile.d/99-neotv-wayland.sh"
fi

seed_neotv_config() {
    local cfg_root="$1"
    mkdir -p \
        "${cfg_root}/labwc" \
        "${cfg_root}/gtk-3.0" \
        "${cfg_root}/gtk-4.0" \
        "${cfg_root}/xdg-desktop-portal" \
        "${cfg_root}/neotv"

    install -m 0644 "${PROJECT_DIR}/config/wayland/rc.xml" "${cfg_root}/labwc/rc.xml"
    install -m 0755 "${PROJECT_DIR}/config/wayland/autostart" "${cfg_root}/labwc/autostart"
    install -m 0644 "${PROJECT_DIR}/config/wayland/themerc-override" "${cfg_root}/labwc/themerc-override"
    install -m 0644 "${PROJECT_DIR}/config/gtk-3.0/settings.ini" "${cfg_root}/gtk-3.0/settings.ini"
    install -m 0644 "${PROJECT_DIR}/config/gtk-3.0/gtk.css" "${cfg_root}/gtk-3.0/gtk.css"
    install -m 0644 "${PROJECT_DIR}/config/gtk-4.0/settings.ini" "${cfg_root}/gtk-4.0/settings.ini"
    install -m 0644 "${PROJECT_DIR}/config/gtk-4.0/gtk.css" "${cfg_root}/gtk-4.0/gtk.css"
    install -m 0644 "${PROJECT_DIR}/config/gtk-4.0/accent.css" "${cfg_root}/gtk-4.0/accent.css"
    install -m 0644 "${PROJECT_DIR}/config/xdg-desktop-portal/portals.conf" \
        "${cfg_root}/xdg-desktop-portal/portals.conf"
    if [ -f "${PROJECT_DIR}/config/user-dirs.dirs" ]; then
        install -m 0644 "${PROJECT_DIR}/config/user-dirs.dirs" "${cfg_root}/user-dirs.dirs"
    fi
}

seed_neotv_config "${ROOTFS}/etc/skel/.config"
touch "${ROOTFS}/etc/skel/.hushlogin"

if [ -d "${ROOTFS}/home/home" ]; then
    seed_neotv_config "${ROOTFS}/home/home/.config"
    touch "${ROOTFS}/home/home/.hushlogin"
    chroot_exec chown -R home:home /home/home
fi

# ---------------------------------------------------------------------------
# 3. Direct-to-Installer USB Boot (NO Live Desktop Mode)
# ---------------------------------------------------------------------------
step "02.3: Configuring direct-to-installer USB boot via greetd (user: home)"

INSTALLER_SRC="${PROJECT_DIR}/installer"
mkdir -p \
    "${ROOTFS}/usr/share/polkit-1/actions" \
    "${ROOTFS}/etc/polkit-1/rules.d"

install -m 0755 "${INSTALLER_SRC}/neotv-installer" "${ROOTFS}/usr/bin/neotv-installer"
install -m 0755 "${INSTALLER_SRC}/neotv-install-backend" "${ROOTFS}/usr/libexec/neotv-install-backend"
install -m 0755 "${INSTALLER_SRC}/neotv-installer-session" "${ROOTFS}/usr/libexec/neotv-installer-session"
install -m 0644 "${INSTALLER_SRC}/org.neotv.installer.policy" "${ROOTFS}/usr/share/polkit-1/actions/org.neotv.installer.policy"
install -m 0644 "${INSTALLER_SRC}/52-neotv-installer.rules" "${ROOTFS}/etc/polkit-1/rules.d/52-neotv-installer.rules"
install -m 0644 "${PROJECT_DIR}/config/polkit/org.neotv.update.policy" "${ROOTFS}/usr/share/polkit-1/actions/org.neotv.update.policy"
install -m 0644 "${PROJECT_DIR}/config/polkit/53-neotv-update.rules" "${ROOTFS}/etc/polkit-1/rules.d/53-neotv-update.rules"

# On USB boot, greetd launches ONLY neotv-installer-session.
# During installation, neotv-install-backend rewrites this to /usr/libexec/neotv-start.
cat > "${ROOTFS}/etc/greetd/config.toml" <<'EOF'
[terminal]
vt = 1

[default_session]
command = "/usr/libexec/neotv-installer-session"
user = "home"
EOF
chmod 0644 "${ROOTFS}/etc/greetd/config.toml"

install -m 0644 "${PROJECT_DIR}/config/pam.d/greetd" "${ROOTFS}/etc/pam.d/greetd"
install -m 0755 "${PROJECT_DIR}/config/openrc/neotv-greeter" "${ROOTFS}/etc/init.d/neotv-greeter"
install -m 0755 "${PROJECT_DIR}/config/openrc/neotv-hdd-automount" "${ROOTFS}/etc/init.d/neotv-hdd-automount"
install -m 0755 "${PROJECT_DIR}/config/openrc/neotv-support" "${ROOTFS}/etc/init.d/neotv-support"
install -m 0755 "${PROJECT_DIR}/config/openrc/neotv-bt-remote" "${ROOTFS}/etc/init.d/neotv-bt-remote"

cat > "${ROOTFS}/etc/conf.d/neotv-greeter" <<'EOF'
rc_need="dbus elogind polkit udev"
rc_after="plymouth-quit"
rc_cgroup_cleanup="YES"
rc_timeout_stopsec="5"
export LIBSEAT_BACKEND="logind"
EOF
chmod 0644 "${ROOTFS}/etc/conf.d/neotv-greeter"

del_rc_service greetd
del_rc_service gdm
del_rc_service seatd

add_rc_service avahi-daemon default
add_rc_service openrc-settingsd default
add_rc_service neotv-hdd-automount default
add_rc_service neotv-bt-remote default
add_rc_service neotv-support default
add_rc_service neotv-greeter default
add_rc_service crond default

# ---------------------------------------------------------------------------
# 4. Background GitHub OTA Hooks & OS Release Identity
# ---------------------------------------------------------------------------
step "02.4: Installing GitHub OTA hooks and /etc/os-release"

mkdir -p "${ROOTFS}/etc/periodic/hourly" "${ROOTFS}/etc/NetworkManager/dispatcher.d" "${ROOTFS}/var/lib/neotv-update"
cat > "${ROOTFS}/etc/periodic/hourly/neotv-ota-sync" <<'EOF'
#!/bin/sh
[ -x /usr/bin/neotv-update ] || exit 0
exec /usr/bin/neotv-update --auto
EOF
chmod 0755 "${ROOTFS}/etc/periodic/hourly/neotv-ota-sync"

cat > "${ROOTFS}/etc/NetworkManager/dispatcher.d/90-neotv-ota" <<'EOF'
#!/bin/sh
case "${2:-}" in
    up|connectivity-change)
        [ -x /usr/bin/neotv-update ] || exit 0
        (
            sleep 5
            exec /usr/bin/neotv-update --auto
        ) >/dev/null 2>&1 &
        ;;
esac
EOF
chmod 0755 "${ROOTFS}/etc/NetworkManager/dispatcher.d/90-neotv-ota"

_neotv_sha="$(git -C "${PROJECT_DIR}" rev-parse HEAD 2>/dev/null || true)"
_neotv_logo_hash="$(sha256sum "${PROJECT_DIR}/assets/plymouth/neotv/logo.png" 2>/dev/null | awk '{print $1}' || true)"
_neotv_sync_ts="$(date -u '+%Y-%m-%dT%H:%M:%SZ' 2>/dev/null || echo initial)"
cat > "${ROOTFS}/var/lib/neotv-update/state" <<EOF
NEOTV_REPO_SHA='${_neotv_sha}'
NEOTV_LOGO_HASH='${_neotv_logo_hash}'
NEOTV_LAST_SYNC='${_neotv_sync_ts}'
EOF
chmod 0644 "${ROOTFS}/var/lib/neotv-update/state"

rm -f "${ROOTFS}/etc/os-release"
cat > "${ROOTFS}/etc/os-release" <<'EOF'
NAME="NeoTV"
PRETTY_NAME="NeoTV"
ID=neotv
ID_LIKE=alpine
VERSION_ID=1.0
EOF
chmod 0644 "${ROOTFS}/etc/os-release"

if chroot_exec command -v update-desktop-database >/dev/null 2>&1; then
    chroot_exec update-desktop-database /usr/share/applications || true
fi
chroot_exec gtk4-update-icon-cache -q -t -f /usr/share/icons/hicolor 2>/dev/null || true

log "Stage 02 (NeoTV layer) complete."
