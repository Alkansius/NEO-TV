# NeoTV environment profile — Wayland, PipeWire, GStreamer & VA-API acceleration
export XDG_SESSION_TYPE=wayland
export GDK_BACKEND=wayland
export QT_QPA_PLATFORM=wayland
export MOZ_ENABLE_WAYLAND=1
export LIBVA_DRIVER_NAME="${LIBVA_DRIVER_NAME:-}"
export LIBVA_MESSAGING_LEVEL=1
export GST_VAAPI_ALL_DRIVERS=1
export GST_PLUGIN_FEATURE_RANK="vaapidecodebin:MAX,vah264dec:MAX,vah265dec:MAX,vavp9dec:MAX,vaav1dec:MAX"
