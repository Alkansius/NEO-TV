use std::fs;
use std::path::PathBuf;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, DropDown, Label, Orientation, StringList};

use super::{
    gsettings_get, gsettings_set, make_card, make_group_title, make_info_row, make_page_container,
    make_row_with_widget, make_switch_row, run_cmd, run_cmd_status,
};

pub fn build_datetime_panel() -> GtkBox {
    let page = make_page_container();

    page.append(&make_group_title("Clock & Format"));

    let now_str = glib::DateTime::now_local()
        .and_then(|dt| dt.format("%H:%M:%S · %A, %d %B %Y"))
        .map(|s| s.to_string())
        .unwrap_or_else(|_| "—".to_string());
    let clock_pill = Label::new(Some(&now_str));
    clock_pill.add_css_class("eon-pill-accent");

    let clock_fmt = gsettings_get("org.gnome.desktop.interface", "clock-format")
        .unwrap_or_else(|| "24h".to_string());
    let show_sec = gsettings_get("org.gnome.desktop.interface", "clock-show-seconds")
        .map(|v| v == "true")
        .unwrap_or(false);

    let tz_list = [
        "Europe/Kyiv",
        "Europe/Warsaw",
        "Europe/Berlin",
        "Europe/London",
        "Europe/Paris",
        "Europe/Stockholm",
        "Europe/Helsinki",
        "Europe/Bucharest",
        "Europe/Budapest",
        "America/New_York",
        "UTC",
    ];
    let cur_tz = fs::read_link("/etc/localtime")
        .ok()
        .and_then(|p| p.to_str().map(|s| s.to_string()))
        .and_then(|s| s.split("zoneinfo/").nth(1).map(|z| z.to_string()))
        .or_else(|| std::env::var("TZ").ok())
        .unwrap_or_else(|| "Europe/Kyiv".to_string());
    let tz_idx = tz_list.iter().position(|&z| z == cur_tz).unwrap_or(0) as u32;

    let tz_dd = DropDown::new(Some(StringList::new(&tz_list)), gtk4::Expression::NONE);
    tz_dd.set_selected(tz_idx);

    let status_lbl = Label::new(None);
    status_lbl.set_halign(Align::Start);
    status_lbl.set_margin_top(6);

    let st_tz = status_lbl.clone();
    tz_dd.connect_selected_notify(move |dd| {
        if let Some(&tz) = tz_list.get(dd.selected() as usize) {
            match run_cmd_status("timedatectl", &["set-timezone", tz]) {
                Ok(_) => {
                    st_tz.remove_css_class("eon-status-err");
                    st_tz.add_css_class("eon-status-ok");
                    st_tz.set_text(&format!("Timezone set to {tz}."));
                }
                Err(_) => {
                    st_tz.remove_css_class("eon-status-ok");
                    st_tz.add_css_class("eon-status-err");
                    st_tz.set_text(&format!(
                        "Timezone change ({tz}) requires active timedated service."
                    ));
                }
            }
        }
    });

    let rows = vec![
        make_row_with_widget("Current Local Time", None, &clock_pill),
        make_switch_row("24-Hour Clock", None, clock_fmt != "12h", |is_24| {
            gsettings_set(
                "org.gnome.desktop.interface",
                "clock-format",
                if is_24 { "'24h'" } else { "'12h'" },
            );
        }),
        make_switch_row("Show Seconds", None, show_sec, |on| {
            gsettings_set(
                "org.gnome.desktop.interface",
                "clock-show-seconds",
                if on { "true" } else { "false" },
            );
        }),
        make_row_with_widget("Time Zone", Some(&format!("Active: {cur_tz}")), &tz_dd),
    ];

    page.append(&make_card(rows));
    page.append(&status_lbl);
    page
}

fn read_os_name() -> String {
    if let Ok(raw) = fs::read_to_string("/etc/os-release") {
        for line in raw.lines() {
            if let Some(val) = line.strip_prefix("PRETTY_NAME=") {
                let clean = val.trim().trim_matches('"');
                if !clean.is_empty() && !clean.to_ascii_lowercase().starts_with("alpine") {
                    return clean.to_string();
                }
            }
        }
    }
    "NeoTV (Alpine Linux 3.25)".to_string()
}

fn read_cpu_model() -> String {
    if let Ok(raw) = fs::read_to_string("/proc/cpuinfo") {
        let mut model = String::new();
        let mut cores = 0usize;
        for line in raw.lines() {
            if line.starts_with("model name")
                && let Some((_, v)) = line.split_once(':')
            {
                if model.is_empty() {
                    model = v.trim().to_string();
                }
                cores += 1;
            }
        }
        if !model.is_empty() {
            return format!("{model} ({cores} threads)");
        }
    }
    "Unknown CPU".to_string()
}

fn read_memory_gb() -> String {
    if let Ok(raw) = fs::read_to_string("/proc/meminfo") {
        for line in raw.lines() {
            if line.starts_with("MemTotal:")
                && let Some(kb) = line.split_whitespace().nth(1).and_then(|s| s.parse::<f64>().ok())
            {
                return format!("{:.1} GiB", kb / (1024.0 * 1024.0));
            }
        }
    }
    "Unknown".to_string()
}

fn read_df_summary(path: &str) -> Option<String> {
    let s = run_cmd("df", &["-h", path])?;
    let line = s.lines().nth(1)?;
    let p: Vec<&str> = line.split_whitespace().collect();
    if p.len() >= 5 {
        Some(format!("{} used of {} ({})", p[2], p[1], p[4]))
    } else {
        None
    }
}

fn find_media_storage() -> Option<(PathBuf, String)> {
    for base in ["/mnt", "/media", "/run/media"] {
        let Ok(entries) = fs::read_dir(base) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            for mdir in ["Media", "media"] {
                let candidate = p.join(mdir);
                if candidate.is_dir()
                    && let Some(usage) = read_df_summary(&candidate.to_string_lossy())
                {
                    return Some((candidate, usage));
                }
            }
            if base == "/run/media"
                && let Ok(sub) = fs::read_dir(&p)
            {
                for mount in sub.flatten() {
                    let mp = mount.path();
                    for mdir in ["Media", "media"] {
                        let candidate = mp.join(mdir);
                        if candidate.is_dir()
                            && let Some(usage) = read_df_summary(&candidate.to_string_lossy())
                        {
                            return Some((candidate, usage));
                        }
                    }
                }
            }
        }
    }
    None
}

fn is_ukrainian() -> bool {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
        .is_some_and(|v| v.to_ascii_lowercase().starts_with("uk"))
}

fn read_last_ota_sync(uk: bool) -> String {
    if let Ok(raw) = fs::read_to_string("/var/lib/neotv-update/state") {
        for line in raw.lines() {
            if let Some(val) = line.strip_prefix("NEOTV_LAST_SYNC=") {
                let clean = val.trim().trim_matches('\'').trim_matches('"');
                if !clean.is_empty() && clean != "unknown" {
                    return clean.replace('T', " ").trim_end_matches('Z').to_string();
                }
            }
        }
    }
    if uk {
        "Автоматичне OTA увімкнено".to_string()
    } else {
        "Automatic OTA enabled".to_string()
    }
}

pub fn build_system_panel() -> GtkBox {
    let page = make_page_container();
    let uk = is_ukrainian();

    // GitHub OTA + Alpine System Updates
    page.append(&make_group_title(if uk { "Оновлення системи" } else { "System Updates" }));
    let last_sync = read_last_ota_sync(uk);
    let ota_status = Label::new(None);
    ota_status.set_halign(Align::Start);
    ota_status.set_margin_top(4);
    ota_status.set_wrap(true);
    ota_status.set_visible(false);

    let check_btn = Button::with_label(if uk {
        "Перевірити оновлення"
    } else {
        "Check for Updates"
    });
    check_btn.add_css_class("eon-btn-primary");

    let btn_c = check_btn.clone();
    let st_c = ota_status.clone();
    check_btn.connect_clicked(move |_| {
        btn_c.set_sensitive(false);
        st_c.set_visible(true);
        st_c.remove_css_class("eon-status-err");
        st_c.add_css_class("eon-status-ok");
        st_c.set_text(if uk {
            "Перевірка оновлень на GitHub..."
        } else {
            "Checking GitHub for updates..."
        });

        let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
        std::thread::spawn(move || {
            let bin = ["/usr/bin/neotv-update", "/workspace/scripts/neotv-update.sh"]
                .into_iter()
                .find(|p| std::path::Path::new(p).is_file())
                .unwrap_or("neotv-update");
            let res = run_cmd_status(bin, &["--check"]);
            let _ = tx.send(res);
        });

        let btn_r = btn_c.clone();
        let st_r = st_c.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
            match rx.try_recv() {
                Ok(Ok(msg)) => {
                    btn_r.set_sensitive(true);
                    st_r.remove_css_class("eon-status-err");
                    st_r.add_css_class("eon-status-ok");
                    st_r.set_text(if msg.is_empty() {
                        if uk {
                            "Система актуальна."
                        } else {
                            "System is up to date."
                        }
                    } else {
                        &msg
                    });
                    glib::ControlFlow::Break
                }
                Ok(Err(err)) => {
                    btn_r.set_sensitive(true);
                    st_r.remove_css_class("eon-status-ok");
                    st_r.add_css_class("eon-status-err");
                    st_r.set_text(&err);
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    btn_r.set_sensitive(true);
                    glib::ControlFlow::Break
                }
            }
        });
    });

    let upd_box = GtkBox::new(Orientation::Horizontal, 10);
    upd_box.append(&check_btn);
    page.append(&make_card(vec![
        make_info_row(if uk { "Остання синхронізація" } else { "Last Sync" }, &last_sync),
        make_row_with_widget(
            if uk { "NeoTV GitHub OTA" } else { "NeoTV GitHub OTA" },
            Some(if uk {
                "Автоматичне оновлення оболонки, конфігів та пакунків Alpine"
            } else {
                "Automatic background updates for shell, configs, and Alpine packages"
            }),
            &upd_box,
        ),
    ]));
    page.append(&ota_status);

    page.append(&make_group_title("About This Device"));
    let os_name = read_os_name();
    let kernel = run_cmd("uname", &["-sr"])
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "Linux".to_string());
    let cpu = read_cpu_model();
    let mem = read_memory_gb();
    let disk = read_df_summary("/").unwrap_or_else(|| "Unknown".to_string());

    let mut rows = vec![
        make_info_row("Operating System", &os_name),
        make_info_row("Desktop Environment", "NeoTV Shell (Wayland / labwc)"),
        make_info_row("Kernel", &kernel),
        make_info_row("Processor", &cpu),
        make_info_row("Memory", &mem),
        make_info_row("Storage (/)", &disk),
    ];

    if let Some((media_path, usage)) = find_media_storage() {
        rows.push(make_info_row(
            "Media Storage",
            &format!("{} — {usage}", media_path.display()),
        ));
    }

    page.append(&make_card(rows));
    page
}
