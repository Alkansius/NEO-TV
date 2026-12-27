# NeoTV

Легка операційна система для перетворення слабких комп'ютерів на медіаприставки під телевізор.

## Політика пакетів

- **Виключно репозиторії Alpine Linux (найсвіжіші версії) — без Flatpak.**

## Базова архітектура

- **База ОС:** Alpine Linux 3.25 Mini Root FS (`musl`), OpenRC, `elogind`, ZRAM (`zstd`).
- **Графіка:** **Wayland** (`labwc` — повноекранні вікна без рамок і плаваючих діалогів).
- **Аудіо:** **PipeWire** + `pipewire-pulse` + `pipewire-alsa` + `pipewire-spa-bluez` + WirePlumber.
- **Медіа, кодеки та апаратне прискорення:**
  - `mpv` (рушій для власних музичного та відеоплеєрів; `vo=gpu-next,gpu`, `gpu-context=wayland`, `ao=pipewire`, `hwdec=auto-safe`).
  - **GStreamer:** `gst-plugins-base`, `gst-plugins-good`, `gst-plugins-bad`, `gst-plugins-ugly`, `gst-libav`.
  - **FFmpeg / кодеки:** `ffmpeg-libs`, `ffmpegthumbnailer`.
  - **VA-API:** `libva`, `libva-utils`, `intel-media-driver`, `libva-intel-driver`, `mesa-va-gallium`, `GST_VAAPI_ALL_DRIVERS=1`.

## TV Launcher та застосунки

- **`crates/neotv-shell` (`neotv-shell`):** 10-foot ТВ-лаунчер на `gtk4-layer-shell` (`Layer::Background`) за макетом із Figma:
  - Ліва вертикальна капсула-док із ціановим кільцем фокусу для керування з пульта (`Up`/`Down`/`Enter`/`Right`/`Escape`/`Back`/`XF86PowerOff`/клавіші гучності):
    1. **Живлення** (`Вимкнути`, `Перезавантажити`, `Сон`, `Вийти`)
    2. **Браузер:** `epiphany`
    3. **Зображення:** `shotwell`
    4. **Музика:** власний `neotv-music` на основі `mpv` JSON IPC (`Artist` / `Albums` / `Songs` / `Genres` / `Now Playing`, плавна циклічна карусель, повноекранний `Now Playing`, черга відтворення)
    5. **Відео:** власний `neotv-video` на основі `mpv` (Wayland, PipeWire, VA-API, локальні файли та URL-потоки)
    6. **Файли:** `nautilus`
    7. **Налаштування:** `neotv-settings` (перенесено з **EON OS**)
  - Правий верхній плаваючий блок: годинник, дата, іконки Wi-Fi та Bluetooth.
- **`crates/neotv-music` (`neotv-music`):** нативний музичний плеєр за 3 макетами з Figma, вбудований парсер ID3v2/FLAC тегів і обкладинок, керування `mpv` через JSON IPC (`ao=pipewire`, gapless).
- **`crates/neotv-video` (`neotv-video`):** нативна ТВ-обгортка над повноекранним `mpv` з вибором папки, перемикачем `VA-API` (`auto-safe` / `vaapi` / `no`) та підтримкою стрім-URL.
- **`crates/neotv-settings` (`neotv-settings`):** нативні налаштування, перенесені з EON OS (`crates/eon-settings`).
- **`crates/neotv-core`:** спільна бібліотека (телеметрія, акцентні кольори, Wayland `foreign-toplevel`).

## Збірка та перегляд

```bash
# Зібрати neotv-shell, neotv-settings, neotv-music та neotv-video в Alpine 3.25 (musl)
./scripts/build-shell.sh

# Вкладений перегляд TV Launcher у Wayland
./scripts/run-nested.sh
```

## Структура репозиторію

- `scripts/build.sh` — оркестратор збірки Live ISO (`--clean`, `--skip-iso`, `--iso-only`).
- `scripts/dev-shell.sh`, `scripts/build-shell.sh`, `scripts/run-nested.sh` — збірка та перегляд у контейнері Alpine 3.25 (`musl`).
- `crates/neotv-core/`, `crates/neotv-shell/`, `crates/neotv-settings/`, `crates/neotv-music/`, `crates/neotv-video/` — Rust-workspace.
- `config/wayland/`, `config/pipewire/`, `config/mpv/`, `config/openrc/` — системні конфігурації.
- `Containerfile` — середовище збірки Alpine 3.25 без Flatpak.
- `apps/`, `services/`, `assets/`, `out/` — ресурси та образи (`NeoTV.iso`).
