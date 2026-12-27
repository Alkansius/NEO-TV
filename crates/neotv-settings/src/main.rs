//! NeoTV Settings — Unified 11-tile translucent TV-remote settings grid.

mod i18n;
mod panels;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use i18n::tr;

use gtk4::gdk::Key;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, CenterBox, Entry, EventControllerKey, EventControllerMotion,
    Grid, Image, Label, Orientation, PolicyType, PropagationPhase, ScrolledWindow, Stack,
    StackTransitionType, WindowHandle, pango,
};
use libadwaita as adw;
use libadwaita::prelude::AdwApplicationWindowExt;

const APP_ID: &str = "org.neotv.Settings";
const SETTINGS_CSS: &str = include_str!("../style.css");
const GRID_COLUMNS: i32 = 4;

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

fn build_ui(app: &adw::Application, initial_panel: Option<String>) -> Rc<dyn Fn(PanelSpec)> {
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

    // Window-level real pointer movement tracker (prevents stationary cursor stealing remote focus).
    let last_mouse_move: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
    let last_mouse_pos: Rc<Cell<Option<(f64, f64)>>> = Rc::new(Cell::new(None));
    {
        let win_motion = EventControllerMotion::new();
        let lm = last_mouse_move.clone();
        let lp = last_mouse_pos.clone();
        win_motion.connect_motion(move |_, x, y| {
            if let Some((px, py)) = lp.get()
                && (x - px).abs() + (y - py).abs() > 3.0
            {
                lm.set(Some(Instant::now()));
            }
            lp.set(Some((x, y)));
        });
        window.add_controller(win_motion);
    }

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

    let open_panel: Rc<dyn Fn(PanelSpec)> = {
        let stack = stack.clone();
        let detail_slot = detail_slot.clone();
        let back_btn = back_btn.clone();
        let header_title = header_title.clone();
        let search_entry = search_entry.clone();
        Rc::new(move |spec: PanelSpec| {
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
            stack.set_visible_child_name("detail");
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
        let icon = Image::from_icon_name(spec.icon);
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

        {
            let motion = EventControllerMotion::new();
            let lm = last_mouse_move.clone();
            let vis_c = Rc::clone(&visible_indices);
            let foc_c = Rc::clone(&focused_pos);
            let tiles_c = Rc::clone(&tiles_vec);
            motion.connect_motion(move |_, _, _| {
                let recent = lm
                    .get()
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(120));
                if !recent {
                    return;
                }
                if let Some(pos) = vis_c.borrow().iter().position(|&i| i == panel_idx)
                    && foc_c.get() != pos
                {
                    foc_c.set(pos);
                    apply_tile_focus(&tiles_c.borrow(), &vis_c.borrow(), pos);
                }
            });
            btn.add_controller(motion);
        }

        tiles_vec.borrow_mut().push(btn);
    }

    rebuild_grid(
        &grid,
        &tiles_vec.borrow(),
        &visible_indices.borrow(),
        focused_pos.get(),
    );

    let home_box = GtkBox::new(Orientation::Vertical, 0);
    home_box.add_css_class("eon-settings-home");
    home_box.set_hexpand(true);
    home_box.set_vexpand(true);
    home_box.set_halign(Align::Center);
    home_box.set_valign(Align::Center);
    home_box.append(&grid);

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
        Rc::new(move || {
            header_title.set_text(tr("Settings"));
            back_btn.set_visible(false);
            search_entry.set_visible(true);
            stack.set_visible_child_name("home");
            apply_tile_focus(&tiles_c.borrow(), &vis_c.borrow(), foc_c.get());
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

        keys.connect_key_pressed(move |_, key, _, mods| {
            let in_detail = stack_k.visible_child_name().as_deref() == Some("detail");

            if search_k.has_focus() {
                match key {
                    Key::Escape => {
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
                let text_focused = gtk4::prelude::GtkWindowExt::focus(&win_k).is_some_and(|w| {
                    w.downcast_ref::<Entry>().is_some()
                        || w.downcast_ref::<gtk4::PasswordEntry>().is_some()
                        || w.downcast_ref::<gtk4::Editable>().is_some()
                });
                let go_back = key == Key::Escape
                    || key == Key::Back
                    || (key == Key::BackSpace && !text_focused)
                    || (key == Key::Left && mods.contains(gtk4::gdk::ModifierType::ALT_MASK));
                if go_back {
                    go_home_k();
                    return glib::Propagation::Stop;
                }
                return glib::Propagation::Proceed;
            }

            // Home unified 11-tile grid navigation
            let len = vis_k.borrow().len();
            if len == 0 && !matches!(key, Key::Escape | Key::Back | Key::BackSpace) {
                return glib::Propagation::Proceed;
            }
            let cur = foc_k.get().min(len.saturating_sub(1));
            let cols = GRID_COLUMNS as usize;

            match key {
                Key::Left | Key::KP_Left => {
                    let next = (cur + len - 1) % len;
                    foc_k.set(next);
                    apply_tile_focus(&tiles_k.borrow(), &vis_k.borrow(), next);
                    glib::Propagation::Stop
                }
                Key::Right | Key::KP_Right => {
                    let next = (cur + 1) % len;
                    foc_k.set(next);
                    apply_tile_focus(&tiles_k.borrow(), &vis_k.borrow(), next);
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
                    glib::Propagation::Stop
                }
                Key::Return | Key::KP_Enter | Key::space => {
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

    let root = GtkBox::new(Orientation::Vertical, 0);
    root.add_css_class("eon-settings-frame");
    root.append(&header_handle);
    root.append(&stack);

    window.set_content(Some(&root));

    if let Some(arg) = initial_panel
        && let Some(spec) = find_panel_spec(&arg)
    {
        open_panel(spec);
    }

    window.present();
    open_panel
}

fn main() -> glib::ExitCode {
    let initial_panel = std::env::args().nth(1);
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gtk4::gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    let init_ref = Rc::new(RefCell::new(initial_panel));
    let opener_ref: Rc<RefCell<Option<Rc<dyn Fn(PanelSpec)>>>> = Rc::new(RefCell::new(None));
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
            if let Some(arg) = panel
                && let Some(spec) = find_panel_spec(&arg)
                && let Some(opener) = opener_ref.borrow().as_ref()
            {
                opener(spec);
            }
            win.present();
        } else {
            let opener = build_ui(app, panel);
            *opener_ref.borrow_mut() = Some(opener);
        }
    });

    app.run()
}
