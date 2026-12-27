# NeoTV development & build environment (Alpine Linux 3.25 / musl, pure Alpine repos — no Flatpak)
FROM docker.io/library/alpine:3.25

RUN printf '%s\n' \
    'https://cdn.alpinelinux.org/v3.25/main' \
    'https://cdn.alpinelinux.org/v3.25/community' \
    > /etc/apk/repositories

RUN apk update && apk add --no-cache \
    bash \
    coreutils \
    git \
    build-base \
    pkgconf \
    ccache \
    wayland-dev \
    wayland-protocols \
    wlroots0.20-dev \
    labwc \
    rust \
    cargo \
    rustfmt \
    rust-clippy \
    gtk4.0-dev \
    libadwaita-dev \
    gtk4-layer-shell-dev \
    mesa-dri-gallium \
    mesa-egl \
    mesa-vulkan-swrast \
    mesa-vulkan-intel \
    mesa-vulkan-ati \
    libva \
    libva-utils \
    intel-media-driver \
    libva-intel-driver \
    mesa-va-gallium \
    ffmpeg-libs \
    ffmpegthumbnailer \
    gst-plugins-base \
    gst-plugins-good \
    gst-plugins-bad \
    gst-plugins-ugly \
    gst-libav \
    pipewire \
    pipewire-pulse \
    pipewire-alsa \
    pipewire-spa-bluez \
    wireplumber \
    wireplumber-logind \
    epiphany \
    shotwell \
    mpv \
    mpv-libs \
    yt-dlp \
    nautilus \
    font-inter \
    font-dejavu \
    ca-certificates \
    dbus-x11 \
    curl

RUN mkdir -p /cache/cargo /cache/target /cache/ccache /workspace /run/host-user \
    && chmod -R 1777 /cache /run/host-user

ENV LANG=uk_UA.UTF-8 \
    LIBSEAT_BACKEND=logind \
    RUST_MIN_STACK=8388608 \
    CARGO_HOME=/cache/cargo \
    CARGO_TARGET_DIR=/cache/target \
    CCACHE_DIR=/cache/ccache \
    XDG_CONFIG_HOME=/workspace/config \
    XDG_DATA_DIRS=/workspace/share:/workspace/build/share:/usr/local/share:/usr/share \
    XDG_CURRENT_DESKTOP=NeoTV:wlroots

WORKDIR /workspace
CMD ["/bin/bash"]
