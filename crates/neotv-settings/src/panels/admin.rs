use std::fs;
use std::path::{Path, PathBuf};

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, DropDown, Entry, Label, Orientation, StringList};
use serde_json::Value;

use crate::i18n::tr;
use super::{
    gsettings_get, gsettings_set, make_card, make_group_title, make_info_row, make_page_container,
    make_row_with_widget, make_switch_row, run_cmd, run_cmd_status, spawn_detached,
    xdg_config_home,
};

fn weather_conf_path() -> PathBuf {
    xdg_config_home().join("neotv").join("weather.conf")
}

fn read_saved_weather_city() -> String {
    let Ok(text) = fs::read_to_string(weather_conf_path()) else {
        return String::new();
    };
    for raw in text.lines() {
        if let Some((k, v)) = raw.trim().split_once('=')
            && k.trim() == "city"
        {
            return v.trim().to_string();
        }
    }
    String::new()
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn geocode_city_lookup(city: &str) -> Result<Option<(f64, f64, String, String)>, ()> {
    let url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=1&format=json",
        percent_encode(city)
    );
    let out = run_cmd("curl", &["-fsSL", "--max-time", "6", &url]).ok_or(())?;
    let v: Value = serde_json::from_str(&out).map_err(|_| ())?;
    let Some(first) = v
        .get("results")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    else {
        return Ok(None);
    };
    let la = first.get("latitude").and_then(Value::as_f64).ok_or(())?;
    let lo = first.get("longitude").and_then(Value::as_f64).ok_or(())?;
    let name = first
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(city)
        .to_string();
    let country = first
        .get("country")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(Some((la, lo, name, country)))
}

fn network_display_flag_path() -> PathBuf {
    xdg_config_home()
        .join("neotv")
        .join("network-display-enabled")
}

fn cast_status_path() -> PathBuf {
    let base = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let h = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
            PathBuf::from(h).join(".cache")
        });
    base.join("neotv").join("cast-status")
}

fn is_network_display_enabled() -> bool {
    if let Ok(raw) = fs::read_to_string(network_display_flag_path()) {
        return raw.trim() == "1";
    }
    false
}

fn set_network_display_enabled(enabled: bool) {
    let p = network_display_flag_path();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&p, if enabled { "1\n" } else { "0\n" });
    if enabled {
        let running = run_cmd("pgrep", &["-x", "neotv-cast"]).is_some_and(|s| !s.trim().is_empty());
        if !running {
            let bin = if Path::new("/usr/bin/neotv-cast").is_file() {
                "/usr/bin/neotv-cast"
            } else if Path::new("/workspace/build/bin/neotv-cast").is_file() {
                "/workspace/build/bin/neotv-cast"
            } else {
                "neotv-cast"
            };
            spawn_detached(bin, &[]);
        }
    } else {
        let _ = run_cmd_status("pkill", &["-TERM", "-x", "neotv-cast"]);
    }
}

fn is_support_active() -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 9095));
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(200)).is_ok()
}

fn read_lan_ip() -> Option<String> {
    if let Some(out) = run_cmd(
        "sh",
        &[
            "-c",
            "ip -4 route get 1.1.1.1 2>/dev/null | awk '{for(i=1;i<=NF;i++) if($i==\"src\"){print $(i+1); exit}}'",
        ],
    ) {
        let ip = out.trim();
        if !ip.is_empty() {
            return Some(ip.to_string());
        }
    }
    None
}

fn format_cast_status(enabled: bool) -> String {
    if !enabled {
        return tr("Disabled").to_string();
    }
    if let Ok(raw) = fs::read_to_string(cast_status_path()) {
        let s = raw.trim();
        if let Some(sender) = s.strip_prefix("casting:")
            && !sender.trim().is_empty()
        {
            return format!("Casting: {}", sender.trim());
        }
    }
    let ready = tr("Ready — select NeoTV in GNOME Network Displays on your PC");
    match read_lan_ip() {
        Some(ip) => format!("{ready} ({ip})"),
        None => ready.to_string(),
    }
}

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

    // Weather location override (optional manual city; blank = automatic IP geolocation)
    page.append(&make_group_title("Weather Location"));
    let city_entry = Entry::builder()
        .placeholder_text(tr("City name (blank = Auto)"))
        .hexpand(true)
        .width_chars(18)
        .build();
    city_entry.set_text(&read_saved_weather_city());

    let save_city_btn = Button::with_label(tr("Save"));
    save_city_btn.add_css_class("eon-btn-primary");
    let auto_city_btn = Button::with_label(tr("Auto"));
    auto_city_btn.add_css_class("eon-btn");

    let wx_status = Label::new(None);
    wx_status.set_halign(Align::Start);
    wx_status.set_margin_top(6);
    wx_status.set_visible(false);

    {
        let entry_c = city_entry.clone();
        let save_c = save_city_btn.clone();
        let st_c = wx_status.clone();
        save_city_btn.connect_clicked(move |_| {
            let query = entry_c.text().trim().to_string();
            if query.is_empty() {
                let _ = fs::remove_file(weather_conf_path());
                st_c.remove_css_class("eon-status-err");
                st_c.add_css_class("eon-status-ok");
                st_c.set_text(tr("Automatic IP location enabled."));
                st_c.set_visible(true);
                return;
            }
            save_c.set_sensitive(false);
            st_c.remove_css_class("eon-status-err");
            st_c.add_css_class("eon-status-ok");
            st_c.set_text(tr("Searching city…"));
            st_c.set_visible(true);

            let (tx, rx) = std::sync::mpsc::channel::<(bool, String)>();
            std::thread::spawn(move || match geocode_city_lookup(&query) {
                Ok(Some((la, lo, name, country))) => {
                    let p = weather_conf_path();
                    if let Some(parent) = p.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let _ = fs::write(&p, format!("city={name}\nlat={la:.4}\nlon={lo:.4}\n"));
                    let display = if country.is_empty() {
                        name
                    } else {
                        format!("{name}, {country}")
                    };
                    let _ = tx.send((false, display));
                }
                Ok(None) => {
                    let _ = tx.send((true, String::new()));
                }
                Err(()) => {
                    // Offline fallback: save raw city so neotv-shell resolves it once online.
                    let p = weather_conf_path();
                    if let Some(parent) = p.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let _ = fs::write(&p, format!("city={query}\n"));
                    let _ = tx.send((false, query));
                }
            });

            let save_r = save_c.clone();
            let st_r = st_c.clone();
            glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
                match rx.try_recv() {
                    Ok((is_err, msg)) => {
                        save_r.set_sensitive(true);
                        if is_err {
                            st_r.remove_css_class("eon-status-ok");
                            st_r.add_css_class("eon-status-err");
                            st_r.set_text(tr("City not found."));
                        } else {
                            st_r.remove_css_class("eon-status-err");
                            st_r.add_css_class("eon-status-ok");
                            st_r.set_text(&msg);
                        }
                        glib::ControlFlow::Break
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        save_r.set_sensitive(true);
                        glib::ControlFlow::Break
                    }
                }
            });
        });
    }
    {
        let entry_c = city_entry.clone();
        let st_c = wx_status.clone();
        auto_city_btn.connect_clicked(move |_| {
            let _ = fs::remove_file(weather_conf_path());
            entry_c.set_text("");
            st_c.remove_css_class("eon-status-err");
            st_c.add_css_class("eon-status-ok");
            st_c.set_text(tr("Automatic IP location enabled."));
            st_c.set_visible(true);
        });
    }

    {
        let save_act = save_city_btn.clone();
        city_entry.connect_activate(move |_| {
            save_act.emit_clicked();
        });
    }
    let wx_ctrl = GtkBox::new(Orientation::Horizontal, 8);
    wx_ctrl.append(&city_entry);
    wx_ctrl.append(&save_city_btn);
    wx_ctrl.append(&auto_city_btn);
    page.append(&make_card(vec![make_row_with_widget("City", None, &wx_ctrl)]));
    page.append(&wx_status);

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

fn read_last_ota_sync() -> String {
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
    tr("Automatic OTA enabled").to_string()
}

pub fn build_system_panel() -> GtkBox {
    let page = make_page_container();

    // Unified GitHub OTA + Alpine System Updates (check -> auto-download & install)
    page.append(&make_group_title("System Updates"));
    let last_sync = read_last_ota_sync();
    let last_sync_pill = Label::new(Some(&last_sync));
    last_sync_pill.add_css_class("eon-pill-muted");

    let ota_status = Label::new(None);
    ota_status.set_halign(Align::Start);
    ota_status.set_margin_top(4);
    ota_status.set_wrap(true);
    ota_status.set_visible(false);

    let update_btn = Button::with_label(tr("Update System"));
    update_btn.add_css_class("eon-btn-primary");

    let btn_c = update_btn.clone();
    let st_c = ota_status.clone();
    let sync_pill_c = last_sync_pill.clone();
    update_btn.connect_clicked(move |_| {
        btn_c.set_sensitive(false);
        st_c.set_visible(true);
        st_c.remove_css_class("eon-status-err");
        st_c.add_css_class("eon-status-ok");
        st_c.set_text(tr("Checking for updates…"));

        let msg_checking = tr("Checking for updates…").to_string();
        let msg_uptodate = tr("System is up to date.").to_string();
        let msg_installing = tr("Update found — downloading & installing…").to_string();
        let msg_updated = tr("System updated successfully.").to_string();

        let (tx, rx) = std::sync::mpsc::channel::<(bool, bool, String)>();
        std::thread::spawn(move || {
            let _ = tx.send((false, false, msg_checking));
            let bin = ["/usr/bin/neotv-update", "/workspace/scripts/neotv-update.sh"]
                .into_iter()
                .find(|p| Path::new(p).is_file())
                .unwrap_or("neotv-update");
            let check_res = run_cmd_status(bin, &["--check"]);
            let check_msg = match check_res {
                Ok(m) => m,
                Err(e) => {
                    let _ = tx.send((true, true, e));
                    return;
                }
            };
            if check_msg.contains("Up to date") {
                let _ = tx.send((true, false, msg_uptodate));
                return;
            }
            if check_msg.contains("unreachable") {
                let _ = tx.send((true, true, check_msg));
                return;
            }
            if !check_msg.contains("Update available") {
                let _ = tx.send((true, false, check_msg));
                return;
            }

            let _ = tx.send((false, false, msg_installing));
            let is_root = run_cmd("id", &["-u"]).is_some_and(|s| s.trim() == "0");
            let install_res = if is_root {
                run_cmd_status(bin, &[])
            } else {
                run_cmd_status("pkexec", &[bin])
            };
            match install_res {
                Ok(_) => {
                    let _ = tx.send((true, false, msg_updated));
                }
                Err(err) => {
                    let _ = tx.send((true, true, err));
                }
            }
        });

        let btn_r = btn_c.clone();
        let st_r = st_c.clone();
        let pill_r = sync_pill_c.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
            let mut finished = false;
            while let Ok((done, is_err, msg)) = rx.try_recv() {
                if is_err {
                    st_r.remove_css_class("eon-status-ok");
                    st_r.add_css_class("eon-status-err");
                } else {
                    st_r.remove_css_class("eon-status-err");
                    st_r.add_css_class("eon-status-ok");
                }
                st_r.set_text(&msg);
                if done {
                    btn_r.set_sensitive(true);
                    if !is_err {
                        pill_r.set_text(&read_last_ota_sync());
                    }
                    finished = true;
                }
            }
            if finished {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    });

    let upd_box = GtkBox::new(Orientation::Horizontal, 10);
    upd_box.append(&update_btn);
    page.append(&make_card(vec![
        make_row_with_widget("Last Sync", None, &last_sync_pill),
        make_row_with_widget(
            "NeoTV GitHub OTA",
            Some("Automatic background updates for shell, configs, and Alpine packages"),
            &upd_box,
        ),
    ]));
    page.append(&ota_status);

    // Wireless Display Receiver (GNOME Network Displays / MS-MICE)
    page.append(&make_group_title("Wireless Display (GNOME Cast)"));
    let cast_init = is_network_display_enabled()
        || run_cmd("pgrep", &["-x", "neotv-cast"]).is_some_and(|s| !s.trim().is_empty());
    let cast_status_lbl = Label::new(Some(&format_cast_status(cast_init)));
    cast_status_lbl.add_css_class("eon-row-sub");
    cast_status_lbl.set_halign(Align::Start);
    cast_status_lbl.set_wrap(true);
    let cast_status_row = make_row_with_widget("Status", None, &cast_status_lbl);

    let cast_st_c = cast_status_lbl.clone();
    let cast_switch_row = make_switch_row(
        "Network Display Receiver",
        Some("Receive screen casting from GNOME Network Displays over Wi-Fi / LAN (Miracast MICE)"),
        cast_init,
        move |on| {
            set_network_display_enabled(on);
            cast_st_c.set_text(&format_cast_status(on));
        },
    );
    page.append(&make_card(vec![cast_switch_row, cast_status_row]));

    // Read-only LAN Remote Support & Live Log Streamer
    page.append(&make_group_title("Remote Support"));
    let support_ok = is_support_active();
    let support_badge = Label::new(Some(if support_ok {
        tr("Active (Read-Only LAN)")
    } else {
        tr("Inactive")
    }));
    support_badge.add_css_class(if support_ok {
        "eon-pill-accent"
    } else {
        "eon-pill-muted"
    });
    let primary_url = match read_lan_ip() {
        Some(ip) => format!("http://{ip}:9095"),
        None => "http://neotv.local:9095".to_string(),
    };
    let support_url_lbl = Label::new(Some(&primary_url));
    support_url_lbl.add_css_class("eon-row-sub");
    support_url_lbl.set_selectable(true);
    page.append(&make_card(vec![
        make_row_with_widget("Status", None, &support_badge),
        make_row_with_widget(
            "Log Stream URL",
            Some("http://neotv.local:9095"),
            &support_url_lbl,
        ),
    ]));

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
