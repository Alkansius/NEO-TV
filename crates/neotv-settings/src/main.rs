//! NeoTV Settings — Unified 11-tile translucent TV-remote settings grid.

mod i18n;
mod nav;
mod panels;
mod sysmon;

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use i18n::tr;

use gtk4::gdk::Key;
use gtk4::{gio, glib};
use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, CenterBox, ContentFit, Entry, EventControllerKey, Grid, Image,
    Label, Orientation, Overflow, Overlay, Picture, PolicyType, PropagationPhase, ScrolledWindow,
    Stack, StackTransitionType, WindowHandle, pango,
};
use libadwaita as adw;
use libadwaita::prelude::AdwApplicationWindowExt;

const APP_ID: &str = "org.neotv.Settings";
const SETTINGS_CSS: &str = include_str!("../style.css");
const GRID_COLUMNS: i32 = 4;

const WALLPAPER_CANDIDATES: &[&str] = &[
    "/workspace/assets/wallpapers/default.png",
    "/usr/share/backgrounds/neotv/default.png",
    "/usr/share/backgrounds/oneos/default.png",
    "/usr/share/backgrounds/eon-os/default.png",
];

fn xdg_config_home() -> PathBuf {
    std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
            PathBuf::from(home).join(".config")
        })
}

fn decode_file_uri(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('\'').trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    let bytes = without_scheme.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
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

fn background_settings() -> Option<gio::Settings> {
    let source = gio::SettingsSchemaSource::default()?;
    source.lookup("org.gnome.desktop.background", true)?;
    Some(gio::Settings::new("org.gnome.desktop.background"))
}

fn resolve_frost_backdrop_path(bg_settings: Option<&gio::Settings>) -> Option<PathBuf> {
    if neotv_core::now_playing::sync_backdrop_enabled()
        && let Some(active) = neotv_core::now_playing::read_active()
        && let Some(photo) = neotv_core::now_playing::collect_photos(&active).into_iter().next()
    {
        return Some(photo);
    }
    if let Some(gs) = bg_settings {
        for key in ["picture-uri-dark", "picture-uri"] {
            if let Some(path) = decode_file_uri(gs.string(key).as_str()) {
                return Some(path);
            }
        }
    }
    for rel in ["neotv/wallpaper", "eon-de/wallpaper"] {
        let saved = xdg_config_home().join(rel);
        if let Ok(text) = fs::read_to_string(&saved)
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

fn apply_frost_backdrop(picture: &Picture, bg_settings: Option<&gio::Settings>) {
    if let Some(path) = resolve_frost_backdrop_path(bg_settings) {
        picture.set_filename(Some(&path));
        picture.set_visible(true);
    } else {
        picture.set_filename(None::<&str>);
        picture.set_visible(false);
    }
}

#[derive(Clone, Copy)]
struct PanelSpec {
    id: &'static str,
    title: &'static str,
    icon: &'static str,
    keywords: &'static str,
}

const PANELS: &[PanelSpec] = &[
    PanelSpec {
        id: "personalization",
        title: "Personalization",
        icon: "preferences-desktop-wallpaper",
        keywords: "personalization desktop wallpaper background appearance accent color icon theme fluent cursor font dark персоналізація робочий стіл шпалери тема іконки колір курсор шрифт",
    },
    PanelSpec {
        id: "language",
        title: "Language & Region",
        icon: "preferences-desktop-locale",
        keywords: "language region locale keyboard layout ukrainian english polish мова регіон розкладка",
    },
    PanelSpec {
        id: "displays",
        title: "Displays",
        icon: "preferences-desktop-display",
        keywords: "display monitor screen resolution scale hidpi dpi refresh rate orientation дисплей монітор екран масштаб",
    },
    PanelSpec {
        id: "sound",
        title: "Sound",
        icon: "preferences-desktop-sound",
        keywords: "sound audio volume speaker headphones microphone pipewire mute звук гучність мікрофон",
    },
    PanelSpec {
        id: "keyboard",
        title: "Keyboard",
        icon: "preferences-desktop-keyboard",
        keywords: "keyboard typing repeat delay rate shortcuts layout клавіатура гарячі клавіші",
    },
    PanelSpec {
        id: "mouse",
        title: "Mouse & Touchpad",
        icon: "preferences-desktop-mouse",
        keywords: "mouse touchpad pointer speed natural scroll tap to click trackpad миша тачпад курсор",
    },
    PanelSpec {
        id: "power",
        title: "Power",
        icon: "preferences-system-power",
        keywords: "power battery brightness backlight profile balanced performance saver sleep живлення батарея яскравість сон",
    },
    PanelSpec {
        id: "network",
        title: "Network & Wi-Fi",
        icon: "preferences-system-network",
        keywords: "wifi wi-fi wireless network ethernet ip password internet nmcli мережа вайфай інтернет",
    },
    PanelSpec {
        id: "bluetooth",
        title: "Bluetooth",
        icon: "preferences-system-bluetooth",
        keywords: "bluetooth wireless headphones mouse speaker pair devices блютуз навушники",
    },
    PanelSpec {
        id: "myphone",
        title: "My Phone",
        icon: "phone",
        keywords: "phone sailfish eon connect remote media volume телефон пульт керування",
    },
    PanelSpec {
        id: "datetime",
        title: "Date & Time",
        icon: "preferences-system-time",
        keywords: "date time clock timezone ntp 24-hour format дата час годинник пояс",
    },
    PanelSpec {
        id: "system",
        title: "System",
        icon: "computer",
        keywords: "about system os version kernel cpu memory ram gpu disk storage media система про пристрій процесор пам'ять диск",
    },
];

fn build_panel_widget(panel_id: &str) -> GtkBox {
    match panel_id {
        "personalization" | "desktop" => panels::personal::build_personalization_panel(),
        "language" => panels::personal::build_language_panel(),
        "displays" => panels::hardware::build_displays_panel(),
        "sound" => panels::hardware::build_sound_panel(),
        "keyboard" => panels::hardware::build_keyboard_panel(),
        "mouse" => panels::hardware::build_mouse_panel(),
        "power" => panels::hardware::build_power_panel(),
        "network" => panels::network::build_network_panel(),
        "bluetooth" => panels::network::build_bluetooth_panel(),
        "myphone" => panels::phone::build_myphone_panel(),
        "datetime" => panels::admin::build_datetime_panel(),
        "system" => panels::admin::build_system_panel(),
        _ => panels::admin::build_system_panel(),
    }
}

fn find_panel_spec(id: &str) -> Option<PanelSpec> {
    let lower = id.trim().to_ascii_lowercase();
    let mapped = match lower.as_str() {
        "wifi" | "wi-fi" => "network",
        "desktop" | "personalization" | "appearance" | "background" | "wallpaper" | "icons"
        | "icon-theme" | "theme" => "personalization",
        "display" | "monitor" | "monitors" | "scale" => "displays",
        "audio" => "sound",
        "touchpad" => "mouse",
        "phone" | "connect" | "sailfish" | "eon-connect" => "myphone",
        "about" => "system",
        other => other,
    };
    PANELS.iter().copied().find(|p| p.id == mapped)
}

fn apply_tile_focus(tiles: &[Button], visible: &[usize], focused_pos: usize) {
    let active_idx = visible.get(focused_pos).copied();
    for (idx, btn) in tiles.iter().enumerate() {
        if active_idx == Some(idx) {
            btn.add_css_class("is-focused");
        } else {
            btn.remove_css_class("is-focused");
        }
    }
}

fn scroll_tile_into_view(scroll: &ScrolledWindow, tiles: &[Button], visible: &[usize], focused_pos: usize) {
    let Some(&idx) = visible.get(focused_pos) else {
        return;
    };
    let Some(btn) = tiles.get(idx) else {
        return;
    };
    let adj = scroll.vadjustment();
    let page = adj.page_size();
    if page <= 0.0 {
        return;
    }
    let Some(child) = scroll.child() else {
        return;
    };
    let Some(rect) = btn.compute_bounds(&child) else {
        return;
    };
    let y0 = rect.y() as f64;
    let y1 = (rect.y() + rect.height()) as f64;
    let max_v = (adj.upper() - page).max(0.0);
    if y0 < adj.value() + 24.0 || y1 > adj.value() + page - 24.0 {
        let center = (y0 + y1) * 0.5;
        adj.set_value((center - page * 0.5).clamp(0.0, max_v));
    }
}

fn rebuild_grid(
    grid: &Grid,
    tiles: &[Button],
    visible: &[usize],
    focused_pos: usize,
) {
    while let Some(child) = grid.first_child() {
        grid.remove(&child);
    }
    for (pos, &panel_idx) in visible.iter().enumerate() {
        let col = (pos as i32) % GRID_COLUMNS;
        let row = (pos as i32) / GRID_COLUMNS;
        grid.attach(&tiles[panel_idx], col, row, 1, 1);
    }
    apply_tile_focus(tiles, visible, focused_pos);
}

fn build_ui(
    app: &adw::Application,
    initial_panel: Option<String>,
) -> (Rc<dyn Fn(PanelSpec)>, Rc<dyn Fn()>) {
    neotv_core::init_dark_theme(SETTINGS_CSS);
    if let Some(display) = gtk4::gdk::Display::default() {
        let theme = gtk4::IconTheme::for_display(&display);
        theme.add_search_path("/workspace/share/icons");
        theme.add_search_path("/workspace/build/share/icons");
    }

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(tr("Settings"))
        .default_width(1280)
        .default_height(720)
        .resizable(true)
        .build();
    window.set_size_request(520, 420);
    window.add_css_class("eon-settings-window");
    neotv_core::remote::install_remote_first_cursor(&window);

    // Header bar
    let back_icon = Image::from_icon_name("go-previous-symbolic");
    back_icon.set_pixel_size(18);
    let back_btn = Button::builder()
        .child(&back_icon)
        .tooltip_text(tr("All Settings"))
        .has_frame(false)
        .can_focus(false)
        .valign(Align::Center)
        .visible(false)
        .build();
    back_btn.add_css_class("eon-settings-back");

    let header_title = Label::new(Some(tr("Settings")));
    header_title.add_css_class("eon-settings-header-title");

    let search_entry = Entry::builder()
        .placeholder_text(tr("Search settings…"))
        .primary_icon_name("system-search-symbolic")
        .build();
    search_entry.add_css_class("eon-settings-search");

    let header = CenterBox::new();
    header.add_css_class("eon-settings-header");
    header.set_start_widget(Some(&back_btn));
    header.set_center_widget(Some(&header_title));
    header.set_end_widget(Some(&search_entry));

    let header_handle = WindowHandle::new();
    header_handle.set_child(Some(&header));

    // Main stack: "home" (unified 11-tile grid) <-> "detail" (active settings panel)
    let stack = Stack::builder()
        .transition_type(StackTransitionType::Crossfade)
        .transition_duration(180)
        .hexpand(true)
        .vexpand(true)
        .build();

    let detail_slot = GtkBox::new(Orientation::Vertical, 0);
    detail_slot.set_hexpand(true);
    detail_slot.set_vexpand(true);

    let detail_scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(&detail_slot)
        .build();
    detail_scroll.add_css_class("eon-settings-scroll");

    let detail_nav = nav::DetailNav::new();
    {
        let stack_f = stack.clone();
        let slot_f = detail_slot.clone();
        let nav_f = detail_nav.clone();
        window.connect_focus_widget_notify(move |win| {
            if stack_f.visible_child_name().as_deref() == Some("detail") {
                nav_f.sync_from_window(win, slot_f.upcast_ref());
            }
        });
    }

    let open_panel: Rc<dyn Fn(PanelSpec)> = {
        let stack = stack.clone();
        let detail_slot = detail_slot.clone();
        let detail_scroll = detail_scroll.clone();
        let nav_open = detail_nav.clone();
        let back_btn = back_btn.clone();
        let header_title = header_title.clone();
        let search_entry = search_entry.clone();
        Rc::new(move |spec: PanelSpec| {
            nav_open.clear_highlight();
            while let Some(child) = detail_slot.first_child() {
                detail_slot.remove(&child);
            }
            let clamp = adw::Clamp::builder()
                .maximum_size(780)
                .tightening_threshold(560)
                .child(&build_panel_widget(spec.id))
                .build();
            detail_slot.append(&clamp);

            header_title.set_text(tr(spec.title));
            back_btn.set_visible(true);
            search_entry.set_visible(false);
            detail_scroll.vadjustment().set_value(0.0);
            stack.set_visible_child_name("detail");

            let nav_idle = nav_open.clone();
            let slot_idle = detail_slot.clone();
            let scroll_idle = detail_scroll.clone();
            glib::idle_add_local_once(move || {
                nav_idle.focus_first(slot_idle.upcast_ref(), &scroll_idle);
            });
        })
    };

    let visible_indices: Rc<RefCell<Vec<usize>>> =
        Rc::new(RefCell::new((0..PANELS.len()).collect()));
    let focused_pos: Rc<Cell<usize>> = Rc::new(Cell::new(0));

    let grid = Grid::builder()
        .column_homogeneous(true)
        .row_homogeneous(true)
        .column_spacing(18)
        .row_spacing(18)
        .halign(Align::Center)
        .valign(Align::Center)
        .build();
    grid.add_css_class("eon-settings-grid");

    let tiles_vec: Rc<RefCell<Vec<Button>>> = Rc::new(RefCell::new(Vec::with_capacity(PANELS.len())));

    for (panel_idx, &spec) in PANELS.iter().enumerate() {
        let icon = if spec.id == "myphone" {
            const PHONE_SAILFISH_PNG: &[u8] = include_bytes!("../assets/phone-sailfish.png");
            let bytes = gtk4::glib::Bytes::from_static(PHONE_SAILFISH_PNG);
            match gtk4::gdk::Texture::from_bytes(&bytes) {
                Ok(tex) => Image::from_paintable(Some(&tex)),
                Err(_) => Image::from_icon_name(spec.icon),
            }
        } else {
            Image::from_icon_name(spec.icon)
        };
        icon.set_pixel_size(54);
        icon.set_halign(Align::Center);
        icon.set_valign(Align::Center);

        let lbl = Label::new(Some(tr(spec.title)));
        lbl.add_css_class("eon-cat-tile-label");
        lbl.set_halign(Align::Center);
        lbl.set_ellipsize(pango::EllipsizeMode::End);
        lbl.set_max_width_chars(20);

        let inner = GtkBox::new(Orientation::Vertical, 10);
        inner.set_halign(Align::Center);
        inner.set_valign(Align::Center);
        inner.append(&icon);
        inner.append(&lbl);

        let btn = Button::builder()
            .child(&inner)
            .has_frame(false)
            .can_focus(false)
            .build();
        btn.add_css_class("eon-cat-tile");

        {
            let open_ref = Rc::clone(&open_panel);
            let vis_c = Rc::clone(&visible_indices);
            let foc_c = Rc::clone(&focused_pos);
            let tiles_c = Rc::clone(&tiles_vec);
            btn.connect_clicked(move |_| {
                if let Some(pos) = vis_c.borrow().iter().position(|&i| i == panel_idx) {
                    foc_c.set(pos);
                    apply_tile_focus(&tiles_c.borrow(), &vis_c.borrow(), pos);
                }
                open_ref(spec);
            });
        }

        tiles_vec.borrow_mut().push(btn);
    }

    rebuild_grid(
        &grid,
        &tiles_vec.borrow(),
        &visible_indices.borrow(),
        focused_pos.get(),
    );

    let sysmon_strip = sysmon::SystemMonitorStrip::new();
    sysmon_strip.start_polling(&stack);

    let home_box = GtkBox::new(Orientation::Vertical, 0);
    home_box.add_css_class("eon-settings-home");
    home_box.set_hexpand(true);
    home_box.set_vexpand(true);
    home_box.set_halign(Align::Center);
    home_box.set_valign(Align::Center);
    home_box.append(&grid);
    home_box.append(sysmon_strip.widget());

    let home_scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .can_focus(false)
        .child(&home_box)
        .build();
    home_scroll.add_css_class("eon-settings-scroll");

    stack.add_named(&home_scroll, Some("home"));
    stack.add_named(&detail_scroll, Some("detail"));
    stack.set_visible_child_name("home");

    let go_home: Rc<dyn Fn()> = {
        let stack = stack.clone();
        let back_btn = back_btn.clone();
        let header_title = header_title.clone();
        let search_entry = search_entry.clone();
        let tiles_c = Rc::clone(&tiles_vec);
        let vis_c = Rc::clone(&visible_indices);
        let foc_c = Rc::clone(&focused_pos);
        let nav_h = detail_nav.clone();
        let win_home = window.clone();
        let home_scroll_h = home_scroll.clone();
        Rc::new(move || {
            nav_h.clear_highlight();
            gtk4::prelude::GtkWindowExt::set_focus(&win_home, None::<&gtk4::Widget>);
            header_title.set_text(tr("Settings"));
            back_btn.set_visible(false);
            search_entry.set_visible(true);
            stack.set_visible_child_name("home");
            apply_tile_focus(&tiles_c.borrow(), &vis_c.borrow(), foc_c.get());
            scroll_tile_into_view(&home_scroll_h, &tiles_c.borrow(), &vis_c.borrow(), foc_c.get());
        })
    };

    let go_home_btn = Rc::clone(&go_home);
    back_btn.connect_clicked(move |_| go_home_btn());

    // Capture-phase TV remote / keyboard controller
    let keys = EventControllerKey::new();
    keys.set_propagation_phase(PropagationPhase::Capture);
    {
        let stack_k = stack.clone();
        let go_home_k = Rc::clone(&go_home);
        let search_k = search_entry.clone();
        let open_k = Rc::clone(&open_panel);
        let vis_k = Rc::clone(&visible_indices);
        let foc_k = Rc::clone(&focused_pos);
        let tiles_k = Rc::clone(&tiles_vec);
        let win_k = window.clone();
        let nav_k = detail_nav.clone();
        let detail_slot_k = detail_slot.clone();
        let detail_scroll_k = detail_scroll.clone();
        let home_scroll_k = home_scroll.clone();

        keys.connect_key_pressed(move |_, key, _, mods| {
            let key = neotv_core::remote::normalize_remote_key(key);
            let in_detail = stack_k.visible_child_name().as_deref() == Some("detail");

            if search_k.has_focus() {
                match key {
                    Key::Escape | Key::Back => {
                        if !search_k.text().is_empty() {
                            search_k.set_text("");
                        }
                        gtk4::prelude::GtkWindowExt::set_focus(&win_k, None::<&gtk4::Widget>);
                        return glib::Propagation::Stop;
                    }
                    Key::Down | Key::KP_Down => {
                        gtk4::prelude::GtkWindowExt::set_focus(&win_k, None::<&gtk4::Widget>);
                        return glib::Propagation::Stop;
                    }
                    _ => return glib::Propagation::Proceed,
                }
            }

            if in_detail {
                return nav_k.handle_detail_key(
                    &win_k,
                    detail_slot_k.upcast_ref(),
                    &detail_scroll_k,
                    key,
                    mods,
                    &*go_home_k,
                );
            }

            // Home unified tile grid navigation
            let len = vis_k.borrow().len();
            if len == 0 && !matches!(key, Key::Escape | Key::Back | Key::BackSpace | Key::slash | Key::Search) {
                return glib::Propagation::Proceed;
            }
            let cur = foc_k.get().min(len.saturating_sub(1));
            let cols = GRID_COLUMNS as usize;

            match key {
                Key::slash | Key::Search => {
                    search_k.grab_focus();
                    glib::Propagation::Stop
                }
                Key::Left | Key::KP_Left => {
                    let next = (cur + len - 1) % len;
                    foc_k.set(next);
                    apply_tile_focus(&tiles_k.borrow(), &vis_k.borrow(), next);
                    scroll_tile_into_view(&home_scroll_k, &tiles_k.borrow(), &vis_k.borrow(), next);
                    glib::Propagation::Stop
                }
                Key::Right | Key::KP_Right => {
                    let next = (cur + 1) % len;
                    foc_k.set(next);
                    apply_tile_focus(&tiles_k.borrow(), &vis_k.borrow(), next);
                    scroll_tile_into_view(&home_scroll_k, &tiles_k.borrow(), &vis_k.borrow(), next);
                    glib::Propagation::Stop
                }
                Key::Up | Key::KP_Up => {
                    let next = if cur >= cols {
                        cur - cols
                    } else {
                        let col = cur % cols;
                        let rows = len.div_ceil(cols);
                        let cand = (rows - 1) * cols + col;
                        if cand < len { cand } else { len - 1 }
                    };
                    foc_k.set(next);
                    apply_tile_focus(&tiles_k.borrow(), &vis_k.borrow(), next);
                    scroll_tile_into_view(&home_scroll_k, &tiles_k.borrow(), &vis_k.borrow(), next);
                    glib::Propagation::Stop
                }
                Key::Down | Key::KP_Down => {
                    let next = if cur + cols < len {
                        cur + cols
                    } else {
                        (cur % cols).min(len - 1)
                    };
                    foc_k.set(next);
                    apply_tile_focus(&tiles_k.borrow(), &vis_k.borrow(), next);
                    scroll_tile_into_view(&home_scroll_k, &tiles_k.borrow(), &vis_k.borrow(), next);
                    glib::Propagation::Stop
                }
                Key::Return | Key::KP_Enter | Key::Select | Key::space => {
                    if let Some(&panel_idx) = vis_k.borrow().get(cur) {
                        open_k(PANELS[panel_idx]);
                    }
                    glib::Propagation::Stop
                }
                Key::Escape | Key::Back | Key::BackSpace => {
                    if !search_k.text().is_empty() {
                        search_k.set_text("");
                    } else {
                        win_k.close();
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
    }
    window.add_controller(keys);

    // Live search filter re-packing tiles cleanly with zero gaps
    {
        let grid_s = grid.clone();
        let tiles_s = Rc::clone(&tiles_vec);
        let vis_s = Rc::clone(&visible_indices);
        let foc_s = Rc::clone(&focused_pos);
        search_entry.connect_changed(move |entry| {
            let q = entry.text().trim().to_lowercase();
            let next_vis: Vec<usize> = PANELS
                .iter()
                .enumerate()
                .filter(|(_, spec)| {
                    q.is_empty()
                        || tr(spec.title).to_lowercase().contains(&q)
                        || spec.title.to_lowercase().contains(&q)
                        || spec.keywords.contains(&q)
                })
                .map(|(i, _)| i)
                .collect();
            *vis_s.borrow_mut() = next_vis.clone();
            foc_s.set(0);
            rebuild_grid(&grid_s, &tiles_s.borrow(), &next_vis, 0);
        });
    }

    // Enter in search opens the first matching panel
    {
        let vis_e = Rc::clone(&visible_indices);
        let open_e = Rc::clone(&open_panel);
        search_entry.connect_activate(move |_| {
            if let Some(&panel_idx) = vis_e.borrow().first() {
                open_e(PANELS[panel_idx]);
            }
        });
    }

    let bg_settings = background_settings();
    let frost_bg = Picture::new();
    frost_bg.add_css_class("eon-settings-frost-bg");
    frost_bg.set_content_fit(ContentFit::Cover);
    frost_bg.set_can_shrink(true);
    frost_bg.set_hexpand(true);
    frost_bg.set_vexpand(true);
    frost_bg.set_halign(Align::Fill);
    frost_bg.set_valign(Align::Fill);
    frost_bg.set_can_target(false);
    frost_bg.set_can_focus(false);
    apply_frost_backdrop(&frost_bg, bg_settings.as_ref());

    let refresh_frost: Rc<dyn Fn()> = {
        let pic = frost_bg.clone();
        let gs = bg_settings.clone();
        Rc::new(move || apply_frost_backdrop(&pic, gs.as_ref()))
    };

    if let Some(gs) = bg_settings.as_ref() {
        let pic_dark = frost_bg.clone();
        let gs_dark = gs.clone();
        gs.connect_changed(Some("picture-uri-dark"), move |_, _| {
            apply_frost_backdrop(&pic_dark, Some(&gs_dark));
        });
        let pic_light = frost_bg.clone();
        let gs_light = gs.clone();
        gs.connect_changed(Some("picture-uri"), move |_, _| {
            apply_frost_backdrop(&pic_light, Some(&gs_light));
        });
        // Keep GSettings alive for the lifetime of the window so signals stay connected.
        let gs_keep = gs.clone();
        window.connect_destroy(move |_| {
            let _ = &gs_keep;
        });
    }

    let root = GtkBox::new(Orientation::Vertical, 0);
    root.add_css_class("eon-settings-frame");
    root.set_hexpand(true);
    root.set_vexpand(true);
    root.append(&header_handle);
    root.append(&stack);

    let frost_clip = Overlay::new();
    frost_clip.add_css_class("eon-settings-frost-clip");
    frost_clip.set_overflow(Overflow::Hidden);
    frost_clip.set_hexpand(true);
    frost_clip.set_vexpand(true);
    frost_clip.set_child(Some(&frost_bg));
    frost_clip.add_overlay(&root);
    frost_clip.set_measure_overlay(&root, true);

    let shell = GtkBox::new(Orientation::Vertical, 0);
    shell.add_css_class("eon-settings-shell");
    shell.set_hexpand(true);
    shell.set_vexpand(true);
    shell.append(&frost_clip);

    window.set_content(Some(&shell));

    let opened_initial = if let Some(arg) = initial_panel
        && let Some(spec) = find_panel_spec(&arg)
    {
        open_panel(spec);
        true
    } else {
        false
    };

    window.present();
    if !opened_initial {
        let win_unfocus = window.clone();
        glib::idle_add_local_once(move || {
            gtk4::prelude::GtkWindowExt::set_focus(&win_unfocus, None::<&gtk4::Widget>);
        });
    }
    (open_panel, refresh_frost)
}

fn main() -> glib::ExitCode {
    let initial_panel = std::env::args().nth(1);
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gtk4::gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    let init_ref = Rc::new(RefCell::new(initial_panel));
    let opener_ref: Rc<RefCell<Option<Rc<dyn Fn(PanelSpec)>>>> = Rc::new(RefCell::new(None));
    let frost_ref: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
    let init_cmd = Rc::clone(&init_ref);
    app.connect_command_line(move |app, cmd| {
        let args = cmd.arguments();
        if args.len() > 1
            && let Some(s) = args[1].to_str()
        {
            *init_cmd.borrow_mut() = Some(s.to_string());
        }
        app.activate();
        0.into()
    });

    app.connect_activate(move |app| {
        let panel = init_ref.borrow_mut().take();
        if let Some(win) = app.active_window() {
            if let Some(refresh) = frost_ref.borrow().as_ref() {
                refresh();
            }
            if let Some(arg) = panel
                && let Some(spec) = find_panel_spec(&arg)
                && let Some(opener) = opener_ref.borrow().as_ref()
            {
                opener(spec);
            }
            win.present();
        } else {
            let (opener, refresh) = build_ui(app, panel);
            *opener_ref.borrow_mut() = Some(opener);
            *frost_ref.borrow_mut() = Some(refresh);
        }
    });

    app.run()
}
