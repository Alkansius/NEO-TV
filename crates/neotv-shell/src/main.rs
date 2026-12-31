//! NeoTV Shell: PlayStation 3 XrossMediaBar (XMB) 10-foot Wayland set-top box launcher.
//!
//! Layout:
//! - Fullscreen `ArtistBackdrop` (smooth cubic crossfade, static wallpaper in Idle,
//!   living 20-photo artist/album/movie/series gallery while browsing XMB Music/Video).
//! - Idle state: floating horizontal circular icons along bottom-left (no pill container):
//!   Home, Video, Music, Photos, Files, Settings, Power (no Browser/Epiphany).
//! - Expanded XMB state: icon bar slides smoothly upward (~22% from top) and shifts
//!   horizontally so the active icon (with `⌄` chevron) anchors at `x = 160px`, while its
//!   inline library/action shelf unfolds directly underneath over the wallpaper.
//! - Top-right clock (`HH:MM`), date (`DD.MM.YYYY`), Wi-Fi & Bluetooth status icons.
//! - Right-center frameless monthly calendar (kept per user request).
//! - Bottom-right minimalist weather widget aligned with the idle icon bar.
//! - Upward frosted dark-glass context & power menus with downward chevron `⌄`.

mod context_menu;
mod power_menu;
mod volume_osd;
mod wallpaper_rotator;
mod widgets;
mod xmb;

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
    Align, Button, ContentFit, EventControllerKey, Fixed, GestureClick, Image, Label,
    Orientation, Overflow, Overlay, Picture, Window, gio,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use libadwaita as adw;
use neotv_core::artist_backdrop::ArtistBackdrop;
use neotv_core::i18n::{Lang, current_lang, pick};
use neotv_core::telemetry::{self, NetKind, TelemetrySnapshot};
use neotv_core::toplevel::{ToplevelClient, ToplevelCmd, ToplevelInfo};

use context_menu::{ContextMenuAction, DockContextMenu};
use power_menu::PowerMenuBox;
use widgets::{CalendarWidget, WeatherWidget};
use xmb::{XmbCallbacks, XmbContent, XmbSection};

const APP_ID: &str = "org.neotv.Shell";
const SHELL_CSS: &str = include_str!("../style.css");

const SLOT_SIZE: i32 = 68;
const SLOT_GAP: i32 = 24;
const SLOT_PITCH: f64 = (SLOT_SIZE + SLOT_GAP) as f64;
const IDLE_BAR_X: f64 = EXPANDED_ANCHOR_X;
const EXPANDED_ANCHOR_X: f64 = 124.0;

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

const VIDEO_SPEC: AppSpec = AppSpec {
    kind: AppKind::Video,
    tooltip_en: "Video",
    tooltip_uk: "Відео",
    tooltip_pl: "Wideo",
    tooltip_de: "Video",
    tooltip_fr: "Vidéo",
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
};

const MUSIC_SPEC: AppSpec = AppSpec {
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
};

const PHOTOS_SPEC: AppSpec = AppSpec {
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
};

const FILES_SPEC: AppSpec = AppSpec {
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
};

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
    App(AppSpec),
    Power,
}

impl SlotKind {
    fn section(&self) -> XmbSection {
        match self {
            SlotKind::Power => XmbSection::Power,
            SlotKind::App(spec) => match spec.kind {
                AppKind::Video => XmbSection::Video,
                AppKind::Music => XmbSection::Music,
                AppKind::Photos => XmbSection::Photos,
                AppKind::Files => XmbSection::Files,
                AppKind::Settings => XmbSection::Settings,
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum XmbFocus {
    Bar,
    List,
}

#[derive(Clone)]
struct DockSlot {
    kind: SlotKind,
    wrap: gtk4::Box,
    btn: Button,
    chevron: Label,
    running_dot: gtk4::Box,
}

#[derive(Clone)]
struct StatusOverlay {
    time_label: Label,
    date_label: Label,
    wifi_icon: Image,
    bt_icon: Image,
}

type BarFrameCb = Rc<RefCell<Option<Box<dyn Fn(f64, f64)>>>>;

#[derive(Clone)]
struct BarAnimator {
    fixed: Fixed,
    bar: gtk4::Box,
    cur_x: Rc<Cell<f64>>,
    cur_y: Rc<Cell<f64>>,
    start_x: Rc<Cell<f64>>,
    start_y: Rc<Cell<f64>>,
    tgt_x: Rc<Cell<f64>>,
    tgt_y: Rc<Cell<f64>>,
    start_at: Rc<Cell<Instant>>,
    duration_secs: Rc<Cell<f64>>,
    running: Rc<Cell<bool>>,
    on_frame: BarFrameCb,
}

impl BarAnimator {
    fn new(fixed: Fixed, bar: gtk4::Box, init_x: f64, init_y: f64) -> Self {
        fixed.put(&bar, init_x, init_y);
        Self {
            fixed,
            bar,
            cur_x: Rc::new(Cell::new(init_x)),
            cur_y: Rc::new(Cell::new(init_y)),
            start_x: Rc::new(Cell::new(init_x)),
            start_y: Rc::new(Cell::new(init_y)),
            tgt_x: Rc::new(Cell::new(init_x)),
            tgt_y: Rc::new(Cell::new(init_y)),
            start_at: Rc::new(Cell::new(Instant::now())),
            duration_secs: Rc::new(Cell::new(0.32)),
            running: Rc::new(Cell::new(false)),
            on_frame: Rc::new(RefCell::new(None)),
        }
    }

    fn set_on_frame<F: Fn(f64, f64) + 'static>(&self, cb: F) {
        *self.on_frame.borrow_mut() = Some(Box::new(cb));
    }

    fn snap_to(&self, x: f64, y: f64) {
        self.cur_x.set(x);
        self.cur_y.set(y);
        self.start_x.set(x);
        self.start_y.set(y);
        self.tgt_x.set(x);
        self.tgt_y.set(y);
        self.fixed.move_(&self.bar, x, y);
        if let Some(cb) = self.on_frame.borrow().as_ref() {
            cb(x, y);
        }
    }

    fn animate_to(&self, x: f64, y: f64) {
        let sx = self.cur_x.get();
        let sy = self.cur_y.get();
        if (x - sx).abs() < 0.5 && (y - sy).abs() < 0.5 {
            self.snap_to(x, y);
            return;
        }
        self.start_x.set(sx);
        self.start_y.set(sy);
        self.tgt_x.set(x);
        self.tgt_y.set(y);
        self.start_at.set(Instant::now());
        // Vertical expand/collapse glides slightly longer; horizontal tab hops feel snappier.
        self.duration_secs.set(if (y - sy).abs() > 20.0 { 0.34 } else { 0.24 });
        if self.running.get() {
            return;
        }
        self.running.set(true);
        let fixed = self.fixed.clone();
        let bar = self.bar.clone();
        let cur_x = self.cur_x.clone();
        let cur_y = self.cur_y.clone();
        let start_x = self.start_x.clone();
        let start_y = self.start_y.clone();
        let tgt_x = self.tgt_x.clone();
        let tgt_y = self.tgt_y.clone();
        let start_at = self.start_at.clone();
        let duration_secs = self.duration_secs.clone();
        let running = self.running.clone();
        let on_frame = self.on_frame.clone();
        self.bar.add_tick_callback(move |_, _| {
            let dur = duration_secs.get().max(0.05);
            let t = (start_at.get().elapsed().as_secs_f64() / dur).clamp(0.0, 1.0);
            // Smooth cubic ease-out synced to compositor vblank.
            let eased = 1.0 - (1.0 - t).powi(3);
            let sx = start_x.get();
            let sy = start_y.get();
            let tx = tgt_x.get();
            let ty = tgt_y.get();
            let nx = sx + (tx - sx) * eased;
            let ny = sy + (ty - sy) * eased;
            cur_x.set(nx);
            cur_y.set(ny);
            fixed.move_(&bar, nx, ny);
            if let Some(cb) = on_frame.borrow().as_ref() {
                cb(nx, ny);
            }
            if t >= 1.0 {
                cur_x.set(tx);
                cur_y.set(ty);
                fixed.move_(&bar, tx, ty);
                if let Some(cb) = on_frame.borrow().as_ref() {
                    cb(tx, ty);
                }
                running.set(false);
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }
}

#[derive(Clone)]
struct LauncherUi {
    shell_win: Window,
    desktop_focused: Rc<Cell<bool>>,
    launch_grace_until: Rc<Cell<Option<Instant>>>,
    slots: Rc<Vec<DockSlot>>,
    focused_idx: Rc<Cell<usize>>,
    expanded: Rc<Cell<bool>>,
    xmb_focus: Rc<Cell<XmbFocus>>,
    bar_anim: BarAnimator,
    scrim: gtk4::Box,
    xmb_content: XmbContent,
    backdrop: ArtistBackdrop,
    last_desktop_wp: Rc<RefCell<Option<PathBuf>>>,
    previewing_media: Rc<Cell<bool>>,
    power_menu: PowerMenuBox,
    context_menu: DockContextMenu,
    root_overlay: Overlay,
    status: StatusOverlay,
    calendar: CalendarWidget,
    weather: WeatherWidget,
    tracker: Option<ToplevelClient>,
    latest_wins: Rc<RefCell<Vec<ToplevelInfo>>>,
    fallback_mon_h: i32,
    fallback_mon_w: i32,
    lang: Lang,
}

impl LauncherUi {
    fn screen_dims(&self) -> (i32, i32) {
        let w = self.root_overlay.width();
        let h = self.root_overlay.height();
        (
            if w > 100 { w } else { self.fallback_mon_w },
            if h > 100 { h } else { self.fallback_mon_h },
        )
    }

    fn target_bar_pos(&self, expanded: bool, idx: usize) -> (f64, f64) {
        let (_, h) = self.screen_dims();
        if expanded {
            let raised_y = ((h as f64) * 0.22).round().clamp(112.0, 240.0);
            let x = EXPANDED_ANCHOR_X - (idx as f64) * SLOT_PITCH;
            (x, raised_y)
        } else {
            let idle_y = (h - 94).max(200) as f64;
            (IDLE_BAR_X, idle_y)
        }
    }

    fn sync_bar_chrome(&self) {
        let exp = self.expanded.get();
        let focused = self.focused_idx.get();
        let bar_focused = !exp || self.xmb_focus.get() == XmbFocus::Bar;
        for (i, slot) in self.slots.iter().enumerate() {
            let is_cur = i == focused;
            if is_cur && bar_focused {
                slot.btn.add_css_class("is-focused");
            } else {
                slot.btn.remove_css_class("is-focused");
            }
            if is_cur && exp {
                slot.btn.add_css_class("is-xmb-active");
                slot.chevron.add_css_class("is-shown");
            } else {
                slot.btn.remove_css_class("is-xmb-active");
                slot.chevron.remove_css_class("is-shown");
            }
        }
        if exp {
            self.scrim.add_css_class("is-expanded");
            self.bar_anim.bar.add_css_class("is-expanded");
        } else {
            self.scrim.remove_css_class("is-expanded");
            self.bar_anim.bar.remove_css_class("is-expanded");
        }
        self.calendar.set_holidays_visible(!exp);
        self.xmb_content.set_list_focused(exp && self.xmb_focus.get() == XmbFocus::List);
    }

    fn restore_desktop_wallpaper(&self) {
        self.xmb_content.cancel_preview();
        self.previewing_media.set(false);
        self.backdrop.set_playing(false);
        if let Some(ref wp) = *self.last_desktop_wp.borrow()
            && wp.is_file()
        {
            self.backdrop.set_first_photo(wp, true);
        }
    }

    fn enter_expanded(&self, idx: usize, focus: XmbFocus) {
        self.power_menu.close();
        self.context_menu.close();
        self.focused_idx.set(idx);
        self.expanded.set(true);
        self.xmb_focus.set(focus);

        let (tx, ty) = self.target_bar_pos(true, idx);
        // Anchor shelf directly beneath the icon bar's current Y before animating upward
        // so the text travels rigidly with the bar instead of jumping ahead to the top.
        self.xmb_content.set_top_margin(self.bar_anim.cur_y.get().round() as i32 + 94);
        self.bar_anim.animate_to(tx, ty);

        let section = self.slots[idx].kind.section();
        let is_media = matches!(section, XmbSection::Music | XmbSection::Video);
        if is_media {
            self.previewing_media.set(true);
            self.backdrop.set_playing(true);
        } else {
            self.restore_desktop_wallpaper();
        }
        self.xmb_content.show_section(section);
        self.xmb_content.set_revealed(true);
        self.sync_bar_chrome();
    }

    fn select_expanded_slot(&self, idx: usize) {
        self.power_menu.close();
        self.context_menu.close();
        self.focused_idx.set(idx);
        let (tx, ty) = self.target_bar_pos(true, idx);
        self.bar_anim.animate_to(tx, ty);

        let section = self.slots[idx].kind.section();
        let is_media = matches!(section, XmbSection::Music | XmbSection::Video);
        if is_media {
            self.previewing_media.set(true);
            self.backdrop.set_playing(true);
        } else if self.previewing_media.get() {
            self.restore_desktop_wallpaper();
        }
        self.xmb_content.show_section(section);
        self.sync_bar_chrome();
    }

    fn collapse_xmb(&self) {
        self.power_menu.close();
        self.context_menu.close();
        self.expanded.set(false);
        self.xmb_focus.set(XmbFocus::Bar);
        self.xmb_content.set_revealed(false);
        let (tx, ty) = self.target_bar_pos(false, self.focused_idx.get());
        self.bar_anim.animate_to(tx, ty);
        self.restore_desktop_wallpaper();
        self.sync_bar_chrome();
    }

    fn slot_center_x(&self, idx: usize) -> i32 {
        if let Some(slot) = self.slots.get(idx)
            && let Some(bounds) = slot.btn.compute_bounds(&self.root_overlay)
        {
            return (bounds.x() + bounds.width() * 0.5).round() as i32;
        }
        let (tx, _) = self.target_bar_pos(self.expanded.get(), idx);
        (tx + (idx as f64) * SLOT_PITCH + (SLOT_SIZE as f64) * 0.5).round() as i32
    }

    fn open_power_popup(&self, idx: usize) {
        let (sw, _) = self.screen_dims();
        let cx = self.slot_center_x(idx);
        self.context_menu.close();
        if self.expanded.get() {
            let (_, ty) = self.target_bar_pos(true, idx);
            self.power_menu.open_below_bar(cx, sw, ty.round() as i32 + 94);
        } else {
            self.power_menu.open_at_x(cx, sw);
        }
    }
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

fn xdg_cache_home() -> PathBuf {
    std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"))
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

fn launch_player_from_shell(
    ui: &LauncherUi,
    spec: &AppSpec,
    cmd_file: &str,
    bin_candidates: &[&str],
) {
    yield_focus_to_app(ui);
    let wins = ui.latest_wins.borrow();
    if let Some(client) = ui.tracker.as_ref()
        && let Some(existing) = wins
            .iter()
            .find(|w| matches_app_id(&w.app_id, spec.app_id_matches))
    {
        write_app_cmd(cmd_file, "launch");
        client.send(ToplevelCmd::Activate(existing.id));
        return;
    }
    for &bin in bin_candidates {
        if let Some(exec_path) = find_in_path(bin) {
            let _ = Command::new(exec_path)
                .arg("--from-shell")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            return;
        }
    }
}

fn open_settings_panel(panel: &str) {
    let args: &[&str] = if panel.is_empty() { &[] } else { &[panel] };
    if find_in_path("neotv-settings").is_some() {
        spawn_cmd("neotv-settings", args);
    } else {
        spawn_cmd("/workspace/build/bin/neotv-settings", args);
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

fn build_slot_button(kind: SlotKind, lang: Lang) -> DockSlot {
    let is_power = matches!(kind, SlotKind::Power);
    let icon_size = if is_power { 26 } else { 34 };
    let icon_name = match &kind {
        SlotKind::Power => "system-shutdown-symbolic".to_string(),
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
    disc.set_size_request(54, 54);
    disc.set_halign(Align::Center);
    disc.set_valign(Align::Center);
    disc.add_css_class(if is_power {
        "neotv-power-disc"
    } else {
        "neotv-dock-disc"
    });
    disc.append(&img);

    let running_dot = gtk4::Box::new(Orientation::Vertical, 0);
    running_dot.set_size_request(6, 6);
    running_dot.set_halign(Align::Center);
    running_dot.set_valign(Align::End);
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
    btn.set_size_request(SLOT_SIZE, SLOT_SIZE);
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

    let chevron = Label::new(Some("⌄"));
    chevron.add_css_class("neotv-xmb-chevron");
    chevron.set_halign(Align::Center);
    chevron.set_valign(Align::Start);

    let wrap = gtk4::Box::new(Orientation::Vertical, 0);
    wrap.add_css_class("neotv-xmb-slot");
    wrap.set_size_request(SLOT_SIZE, SLOT_SIZE + 18);
    wrap.set_valign(Align::Start);
    wrap.append(&btn);
    wrap.append(&chevron);

    DockSlot {
        kind,
        wrap,
        btn,
        chevron,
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

fn build_context_actions(kind: &SlotKind, ui: &LauncherUi) -> Option<Vec<ContextMenuAction>> {
    let lang = ui.lang;
    let tracker = ui.tracker.clone();
    let latest_wins = ui.latest_wins.clone();
    match kind {
        SlotKind::Power => None,
        SlotKind::App(spec) => {
            let spec_c = *spec;
            let tr_close = tracker.clone();
            let wins_close = latest_wins.clone();
            let ui_close = ui.clone();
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
                    if ui_close.expanded.get() {
                        ui_close.collapse_xmb();
                    }
                }),
            };

            match spec.kind {
                AppKind::Settings => None,
                AppKind::Video => {
                    let tr_1 = tracker;
                    let w_1 = latest_wins;
                    let ui_1 = ui.clone();
                    let xmb_2 = ui.xmb_content.clone();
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
                                xmb_2.rescan_video();
                                write_app_cmd("video-cmd", "rescan");
                            }),
                        },
                        close_item,
                    ])
                }
                AppKind::Music => {
                    let tr_1 = tracker;
                    let w_1 = latest_wins;
                    let ui_1 = ui.clone();
                    let xmb_2 = ui.xmb_content.clone();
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
                                xmb_2.rescan_music();
                                write_app_cmd("music-cmd", "rescan");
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
    if matches!(slot.kind, SlotKind::Power) {
        ui.open_power_popup(idx);
        return true;
    }
    let Some(items) = build_context_actions(&slot.kind, ui) else {
        return false;
    };
    let (sw, _) = ui.screen_dims();
    let cx = ui.slot_center_x(idx);
    ui.power_menu.close();
    if ui.expanded.get() {
        let (_, ty) = ui.target_bar_pos(true, idx);
        ui.context_menu
            .open_below_bar(cx, sw, ty.round() as i32 + 94, items);
    } else {
        ui.context_menu.open_above_bottom(cx, sw, items);
    }
    true
}

fn build_launcher_ui(
    mon_w: i32,
    mon_h: i32,
    tracker: Option<ToplevelClient>,
    shell_win: &Window,
    backdrop: ArtistBackdrop,
    last_desktop_wp: Rc<RefCell<Option<PathBuf>>>,
) -> (gtk4::Box, LauncherUi) {
    let lang = current_lang();

    // Horizontal XMB order (no Home / Epiphany):
    // Video, Music, Photos, Files, Settings, Power
    let slot_kinds = vec![
        SlotKind::App(VIDEO_SPEC),
        SlotKind::App(MUSIC_SPEC),
        SlotKind::App(PHOTOS_SPEC),
        SlotKind::App(FILES_SPEC),
        SlotKind::App(SETTINGS_SPEC),
        SlotKind::Power,
    ];

    let bar_box = gtk4::Box::new(Orientation::Horizontal, SLOT_GAP);
    bar_box.add_css_class("neotv-xmb-bar");
    bar_box.set_valign(Align::Start);
    bar_box.set_halign(Align::Start);

    let mut slots_vec = Vec::with_capacity(slot_kinds.len());
    for kind in slot_kinds {
        let slot = build_slot_button(kind, lang);
        bar_box.append(&slot.wrap);
        slots_vec.push(slot);
    }

    let bar_fixed = Fixed::new();
    bar_fixed.set_hexpand(true);
    bar_fixed.set_vexpand(true);
    bar_fixed.set_overflow(Overflow::Hidden);
    bar_fixed.set_can_target(true);

    let init_y = (mon_h - 94).max(200) as f64;
    let bar_anim = BarAnimator::new(bar_fixed.clone(), bar_box, IDLE_BAR_X, init_y);

    let power_menu = PowerMenuBox::new(lang);
    let context_menu = DockContextMenu::new();
    let (status_box, status) = build_status_overlay();
    let calendar = CalendarWidget::new(lang);
    let weather = WeatherWidget::new();

    let scrim = gtk4::Box::new(Orientation::Vertical, 0);
    scrim.add_css_class("neotv-scrim");
    scrim.set_hexpand(true);
    scrim.set_vexpand(true);
    scrim.set_can_target(false);

    let slots = Rc::new(slots_vec);
    let focused_idx = Rc::new(Cell::new(1)); // Start cleanly on Music (index 1).
    let expanded = Rc::new(Cell::new(false));
    let xmb_focus = Rc::new(Cell::new(XmbFocus::Bar));
    let latest_wins = Rc::new(RefCell::new(Vec::new()));
    let desktop_focused = Rc::new(Cell::new(tracker.is_some()));
    let launch_grace_until = Rc::new(Cell::new(None));
    let previewing_media = Rc::new(Cell::new(false));

    let ui_cell: Rc<RefCell<Option<LauncherUi>>> = Rc::new(RefCell::new(None));

    let xmb_callbacks = XmbCallbacks {
        on_launch_music: {
            let ui_c = ui_cell.clone();
            Rc::new(move || {
                if let Some(ui) = ui_c.borrow().as_ref() {
                    launch_player_from_shell(
                        ui,
                        &MUSIC_SPEC,
                        "music-cmd",
                        &["neotv-music", "/workspace/build/bin/neotv-music"],
                    );
                }
            })
        },
        on_open_music_now_playing: {
            let ui_c = ui_cell.clone();
            Rc::new(move || {
                if let Some(ui) = ui_c.borrow().as_ref() {
                    write_app_cmd("music-cmd", "now-playing");
                    launch_or_activate(ui, &MUSIC_SPEC, ui.tracker.as_ref(), &ui.latest_wins.borrow());
                }
            })
        },
        on_launch_video: {
            let ui_c = ui_cell.clone();
            Rc::new(move || {
                if let Some(ui) = ui_c.borrow().as_ref() {
                    launch_player_from_shell(
                        ui,
                        &VIDEO_SPEC,
                        "video-cmd",
                        &["neotv-video", "/workspace/build/bin/neotv-video"],
                    );
                }
            })
        },
        on_open_settings: {
            let ui_c = ui_cell.clone();
            Rc::new(move |panel: &str| {
                if let Some(ui) = ui_c.borrow().as_ref() {
                    yield_focus_to_app(ui);
                    open_settings_panel(panel);
                }
            })
        },
        on_open_photos: {
            let ui_c = ui_cell.clone();
            Rc::new(move || {
                if let Some(ui) = ui_c.borrow().as_ref() {
                    launch_or_activate(ui, &PHOTOS_SPEC, ui.tracker.as_ref(), &ui.latest_wins.borrow());
                }
            })
        },
        on_open_files: {
            let ui_c = ui_cell.clone();
            Rc::new(move || {
                if let Some(ui) = ui_c.borrow().as_ref() {
                    launch_or_activate(ui, &FILES_SPEC, ui.tracker.as_ref(), &ui.latest_wins.borrow());
                }
            })
        },
        on_open_media_dir: {
            let ui_c = ui_cell.clone();
            Rc::new(move |sub: Option<&'static str>| {
                if let Some(ui) = ui_c.borrow().as_ref() {
                    yield_focus_to_app(ui);
                    let dir = find_media_root(sub);
                    spawn_cmd("nautilus", &[&dir]);
                }
            })
        },
        on_open_disks: {
            let ui_c = ui_cell.clone();
            Rc::new(move || {
                if let Some(ui) = ui_c.borrow().as_ref() {
                    yield_focus_to_app(ui);
                    spawn_cmd("gnome-disks", &[]);
                }
            })
        },
        on_power_confirm: {
            let pm = power_menu.clone();
            Rc::new(move || {
                pm.open_confirm();
            })
        },
    };

    let xmb_content = XmbContent::new(lang, backdrop.clone(), xmb_callbacks);
    {
        let xmb_sync = xmb_content.clone();
        bar_anim.set_on_frame(move |_x, y| {
            xmb_sync.set_top_margin(y.round() as i32 + 94);
        });
    }

    let right_col = gtk4::Box::new(Orientation::Vertical, 0);
    right_col.set_halign(Align::End);
    right_col.set_valign(Align::Fill);
    right_col.set_vexpand(true);
    right_col.set_margin_top(20);
    right_col.set_margin_bottom(22);
    right_col.set_margin_end(34);
    right_col.set_can_target(false);
    right_col.append(&status_box);
    right_col.append(calendar.widget());
    right_col.append(weather.widget());

    let root_overlay = Overlay::new();
    root_overlay.set_hexpand(true);
    root_overlay.set_vexpand(true);
    root_overlay.set_child(Some(&scrim));
    root_overlay.add_overlay(xmb_content.widget());
    root_overlay.add_overlay(calendar.holidays_widget());
    root_overlay.add_overlay(&bar_fixed);
    root_overlay.add_overlay(power_menu.widget());
    root_overlay.add_overlay(context_menu.widget());
    root_overlay.add_overlay(&right_col);
    root_overlay.add_overlay(power_menu.confirm_widget());

    let root = gtk4::Box::new(Orientation::Vertical, 0);
    root.set_hexpand(true);
    root.set_vexpand(true);
    root.append(&root_overlay);

    let ui = LauncherUi {
        shell_win: shell_win.clone(),
        desktop_focused,
        launch_grace_until,
        slots: slots.clone(),
        focused_idx,
        expanded,
        xmb_focus,
        bar_anim,
        scrim,
        xmb_content,
        backdrop,
        last_desktop_wp,
        previewing_media,
        power_menu,
        context_menu,
        root_overlay,
        status,
        calendar,
        weather,
        tracker,
        latest_wins,
        fallback_mon_h: mon_h,
        fallback_mon_w: mon_w,
        lang,
    };
    *ui_cell.borrow_mut() = Some(ui.clone());
    ui.sync_bar_chrome();

    // Keep bar position accurate if window size changes (e.g. resizing nested window).
    {
        let ui_r = ui.clone();
        let last_dims = Rc::new(Cell::new((0, 0)));
        glib::timeout_add_local(Duration::from_millis(200), move || {
            let w = ui_r.root_overlay.width();
            let h = ui_r.root_overlay.height();
            if w > 100 && h > 100 && last_dims.replace((w, h)) != (w, h) {
                let (tx, ty) = ui_r.target_bar_pos(ui_r.expanded.get(), ui_r.focused_idx.get());
                ui_r.bar_anim.snap_to(tx, ty);
                if ui_r.expanded.get() {
                    ui_r.xmb_content.set_top_margin(ty.round() as i32 + 94);
                }
            }
            glib::ControlFlow::Continue
        });
    }

    for (idx, slot) in slots.iter().enumerate() {
        let ui_click = ui.clone();
        let kind_c = slot.kind.clone();
        slot.btn.connect_clicked(move |_| {
            let was_expanded = ui_click.expanded.get();
            let was_same = ui_click.focused_idx.get() == idx;
            ui_click.focused_idx.set(idx);
            match &kind_c {
                SlotKind::Power => {
                    if was_expanded {
                        ui_click.select_expanded_slot(idx);
                    } else if ui_click.power_menu.is_revealed() {
                        ui_click.power_menu.close();
                    } else {
                        ui_click.open_power_popup(idx);
                    }
                }
                SlotKind::App(spec) => match spec.kind {
                    AppKind::Video | AppKind::Music => {
                        if was_expanded {
                            if was_same {
                                ui_click.xmb_focus.set(XmbFocus::List);
                                ui_click.sync_bar_chrome();
                            } else {
                                ui_click.select_expanded_slot(idx);
                            }
                        } else {
                            ui_click.enter_expanded(idx, XmbFocus::List);
                        }
                    }
                    _ => {
                        if was_expanded && !was_same {
                            ui_click.select_expanded_slot(idx);
                        } else {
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
                },
            }
        });

        let rclick = GestureClick::new();
        rclick.set_button(3);
        let ui_rc = ui.clone();
        rclick.connect_pressed(move |gesture, _, _, _| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            ui_rc.focused_idx.set(idx);
            ui_rc.sync_bar_chrome();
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
        let key = neotv_core::remote::normalize_remote_key(key);
        // Global media volume keys work everywhere.
        match key {
            Key::AudioRaiseVolume => {
                thread::spawn(|| {
                    telemetry::step_volume(5);
                });
                return glib::Propagation::Stop;
            }
            Key::AudioLowerVolume => {
                thread::spawn(|| {
                    telemetry::step_volume(-5);
                });
                return glib::Propagation::Stop;
            }
            Key::AudioMute => {
                telemetry::toggle_mute();
                return glib::Propagation::Stop;
            }
            Key::PowerOff => {
                let p_idx = ui_c.slots.len() - 1;
                ui_c.focused_idx.set(p_idx);
                ui_c.sync_bar_chrome();
                ui_c.open_power_popup(p_idx);
                return glib::Propagation::Stop;
            }
            _ => {}
        }

        // 1. Shutdown confirmation dialog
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
                _ => return glib::Propagation::Stop,
            }
        }

        // 2. Power menu popup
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
                Key::Left
                | Key::KP_Left
                | Key::Right
                | Key::KP_Right
                | Key::Escape
                | Key::BackSpace
                | Key::Back
                | Key::Menu => {
                    ui_c.power_menu.close();
                    return glib::Propagation::Stop;
                }
                _ => return glib::Propagation::Proceed,
            }
        }

        // 3. Context menu popup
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
                Key::Left
                | Key::KP_Left
                | Key::Right
                | Key::KP_Right
                | Key::Escape
                | Key::BackSpace
                | Key::Back
                | Key::Menu => {
                    ui_c.context_menu.close();
                    return glib::Propagation::Stop;
                }
                _ => return glib::Propagation::Proceed,
            }
        }

        let len = ui_c.slots.len() as i32;
        let idx = ui_c.focused_idx.get();

        // 4. Idle bottom horizontal XMB bar
        if !ui_c.expanded.get() {
            return match key {
                Key::Left | Key::KP_Left | Key::h => {
                    let next = (idx as i32 - 1).rem_euclid(len) as usize;
                    ui_c.focused_idx.set(next);
                    ui_c.sync_bar_chrome();
                    glib::Propagation::Stop
                }
                Key::Right | Key::KP_Right | Key::l => {
                    let next = (idx as i32 + 1).rem_euclid(len) as usize;
                    ui_c.focused_idx.set(next);
                    ui_c.sync_bar_chrome();
                    glib::Propagation::Stop
                }
                Key::Up | Key::KP_Up | Key::Menu => {
                    if open_slot_menu(&ui_c, idx) {
                        glib::Propagation::Stop
                    } else {
                        glib::Propagation::Proceed
                    }
                }
                Key::Down | Key::KP_Down | Key::j => {
                    if let Some(slot) = ui_c.slots.get(idx)
                        && matches!(slot.kind.section(), XmbSection::Video | XmbSection::Music)
                    {
                        ui_c.enter_expanded(idx, XmbFocus::List);
                        return glib::Propagation::Stop;
                    }
                    glib::Propagation::Proceed
                }
                Key::Return | Key::KP_Enter | Key::Select | Key::space => {
                    if let Some(slot) = ui_c.slots.get(idx) {
                        match &slot.kind {
                            SlotKind::Power => ui_c.open_power_popup(idx),
                            SlotKind::App(spec) => match spec.kind {
                                AppKind::Video | AppKind::Music => {
                                    ui_c.enter_expanded(idx, XmbFocus::List);
                                }
                                _ => {
                                    launch_or_activate(
                                        &ui_c,
                                        spec,
                                        ui_c.tracker.as_ref(),
                                        &ui_c.latest_wins.borrow(),
                                    );
                                }
                            },
                        }
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            };
        }

        // 5. Expanded XMB — focus on the raised horizontal carousel bar
        if ui_c.xmb_focus.get() == XmbFocus::Bar {
            return match key {
                Key::Left | Key::KP_Left | Key::h => {
                    let next = (idx as i32 - 1).rem_euclid(len) as usize;
                    ui_c.select_expanded_slot(next);
                    glib::Propagation::Stop
                }
                Key::Right | Key::KP_Right | Key::l => {
                    let next = (idx as i32 + 1).rem_euclid(len) as usize;
                    ui_c.select_expanded_slot(next);
                    glib::Propagation::Stop
                }
                Key::Down | Key::KP_Down | Key::j => {
                    if ui_c.xmb_content.has_list_items() {
                        ui_c.xmb_focus.set(XmbFocus::List);
                        ui_c.sync_bar_chrome();
                    }
                    glib::Propagation::Stop
                }
                Key::Return | Key::KP_Enter | Key::Select | Key::space => {
                    if let Some(slot) = ui_c.slots.get(idx) {
                        match &slot.kind {
                            SlotKind::App(spec)
                                if !matches!(spec.kind, AppKind::Video | AppKind::Music) =>
                            {
                                launch_or_activate(
                                    &ui_c,
                                    spec,
                                    ui_c.tracker.as_ref(),
                                    &ui_c.latest_wins.borrow(),
                                );
                            }
                            _ => {
                                if ui_c.xmb_content.has_list_items() {
                                    ui_c.xmb_focus.set(XmbFocus::List);
                                    ui_c.sync_bar_chrome();
                                }
                            }
                        }
                    }
                    glib::Propagation::Stop
                }
                Key::Up | Key::KP_Up | Key::Escape | Key::BackSpace | Key::Back => {
                    ui_c.collapse_xmb();
                    glib::Propagation::Stop
                }
                Key::Menu => {
                    if open_slot_menu(&ui_c, idx) {
                        glib::Propagation::Stop
                    } else {
                        glib::Propagation::Proceed
                    }
                }
                _ => glib::Propagation::Proceed,
            };
        }

        // 6. Expanded XMB — focus inside the inline library/action list
        match key {
            Key::Up | Key::KP_Up | Key::k => {
                if ui_c.xmb_content.is_at_top_root_row() {
                    ui_c.xmb_focus.set(XmbFocus::Bar);
                    ui_c.sync_bar_chrome();
                } else {
                    ui_c.xmb_content.move_row(-1, true);
                }
                glib::Propagation::Stop
            }
            Key::Down | Key::KP_Down | Key::j => {
                ui_c.xmb_content.move_row(1, true);
                glib::Propagation::Stop
            }
            Key::Page_Up | Key::ChannelUp => {
                ui_c.xmb_content.jump_rows(-6);
                glib::Propagation::Stop
            }
            Key::Page_Down | Key::ChannelDown => {
                ui_c.xmb_content.jump_rows(6);
                glib::Propagation::Stop
            }
            Key::Left | Key::KP_Left | Key::h => {
                if ui_c.xmb_content.is_in_drill() {
                    ui_c.xmb_content.pop_drill();
                } else if !ui_c.xmb_content.step_tab(-1) {
                    let next = (idx as i32 - 1).rem_euclid(len) as usize;
                    ui_c.select_expanded_slot(next);
                }
                glib::Propagation::Stop
            }
            Key::Right | Key::KP_Right | Key::l => {
                if !ui_c.xmb_content.is_in_drill() && !ui_c.xmb_content.step_tab(1) {
                    let next = (idx as i32 + 1).rem_euclid(len) as usize;
                    ui_c.select_expanded_slot(next);
                }
                glib::Propagation::Stop
            }
            Key::Return | Key::KP_Enter | Key::Select | Key::space => {
                ui_c.xmb_content.activate_focused();
                glib::Propagation::Stop
            }
            Key::Escape | Key::BackSpace | Key::Back => {
                if !ui_c.xmb_content.pop_drill() {
                    ui_c.xmb_focus.set(XmbFocus::Bar);
                    ui_c.sync_bar_chrome();
                }
                glib::Propagation::Stop
            }
            Key::Menu => {
                if open_slot_menu(&ui_c, idx) {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            }
            _ => glib::Propagation::Proceed,
        }
    });
    win.add_controller(ctrl);
}

enum MonitorBg {
    Primary(ArtistBackdrop),
    Secondary(Picture),
}

fn create_monitor_window(
    app: &adw::Application,
    monitor: Option<&Monitor>,
    interactive: bool,
    tracker: Option<ToplevelClient>,
    last_desktop_wp: Rc<RefCell<Option<PathBuf>>>,
) -> (Window, MonitorBg, Option<LauncherUi>) {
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

    if interactive {
        let backdrop = ArtistBackdrop::default();
        backdrop.set_hexpand(true);
        backdrop.set_vexpand(true);
        backdrop.set_crossfade_secs(0.65);
        backdrop.set_playing(false);

        neotv_core::remote::install_remote_first_cursor(&win);
        let (mon_w, mon_h) = monitor
            .map(|m| {
                let g = m.geometry();
                (
                    if g.width() > 0 { g.width() } else { 1280 },
                    if g.height() > 0 { g.height() } else { 720 },
                )
            })
            .unwrap_or((1280, 720));
        let (root, ui) = build_launcher_ui(mon_w, mon_h, tracker, &win, backdrop.clone(), last_desktop_wp);
        let overlay = Overlay::new();
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);
        overlay.set_child(Some(&backdrop));
        overlay.add_overlay(&root);
        win.set_child(Some(&overlay));
        wire_remote_keys(&win, &ui);
        (win, MonitorBg::Primary(backdrop), Some(ui))
    } else {
        let picture = Picture::new();
        picture.set_content_fit(ContentFit::Cover);
        picture.set_can_shrink(true);
        picture.set_hexpand(true);
        picture.set_vexpand(true);
        win.set_child(Some(&picture));
        (win, MonitorBg::Secondary(picture), None)
    }
}

fn apply_startup_display_scale() {
    let cfg_home = xdg_config_home();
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
    let last_desktop_wp = Rc::new(RefCell::new(wallpaper.clone()));

    let secondary_pics: Rc<RefCell<Vec<Picture>>> = Rc::new(RefCell::new(Vec::new()));
    let primary_ui: Rc<RefCell<Option<LauncherUi>>> = Rc::new(RefCell::new(None));

    if monitors.is_empty() {
        let (win, bg, ui) =
            create_monitor_window(app, None, true, tracker.clone(), last_desktop_wp.clone());
        if let MonitorBg::Primary(bd) = bg
            && let Some(ref wp) = wallpaper
        {
            bd.set_first_photo(wp, true);
        }
        *primary_ui.borrow_mut() = ui;
        win.present();
    } else {
        for (idx, mon) in monitors.iter().enumerate() {
            let interactive = idx == 0;
            let (win, bg, ui) = create_monitor_window(
                app,
                Some(mon),
                interactive,
                tracker.clone(),
                last_desktop_wp.clone(),
            );
            match bg {
                MonitorBg::Primary(bd) => {
                    if let Some(ref wp) = wallpaper {
                        bd.set_first_photo(wp, true);
                    }
                }
                MonitorBg::Secondary(pic) => {
                    if let Some(ref wp) = wallpaper {
                        pic.set_filename(Some(wp));
                    }
                    secondary_pics.borrow_mut().push(pic);
                }
            }
            if interactive {
                *primary_ui.borrow_mut() = ui;
            }
            win.present();
        }
    }

    let apply_wp_path = {
        let ui_wp = primary_ui.clone();
        let sec_wp = secondary_pics.clone();
        let last_wp = last_desktop_wp.clone();
        Rc::new(move |wp: PathBuf| {
            *last_wp.borrow_mut() = Some(wp.clone());
            for pic in sec_wp.borrow().iter() {
                pic.set_filename(Some(&wp));
            }
            if let Some(ui) = ui_wp.borrow().as_ref()
                && !ui.previewing_media.get()
            {
                ui.backdrop.set_first_photo(&wp, true);
            }
        })
    };

    // Watch wallpaper changes from NeoTV Settings.
    let bg_settings_wp = bg_settings.clone();
    if let Some(gs) = bg_settings {
        let gs_c = gs.clone();
        let apply_c = apply_wp_path.clone();
        let apply_wp = move || {
            if let Some(wp) = resolve_wallpaper(Some(&gs_c)) {
                apply_c(wp);
            }
        };
        let apply_dark = apply_wp.clone();
        gs.connect_changed(Some("picture-uri-dark"), move |_, _| apply_dark());
        gs.connect_changed(Some("picture-uri"), move |_, _| apply_wp());
        std::mem::forget(gs);
    }

    // Dynamic wallpaper / screensaver rotator + active playing-media backdrop override.
    {
        let wp_rx = wallpaper_rotator::spawn_wallpaper_rotator();
        let apply_rot = apply_wp_path.clone();
        let ui_rot = primary_ui.clone();
        glib::timeout_add_local(Duration::from_millis(400), move || {
            let mut latest = None;
            while let Ok(upd) = wp_rx.try_recv() {
                latest = Some(upd);
            }
            if let Some(upd) = latest {
                match upd {
                    wallpaper_rotator::WallpaperUpdate::Path(path) => {
                        apply_rot(path);
                    }
                    wallpaper_rotator::WallpaperUpdate::RestoreStatic => {
                        if let Some(wp) = resolve_wallpaper(bg_settings_wp.as_ref()) {
                            apply_rot(wp);
                        }
                    }
                }
            }
            if let Some(ui) = ui_rot.borrow().as_ref() {
                ui.xmb_content.refresh_now_playing_tab();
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
            let prev_has_visible: Cell<bool> = Cell::new(false);
            glib::timeout_add_local(Duration::from_millis(50), move || {
                let mut latest = None;
                while let Ok(snap) = rx.try_recv() {
                    latest = Some(snap);
                }
                if let Some(snap) = latest {
                    update_running_dots(&ui_t.slots, &snap.windows);
                    *ui_t.latest_wins.borrow_mut() = snap.windows;
                }
                if let Some(ref client) = tracker_unload {
                    let wins = ui_t.latest_wins.borrow();
                    let music_win = wins
                        .iter()
                        .find(|w| matches_app_id(&w.app_id, MUSIC_SPEC.app_id_matches));
                    let video_win = wins
                        .iter()
                        .find(|w| matches_app_id(&w.app_id, VIDEO_SPEC.app_id_matches));
                    let now = Instant::now();
                    if let (Some(mw), Some(vw)) = (music_win, video_win) {
                        let active_np = neotv_core::now_playing::read_active();
                        let video_playing = active_np
                            .as_ref()
                            .is_some_and(|np| np.kind == "video" && np.playing);
                        let music_playing = active_np
                            .as_ref()
                            .is_some_and(|np| np.kind == "music" && np.playing);

                        if mw.minimized && !music_playing && video_playing {
                            let ready = last_close_music
                                .get()
                                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(2));
                            if ready {
                                last_close_music.set(Some(now));
                                client.send(ToplevelCmd::Close(mw.id));
                            }
                        }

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
                let was_visible = prev_has_visible.replace(has_visible);
                if has_visible {
                    ui_t.launch_grace_until.set(None);
                    sync_desktop_remote_focus(&ui_t, true);
                } else {
                    if was_visible && ui_t.expanded.get() {
                        ui_t.collapse_xmb();
                    }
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

fn write_player_cmd(file: &str, cmd: &str) {
    let cache_base = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let h = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
            PathBuf::from(h).join(".cache")
        });
    let dir = cache_base.join("neotv");
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(dir.join(file), format!("{cmd}\n"));
}

fn is_proc_running_by_name(name: &str) -> bool {
    Command::new("pgrep")
        .args(["-x", name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn dispatch_global_media_cmd(cmd: &str) {
    match neotv_core::now_playing::read_latest_alive_kind().as_deref() {
        Some("video") => {
            write_player_cmd("video-cmd", cmd);
            return;
        }
        Some("music") => {
            write_player_cmd("music-cmd", cmd);
            return;
        }
        _ => {}
    }
    if is_proc_running_by_name("neotv-video") {
        write_player_cmd("video-cmd", cmd);
        return;
    }
    if is_proc_running_by_name("neotv-music") {
        write_player_cmd("music-cmd", cmd);
        return;
    }
    let method = match cmd {
        "play-pause" => "PlayPause",
        "next" => "Next",
        "previous" => "Previous",
        "stop" => "Stop",
        _ => return,
    };
    let script = format!(
        r#"for name in $(gdbus call --session -d org.freedesktop.DBus -o /org/freedesktop/DBus -m org.freedesktop.DBus.ListNames 2>/dev/null | grep -oE 'org\.mpris\.MediaPlayer2\.[^'\''"]+'); do gdbus call --session -d "$name" -o /org/mpris/MediaPlayer2 -m org.mpris.MediaPlayer2.Player.{method} >/dev/null 2>&1 && break; done"#
    );
    let _ = Command::new("sh")
        .args(["-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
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
            "--media-play-pause" => {
                dispatch_global_media_cmd("play-pause");
                return;
            }
            "--media-next" => {
                dispatch_global_media_cmd("next");
                return;
            }
            "--media-prev" => {
                dispatch_global_media_cmd("previous");
                return;
            }
            "--media-stop" => {
                dispatch_global_media_cmd("stop");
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

    // One-shot self-bootstrap migration after updating from pre-neotv-support builds.
    if std::path::Path::new("/etc/neotv-installed").is_file()
        && !std::path::Path::new("/usr/libexec/neotv-support").is_file()
        && std::path::Path::new("/usr/bin/neotv-update").is_file()
    {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(4));
            let _ = std::process::Command::new("pkexec")
                .args(["/usr/bin/neotv-update", "--auto"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
    }

    app.run();
}
