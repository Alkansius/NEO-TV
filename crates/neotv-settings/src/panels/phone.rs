//! My Phone panel — EON Connect synchronization & playback remote for Sailfish OS smartphones.
//! Lives inside Settings only (no separate dialer icon on the NeoTV launcher dock).

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, Entry, Label, Orientation};
use serde_json::Value;

use crate::i18n::tr;
use super::{make_card, make_group_title, make_page_container, make_row_with_widget, make_switch_row};

fn read_connect_raw() -> Option<String> {
    let rt = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    let path = PathBuf::from(rt).join("eon-connect-state.json");
    fs::read_to_string(path).ok()
}

fn read_connect_snapshot() -> Option<Value> {
    let raw = read_connect_raw()?;
    serde_json::from_str(&raw).ok()
}

fn send_connect_ipc(cmd: &str) {
    neotv_core::ipc::send(neotv_core::ipc::SOCK_CONNECT, cmd);
}

fn v_str<'a>(v: &'a Value, key: &str, default: &'a str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or(default)
}

fn v_bool(v: &Value, key: &str, default: bool) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(default)
}

pub fn build_myphone_panel() -> GtkBox {
    let page = make_page_container();

    page.append(&make_group_title("My Phone — EON Connect (Sailfish OS)"));

    let snap_init = read_connect_snapshot();
    let pc_name = snap_init
        .as_ref()
        .map(|s| v_str(s, "device_name", "NeoTV").to_string())
        .unwrap_or_else(|| "NeoTV".to_string());
    let pc_sub = snap_init
        .as_ref()
        .map(|s| {
            format!(
                "Protocol eon-connect/1  •  Port {}  •  Key {}",
                s.get("tcp_port").and_then(Value::as_u64).unwrap_or(17171),
                v_str(s, "pubkey_short", "—")
            )
        })
        .unwrap_or_else(|| "Waiting for neotv-connect daemon...".to_string());

    let scan_btn = Button::with_label(tr("Scan Wi-Fi"));
    scan_btn.add_css_class("eon-btn-primary");
    let status_lbl = Label::new(None);
    status_lbl.add_css_class("eon-row-sub");
    status_lbl.set_halign(Align::Start);

    let ip_entry = Entry::builder()
        .placeholder_text(tr("Phone IP (e.g. 192.168.1.42)"))
        .width_chars(20)
        .build();
    ip_entry.add_css_class("eon-settings-search");
    let ip_btn = Button::with_label(tr("Connect"));
    ip_btn.add_css_class("eon-btn");
    let ip_box = GtkBox::new(Orientation::Horizontal, 8);
    ip_box.append(&ip_entry);
    ip_box.append(&ip_btn);

    let header_row = make_row_with_widget(&pc_name, Some(&pc_sub), &scan_btn);
    page.append(&make_card(vec![
        header_row,
        make_row_with_widget(
            "Connect by IP",
            Some("Direct encrypted connection if UDP discovery is blocked"),
            &ip_box,
        ),
    ]));
    page.append(&status_lbl);

    page.append(&make_group_title("Sailfish OS Devices"));
    let devices_container = GtkBox::new(Orientation::Vertical, 10);
    page.append(&devices_container);

    let devices_ref = devices_container.clone();
    let status_ref = status_lbl.clone();
    let last_raw: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let last_raw_c = Rc::clone(&last_raw);
    let render_devices: Rc<dyn Fn(bool)> = Rc::new(move |force: bool| {
        let raw_opt = read_connect_raw();
        if !force && *last_raw_c.borrow() == raw_opt {
            return;
        }
        *last_raw_c.borrow_mut() = raw_opt.clone();
        while let Some(c) = devices_ref.first_child() {
            devices_ref.remove(&c);
        }
        let Some(snap) = raw_opt.as_deref().and_then(|r| serde_json::from_str::<Value>(r).ok()) else {
            let empty = Label::new(Some(
                "neotv-connect daemon is starting...",
            ));
            empty.add_css_class("eon-row-sub");
            empty.set_halign(Align::Start);
            devices_ref.append(&make_card(vec![make_row_with_widget(
                "Service offline",
                None,
                &empty,
            )]));
            return;
        };

        let empty_vec = Vec::new();
        let devices = snap
            .get("devices")
            .and_then(Value::as_array)
            .unwrap_or(&empty_vec);

        if devices.is_empty() {
            let hint = Label::new(Some(tr(
                "Open EON Connect on your Sailfish OS phone on the same Wi-Fi",
            )));
            hint.add_css_class("eon-pill-muted");
            devices_ref.append(&make_card(vec![make_row_with_widget(
                "No devices found yet",
                Some("Scanning local Wi-Fi on UDP 17170 / TCP 17171"),
                &hint,
            )]));
            return;
        }

        for dev in devices {
            let id = v_str(dev, "device_id", "").to_string();
            let name = v_str(dev, "device_name", "Sailfish Phone").to_string();
            let platform = v_str(dev, "platform", "sailfish");
            let ip = v_str(dev, "ip", "");
            let port = dev.get("tcp_port").and_then(Value::as_u64).unwrap_or(17171);
            let paired = v_bool(dev, "paired", false);
            let connected = v_bool(dev, "connected", false);
            let pending = v_bool(dev, "pending_pair", false);
            let pin = v_str(dev, "pin", "");
            let allow_media = v_bool(dev, "allow_media", true);
            let allow_clip = v_bool(dev, "allow_clipboard", true);

            let bat = dev
                .get("battery_pct")
                .and_then(Value::as_u64)
                .map(|p| format!("  •  {p}%"))
                .unwrap_or_default();
            let sub = format!("{platform}  •  {ip}:{port}{bat}");

            let badge = if pending {
                let l = Label::new(Some(&format!("PIN {pin}")));
                l.add_css_class("eon-pill-accent");
                l
            } else if connected {
                let l = Label::new(Some(tr("Connected")));
                l.add_css_class("eon-pill-accent");
                l
            } else if paired {
                let l = Label::new(Some(tr("Paired (Offline)")));
                l.add_css_class("eon-pill-muted");
                l
            } else {
                let l = Label::new(Some(tr("Available")));
                l.add_css_class("eon-pill-muted");
                l
            };

            let mut rows = vec![make_row_with_widget(&name, Some(&sub), &badge)];
            let actions = GtkBox::new(Orientation::Horizontal, 8);
            actions.set_halign(Align::End);

            if pending {
                let accept_btn = Button::with_label(&format!("Accept (PIN {pin})"));
                accept_btn.add_css_class("eon-btn-primary");
                let id_a = id.clone();
                accept_btn.connect_clicked(move |_| {
                    send_connect_ipc(&format!("accept:{id_a}"));
                });
                let reject_btn = Button::with_label(tr("Reject"));
                reject_btn.add_css_class("eon-btn");
                let id_r = id.clone();
                reject_btn.connect_clicked(move |_| {
                    send_connect_ipc(&format!("reject:{id_r}"));
                });
                actions.append(&reject_btn);
                actions.append(&accept_btn);
                rows.push(make_row_with_widget(
                    "Pairing Request",
                    Some("Verify the 6-digit PIN matches your Sailfish OS phone"),
                    &actions,
                ));
            } else if !paired {
                let pair_btn = Button::with_label(tr("Pair Device"));
                pair_btn.add_css_class("eon-btn-primary");
                let id_p = id.clone();
                let st_p = status_ref.clone();
                pair_btn.connect_clicked(move |_| {
                    send_connect_ipc(&format!("pair:{id_p}"));
                    st_p.set_text(
                        "Pairing request sent — confirm the 6-digit PIN on your phone.",
                    );
                });
                actions.append(&pair_btn);
                rows.push(make_row_with_widget(
                    "Not paired",
                    Some("Encrypted X25519 + ChaCha20-Poly1305 session"),
                    &actions,
                ));
            } else {
                let ping_btn = Button::with_label(tr("Ping"));
                ping_btn.add_css_class("eon-btn");
                ping_btn.set_sensitive(connected);
                let id_pg = id.clone();
                ping_btn.connect_clicked(move |_| {
                    send_connect_ipc(&format!("ping:{id_pg}"));
                });

                let unpair_btn = Button::with_label(tr("Unpair"));
                unpair_btn.add_css_class("eon-btn");
                let id_u = id.clone();
                unpair_btn.connect_clicked(move |_| {
                    send_connect_ipc(&format!("unpair:{id_u}"));
                });
                actions.append(&ping_btn);
                actions.append(&unpair_btn);
                rows.push(make_row_with_widget("Actions", None, &actions));

                let id_m = id.clone();
                rows.push(make_switch_row(
                    "Media & Volume Remote",
                    Some("Allow phone to control NeoTV Music, Video, and volume"),
                    allow_media,
                    move |on| {
                        send_connect_ipc(&format!("perm:{id_m}:media:{}", usize::from(on)));
                    },
                ));

                let id_c = id;
                rows.push(make_switch_row(
                    "Shared Clipboard",
                    Some("Sync copied text between NeoTV and Sailfish OS"),
                    allow_clip,
                    move |on| {
                        send_connect_ipc(&format!("perm:{id_c}:clipboard:{}", usize::from(on)));
                    },
                ));
            }

            devices_ref.append(&make_card(rows));
        }
    });

    {
        let render_scan = Rc::clone(&render_devices);
        let st_scan = status_lbl.clone();
        scan_btn.connect_clicked(move |_| {
            send_connect_ipc("scan");
            st_scan.set_text("Broadcasted LAN discovery beacon on UDP 17170...");
            let r = Rc::clone(&render_scan);
            glib::timeout_add_local_once(std::time::Duration::from_millis(600), move || r(true));
        });
    }

    {
        let ip_e = ip_entry.clone();
        let st_ip = status_lbl.clone();
        let render_ip = Rc::clone(&render_devices);
        ip_btn.connect_clicked(move |_| {
            let ip = ip_e.text().trim().to_string();
            if !ip.is_empty() {
                send_connect_ipc(&format!("connect_ip:{ip}:17171"));
                st_ip.set_text(&format!("Connecting to {ip}:17171..."));
                let r = Rc::clone(&render_ip);
                glib::timeout_add_local_once(std::time::Duration::from_millis(900), move || r(true));
            }
        });
    }
    {
        let btn_act = ip_btn.clone();
        ip_entry.connect_activate(move |_| {
            btn_act.emit_clicked();
        });
    }

    render_devices(true);

    let page_weak = page.downgrade();
    let render_poll = Rc::clone(&render_devices);
    glib::timeout_add_seconds_local(2, move || {
        let Some(p) = page_weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if p.is_mapped() {
            render_poll(false);
        }
        glib::ControlFlow::Continue
    });

    page
}
