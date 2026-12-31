#!/usr/bin/env bash
# Stage 01: NeoTV Core Base Layer (Alpine 3.25 minirootfs, Linux LTS kernel, OpenRC,
# GPU/VA-API/GStreamer codecs, ZRAM, Limine, Plymouth `neotv` splash, NetworkManager +
# AdGuard DNS, Bluetooth, PipeWire, Polkit, fixed passwordless unprivileged user `home`).
# Pure Alpine repositories — ZERO Flatpak, ZERO sudo/doas.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/common.sh
source "${SCRIPT_DIR}/lib/common.sh"

require_root "$@"

FLUENT_ICON_REPO="${FLUENT_ICON_REPO:-https://github.com/Alkansius/Fluent-icon-Eon-OS.git}"
FIXED_USER="home"
FIXED_GROUPS="users,video,audio,input,render,seat,netdev,bluetooth,plugdev"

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
# 1. Repositories, Base System, Kernel, Firmware, GPU/VA-API & Codecs
# ---------------------------------------------------------------------------
step "01.1: Configuring Alpine 3.25 repositories and installing base + GPU/VA-API stack"

cat > "${ROOTFS}/etc/apk/repositories" <<'EOF'
https://cdn.alpinelinux.org/v3.25/main
https://cdn.alpinelinux.org/v3.25/community
EOF

chroot_exec apk update
chroot_exec apk upgrade --available

chroot_exec apk add --no-cache \
    alpine-base \
    openrc \
    linux-lts \
    amd-ucode \
    intel-ucode \
    linux-firmware-amd-ucode \
    linux-firmware-amdgpu \
    linux-firmware-radeon \
    linux-firmware-i915 \
    linux-firmware-xe \
    linux-firmware-rtl_nic \
    linux-firmware-rtl_bt \
    linux-firmware-rtlwifi \
    linux-firmware-rtw88 \
    linux-firmware-rtw89 \
    linux-firmware-brcm \
    linux-firmware-ath10k \
    linux-firmware-mediatek \
    linux-firmware-intel \
    mkinitfs \
    zstd \
    eudev \
    eudev-openrc \
    udev-init-scripts \
    udev-init-scripts-openrc \
    zram-init \
    zram-init-openrc \
    util-linux \
    blkid \
    lsblk \
    parted \
    sfdisk \
    efibootmgr \
    rsync \
    py3-gobject3 \
    shadow \
    bash \
    tzdata \
    chrony \
    chrony-openrc \
    ca-certificates \
    curl \
    git \
    unzip \
    jq \
    dosfstools \
    e2fsprogs \
    linux-pam \
    fontconfig \
    font-inter \
    font-dejavu \
    font-noto \
    font-noto-common \
    font-noto-emoji \
    font-liberation \
    font-roboto \
    font-jetbrains-mono \
    lang \
    musl-locales \
    musl-locales-lang \
    gettext \
    iso-codes \
    iso-codes-lang \
    xkeyboard-config \
    xkeyboard-config-lang \
    hicolor-icon-theme \
    gtk-update-icon-cache \
    mesa-dri-gallium \
    mesa-egl \
    mesa-gbm \
    mesa-gl \
    mesa-vulkan-intel \
    mesa-vulkan-ati \
    mesa-vulkan-swrast \
    libva \
    libva-utils \
    intel-media-driver \
    libva-intel-driver \
    mesa-va-gallium \
    alsa-ucm-conf \
    alsa-utils \
    alsa-plugins-pulse \
    sof-firmware \
    ffmpeg-libs \
    dav1d \
    gst-plugins-base \
    gst-plugins-good \
    gst-plugins-bad \
    gst-plugins-ugly \
    gst-libav \
    elogind \
    elogind-openrc \
    polkit \
    polkit-openrc \
    polkit-elogind \
    dbus \
    dbus-openrc \
    limine \
    plymouth \
    plymouth-drm \
    plymouth-themes \
    plymouth-openrc-plugin \
    brightnessctl \
    eudev-hwids \
    hwdata \
    iw \
    libinput \
    libinput-udev \
    networkmanager \
    networkmanager-openrc \
    networkmanager-cli \
    networkmanager-wifi \
    networkmanager-bluetooth \
    pciutils \
    usbutils \
    util-linux-misc \
    wireless-regdb \
    bluez \
    bluez-openrc \
    bluez-firmware \
    bluez-hid2hci \
    bluez-obexd \
    bluez-btmgmt \
    sbc \
    libldac \
    libfreeaptx \
    upower \
    upower-udev \
    power-profiles-daemon \
    pipewire \
    pipewire-tools \
    pipewire-pulse \
    pipewire-alsa \
    pipewire-spa-bluez \
    wireplumber \
    wireplumber-logind \
    xdg-desktop-portal \
    xdg-desktop-portal-gtk \
    libnotify

# ---------------------------------------------------------------------------
# 2. PAM / elogind & musl / Wayland / VA-API Environment
# ---------------------------------------------------------------------------
step "01.2: Configuring elogind PAM integration and musl/Wayland/VA-API environment"

mkdir -p "${ROOTFS}/etc/pam.d"
if [ ! -f "${ROOTFS}/etc/pam.d/base-session" ] && [ -f "${ROOTFS}/usr/lib/pam.d/base-session" ]; then
    cp "${ROOTFS}/usr/lib/pam.d/base-session" "${ROOTFS}/etc/pam.d/base-session"
fi

if [ -f "${ROOTFS}/etc/pam.d/base-session" ]; then
    if grep -Eq '^[#[:space:]]*-?session.*pam_elogind\.so' "${ROOTFS}/etc/pam.d/base-session"; then
        sed -i -E 's/^[#[:space:]]*(-?session[[:space:]]+.*pam_elogind\.so)/\1/' "${ROOTFS}/etc/pam.d/base-session"
    else
        printf '\n-session optional pam_elogind.so\n' >> "${ROOTFS}/etc/pam.d/base-session"
    fi
else
    die "Missing /etc/pam.d/base-session after installing linux-pam"
fi

mkdir -p "${ROOTFS}/etc/elogind"
install -m 0644 "${PROJECT_DIR}/config/system/logind.conf" "${ROOTFS}/etc/elogind/logind.conf"

cat > "${ROOTFS}/etc/environment" <<'EOF'
LANG=uk_UA.UTF-8
MUSL_LOCPATH=/usr/share/i18n/locales/musl
LIBSEAT_BACKEND=logind
RUST_MIN_STACK=8388608
MESA_SHADER_CACHE_MAX_SIZE=2G
AMD_VULKAN_ICD=RADV
MOZ_ENABLE_WAYLAND=1
GST_VAAPI_ALL_DRIVERS=1
GST_PLUGIN_FEATURE_RANK=vaapidecodebin:MAX,vah264dec:MAX,vah265dec:MAX,vavp9dec:MAX,vaav1dec:MAX
EOF
chmod 0644 "${ROOTFS}/etc/environment"

mkdir -p "${ROOTFS}/etc/profile.d"
cat > "${ROOTFS}/etc/profile.d/99-neotv-env.sh" <<'EOF'
# NeoTV global runtime defaults for musl/Wayland/PipeWire/GStreamer/VA-API.
export LANG="${LANG:-uk_UA.UTF-8}"
export MUSL_LOCPATH=/usr/share/i18n/locales/musl
export LIBSEAT_BACKEND="${LIBSEAT_BACKEND:-logind}"
export RUST_MIN_STACK=8388608
export MESA_SHADER_CACHE_MAX_SIZE=2G
export AMD_VULKAN_ICD=RADV
export MOZ_ENABLE_WAYLAND=1
export GST_VAAPI_ALL_DRIVERS=1
export GST_PLUGIN_FEATURE_RANK="vaapidecodebin:MAX,vah264dec:MAX,vah265dec:MAX,vavp9dec:MAX,vaav1dec:MAX"
EOF
chmod 0644 "${ROOTFS}/etc/profile.d/99-neotv-env.sh"

# Ensure all 5 NeoTV UTF-8 locales are resolvable under MUSL_LOCPATH.
MUSL_LOC_DIR="${ROOTFS}/usr/share/i18n/locales/musl"
if [ -f "${MUSL_LOC_DIR}/en_US.UTF-8" ]; then
    for loc in uk_UA.UTF-8 pl_PL.UTF-8 de_DE.UTF-8 fr_FR.UTF-8; do
        if [ ! -e "${MUSL_LOC_DIR}/${loc}" ]; then
            ln -s en_US.UTF-8 "${MUSL_LOC_DIR}/${loc}"
        fi
    done
fi

# ---------------------------------------------------------------------------
# 3. Performance, ZRAM, Sysctl, I/O Schedulers & Hardened Security
# ---------------------------------------------------------------------------
step "01.3: Applying performance tuning, ZRAM (zstd), I/O schedulers, and security hardening"

if [ -f "${ROOTFS}/etc/rc.conf" ]; then
    sed -i -E 's/^[#[:space:]]*rc_parallel=.*/rc_parallel="YES"/' "${ROOTFS}/etc/rc.conf"
    sed -i -E 's/^[#[:space:]]*rc_verbose=.*/rc_verbose="no"/' "${ROOTFS}/etc/rc.conf"
    sed -i -E 's/^[#[:space:]]*rc_cgroup_mode=.*/rc_cgroup_mode="unified"/' "${ROOTFS}/etc/rc.conf"
    sed -i -E 's/^[#[:space:]]*unicode=.*/unicode="YES"/' "${ROOTFS}/etc/rc.conf"
    grep -q '^rc_parallel=' "${ROOTFS}/etc/rc.conf" || printf '\nrc_parallel="YES"\n' >> "${ROOTFS}/etc/rc.conf"
    grep -q '^rc_verbose=' "${ROOTFS}/etc/rc.conf" || printf 'rc_verbose="no"\n' >> "${ROOTFS}/etc/rc.conf"
    grep -q '^rc_cgroup_mode=' "${ROOTFS}/etc/rc.conf" || printf 'rc_cgroup_mode="unified"\n' >> "${ROOTFS}/etc/rc.conf"
    grep -q '^unicode=' "${ROOTFS}/etc/rc.conf" || printf 'unicode="YES"\n' >> "${ROOTFS}/etc/rc.conf"
else
    cat > "${ROOTFS}/etc/rc.conf" <<'EOF'
rc_parallel="YES"
rc_verbose="no"
rc_cgroup_mode="unified"
unicode="YES"
EOF
fi

mkdir -p "${ROOTFS}/etc/conf.d"
cat > "${ROOTFS}/etc/conf.d/elogind" <<'EOF'
rc_need="dbus cgroups"
rc_timeout_stopsec="5"
EOF
chmod 0644 "${ROOTFS}/etc/conf.d/elogind"

cat > "${ROOTFS}/etc/conf.d/polkit" <<'EOF'
rc_need="dbus elogind"
rc_cgroup_cleanup="YES"
rc_timeout_stopsec="5"
EOF
chmod 0644 "${ROOTFS}/etc/conf.d/polkit"

if [ -f "${ROOTFS}/etc/conf.d/dbus" ]; then
    sed -i -E '/^rc_(timeout_stopsec|need)=/d' "${ROOTFS}/etc/conf.d/dbus"
fi
cat >> "${ROOTFS}/etc/conf.d/dbus" <<'EOF'
rc_need="localmount"
rc_timeout_stopsec="5"
EOF
chmod 0644 "${ROOTFS}/etc/conf.d/dbus"

cat > "${ROOTFS}/etc/conf.d/killprocs" <<'EOF'
killall5_opts=""
kill_delay=0
EOF
chmod 0644 "${ROOTFS}/etc/conf.d/killprocs"

cat > "${ROOTFS}/etc/conf.d/zram-init" <<'EOF'
# NeoTV ZRAM swap configuration (zstd at 100% of physical RAM for low-spec PCs)
load_on_start=yes
unload_on_stop=yes
num_devices=1

type0=swap
algo0=zstd
flag0=100
size0=$(awk '/MemTotal:/ {printf "%d", $2/1024}' /proc/meminfo)
EOF
chmod 0644 "${ROOTFS}/etc/conf.d/zram-init"

mkdir -p "${ROOTFS}/etc/sysctl.d"
cat > "${ROOTFS}/etc/sysctl.d/99-neotv-performance.conf" <<'EOF'
vm.swappiness=180
vm.page-cluster=0
vm.vfs_cache_pressure=50
vm.dirty_background_ratio=5
EOF
chmod 0644 "${ROOTFS}/etc/sysctl.d/99-neotv-performance.conf"

cat > "${ROOTFS}/etc/sysctl.d/99-neotv-security.conf" <<'EOF'
kernel.kptr_restrict=2
kernel.dmesg_restrict=1
kernel.unprivileged_bpf_disabled=1
net.ipv4.conf.all.rp_filter=1
net.ipv4.icmp_echo_ignore_broadcasts=1
EOF
chmod 0644 "${ROOTFS}/etc/sysctl.d/99-neotv-security.conf"

cat > "${ROOTFS}/etc/sysctl.d/99-neotv-quiet.conf" <<'EOF'
kernel.printk = 0 0 0 0
EOF
chmod 0644 "${ROOTFS}/etc/sysctl.d/99-neotv-quiet.conf"

mkdir -p "${ROOTFS}/etc/udev/rules.d"
cat > "${ROOTFS}/etc/udev/rules.d/60-ioschedulers.rules" <<'EOF'
ACTION=="add|change", KERNEL=="nvme[0-9]*n[0-9]*", ATTR{queue/scheduler}="none"
ACTION=="add|change", KERNEL=="sd[a-z]*|mmcblk[0-9]*", ATTR{queue/scheduler}="mq-deadline"
EOF
chmod 0644 "${ROOTFS}/etc/udev/rules.d/60-ioschedulers.rules"

cat > "${ROOTFS}/etc/udev/rules.d/85-neotv-backlight.rules" <<'EOF'
ACTION=="add|change", SUBSYSTEM=="backlight", RUN+="/bin/chgrp video /sys/class/backlight/%k/brightness", RUN+="/bin/chmod 0664 /sys/class/backlight/%k/brightness"
EOF
chmod 0644 "${ROOTFS}/etc/udev/rules.d/85-neotv-backlight.rules"

mkdir -p "${ROOTFS}/etc/modprobe.d"
cat > "${ROOTFS}/etc/modprobe.d/neotv-drm.conf" <<'EOF'
options drm_kms_helper poll=1
EOF
chmod 0644 "${ROOTFS}/etc/modprobe.d/neotv-drm.conf"

cat > "${ROOTFS}/etc/modprobe.d/neotv-audio.conf" <<'EOF'
# Keep Intel HDA HDMI/DisplayPort audio codecs awake (prevents silent DP->HDMI adapters
# on HP EliteDesk 800 G3 and similar set-top PCs).
options snd_hda_intel power_save=0 power_save_controller=N
EOF
chmod 0644 "${ROOTFS}/etc/modprobe.d/neotv-audio.conf"

cat > "${ROOTFS}/etc/udev/rules.d/86-neotv-drm-hotplug.rules" <<'EOF'
SUBSYSTEM=="drm", KERNEL=="card[0-9]*", GROUP="video", MODE="0660", TAG+="uaccess"
SUBSYSTEM=="drm", KERNEL=="renderD[0-9]*", GROUP="render", MODE="0666", TAG+="uaccess"
EOF
chmod 0644 "${ROOTFS}/etc/udev/rules.d/86-neotv-drm-hotplug.rules"

cat > "${ROOTFS}/etc/modules" <<'EOF'
af_packet
ipv6
snd_hda_intel
snd_hda_codec_hdmi
i2c-dev
i2c-hid
i2c-hid-acpi
hid-multitouch
hid-generic
uhid
hidp
uinput
fuse
bluetooth
btusb
rfcomm
bnep
EOF
chmod 0644 "${ROOTFS}/etc/modules"

cat > "${ROOTFS}/etc/fstab" <<'EOF'
# <fs>      <mountpoint>  <type>  <opts>                                   <dump> <pass>
tmpfs       /tmp          tmpfs   defaults,noexec,nosuid,nodev,mode=1777   0      0
tmpfs       /dev/shm      tmpfs   defaults,noexec,nosuid,nodev,mode=1777   0      0
EOF
chmod 0644 "${ROOTFS}/etc/fstab"

# ---------------------------------------------------------------------------
# 4. Fixed Unprivileged Passwordless User `home` (NO root login, NO sudo)
# ---------------------------------------------------------------------------
step "01.4: Configuring single unprivileged passwordless user '${FIXED_USER}'"

for grp in users video audio input render seat netdev bluetooth plugdev; do
    chroot_exec sh -c "getent group '${grp}' >/dev/null || addgroup '${grp}'"
done

if ! chroot_exec id -u "$FIXED_USER" >/dev/null 2>&1; then
    chroot_exec useradd -m -s /bin/sh -G "$FIXED_GROUPS" -c "NeoTV" "$FIXED_USER"
else
    chroot_exec usermod -s /bin/sh -G "$FIXED_GROUPS" "$FIXED_USER"
fi

chroot_exec passwd -d "$FIXED_USER" >/dev/null 2>&1 || true
chroot_exec passwd -l root >/dev/null 2>&1 || true

# ---------------------------------------------------------------------------
# 5. Bootloader (Limine) & Silent Boot/Shutdown Splash (Plymouth `neotv`)
# ---------------------------------------------------------------------------
step "01.5: Configuring Limine bootloader and NeoTV Plymouth splash"

mkdir -p "${ROOTFS}/boot/limine"
install -m 0644 "${PROJECT_DIR}/config/limine/limine.conf" "${ROOTFS}/boot/limine/limine.conf"

PLYMOUTH_THEME_DIR="${ROOTFS}/usr/share/plymouth/themes/neotv"
mkdir -p "$PLYMOUTH_THEME_DIR" "${ROOTFS}/etc/plymouth"
cp -af "${PROJECT_DIR}/assets/plymouth/neotv/." "${PLYMOUTH_THEME_DIR}/"
chmod 0644 "${PLYMOUTH_THEME_DIR}/"*
install -m 0644 "${PROJECT_DIR}/config/plymouth/plymouthd.conf" "${ROOTFS}/etc/plymouth/plymouthd.conf"

chroot_exec plymouth-set-default-theme neotv

mkdir -p "${ROOTFS}/etc/init.d"
cat > "${ROOTFS}/etc/init.d/plymouth" <<'EOF'
#!/sbin/openrc-run

name="plymouth"
description="Plymouth graphical boot splash"

depend() {
    after udev-settle
    before modules
}

start() {
    ebegin "Starting Plymouth boot splash"
    mkdir -p /run/plymouth
    if /usr/bin/plymouth --ping 2>/dev/null; then
        /usr/bin/plymouth update-root-fs --read-write 2>/dev/null || true
    elif grep -qw splash /proc/cmdline; then
        /usr/sbin/plymouthd --mode=boot --pid-file=/run/plymouth/pid --attach-to-session --ignore-serial-consoles --no-boot-log 2>/dev/null || true
        /usr/bin/plymouth show-splash 2>/dev/null || true
    fi
    eend 0
}
EOF
chmod 0755 "${ROOTFS}/etc/init.d/plymouth"

cat > "${ROOTFS}/etc/init.d/plymouth-quit" <<'EOF'
#!/sbin/openrc-run

name="plymouth-quit"
description="Terminate Plymouth cleanly before display manager"

depend() {
    after localmount bootmisc dbus elogind
    before display-manager
}

start() {
    ebegin "Stopping Plymouth boot splash"
    if /usr/bin/plymouth --ping 2>/dev/null; then
        /usr/bin/plymouth quit --retain-splash 2>/dev/null || true
    fi
    eend 0
}
EOF
chmod 0755 "${ROOTFS}/etc/init.d/plymouth-quit"

cat > "${ROOTFS}/etc/init.d/plymouth-shutdown" <<'EOF'
#!/sbin/openrc-run

name="plymouth-shutdown"
description="Show NeoTV Plymouth splash during shutdown and reboot"

depend() {
    before killprocs
}

start() {
    ebegin "Starting Plymouth shutdown splash"
    mkdir -p /run/plymouth
    if /usr/bin/plymouth --ping 2>/dev/null; then
        /usr/bin/plymouth change-mode --shutdown 2>/dev/null || true
    else
        /usr/sbin/plymouthd --mode=shutdown --pid-file=/run/plymouth/pid --attach-to-session --ignore-serial-consoles --no-boot-log 2>/dev/null || true
    fi
    /usr/bin/plymouth show-splash 2>/dev/null || true
    eend 0
}
EOF
chmod 0755 "${ROOTFS}/etc/init.d/plymouth-shutdown"

mkdir -p "${ROOTFS}/etc/mkinitfs/features.d"
cat > "${ROOTFS}/etc/mkinitfs/features.d/overlay.modules" <<'EOF'
kernel/fs/overlayfs
EOF

cat > "${ROOTFS}/etc/mkinitfs/features.d/plymouth.files" <<'EOF'
/usr/sbin/plymouthd
/usr/bin/plymouth
/usr/libexec/plymouth/plymouthd-fd-escrow
/usr/lib/plymouth/script.so
/usr/lib/plymouth/text.so
/usr/lib/plymouth/details.so
/usr/lib/plymouth/renderers/drm.so
/usr/lib/plymouth/renderers/frame-buffer.so
/etc/plymouth/plymouthd.conf
/usr/share/plymouth/plymouthd.defaults
/usr/share/plymouth/themes/neotv
/usr/share/plymouth/themes/text
/usr/share/plymouth/themes/details
/sbin/udevd
/bin/udevadm
/etc/udev/udev.conf
/usr/lib/udev/rules.d/50-udev-default.rules
/usr/lib/udev/rules.d/60-drm.rules
/usr/lib/udev/rules.d/60-input-id.rules
/usr/lib/udev/rules.d/71-seat.rules
/usr/lib/udev/rules.d/80-drivers.rules
EOF

cat > "${ROOTFS}/etc/mkinitfs/mkinitfs.conf" <<'EOF'
features="ata base cdrom kms mmc nvme overlay plymouth scsi squashfs usb vfat virtio"
EOF

KVER="$(detect_kernel_version "$ROOTFS")"
log "Rebuilding initramfs for kernel ${KVER} with KMS and Plymouth"
chroot_exec mkinitfs -C zstd "$KVER"

# ---------------------------------------------------------------------------
# 6. Networking (AdGuard DNS), Bluetooth, OpenRC Runlevels & Silent Boot
# ---------------------------------------------------------------------------
step "01.6: Configuring NetworkManager (AdGuard DNS), Bluetooth, and OpenRC runlevels"

printf 'neotv\n' > "${ROOTFS}/etc/hostname"
cat > "${ROOTFS}/etc/hosts" <<'EOF'
127.0.0.1   localhost neotv
::1         localhost neotv ip6-localhost ip6-loopback
EOF
chmod 0644 "${ROOTFS}/etc/hostname" "${ROOTFS}/etc/hosts"

mkdir -p "${ROOTFS}/etc/network"
cat > "${ROOTFS}/etc/network/interfaces" <<'EOF'
auto lo
iface lo inet loopback
EOF
chmod 0644 "${ROOTFS}/etc/network/interfaces"

mkdir -p "${ROOTFS}/etc/NetworkManager/conf.d" "${ROOTFS}/etc/conf.d" "${ROOTFS}/etc/init.d"
cat > "${ROOTFS}/etc/NetworkManager/conf.d/10-neotv-network.conf" <<'EOF'
[main]
plugins=keyfile

[ifupdown]
managed=true

[device]
wifi.scan-rand-mac-address=no

[connection]
wifi.powersave=2
EOF
chmod 0644 "${ROOTFS}/etc/NetworkManager/conf.d/10-neotv-network.conf"

if [ -f "${PROJECT_DIR}/config/network/90-adguard-dns.conf" ]; then
    install -m 0644 "${PROJECT_DIR}/config/network/90-adguard-dns.conf" \
        "${ROOTFS}/etc/NetworkManager/conf.d/90-adguard-dns.conf"
fi

cat > "${ROOTFS}/etc/conf.d/networkmanager" <<'EOF'
rc_need="dbus"
rc_after="udev-settle hwdrivers modules neotv-hw-ready"
EOF
chmod 0644 "${ROOTFS}/etc/conf.d/networkmanager"

cat > "${ROOTFS}/etc/init.d/neotv-hw-ready" <<'EOF'
#!/sbin/openrc-run

description="Coldplug input, backlight, DRM, and Wi-Fi hardware and normalize permissions"

depend() {
    need sysfs udev
    after modules hwdrivers udev-settle udev-postmount
    before networkmanager neotv-greeter
}

start() {
    ebegin "Finalizing hardware initialization"
    find /sys/devices -name modalias -type f -print0 2>/dev/null \
        | xargs -0 sort -u \
        | xargs modprobe -b -a 2>/dev/null || true

    if command -v udevadm >/dev/null 2>&1; then
        udevadm trigger --type=subsystems --action=add >/dev/null 2>&1 || true
        udevadm trigger --type=devices --action=change --subsystem-match=input --subsystem-match=backlight --subsystem-match=drm >/dev/null 2>&1 || true
        udevadm trigger --type=devices --action=add --subsystem-match=net >/dev/null 2>&1 || true
        udevadm settle --timeout=5 >/dev/null 2>&1 || true
    fi

    for bl in /sys/class/backlight/*/brightness; do
        [ -e "$bl" ] || continue
        chgrp video "$bl" 2>/dev/null || true
        chmod 0664 "$bl" 2>/dev/null || true
    done

    if command -v rfkill >/dev/null 2>&1; then
        rfkill unblock wifi >/dev/null 2>&1 || true
        rfkill unblock bluetooth >/dev/null 2>&1 || true
    fi
    eend 0
}
EOF
chmod 0755 "${ROOTFS}/etc/init.d/neotv-hw-ready"

chroot_exec udevadm hwdb --update >/dev/null 2>&1 || true

del_rc_service networking
del_rc_service wpa_supplicant

# sysinit
add_rc_service sysfs sysinit
add_rc_service devfs sysinit
add_rc_service dmesg sysinit
add_rc_service hwdrivers sysinit
add_rc_service cgroups sysinit
add_rc_service udev sysinit
add_rc_service udev-trigger sysinit
add_rc_service udev-settle sysinit
add_rc_service plymouth sysinit

# boot
add_rc_service modules boot
add_rc_service sysctl boot
add_rc_service hostname boot
add_rc_service bootmisc boot
add_rc_service localmount boot
add_rc_service seedrng boot
add_rc_service zram-init boot
add_rc_service udev-postmount boot
add_rc_service neotv-hw-ready boot

if [ -x "${ROOTFS}/usr/libexec/upowerd" ]; then
    cat > "${ROOTFS}/etc/init.d/upower" <<'EOF'
#!/sbin/openrc-run

supervisor=supervise-daemon
name="UPower Daemon"
description="Daemon for power management"
command="/usr/libexec/upowerd"
rc_timeout_stopsec="5"

depend() {
	need dbus localmount udev
	after elogind polkit
}

start_pre() {
	checkpath -d -m 0755 /var/lib/upower
}
EOF
    chmod 0755 "${ROOTFS}/etc/init.d/upower"
fi

if [ -x "${ROOTFS}/usr/libexec/power-profiles-daemon" ]; then
    cat > "${ROOTFS}/etc/init.d/power-profiles-daemon" <<'EOF'
#!/sbin/openrc-run

supervisor=supervise-daemon
name="Power Profiles Daemon"
description="Power profiles backend (org.freedesktop.UPower.PowerProfiles)"
command="/usr/libexec/power-profiles-daemon"
rc_timeout_stopsec="5"

depend() {
	need dbus localmount udev
	after upower elogind polkit
}

start_pre() {
	checkpath -d -m 0755 /var/lib/power-profiles-daemon
}
EOF
    chmod 0755 "${ROOTFS}/etc/init.d/power-profiles-daemon"
fi

if [ ! -e "${ROOTFS}/etc/localtime" ] && [ -f "${ROOTFS}/usr/share/zoneinfo/Europe/Kyiv" ]; then
    ln -sf /usr/share/zoneinfo/Europe/Kyiv "${ROOTFS}/etc/localtime"
    printf 'Europe/Kyiv\n' > "${ROOTFS}/etc/timezone"
    chmod 0644 "${ROOTFS}/etc/timezone"
fi

# default
add_rc_service dbus default
add_rc_service elogind default
add_rc_service polkit default
add_rc_service networkmanager default
add_rc_service bluetooth default
cat > "${ROOTFS}/etc/conf.d/bluetooth" <<'EOF'
rc_need="dbus"
rc_after="udev-settle hwdrivers modules neotv-hw-ready"
EOF
chmod 0644 "${ROOTFS}/etc/conf.d/bluetooth"
mkdir -p "${ROOTFS}/etc/bluetooth"
install -m 0644 "${PROJECT_DIR}/config/bluetooth/main.conf" "${ROOTFS}/etc/bluetooth/main.conf"
install -m 0644 "${PROJECT_DIR}/config/bluetooth/input.conf" "${ROOTFS}/etc/bluetooth/input.conf"
mkdir -p "${ROOTFS}/etc/udev/hwdb.d"
install -m 0644 "${PROJECT_DIR}/config/udev/90-neotv-bt-remote.hwdb" "${ROOTFS}/etc/udev/hwdb.d/90-neotv-bt-remote.hwdb"
install -m 0644 "${PROJECT_DIR}/config/udev/87-neotv-bt-remote.rules" "${ROOTFS}/etc/udev/rules.d/87-neotv-bt-remote.rules"
chroot_exec udevadm hwdb --update 2>/dev/null || true
add_rc_service plymouth-quit default
[ -x "${ROOTFS}/etc/init.d/chronyd" ] && add_rc_service chronyd default
[ -x "${ROOTFS}/etc/init.d/upower" ] && add_rc_service upower default
[ -x "${ROOTFS}/etc/init.d/power-profiles-daemon" ] && add_rc_service power-profiles-daemon default

# shutdown
add_rc_service plymouth-shutdown shutdown
add_rc_service killprocs shutdown
add_rc_service savecache shutdown
add_rc_service mount-ro shutdown

# Silence OpenRC console output on tty1 unless neotv.verbose is set.
mkdir -p "${ROOTFS}/usr/libexec"
cat > "${ROOTFS}/usr/libexec/neotv-openrc-quiet" <<'EOF'
#!/bin/sh
if grep -qw 'neotv\.verbose' /proc/cmdline 2>/dev/null; then
    exec /sbin/openrc "$@"
fi
mkdir -p /run 2>/dev/null || true
if ( : >> /run/openrc-boot.log ) 2>/dev/null; then
    exec /sbin/openrc "$@" >> /run/openrc-boot.log 2>&1
fi
exec /sbin/openrc "$@" >/dev/null 2>&1
EOF
chmod 0755 "${ROOTFS}/usr/libexec/neotv-openrc-quiet"

cat > "${ROOTFS}/etc/inittab" <<'EOF'
# /etc/inittab — NeoTV silent boot (OpenRC logged to /run/openrc-boot.log)

::sysinit:/usr/libexec/neotv-openrc-quiet sysinit
::sysinit:/usr/libexec/neotv-openrc-quiet boot
::wait:/usr/libexec/neotv-openrc-quiet default

tty2::respawn:/sbin/getty 38400 tty2
tty3::respawn:/sbin/getty 38400 tty3
tty4::respawn:/sbin/getty 38400 tty4
tty5::respawn:/sbin/getty 38400 tty5
tty6::respawn:/sbin/getty 38400 tty6

::ctrlaltdel:/sbin/reboot
::shutdown:/usr/libexec/neotv-openrc-quiet shutdown
EOF
chmod 0644 "${ROOTFS}/etc/inittab"

cat > "${ROOTFS}/etc/issue" <<'EOF'
NeoTV 1.0 (\l)

EOF
chmod 0644 "${ROOTFS}/etc/issue"

# ---------------------------------------------------------------------------
# 7. PipeWire Startup Helper & Passwordless Polkit Rules for User `home`
# ---------------------------------------------------------------------------
step "01.7: Installing PipeWire startup helper and passwordless Polkit rules"

install -m 0755 "${PROJECT_DIR}/config/pipewire/neotv-pipewire-start" \
    "${ROOTFS}/usr/libexec/neotv-pipewire-start"

mkdir -p "${ROOTFS}/etc/polkit-1/rules.d"
cat > "${ROOTFS}/etc/polkit-1/rules.d/51-neotv-permissions.rules" <<'EOF'
/* Allow the unprivileged NeoTV `home` session to mount/eject external drives (udisks2),
 * manage Wi-Fi/Bluetooth, power actions, and timezone without password prompts. */
polkit.addRule(function(action, subject) {
    if ((subject.user === "home" || subject.isInGroup("plugdev") || subject.isInGroup("netdev") || subject.isInGroup("users")) && (
        action.id.indexOf("org.freedesktop.udisks2.") === 0 ||
        action.id.indexOf("org.freedesktop.NetworkManager.") === 0 ||
        action.id.indexOf("org.freedesktop.login1.") === 0 ||
        action.id.indexOf("org.freedesktop.upower.") === 0 ||
        action.id.indexOf("org.freedesktop.UPower.") === 0 ||
        action.id.indexOf("net.hadess.PowerProfiles.") === 0 ||
        action.id.indexOf("org.bluez.") === 0 ||
        action.id.indexOf("org.freedesktop.rfkill.") === 0 ||
        action.id.indexOf("org.freedesktop.timedate1.") === 0 ||
        action.id.indexOf("org.freedesktop.hostname1.") === 0 ||
        action.id.indexOf("org.freedesktop.locale1.") === 0
    )) {
        return polkit.Result.YES;
    }
});
EOF
chmod 0644 "${ROOTFS}/etc/polkit-1/rules.d/51-neotv-permissions.rules"

# ---------------------------------------------------------------------------
# 8. Fluent-dark Icon Theme & Font Cache
# ---------------------------------------------------------------------------
step "01.8: Installing Fluent-dark icon theme and rebuilding font cache"

if [ -f "${ROOTFS}/usr/share/icons/Fluent-dark/index.theme" ] && [ -d "${ROOTFS}/usr/share/icons/Fluent-dark/scalable/apps" ]; then
    log "Fluent icon theme already installed; reusing existing /usr/share/icons/Fluent-dark"
elif [ -f "${PROJECT_DIR}/build/share/icons/Fluent-dark/index.theme" ] && [ -d "${PROJECT_DIR}/build/share/icons/Fluent-dark/scalable/apps" ] && [ -d "${PROJECT_DIR}/build/share/icons/.Fluent-base" ]; then
    log "Installing pre-staged Fluent icon theme from build/share/icons/"
    rm -rf "${ROOTFS}/usr/share/icons/Fluent"* "${ROOTFS}/usr/share/icons/.Fluent"*
    cp -a "${PROJECT_DIR}/build/share/icons/Fluent"* "${PROJECT_DIR}/build/share/icons/.Fluent"* "${ROOTFS}/usr/share/icons/"
else
    rm -rf "${ROOTFS}/tmp/fluent-icon-src" "${ROOTFS}/usr/share/icons/Fluent"* "${ROOTFS}/usr/share/icons/.Fluent"*
    chroot_exec apk add --no-cache --virtual .neotv-fluent-deps coreutils
    chroot_exec git clone --depth 1 "$FLUENT_ICON_REPO" /tmp/fluent-icon-src
    chroot_exec sh -ec 'cd /tmp/fluent-icon-src && bash ./install.sh -d /usr/share/icons -n Fluent'
    rm -rf "${ROOTFS}/tmp/fluent-icon-src"
    chroot_exec apk del .neotv-fluent-deps
fi

[ -f "${ROOTFS}/usr/share/icons/Fluent-dark/index.theme" ] && [ -d "${ROOTFS}/usr/share/icons/Fluent-dark/scalable/apps" ] \
    || die "Fluent icon theme symlinks are broken or missing in /usr/share/icons/Fluent-dark"
for icon_dir in "${ROOTFS}/usr/share/icons/Fluent"*; do
    [ -f "${icon_dir}/index.theme" ] || continue
    chroot_exec gtk-update-icon-cache -f -t "/usr/share/icons/$(basename "$icon_dir")" 2>/dev/null || true
done

chroot_exec fc-cache -f

log "Stage 01 (NeoTV core base) complete."
