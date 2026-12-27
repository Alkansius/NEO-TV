//! NeoTV Shell: 10-foot Wayland set-top box launcher adapted from OneOS.
//!
//! Layout (matching the Figma TV Launcher mockup):
//! - Fullscreen wallpaper on `Layer::Background` (`exclusive_zone(0)`).
//! - Left vertical floating dark-glass capsule dock with glowing cyan focus ring:
//!   Power (top), Epiphany, Shotwell, Music, Video (`mpv`), Files (middle), Settings (bottom).
//! - Top-right floating clock (`HH:MM`), date (`DD.MM.YYYY`), Wi-Fi & Bluetooth status icons.
//! - Remote / D-pad / keyboard navigation + mouse hover/click + PipeWire volume keys.

mod context_menu;
mod power_menu;
mod volume_osd;
mod wallpaper_rotator;
mod widgets;

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use gtk4::gdk::{Key, Monitor};
use gtk4::gio::prelude::{ListModelExt, SettingsExt};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Button, CenterBox, ContentFit, EventControllerKey, GestureClick,
    Image, Label, Orientation, Overlay, Picture, Window, gio,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use libadwaita as adw;
use neotv_core::i18n::{Lang, current_lang, pick};
use neotv_core::telemetry::{self, NetKind, TelemetrySnapshot};
use neotv_core::toplevel::{ToplevelClient, ToplevelCmd, ToplevelInfo};

use context_menu::{ContextMenuAction, DockContextMenu};
use power_menu::PowerMenuBox;
use widgets::{CalendarWidget, WeatherWidget};

const APP_ID: &str = "org.neotv.Shell";
const SHELL_CSS: &str = include_str!("../style.css");

const WALLPAPER_CANDIDATES: &[&str] = &[
    "/workspace/assets/wallpapers/default.png",
    "/usr/share/backgrounds/neotv/default.png",
    "/usr/share/backgrounds/oneos/default.png",
    "/usr/share/backgrounds/eon-os/default.png",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum AppKind {
    Video,
    Music,
    Photos,
    Browser,
    Files,
    Settings,
}

#[derive(Clone, Copy)]
struct AppSpec {
    kind: AppKind,
    tooltip_en: &'static str,
    tooltip_uk: &'static str,
    tooltip_pl: &'static str,
    tooltip_de: &'static str,
    tooltip_fr: &'static str,
    launch_candidates: &'static [(&'static str, &'static [&'static str])],
    app_id_matches: &'static [&'static str],
    icon_candidates: &'static [&'static str],
    fallback_icon: &'static str,
    pkill_name: &'static str,
}

const DOCK_APPS: &[AppSpec] = &[
    AppSpec {
        kind: AppKind::Video,
        tooltip_en: "Video (mpv)",
        tooltip_uk: "Відео (mpv)",
        tooltip_pl: "Wideo (mpv)",
        tooltip_de: "Video (mpv)",
        tooltip_fr: "Vidéo (mpv)",
        launch_candidates: &[
            ("neotv-video", &[]),
            ("/workspace/build/bin/neotv-video", &[]),
            ("mpv", &["--player-operation-mode=pseudo-gui"]),
        ],
        app_id_matches: &["neotv-video", "org.neotv.video", "mpv"],
        icon_candidates: &[
            "neotv-video",
            "multimedia-video-player",
            "io.github.GnomeMpv",
            "mpv",
            "video-x-generic",
        ],
        fallback_icon: "video-x-generic",
        pkill_name: "neotv-video",
    },
    AppSpec {
        kind: AppKind::Music,
        tooltip_en: "Music",
        tooltip_uk: "Музика",
        tooltip_pl: "Muzyka",
        tooltip_de: "Musik",
        tooltip_fr: "Musique",
        launch_candidates: &[
            ("neotv-music", &[]),
            ("/workspace/build/bin/neotv-music", &[]),
            ("eon-music", &[]),
            ("amberol", &[]),
        ],
        app_id_matches: &["neotv-music", "org.neotv.music", "eon-music", "amberol"],
        icon_candidates: &[
            "neotv-music",
            "io.bassi.Amberol",
            "com.deepin.Music",
            "multimedia-audio-player",
            "audio-x-generic",
        ],
        fallback_icon: "audio-x-generic",
        pkill_name: "neotv-music",
    },
    AppSpec {
        kind: AppKind::Photos,
        tooltip_en: "Photos (Shotwell)",
        tooltip_uk: "Зображення (Shotwell)",
        tooltip_pl: "Zdjęcia (Shotwell)",
        tooltip_de: "Fotos (Shotwell)",
        tooltip_fr: "Photos (Shotwell)",
        launch_candidates: &[("shotwell", &[]), ("loupe", &[])],
        app_id_matches: &["shotwell", "org.gnome.shotwell", "loupe"],
        icon_candidates: &[
            "shotwell",
            "org.gnome.Shotwell",
            "accessories-image-viewer",
            "image-viewer",
        ],
        fallback_icon: "image-x-generic",
        pkill_name: "shotwell",
    },
    AppSpec {
        kind: AppKind::Browser,
        tooltip_en: "Browser (Epiphany)",
        tooltip_uk: "Браузер (Epiphany)",
        tooltip_pl: "Przeglądarka (Epiphany)",
        tooltip_de: "Browser (Epiphany)",
        tooltip_fr: "Navigateur (Epiphany)",
        launch_candidates: &[("epiphany", &[]), ("chromium", &[])],
        app_id_matches: &["epiphany", "org.gnome.epiphany", "chromium"],
        icon_candidates: &[
            "org.gnome.Epiphany",
            "web-browser",
            "web-browser-app",
            "chromium",
        ],
        fallback_icon: "web-browser",
        pkill_name: "epiphany",
    },
    AppSpec {
        kind: AppKind::Files,
        tooltip_en: "Files",
        tooltip_uk: "Файли",
        tooltip_pl: "Pliki",
        tooltip_de: "Dateien",
        tooltip_fr: "Fichiers",
        launch_candidates: &[("nautilus", &[]), ("thunar", &[]), ("pcmanfm", &[])],
        app_id_matches: &["nautilus", "org.gnome.nautilus", "thunar", "pcmanfm"],
        icon_candidates: &[
            "org.gnome.Nautilus",
            "file-manager",
            "system-file-manager",
        ],
        fallback_icon: "folder",
        pkill_name: "nautilus",
    },
];

const SETTINGS_SPEC: AppSpec = AppSpec {
    kind: AppKind::Settings,
    tooltip_en: "Settings",
    tooltip_uk: "Налаштування",
    tooltip_pl: "Ustawienia",
    tooltip_de: "Einstellungen",
    tooltip_fr: "Paramètres",
    launch_candidates: &[
        ("neotv-settings", &[]),
        ("/workspace/build/bin/neotv-settings", &[]),
        ("eon-settings", &[]),
    ],
    app_id_matches: &["neotv-settings", "org.neotv.settings", "eon-settings"],
    icon_candidates: &[
        "preferences-system",
        "org.gnome.Settings",
        "systemsettings",
    ],
    fallback_icon: "preferences-system-symbolic",
    pkill_name: "neotv-settings",
};

#[derive(Clone)]
enum SlotKind {
    Power,
    Home,
    App(AppSpec),
}

#[derive(Clone)]
struct DockSlot {
    kind: SlotKind,
    btn: Button,
    running_dot: gtk4::Box,
}

#[derive(Clone)]
struct StatusOverlay {
    time_label: Label,
    date_label: Label,
    wifi_icon: Image,
    bt_icon: Image,
}

#[derive(Clone)]
struct LauncherUi {
    shell_win: Window,
    desktop_focused: Rc<Cell<bool>>,
    launch_grace_until: Rc<Cell<Option<Instant>>>,
    slots: Rc<Vec<DockSlot>>,
    focused_idx: Rc<Cell<usize>>,
    power_menu: PowerMenuBox,
    context_menu: DockContextMenu,
    root_overlay: Overlay,
    status: StatusOverlay,
    calendar: CalendarWidget,
    weather: WeatherWidget,
    tracker: Option<ToplevelClient>,
    latest_wins: Rc<RefCell<Vec<ToplevelInfo>>>,
    lang: Lang,
}

fn sync_desktop_remote_focus(ui: &LauncherUi, has_visible_app: bool) {
    let want_desktop = !has_visible_app;
    if ui.desktop_focused.get() == want_desktop {
        return;
    }
    ui.desktop_focused.set(want_desktop);
    if gtk4_layer_shell::is_supported() {
        if has_visible_app {
            ui.power_menu.close();
            ui.context_menu.close();
            ui.shell_win.set_layer(Layer::Background);
            ui.shell_win.set_keyboard_mode(KeyboardMode::None);
        } else {
            ui.shell_win.set_layer(Layer::Top);
            ui.shell_win.set_keyboard_mode(KeyboardMode::Exclusive);
        }
    } else if has_visible_app {
        ui.power_menu.close();
        ui.context_menu.close();
    }
}

fn yield_focus_to_app(ui: &LauncherUi) {
    ui.launch_grace_until
        .set(Some(Instant::now() + Duration::from_millis(1500)));
    sync_desktop_remote_focus(ui, true);
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn xdg_config_home() -> PathBuf {
    if let Ok(cfg) = std::env::var("XDG_CONFIG_HOME")
        && !cfg.trim().is_empty()
    {
        return PathBuf::from(cfg);
    }
    home_dir().join(".config")
}

fn xdg_data_home() -> PathBuf {
    if let Ok(data) = std::env::var("XDG_DATA_HOME")
        && !data.trim().is_empty()
    {
        return PathBuf::from(data);
    }
    home_dir().join(".local").join("share")
}

fn register_icon_search_paths(theme: &gtk4::IconTheme) {
    let candidates = [
        PathBuf::from("/workspace/build/share/icons"),
        PathBuf::from("/workspace/share/icons"),
        xdg_data_home().join("icons"),
        PathBuf::from("/usr/share/icons"),
    ];
    for dir in candidates {
        if dir.is_dir() {
            theme.add_search_path(&dir);
        }
    }
}

fn resolve_icon_name(candidates: &[&str], fallback: &str) -> String {
    if let Some(display) = gtk4::gdk::Display::default() {
        let theme = gtk4::IconTheme::for_display(&display);
        for &name in candidates {
            if theme.has_icon(name) {
                return name.to_string();
            }
        }
    }
    fallback.to_string()
}

fn schema_exists(schema_id: &str) -> bool {
    gio::SettingsSchemaSource::default()
        .and_then(|src| src.lookup(schema_id, true))
        .is_some()
}

fn open_settings(schema_id: &str) -> Option<gio::Settings> {
    if schema_exists(schema_id) {
        Some(gio::Settings::new(schema_id))
    } else {
        None
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_file_uri(uri: &str) -> Option<PathBuf> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    let raw = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8(out).ok()?;
    let path = PathBuf::from(decoded);
    if path.is_file() { Some(path) } else { None }
}

fn resolve_wallpaper(bg_settings: Option<&gio::Settings>) -> Option<PathBuf> {
    if let Some(gs) = bg_settings {
        for key in ["picture-uri-dark", "picture-uri"] {
            if let Some(path) = decode_file_uri(gs.string(key).as_str()) {
                return Some(path);
            }
        }
    }
    for rel in ["neotv/wallpaper", "eon-de/wallpaper"] {
        let saved_file = xdg_config_home().join(rel);
        if let Ok(text) = fs::read_to_string(&saved_file)
            && let Some(path) = decode_file_uri(&text)
        {
            return Some(path);
        }
    }
    if let Ok(env_path) = std::env::var("NEOTV_WALLPAPER") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Some(p);
        }
    }
    WALLPAPER_CANDIDATES
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

fn reconfigure_compositor() {
    for bin in ["labwc", "/workspace/build/bin/labwc"] {
        if Command::new(bin)
            .arg("--reconfigure")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            return;
        }
    }
}

fn sync_labwc_accent(p: neotv_core::accent::AccentPalette) {
    let cfg = xdg_config_home();
    for dir in ["wayland", "labwc"] {
        let override_path = cfg.join(dir).join("themerc-override");
        if override_path.parent().is_some_and(Path::is_dir) {
            let content = format!(
                "# Auto-synced by NeoTV Shell from Settings accent-color ({})\n\
                 menu.items.active.bg.color: {}\n",
                p.name, p.hover
            );
            let existing = fs::read_to_string(&override_path).unwrap_or_default();
            if existing != content && fs::write(&override_path, content).is_ok() {
                reconfigure_compositor();
            }
        }
    }

    let gtk4_accent = cfg.join("gtk-4.0").join("accent.css");
    if let Some(parent) = gtk4_accent.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let css = format!(
        "/* Auto-synced by NeoTV Shell from Settings accent-color ({}) */\n\
         :root {{\n\
             --accent-bg-color: {};\n\
             --accent-fg-color: #ffffff;\n\
         }}\n",
        p.name, p.primary
    );
    let existing_css = fs::read_to_string(&gtk4_accent).unwrap_or_default();
    if existing_css != css {
        let _ = fs::write(&gtk4_accent, css);
    }
}

fn find_in_path(bin: &str) -> Option<PathBuf> {
    let p = Path::new(bin);
    if p.is_absolute() {
        return if p.is_file() {
            Some(p.to_path_buf())
        } else {
            None
        };
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn matches_app_id(win_app_id: &str, patterns: &[&str]) -> bool {
    let lower = win_app_id.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    patterns
        .iter()
        .any(|&pat| lower == pat || lower.contains(pat))
}

fn launch_or_activate(
    ui: &LauncherUi,
    spec: &AppSpec,
    tracker: Option<&ToplevelClient>,
    wins: &[ToplevelInfo],
) {
    yield_focus_to_app(ui);
    match spec.kind {
        AppKind::Music => write_app_cmd("music-cmd", "show"),
        AppKind::Video => write_app_cmd("video-cmd", "show"),
        _ => {}
    }

    if let Some(client) = tracker
        && let Some(existing) = wins
            .iter()
            .find(|w| matches_app_id(&w.app_id, spec.app_id_matches))
    {
        client.send(ToplevelCmd::Activate(existing.id));
        return;
    }

    for &(bin, args) in spec.launch_candidates {
        if let Some(exec_path) = find_in_path(bin) {
            let _ = Command::new(exec_path)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            return;
        }
    }
    eprintln!(
        "[neotv-shell] No installed executable found for '{}'",
        spec.tooltip_en
    );
}

fn apply_dock_focus(slots: &[DockSlot], focused: usize) {
    for (i, slot) in slots.iter().enumerate() {
        if i == focused {
            slot.btn.add_css_class("is-focused");
        } else {
            slot.btn.remove_css_class("is-focused");
        }
    }
}

fn build_slot_button(
    kind: SlotKind,
    is_power: bool,
    lang: Lang,
) -> DockSlot {
    let icon_size = if is_power { 22 } else { 30 };
    let icon_name = match &kind {
        SlotKind::Power => "system-shutdown-symbolic".to_string(),
        SlotKind::Home => resolve_icon_name(
            &[
                "preferences-desktop-wallpaper",
                "user-desktop",
                "cs-backgrounds",
                "go-home",
            ],
            "user-desktop",
        ),
        SlotKind::App(spec) => resolve_icon_name(spec.icon_candidates, spec.fallback_icon),
    };

    let img = Image::from_icon_name(&icon_name);
    img.set_pixel_size(icon_size);
    img.set_halign(Align::Center);
    img.set_valign(Align::Center);
    img.set_hexpand(true);
    img.set_vexpand(true);
    if is_power {
        img.add_css_class("neotv-power-icon");
    } else {
        img.add_css_class("neotv-app-icon");
    }

    let disc = gtk4::Box::new(Orientation::Vertical, 0);
    disc.set_size_request(44, 44);
    disc.set_halign(Align::Center);
    disc.set_valign(Align::Center);
    disc.add_css_class(if is_power {
        "neotv-power-disc"
    } else {
        "neotv-dock-disc"
    });
    disc.append(&img);

    let running_dot = gtk4::Box::new(Orientation::Vertical, 0);
    running_dot.set_size_request(5, 5);
    running_dot.set_halign(Align::Start);
    running_dot.set_valign(Align::Center);
    running_dot.add_css_class("neotv-running-dot");
    running_dot.set_visible(false);

    let overlay = Overlay::new();
    overlay.set_halign(Align::Center);
    overlay.set_valign(Align::Center);
    overlay.set_child(Some(&disc));
    overlay.add_overlay(&running_dot);

    let btn = Button::builder()
        .child(&overlay)
        .has_frame(false)
        .can_focus(false)
        .halign(Align::Center)
        .valign(Align::Center)
        .build();
    btn.set_size_request(54, 54);
    btn.add_css_class("neotv-dock-btn");
    match &kind {
        SlotKind::Power => {
            btn.add_css_class("is-power");
            btn.set_tooltip_text(Some(pick(
                lang,
                "Power",
                "Живлення",
                "Zasilanie",
                "Energie",
                "Alimentation",
            )));
        }
        SlotKind::Home => {
            btn.set_tooltip_text(Some(pick(
                lang,
                "Home Screen",
                "Домашній екран",
                "Ekran główny",
                "Startbildschirm",
                "Écran d'accueil",
            )));
        }
        SlotKind::App(spec) => {
            btn.set_tooltip_text(Some(pick(
                lang,
                spec.tooltip_en,
                spec.tooltip_uk,
                spec.tooltip_pl,
                spec.tooltip_de,
                spec.tooltip_fr,
            )));
        }
    }

    DockSlot {
        kind,
        btn,
        running_dot,
    }
}

fn build_status_overlay() -> (gtk4::Box, StatusOverlay) {
    let time_label = Label::new(Some("--:--"));
    time_label.add_css_class("neotv-clock-time");
    time_label.set_valign(Align::Baseline);

    let date_label = Label::new(Some("01.01.2026"));
    date_label.add_css_class("neotv-clock-date");
    date_label.set_valign(Align::Baseline);

    let top_row = gtk4::Box::new(Orientation::Horizontal, 16);
    top_row.set_halign(Align::End);
    top_row.set_valign(Align::Start);
    top_row.append(&time_label);
    top_row.append(&date_label);

    let wifi_icon = Image::from_icon_name("network-wireless-signal-excellent-symbolic");
    wifi_icon.set_pixel_size(18);
    wifi_icon.add_css_class("neotv-status-icon");

    let bt_icon = Image::from_icon_name("bluetooth-active-symbolic");
    bt_icon.set_pixel_size(18);
    bt_icon.add_css_class("neotv-status-icon");

    let icons_row = gtk4::Box::new(Orientation::Horizontal, 12);
    icons_row.set_halign(Align::End);
    icons_row.set_margin_top(6);
    icons_row.append(&wifi_icon);
    icons_row.append(&bt_icon);

    let container = gtk4::Box::new(Orientation::Vertical, 0);
    container.add_css_class("neotv-status-block");
    container.set_halign(Align::End);
    container.set_valign(Align::Start);
    container.set_margin_top(22);
    container.set_margin_end(34);
    container.append(&top_row);
    container.append(&icons_row);

    (
        container,
        StatusOverlay {
            time_label,
            date_label,
            wifi_icon,
            bt_icon,
        },
    )
}

fn update_status_overlay(status: &StatusOverlay, snap: &TelemetrySnapshot) {
    status.time_label.set_text(&snap.time_str);
    status.date_label.set_text(&snap.date_str);

    status.wifi_icon.set_icon_name(Some(snap.net_icon_name()));
    if matches!(snap.net_kind, NetKind::Offline) {
        status.wifi_icon.add_css_class("is-inactive");
    } else {
        status.wifi_icon.remove_css_class("is-inactive");
    }

    status.bt_icon.set_icon_name(Some(snap.bt_icon_name()));
    if snap.bt_enabled || snap.bt_connected {
        status.bt_icon.remove_css_class("is-inactive");
    } else {
        status.bt_icon.add_css_class("is-inactive");
    }
}

fn update_running_dots(slots: &[DockSlot], wins: &[ToplevelInfo]) {
    for slot in slots {
        if let SlotKind::App(spec) = &slot.kind {
            let active = wins
                .iter()
                .any(|w| matches_app_id(&w.app_id, spec.app_id_matches));
            slot.running_dot.set_visible(active);
        }
    }
}

fn xdg_cache_home() -> PathBuf {
    std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"))
}

fn write_app_cmd(file_name: &str, cmd: &str) {
    let path = xdg_cache_home().join("neotv").join(file_name);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(path, format!("{cmd}\n"));
}

fn spawn_cmd(bin: &str, args: &[&str]) {
    if let Some(exec_path) = find_in_path(bin) {
        let _ = Command::new(exec_path)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

fn close_app(spec: AppSpec, tracker: Option<&ToplevelClient>, wins: &[ToplevelInfo]) {
    match spec.kind {
        AppKind::Music => write_app_cmd("music-cmd", "quit"),
        AppKind::Video => write_app_cmd("video-cmd", "quit"),
        _ => {}
    }
    if let Some(client) = tracker {
        for w in wins {
            if matches_app_id(&w.app_id, spec.app_id_matches) {
                client.send(ToplevelCmd::Close(w.id));
            }
        }
    }
    if !spec.pkill_name.is_empty() {
        spawn_cmd("pkill", &["-x", spec.pkill_name]);
    }
}

fn find_media_root(subdir: Option<&str>) -> String {
    for base in ["/media", "/mnt"] {
        if let Ok(entries) = fs::read_dir(base) {
            for e in entries.flatten() {
                let p = e.path();
                for mdir in ["Media", "media"] {
                    let m = p.join(mdir);
                    if m.is_dir() {
                        if let Some(sub) = subdir {
                            let sp = m.join(sub);
                            if sp.is_dir() {
                                return sp.to_string_lossy().to_string();
                            }
                        } else {
                            return m.to_string_lossy().to_string();
                        }
                    }
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir("/run/media") {
        for user_dir in entries.flatten() {
            if let Ok(disks) = fs::read_dir(user_dir.path()) {
                for disk in disks.flatten() {
                    for mdir in ["Media", "media"] {
                        let m = disk.path().join(mdir);
                        if m.is_dir() {
                            if let Some(sub) = subdir {
                                let sp = m.join(sub);
                                if sp.is_dir() {
                                    return sp.to_string_lossy().to_string();
                                }
                            } else {
                                return m.to_string_lossy().to_string();
                            }
                        }
                    }
                }
            }
        }
    }
    home_dir().to_string_lossy().to_string()
}

fn open_settings_panel(panel: &str) {
    if find_in_path("neotv-settings").is_some() {
        spawn_cmd("neotv-settings", &[panel]);
    } else {
        spawn_cmd("/workspace/build/bin/neotv-settings", &[panel]);
    }
}

fn build_context_actions(
    kind: &SlotKind,
    ui: &LauncherUi,
) -> Option<Vec<ContextMenuAction>> {
    let lang = ui.lang;
    let tracker = ui.tracker.clone();
    let latest_wins = ui.latest_wins.clone();
    match kind {
        SlotKind::Power => None,
        SlotKind::Home => {
            let ui_cust = ui.clone();
            let ui_disp = ui.clone();
            Some(vec![
                ContextMenuAction {
                    label_markup: pick(
                        lang,
                        "Next wallpaper",
                        "Наступні шпалери",
                        "Następna tapeta",
                        "Nächstes Hintergrundbild",
                        "Fond d'écran suivant",
                    )
                    .to_string(),
                    action: Box::new(wallpaper_rotator::trigger_next_wallpaper),
                },
                ContextMenuAction {
                    label_markup: pick(
                        lang,
                        "Customisation",
                        "Персоналізація",
                        "Personalizacja",
                        "Personalisierung",
                        "Personnalisation",
                    )
                    .to_string(),
                    action: Box::new(move || {
                        yield_focus_to_app(&ui_cust);
                        open_settings_panel("personalization");
                    }),
                },
                ContextMenuAction {
                    label_markup: pick(
                        lang,
                        "Display settings",
                        "Налаштування дисплея",
                        "Ustawienia ekranu",
                        "Anzeigeeinstellungen",
                        "Paramètres d'affichage",
                    )
                    .to_string(),
                    action: Box::new(move || {
                        yield_focus_to_app(&ui_disp);
                        open_settings_panel("displays");
                    }),
                },
            ])
        }
        SlotKind::App(spec) => {
            let spec_c = *spec;
            let tr_close = tracker.clone();
            let wins_close = latest_wins.clone();
            let close_lbl = pick(
                lang,
                "Close App",
                "Закрити програму",
                "Zamknij aplikację",
                "App schließen",
                "Fermer l'application",
            )
            .to_string();
            let close_item = ContextMenuAction {
                label_markup: close_lbl,
                action: Box::new(move || {
                    close_app(spec_c, tr_close.as_ref(), &wins_close.borrow());
                }),
            };

            match spec.kind {
                AppKind::Settings => None, // No context menu for Settings
                AppKind::Video => {
                    let tr_1 = tracker.clone();
                    let w_1 = latest_wins.clone();
                    let ui_1 = ui.clone();
                    let tr_2 = tracker;
                    let w_2 = latest_wins;
                    let ui_2 = ui.clone();
                    Some(vec![
                        ContextMenuAction {
                            label_markup: pick(
                                lang,
                                "Back to <b>Player</b>",
                                "До <b>плеєра</b>",
                                "Wróć do <b>odtwarzacza</b>",
                                "Zum <b>Player</b>",
                                "Retour au <b>lecteur</b>",
                            )
                            .to_string(),
                            action: Box::new(move || {
                                write_app_cmd("video-cmd", "player");
                                launch_or_activate(&ui_1, &spec_c, tr_1.as_ref(), &w_1.borrow());
                            }),
                        },
                        ContextMenuAction {
                            label_markup: pick(
                                lang,
                                "Update library",
                                "Оновити бібліотеку",
                                "Aktualizuj bibliotekę",
                                "Bibliothek aktualisieren",
                                "Mettre à jour la bibliothèque",
                            )
                            .to_string(),
                            action: Box::new(move || {
                                write_app_cmd("video-cmd", "rescan");
                                launch_or_activate(&ui_2, &spec_c, tr_2.as_ref(), &w_2.borrow());
                            }),
                        },
                        close_item,
                    ])
                }
                AppKind::Music => {
                    let tr_1 = tracker.clone();
                    let w_1 = latest_wins.clone();
                    let ui_1 = ui.clone();
                    let tr_2 = tracker;
                    let w_2 = latest_wins;
                    let ui_2 = ui.clone();
                    Some(vec![
                        ContextMenuAction {
                            label_markup: pick(
                                lang,
                                "Back to <b>Now Playing</b>",
                                "До <b>Відтворюється зараз</b>",
                                "Wróć do <b>Teraz odtwarzane</b>",
                                "Zu <b>Wird abgespielt</b>",
                                "Retour à <b>En cours</b>",
                            )
                            .to_string(),
                            action: Box::new(move || {
                                write_app_cmd("music-cmd", "now-playing");
                                launch_or_activate(&ui_1, &spec_c, tr_1.as_ref(), &w_1.borrow());
                            }),
                        },
                        ContextMenuAction {
                            label_markup: pick(
                                lang,
                                "Update library",
                                "Оновити бібліотеку",
                                "Aktualizuj bibliotekę",
                                "Bibliothek aktualisieren",
                                "Mettre à jour la bibliothèque",
                            )
                            .to_string(),
                            action: Box::new(move || {
                                write_app_cmd("music-cmd", "rescan");
                                launch_or_activate(&ui_2, &spec_c, tr_2.as_ref(), &w_2.borrow());
                            }),
                        },
                        close_item,
                    ])
                }
                AppKind::Photos => {
                    let tr_1 = tracker;
                    let w_1 = latest_wins;
                    let ui_1 = ui.clone();
                    let ui_2 = ui.clone();
                    Some(vec![
                        ContextMenuAction {
                            label_markup: pick(
                                lang,
                                "Open <b>Photos</b>",
                                "Відкрити <b>Зображення</b>",
                                "Otwórz <b>Zdjęcia</b>",
                                "<b>Fotos</b> öffnen",
                                "Ouvrir <b>Photos</b>",
                            )
                            .to_string(),
                            action: Box::new(move || {
                                launch_or_activate(&ui_1, &spec_c, tr_1.as_ref(), &w_1.borrow());
                            }),
                        },
                        ContextMenuAction {
                            label_markup: pick(
                                lang,
                                "Pictures folder",
                                "Папка зображень",
                                "Folder zdjęć",
                                "Bilderordner",
                                "Dossier Images",
                            )
                            .to_string(),
                            action: Box::new(move || {
                                yield_focus_to_app(&ui_2);
                                let dir = find_media_root(Some("Pictures"));
                                spawn_cmd("nautilus", &[&dir]);
                            }),
                        },
                        close_item,
                    ])
                }
                AppKind::Browser => {
                    let ui_1 = ui.clone();
                    let ui_2 = ui.clone();
                    Some(vec![
                        ContextMenuAction {
                            label_markup: pick(
                                lang,
                                "New Window",
                                "Нове вікно",
                                "Nowe okno",
                                "Neues Fenster",
                                "Nouvelle fenêtre",
                            )
                            .to_string(),
                            action: Box::new(move || {
                                yield_focus_to_app(&ui_1);
                                spawn_cmd("epiphany", &["--new-window"]);
                            }),
                        },
                        ContextMenuAction {
                            label_markup: pick(
                                lang,
                                "Incognito Window",
                                "Приватне вікно",
                                "Okno prywatne",
                                "Privates Fenster",
                                "Navigation privée",
                            )
                            .to_string(),
                            action: Box::new(move || {
                                yield_focus_to_app(&ui_2);
                                spawn_cmd("epiphany", &["--incognito-mode"]);
                            }),
                        },
                        close_item,
                    ])
                }
                AppKind::Files => {
                    let ui_1 = ui.clone();
                    let ui_2 = ui.clone();
                    Some(vec![
                        ContextMenuAction {
                            label_markup: pick(
                                lang,
                                "Media folder",
                                "Папка Media",
                                "Folder Media",
                                "Media-Ordner",
                                "Dossier Media",
                            )
                            .to_string(),
                            action: Box::new(move || {
                                yield_focus_to_app(&ui_1);
                                let dir = find_media_root(None);
                                spawn_cmd("nautilus", &[&dir]);
                            }),
                        },
                        ContextMenuAction {
                            label_markup: pick(
                                lang,
                                "Disks",
                                "Диски",
                                "Dyski",
                                "Laufwerke",
                                "Disques",
                            )
                            .to_string(),
                            action: Box::new(move || {
                                yield_focus_to_app(&ui_2);
                                spawn_cmd("gnome-disks", &[]);
                            }),
                        },
                        close_item,
                    ])
                }
            }
        }
    }
}

fn open_slot_menu(ui: &LauncherUi, idx: usize) -> bool {
    let Some(slot) = ui.slots.get(idx) else {
        return false;
    };
    let Some(items) = build_context_actions(&slot.kind, ui) else {
        return false;
    };
    let top_y = slot
        .btn
        .compute_bounds(&ui.root_overlay)
        .map(|b| (b.y() as i32) - 4)
        .unwrap_or(140)
        .clamp(24, 540);
    ui.power_menu.close();
    ui.context_menu.open_at(top_y, items);
    true
}

fn minimize_all_windows(tracker: Option<&ToplevelClient>, wins: &[ToplevelInfo]) -> bool {
    let Some(client) = tracker else {
        return false;
    };
    let mut minimized_any = false;
    for w in wins {
        if !w.minimized {
            client.send(ToplevelCmd::Minimize(w.id));
            minimized_any = true;
        }
    }
    minimized_any
}

fn build_launcher_ui(
    mon_h: i32,
    tracker: Option<ToplevelClient>,
    shell_win: &Window,
) -> (gtk4::Box, LauncherUi) {
    let lang = current_lang();
    let dock_margin_v = ((mon_h as f64) * 0.11).round().clamp(56.0, 128.0) as i32;

    let mut slots_vec = Vec::with_capacity(3 + DOCK_APPS.len());
    let power_slot = build_slot_button(SlotKind::Power, true, lang);
    slots_vec.push(power_slot.clone());

    let apps_box = gtk4::Box::new(Orientation::Vertical, 14);
    apps_box.set_valign(Align::Center);
    apps_box.set_halign(Align::Center);

    let home_slot = build_slot_button(SlotKind::Home, false, lang);
    apps_box.append(&home_slot.btn);
    slots_vec.push(home_slot);

    for &spec in DOCK_APPS {
        let slot = build_slot_button(SlotKind::App(spec), false, lang);
        apps_box.append(&slot.btn);
        slots_vec.push(slot);
    }

    let settings_slot = build_slot_button(SlotKind::App(SETTINGS_SPEC), false, lang);
    slots_vec.push(settings_slot.clone());

    let dock_pill = CenterBox::new();
    dock_pill.set_orientation(Orientation::Vertical);
    dock_pill.add_css_class("neotv-dock-pill");
    dock_pill.set_halign(Align::Start);
    dock_pill.set_valign(Align::Fill);
    dock_pill.set_margin_start(18);
    dock_pill.set_margin_top(dock_margin_v);
    dock_pill.set_margin_bottom(dock_margin_v);
    dock_pill.set_start_widget(Some(&power_slot.btn));
    dock_pill.set_center_widget(Some(&apps_box));
    dock_pill.set_end_widget(Some(&settings_slot.btn));

    let power_menu = PowerMenuBox::new(dock_margin_v, lang);
    let context_menu = DockContextMenu::new();
    let (status_box, status) = build_status_overlay();
    let calendar = CalendarWidget::new(lang);
    let weather = WeatherWidget::new();

    let scrim = gtk4::Box::new(Orientation::Vertical, 0);
    scrim.add_css_class("neotv-scrim");
    scrim.set_hexpand(true);
    scrim.set_vexpand(true);
    scrim.set_can_target(false);

    let root_overlay = Overlay::new();
    root_overlay.set_hexpand(true);
    root_overlay.set_vexpand(true);
    root_overlay.set_child(Some(&scrim));
    root_overlay.add_overlay(&dock_pill);
    root_overlay.add_overlay(power_menu.widget());
    root_overlay.add_overlay(context_menu.widget());
    root_overlay.add_overlay(&status_box);
    root_overlay.add_overlay(calendar.widget());
    root_overlay.add_overlay(weather.widget());
    root_overlay.add_overlay(power_menu.confirm_widget());

    let root = gtk4::Box::new(Orientation::Vertical, 0);
    root.set_hexpand(true);
    root.set_vexpand(true);
    root.append(&root_overlay);

    let slots = Rc::new(slots_vec);
    let focused_idx = Rc::new(Cell::new(0));
    let latest_wins = Rc::new(RefCell::new(Vec::new()));

    apply_dock_focus(&slots, 0);

    let desktop_focused = Rc::new(Cell::new(tracker.is_some()));
    let launch_grace_until = Rc::new(Cell::new(None));

    let ui = LauncherUi {
        shell_win: shell_win.clone(),
        desktop_focused,
        launch_grace_until,
        slots: slots.clone(),
        focused_idx: focused_idx.clone(),
        power_menu: power_menu.clone(),
        context_menu: context_menu.clone(),
        root_overlay: root_overlay.clone(),
        status,
        calendar,
        weather,
        tracker: tracker.clone(),
        latest_wins: latest_wins.clone(),
        lang,
    };

    for (idx, slot) in slots.iter().enumerate() {
        let ui_click = ui.clone();
        let kind_c = slot.kind.clone();
        slot.btn.connect_clicked(move |_| {
            ui_click.focused_idx.set(idx);
            apply_dock_focus(&ui_click.slots, idx);
            match &kind_c {
                SlotKind::Power => {
                    ui_click.context_menu.close();
                    if ui_click.power_menu.is_revealed() {
                        ui_click.power_menu.close();
                    } else {
                        ui_click.power_menu.open();
                    }
                }
                SlotKind::Home => {
                    ui_click.power_menu.close();
                    if minimize_all_windows(
                        ui_click.tracker.as_ref(),
                        &ui_click.latest_wins.borrow(),
                    ) {
                        ui_click.launch_grace_until.set(None);
                        sync_desktop_remote_focus(&ui_click, false);
                        ui_click.context_menu.close();
                    } else if ui_click.context_menu.is_revealed() {
                        ui_click.context_menu.close();
                    } else {
                        open_slot_menu(&ui_click, idx);
                    }
                }
                SlotKind::App(spec) => {
                    ui_click.power_menu.close();
                    ui_click.context_menu.close();
                    launch_or_activate(
                        &ui_click,
                        spec,
                        ui_click.tracker.as_ref(),
                        &ui_click.latest_wins.borrow(),
                    );
                }
            }
        });

        // Right-click opens thematic context menu for Home & all apps except Settings.
        let rclick = GestureClick::new();
        rclick.set_button(3);
        let ui_rc = ui.clone();
        rclick.connect_pressed(move |gesture, _, _, _| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            ui_rc.focused_idx.set(idx);
            apply_dock_focus(&ui_rc.slots, idx);
            open_slot_menu(&ui_rc, idx);
        });
        slot.btn.add_controller(rclick);
    }

    (root, ui)
}

fn wire_remote_keys(win: &Window, ui: &LauncherUi) {
    let ctrl = EventControllerKey::new();
    ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let ui_c = ui.clone();
    ctrl.connect_key_pressed(move |_, key, _, _| {
        if ui_c.power_menu.is_confirm_open() {
            match key {
                Key::Left | Key::KP_Left | Key::h => {
                    ui_c.power_menu.set_confirm_choice(false);
                    return glib::Propagation::Stop;
                }
                Key::Right | Key::KP_Right | Key::l => {
                    ui_c.power_menu.set_confirm_choice(true);
                    return glib::Propagation::Stop;
                }
                Key::Tab | Key::ISO_Left_Tab => {
                    ui_c.power_menu.toggle_confirm_choice();
                    return glib::Propagation::Stop;
                }
                Key::Return | Key::KP_Enter | Key::Select | Key::space => {
                    ui_c.power_menu.activate_confirm();
                    return glib::Propagation::Stop;
                }
                Key::Escape | Key::BackSpace | Key::Back | Key::Menu => {
                    ui_c.power_menu.close_confirm();
                    return glib::Propagation::Stop;
                }
                Key::Up | Key::KP_Up | Key::Down | Key::KP_Down => {
                    return glib::Propagation::Stop;
                }
                _ => return glib::Propagation::Proceed,
            }
        }

        if ui_c.power_menu.is_revealed() {
            match key {
                Key::Up | Key::KP_Up | Key::k => {
                    ui_c.power_menu.move_focus(-1);
                    return glib::Propagation::Stop;
                }
                Key::Down | Key::KP_Down | Key::j => {
                    ui_c.power_menu.move_focus(1);
                    return glib::Propagation::Stop;
                }
                Key::Return | Key::KP_Enter | Key::Select | Key::space => {
                    ui_c.power_menu.activate_focused();
                    return glib::Propagation::Stop;
                }
                Key::Left | Key::KP_Left | Key::Escape | Key::BackSpace | Key::Back | Key::Menu => {
                    ui_c.power_menu.close();
                    return glib::Propagation::Stop;
                }
                _ => return glib::Propagation::Proceed,
            }
        }

        if ui_c.context_menu.is_revealed() {
            match key {
                Key::Up | Key::KP_Up | Key::k => {
                    ui_c.context_menu.move_focus(-1);
                    return glib::Propagation::Stop;
                }
                Key::Down | Key::KP_Down | Key::j => {
                    ui_c.context_menu.move_focus(1);
                    return glib::Propagation::Stop;
                }
                Key::Return | Key::KP_Enter | Key::Select | Key::space => {
                    ui_c.context_menu.activate_focused();
                    return glib::Propagation::Stop;
                }
                Key::Left | Key::KP_Left | Key::Escape | Key::BackSpace | Key::Back | Key::Menu => {
                    ui_c.context_menu.close();
                    return glib::Propagation::Stop;
                }
                _ => return glib::Propagation::Proceed,
            }
        }

        let len = ui_c.slots.len() as i32;
        match key {
            Key::Up | Key::KP_Up | Key::k | Key::ChannelUp => {
                let next = (ui_c.focused_idx.get() as i32 - 1).rem_euclid(len) as usize;
                ui_c.focused_idx.set(next);
                apply_dock_focus(&ui_c.slots, next);
                glib::Propagation::Stop
            }
            Key::Down | Key::KP_Down | Key::j | Key::ChannelDown => {
                let next = (ui_c.focused_idx.get() as i32 + 1).rem_euclid(len) as usize;
                ui_c.focused_idx.set(next);
                apply_dock_focus(&ui_c.slots, next);
                glib::Propagation::Stop
            }
            Key::Right | Key::KP_Right | Key::Menu => {
                let idx = ui_c.focused_idx.get();
                if idx == 0 {
                    ui_c.context_menu.close();
                    ui_c.power_menu.open();
                    return glib::Propagation::Stop;
                }
                if open_slot_menu(&ui_c, idx) {
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
            Key::Return | Key::KP_Enter | Key::Select | Key::space => {
                let idx = ui_c.focused_idx.get();
                if let Some(slot) = ui_c.slots.get(idx) {
                    match &slot.kind {
                        SlotKind::Power => ui_c.power_menu.open(),
                        SlotKind::Home => {
                            if minimize_all_windows(
                                ui_c.tracker.as_ref(),
                                &ui_c.latest_wins.borrow(),
                            ) {
                                ui_c.launch_grace_until.set(None);
                                sync_desktop_remote_focus(&ui_c, false);
                            } else {
                                open_slot_menu(&ui_c, idx);
                            }
                        }
                        SlotKind::App(spec) => {
                            launch_or_activate(
                                &ui_c,
                                spec,
                                ui_c.tracker.as_ref(),
                                &ui_c.latest_wins.borrow(),
                            );
                        }
                    }
                }
                glib::Propagation::Stop
            }
            Key::PowerOff => {
                ui_c.focused_idx.set(0);
                apply_dock_focus(&ui_c.slots, 0);
                ui_c.context_menu.close();
                ui_c.power_menu.open();
                glib::Propagation::Stop
            }
            Key::AudioRaiseVolume => {
                thread::spawn(|| {
                    telemetry::step_volume(5);
                });
                glib::Propagation::Stop
            }
            Key::AudioLowerVolume => {
                thread::spawn(|| {
                    telemetry::step_volume(-5);
                });
                glib::Propagation::Stop
            }
            Key::AudioMute => {
                telemetry::toggle_mute();
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    win.add_controller(ctrl);
}

fn create_monitor_window(
    app: &adw::Application,
    monitor: Option<&Monitor>,
    interactive: bool,
    tracker: Option<ToplevelClient>,
) -> (Window, Picture, Option<LauncherUi>) {
    let win = Window::builder()
        .application(app)
        .title("NeoTV Shell")
        .decorated(false)
        .build();
    win.add_css_class("neotv-shell-window");

    if gtk4_layer_shell::is_supported() {
        win.init_layer_shell();
        win.set_namespace(Some(if interactive {
            "neotv-shell"
        } else {
            "neotv-wallpaper"
        }));
        win.set_layer(if interactive && tracker.is_some() {
            Layer::Top
        } else {
            Layer::Background
        });
        if let Some(mon) = monitor {
            win.set_monitor(Some(mon));
        }
        win.set_anchor(Edge::Top, true);
        win.set_anchor(Edge::Bottom, true);
        win.set_anchor(Edge::Left, true);
        win.set_anchor(Edge::Right, true);
        win.set_exclusive_zone(0);
        win.set_keyboard_mode(if interactive {
            if tracker.is_some() {
                KeyboardMode::Exclusive
            } else {
                KeyboardMode::OnDemand
            }
        } else {
            KeyboardMode::None
        });
    } else {
        win.set_default_size(1280, 720);
    }

    let picture = Picture::new();
    picture.set_content_fit(ContentFit::Cover);
    picture.set_can_shrink(true);
    picture.set_hexpand(true);
    picture.set_vexpand(true);

    let ui = if interactive {
        neotv_core::remote::install_remote_first_cursor(&win);
        let mon_h = monitor
            .map(|m| m.geometry().height())
            .filter(|&h| h > 0)
            .unwrap_or(720);
        let (root, ui) = build_launcher_ui(mon_h, tracker, &win);
        let overlay = Overlay::new();
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);
        overlay.set_child(Some(&picture));
        overlay.add_overlay(&root);
        win.set_child(Some(&overlay));
        wire_remote_keys(&win, &ui);
        Some(ui)
    } else {
        win.set_child(Some(&picture));
        None
    };

    (win, picture, ui)
}

fn apply_startup_display_scale() {
    let cfg_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var("HOME")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
                .unwrap_or_else(|| PathBuf::from("/tmp"))
        });
    let displays_cfg = cfg_home.join("eon-de").join("displays.sh");
    if displays_cfg.is_file() {
        let _ = Command::new("sh")
            .arg(&displays_cfg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        return;
    }

    for attempt in 0..2 {
        if attempt > 0 {
            thread::sleep(Duration::from_secs(2));
        }
        let Ok(out) = Command::new("wlr-randr")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            return;
        };
        if !out.status.success() {
            continue;
        }
        let txt = String::from_utf8_lossy(&out.stdout);
        let mut cur_out: Option<String> = None;
        let mut enabled_outputs = Vec::new();
        for line in txt.lines() {
            if !line.starts_with(char::is_whitespace) && !line.trim().is_empty() {
                cur_out = line.split_whitespace().next().map(ToString::to_string);
            } else if line.trim_start().starts_with("Enabled:")
                && line.contains("yes")
                && let Some(name) = cur_out.take()
            {
                enabled_outputs.push(name);
            }
        }
        if !enabled_outputs.is_empty() {
            for name in enabled_outputs {
                let _ = Command::new("wlr-randr")
                    .args(["--output", &name, "--scale", "1.25"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            return;
        }
    }
}

fn find_app_spec(kind: AppKind) -> Option<&'static AppSpec> {
    DOCK_APPS.iter().find(|s| s.kind == kind)
}

fn encode_osd_vol(pct: u8, muted: bool) -> u16 {
    (u16::from(muted) << 8) | u16::from(pct.min(100))
}

fn build_ui(app: &adw::Application) {
    if !app.windows().is_empty() {
        return;
    }

    neotv_core::init_dark_theme(SHELL_CSS);
    if let Some(display) = gtk4::gdk::Display::default() {
        let theme = gtk4::IconTheme::for_display(&display);
        register_icon_search_paths(&theme);
    }

    let (tracker, toplevel_rx) = match ToplevelClient::spawn() {
        Some((client, rx)) => (Some(client), Some(rx)),
        None => (None, None),
    };

    let monitors: Vec<Monitor> = gtk4::gdk::Display::default()
        .map(|d| {
            let model = d.monitors();
            (0..model.n_items())
                .filter_map(|i| model.item(i).and_then(|o| o.downcast::<Monitor>().ok()))
                .collect()
        })
        .unwrap_or_default();

    let bg_settings = open_settings("org.gnome.desktop.background");
    let wallpaper = resolve_wallpaper(bg_settings.as_ref());

    let pictures: Rc<RefCell<Vec<Picture>>> = Rc::new(RefCell::new(Vec::new()));
    let primary_ui: Rc<RefCell<Option<LauncherUi>>> = Rc::new(RefCell::new(None));

    if monitors.is_empty() {
        let (win, pic, ui) = create_monitor_window(app, None, true, tracker.clone());
        if let Some(ref wp) = wallpaper {
            pic.set_filename(Some(wp));
        }
        pictures.borrow_mut().push(pic);
        *primary_ui.borrow_mut() = ui;
        win.present();
    } else {
        for (idx, mon) in monitors.iter().enumerate() {
            let interactive = idx == 0;
            let (win, pic, ui) = create_monitor_window(app, Some(mon), interactive, tracker.clone());
            if let Some(ref wp) = wallpaper {
                pic.set_filename(Some(wp));
            }
            pictures.borrow_mut().push(pic);
            if interactive {
                *primary_ui.borrow_mut() = ui;
            }
            win.present();
        }
    }

    // Watch wallpaper changes from NeoTV Settings.
    let bg_settings_wp = bg_settings.clone();
    if let Some(gs) = bg_settings {
        let pics_c = pictures.clone();
        let gs_c = gs.clone();
        let apply_wp = move || {
            if let Some(wp) = resolve_wallpaper(Some(&gs_c)) {
                for pic in pics_c.borrow().iter() {
                    pic.set_filename(Some(&wp));
                }
            }
        };
        let apply_dark = apply_wp.clone();
        gs.connect_changed(Some("picture-uri-dark"), move |_, _| apply_dark());
        gs.connect_changed(Some("picture-uri"), move |_, _| apply_wp());
        // Keep settings handle alive for process lifetime.
        std::mem::forget(gs);
    }

    // Dynamic wallpaper / screensaver rotator + active playing-media backdrop override.
    {
        let wp_rx = wallpaper_rotator::spawn_wallpaper_rotator();
        let pics_rot = pictures.clone();
        glib::timeout_add_local(Duration::from_millis(400), move || {
            let mut latest = None;
            while let Ok(upd) = wp_rx.try_recv() {
                latest = Some(upd);
            }
            if let Some(upd) = latest {
                match upd {
                    wallpaper_rotator::WallpaperUpdate::Path(path) => {
                        for pic in pics_rot.borrow().iter() {
                            pic.set_filename(Some(&path));
                        }
                    }
                    wallpaper_rotator::WallpaperUpdate::RestoreStatic => {
                        if let Some(wp) = resolve_wallpaper(bg_settings_wp.as_ref()) {
                            for pic in pics_rot.borrow().iter() {
                                pic.set_filename(Some(&wp));
                            }
                        }
                    }
                }
            }
            glib::ControlFlow::Continue
        });
    }

    // Sync accent color from GSettings to labwc & GTK4.
    sync_labwc_accent(neotv_core::accent::current_accent());
    neotv_core::accent::watch_accent(|palette| {
        sync_labwc_accent(palette);
    });

    let _ = thread::Builder::new()
        .name("neotv-display-scale".into())
        .spawn(apply_startup_display_scale);

    let volume_osd = volume_osd::VolumeOsd::new(app);
    let last_osd_state = Arc::new(AtomicU16::new(u16::MAX));
    let vol_ipc = volume_osd.clone();
    let last_ipc = Arc::clone(&last_osd_state);
    neotv_core::ipc::listen(neotv_core::ipc::SOCK_SHELL, move |msg| {
        if let Some(rest) = msg.strip_prefix("osd:volume:") {
            let mut parts = rest.split(':');
            if let Some(pct_s) = parts.next()
                && let Ok(pct) = pct_s.parse::<u8>()
            {
                let pct = pct.min(100);
                let muted = parts.next().is_some_and(|v| v == "1" || v == "true");
                last_ipc.store(encode_osd_vol(pct, muted), Ordering::Relaxed);
                vol_ipc.show(pct, muted);
            }
        }
    });

    // Universal volume watcher so hardware remote / PipeWire changes always show the OSD pill.
    let (vol_tx, vol_rx) = mpsc::channel::<(u8, bool)>();
    let last_watch = Arc::clone(&last_osd_state);
    let _ = thread::Builder::new()
        .name("neotv-vol-watch".into())
        .spawn(move || {
            let mut last = telemetry::read_system_volume().map(|(v, m)| {
                ((v * 100.0).round().clamp(0.0, 100.0) as u8, m)
            });
            loop {
                thread::sleep(Duration::from_millis(200));
                if let Some((vol, muted)) = telemetry::read_system_volume() {
                    let pct = (vol * 100.0).round().clamp(0.0, 100.0) as u8;
                    if last.is_none() {
                        last = Some((pct, muted));
                        continue;
                    }
                    if last != Some((pct, muted)) {
                        last = Some((pct, muted));
                        let code = encode_osd_vol(pct, muted);
                        if last_watch.swap(code, Ordering::Relaxed) != code
                            && vol_tx.send((pct, muted)).is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });
    let vol_watch = volume_osd.clone();
    glib::timeout_add_local(Duration::from_millis(80), move || {
        let mut latest = None;
        while let Ok(evt) = vol_rx.try_recv() {
            latest = Some(evt);
        }
        if let Some((pct, muted)) = latest {
            vol_watch.show(pct, muted);
        }
        glib::ControlFlow::Continue
    });

    // Background telemetry polling every 2 seconds (clock, date, Wi-Fi, Bluetooth).
    if let Some(ui) = primary_ui.borrow().clone() {
        let initial = TelemetrySnapshot::collect_dock();
        update_status_overlay(&ui.status, &initial);

        let (tel_tx, tel_rx) = mpsc::channel::<TelemetrySnapshot>();
        thread::Builder::new()
            .name("neotv-telemetry".into())
            .spawn(move || loop {
                thread::sleep(Duration::from_secs(2));
                if tel_tx.send(TelemetrySnapshot::collect_dock()).is_err() {
                    break;
                }
            })
            .ok();

        let status_c = ui.status.clone();
        let cal_c = ui.calendar.clone();
        glib::timeout_add_local(Duration::from_millis(400), move || {
            let mut latest = None;
            while let Ok(snap) = tel_rx.try_recv() {
                latest = Some(snap);
            }
            if let Some(snap) = latest {
                update_status_overlay(&status_c, &snap);
                cal_c.refresh_if_needed();
            }
            glib::ControlFlow::Continue
        });

        // Live bottom-right weather polling via Open-Meteo (zero API key required).
        let wx_rx = widgets::spawn_weather_poller();
        let wx_ui = ui.weather.clone();
        glib::timeout_add_local(Duration::from_millis(800), move || {
            let mut latest = None;
            while let Ok(data) = wx_rx.try_recv() {
                latest = Some(data);
            }
            if let Some(data) = latest {
                wx_ui.apply(&data);
            }
            glib::ControlFlow::Continue
        });

        // Update running dots, claim/yield exclusive remote focus, and mutually unload minimized players.
        if let Some(rx) = toplevel_rx {
            let ui_t = ui.clone();
            let tracker_unload = tracker.clone();
            let last_close_music: Cell<Option<Instant>> = Cell::new(None);
            let last_close_video: Cell<Option<Instant>> = Cell::new(None);
            glib::timeout_add_local(Duration::from_millis(50), move || {
                let mut latest = None;
                while let Ok(snap) = rx.try_recv() {
                    latest = Some(snap);
                }
                if let Some(snap) = latest {
                    update_running_dots(&ui_t.slots, &snap.windows);
                    *ui_t.latest_wins.borrow_mut() = snap.windows;
                }
                if let Some(ref client) = tracker_unload
                    && let (Some(music_spec), Some(video_spec)) =
                        (find_app_spec(AppKind::Music), find_app_spec(AppKind::Video))
                {
                    let wins = ui_t.latest_wins.borrow();
                    let music_win = wins
                        .iter()
                        .find(|w| matches_app_id(&w.app_id, music_spec.app_id_matches));
                    let video_win = wins
                        .iter()
                        .find(|w| matches_app_id(&w.app_id, video_spec.app_id_matches));
                    let now = Instant::now();
                    if let (Some(mw), Some(vw)) = (music_win, video_win) {
                        let active_np = neotv_core::now_playing::read_active();
                        let video_playing = active_np
                            .as_ref()
                            .is_some_and(|np| np.kind == "video" && np.playing);
                        let music_playing = active_np
                            .as_ref()
                            .is_some_and(|np| np.kind == "music" && np.playing);

                        // Close minimized & non-playing Music when Video starts playing.
                        if mw.minimized && !music_playing && video_playing {
                            let ready = last_close_music
                                .get()
                                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(2));
                            if ready {
                                last_close_music.set(Some(now));
                                client.send(ToplevelCmd::Close(mw.id));
                            }
                        }

                        // Close minimized Video when Music is opened/active.
                        if vw.minimized && !mw.minimized {
                            let ready = last_close_video
                                .get()
                                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(2));
                            if ready {
                                last_close_video.set(Some(now));
                                client.send(ToplevelCmd::Close(vw.id));
                            }
                        }
                    }
                }
                let has_visible = ui_t.latest_wins.borrow().iter().any(|w| !w.minimized);
                if has_visible {
                    ui_t.launch_grace_until.set(None);
                    sync_desktop_remote_focus(&ui_t, true);
                } else {
                    let in_grace = ui_t
                        .launch_grace_until
                        .get()
                        .is_some_and(|t| Instant::now() < t);
                    if !in_grace {
                        ui_t.launch_grace_until.set(None);
                        sync_desktop_remote_focus(&ui_t, false);
                    }
                }
                glib::ControlFlow::Continue
            });
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(cmd) = args.first().map(String::as_str) {
        match cmd {
            "--volume-up" => {
                telemetry::step_volume(5);
                return;
            }
            "--volume-down" => {
                telemetry::step_volume(-5);
                return;
            }
            "--volume-mute" => {
                let _ = telemetry::toggle_mute_and_read();
                return;
            }
            "--volume-osd" if args.len() >= 2 => {
                let pct = args[1].parse::<u8>().unwrap_or(50).min(100);
                let muted = args
                    .get(2)
                    .is_some_and(|v| v == "1" || v == "mute" || v == "true");
                telemetry::notify_volume_osd(pct, muted);
                return;
            }
            _ => {}
        }
    }

    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(build_ui);
    app.run();
}
