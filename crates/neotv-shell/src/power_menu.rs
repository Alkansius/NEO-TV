//! Remote-navigable frosted-glass Power Menu popover anchored beside the NeoTV dock Power button.

use std::cell::Cell;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Align, Button, EventControllerMotion, Image, Label, Orientation, Revealer,
    RevealerTransitionType,
};
use neotv_core::telemetry;

fn is_ukrainian() -> bool {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_ascii_lowercase().starts_with("uk");
            }
        }
    }
    false
}

struct PowerRow {
    btn: Button,
    action: fn(),
}

#[derive(Clone)]
pub struct PowerMenuBox {
    revealer: Revealer,
    rows: Rc<Vec<PowerRow>>,
    focused_idx: Rc<Cell<usize>>,
}

impl PowerMenuBox {
    pub fn new(margin_top: i32) -> Self {
        let uk = is_ukrainian();
        let container = gtk4::Box::new(Orientation::Vertical, 4);
        container.add_css_class("neotv-power-menu");
        container.set_halign(Align::Start);
        container.set_valign(Align::Start);

        let revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideRight)
            .transition_duration(180)
            .reveal_child(false)
            .halign(Align::Start)
            .valign(Align::Start)
            .margin_start(98)
            .margin_top(margin_top)
            .child(&container)
            .build();

        let specs: [(&str, &str, bool, fn()); 4] = [
            (
                "system-shutdown-symbolic",
                if uk { "Вимкнути" } else { "Power Off" },
                true,
                telemetry::run_power_shutdown,
            ),
            (
                "system-reboot-symbolic",
                if uk {
                    "Перезавантажити"
                } else {
                    "Restart"
                },
                false,
                telemetry::run_power_reboot,
            ),
            (
                "weather-clear-night-symbolic",
                if uk { "Сон" } else { "Suspend" },
                false,
                telemetry::run_power_suspend,
            ),
            (
                "system-log-out-symbolic",
                if uk { "Вийти" } else { "Log Out" },
                false,
                telemetry::run_power_logout,
            ),
        ];

        let mut rows = Vec::with_capacity(specs.len());
        for (icon_name, text, danger, action) in specs {
            let icon = Image::from_icon_name(icon_name);
            icon.set_pixel_size(18);
            icon.add_css_class("neotv-power-item-icon");

            let label = Label::new(Some(text));
            label.set_halign(Align::Start);
            label.set_hexpand(true);
            label.set_ellipsize(gtk4::pango::EllipsizeMode::End);

            let row_box = gtk4::Box::new(Orientation::Horizontal, 12);
            row_box.append(&icon);
            row_box.append(&label);

            let btn = Button::builder()
                .child(&row_box)
                .has_frame(false)
                .can_focus(false)
                .build();
            btn.add_css_class("neotv-power-item");
            if danger {
                btn.add_css_class("is-danger");
            }

            rows.push(PowerRow { btn, action });
        }

        for (i, row) in rows.iter().enumerate() {
            if i == 2 {
                let sep = gtk4::Separator::new(Orientation::Horizontal);
                sep.add_css_class("neotv-menu-sep");
                container.append(&sep);
            }
            container.append(&row.btn);
        }

        let rows_rc = Rc::new(rows);
        let focused_idx = Rc::new(Cell::new(0));

        for (idx, row) in rows_rc.iter().enumerate() {
            let rev_c = revealer.clone();
            let action = row.action;
            row.btn.connect_clicked(move |_| {
                rev_c.set_reveal_child(false);
                action();
            });

            let motion = EventControllerMotion::new();
            let rows_m = rows_rc.clone();
            let focused_m = focused_idx.clone();
            motion.connect_enter(move |_, _, _| {
                focused_m.set(idx);
                apply_focus(&rows_m, idx);
            });
            row.btn.add_controller(motion);
        }

        let menu = Self {
            revealer,
            rows: rows_rc,
            focused_idx,
        };
        apply_focus(&menu.rows, 0);
        menu
    }

    pub fn widget(&self) -> &Revealer {
        &self.revealer
    }

    pub fn is_revealed(&self) -> bool {
        self.revealer.reveals_child()
    }

    pub fn open(&self) {
        self.focused_idx.set(0);
        apply_focus(&self.rows, 0);
        self.revealer.set_reveal_child(true);
    }

    pub fn close(&self) {
        self.revealer.set_reveal_child(false);
    }

    pub fn move_focus(&self, delta: i32) {
        let len = self.rows.len() as i32;
        if len == 0 {
            return;
        }
        let cur = self.focused_idx.get() as i32;
        let next = (cur + delta).rem_euclid(len) as usize;
        self.focused_idx.set(next);
        apply_focus(&self.rows, next);
    }

    pub fn activate_focused(&self) {
        let idx = self.focused_idx.get();
        if let Some(row) = self.rows.get(idx) {
            self.close();
            (row.action)();
        }
    }
}

fn apply_focus(rows: &[PowerRow], focused: usize) {
    for (i, row) in rows.iter().enumerate() {
        if i == focused {
            row.btn.add_css_class("is-focused");
        } else {
            row.btn.remove_css_class("is-focused");
        }
    }
}
