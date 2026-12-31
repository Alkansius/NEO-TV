//! Remote-navigable frosted-glass Power Menu popover anchored above the XMB Power icon
//! (with downward chevron `⌄`), or below it when the XMB bar is raised,
//! plus a centered shutdown confirmation dialog with large Yes/No buttons.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Button, GestureClick, Image, Label, Orientation, Revealer, RevealerTransitionType,
};
use neotv_core::i18n::{Lang, pick};
use neotv_core::telemetry;

const POWER_MENU_WIDTH_EST: i32 = 236;

struct PowerRow {
    btn: Button,
    action: fn(),
    needs_confirm: bool,
}

#[derive(Clone)]
pub struct PowerMenuBox {
    revealer: Revealer,
    arrow_up: Label,
    arrow_down: Label,
    rows: Rc<Vec<PowerRow>>,
    focused_idx: Rc<Cell<usize>>,
    confirm_revealer: Revealer,
    confirm_no_btn: Button,
    confirm_yes_btn: Button,
    confirm_yes_focused: Rc<Cell<bool>>,
    confirm_gen: Rc<Cell<u64>>,
}

impl PowerMenuBox {
    pub fn new(lang: Lang) -> Self {
        let arrow_up = Label::new(Some("⌃"));
        arrow_up.add_css_class("neotv-ctx-arrow");
        arrow_up.set_halign(Align::Start);
        arrow_up.set_visible(false);

        let container = gtk4::Box::new(Orientation::Vertical, 4);
        container.add_css_class("neotv-power-menu");
        container.set_halign(Align::Start);
        container.set_valign(Align::Start);

        let arrow_down = Label::new(Some("⌄"));
        arrow_down.add_css_class("neotv-ctx-arrow");
        arrow_down.set_halign(Align::Start);

        let wrap = gtk4::Box::new(Orientation::Vertical, 2);
        wrap.add_css_class("neotv-ctx-wrap");
        wrap.set_halign(Align::Start);
        wrap.set_valign(Align::Start);
        wrap.append(&arrow_up);
        wrap.append(&container);
        wrap.append(&arrow_down);

        let revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::Crossfade)
            .transition_duration(160)
            .reveal_child(false)
            .halign(Align::Start)
            .valign(Align::End)
            .margin_start(360)
            .margin_bottom(108)
            .child(&wrap)
            .build();

        let specs: [(&str, &str, bool, bool, fn()); 4] = [
            (
                "system-shutdown-symbolic",
                pick(lang, "Power Off", "Вимкнути", "Wyłącz", "Ausschalten", "Éteindre"),
                true,
                true,
                telemetry::run_power_shutdown,
            ),
            (
                "system-reboot-symbolic",
                pick(
                    lang,
                    "Restart",
                    "Перезавантажити",
                    "Uruchom ponownie",
                    "Neustart",
                    "Redémarrer",
                ),
                false,
                false,
                telemetry::run_power_reboot,
            ),
            (
                "weather-clear-night-symbolic",
                pick(lang, "Suspend", "Сон", "Uśpij", "Bereitschaft", "Mettre en veille"),
                false,
                false,
                telemetry::run_power_suspend,
            ),
            (
                "system-log-out-symbolic",
                pick(lang, "Log Out", "Вийти", "Wyloguj", "Abmelden", "Se déconnecter"),
                false,
                false,
                telemetry::run_power_logout,
            ),
        ];

        let mut rows = Vec::with_capacity(specs.len());
        for (icon_name, text, danger, needs_confirm, action) in specs {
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

            rows.push(PowerRow {
                btn,
                action,
                needs_confirm,
            });
        }

        for (i, row) in rows.iter().enumerate() {
            if i == 2 {
                let sep = gtk4::Separator::new(Orientation::Horizontal);
                sep.add_css_class("neotv-menu-sep");
                container.append(&sep);
            }
            container.append(&row.btn);
        }

        // Centered shutdown confirmation dialog overlay
        let confirm_icon = Image::from_icon_name("system-shutdown-symbolic");
        confirm_icon.set_pixel_size(46);
        confirm_icon.set_halign(Align::Center);
        confirm_icon.add_css_class("neotv-confirm-icon");

        let confirm_title = Label::new(Some(pick(
            lang,
            "Power Off System?",
            "Вимкнути систему?",
            "Wyłączyć system?",
            "System ausschalten?",
            "Éteindre le système ?",
        )));
        confirm_title.set_halign(Align::Center);
        confirm_title.add_css_class("neotv-confirm-title");

        let confirm_sub = Label::new(Some(pick(
            lang,
            "Are you sure you want to shut down NeoTV?",
            "Ви впевнені, що хочете вимкнути NeoTV?",
            "Czy na pewno chcesz wyłączyć NeoTV?",
            "Möchten Sie NeoTV wirklich ausschalten?",
            "Voulez-vous vraiment éteindre NeoTV ?",
        )));
        confirm_sub.set_halign(Align::Center);
        confirm_sub.set_wrap(true);
        confirm_sub.add_css_class("neotv-confirm-sub");

        let confirm_no_btn = Button::builder()
            .label(pick(lang, "No", "Ні", "Nie", "Nein", "Non"))
            .has_frame(false)
            .can_focus(false)
            .build();
        confirm_no_btn.add_css_class("neotv-confirm-btn");
        confirm_no_btn.add_css_class("is-cancel");

        let confirm_yes_btn = Button::builder()
            .label(pick(lang, "Yes", "Так", "Tak", "Ja", "Oui"))
            .has_frame(false)
            .can_focus(false)
            .build();
        confirm_yes_btn.add_css_class("neotv-confirm-btn");
        confirm_yes_btn.add_css_class("is-danger");

        let btn_row = gtk4::Box::new(Orientation::Horizontal, 18);
        btn_row.set_halign(Align::Center);
        btn_row.set_homogeneous(true);
        btn_row.set_margin_top(10);
        btn_row.append(&confirm_no_btn);
        btn_row.append(&confirm_yes_btn);

        let card = gtk4::Box::new(Orientation::Vertical, 14);
        card.add_css_class("neotv-confirm-card");
        card.set_halign(Align::Center);
        card.set_valign(Align::Center);
        card.append(&confirm_icon);
        card.append(&confirm_title);
        card.append(&confirm_sub);
        card.append(&btn_row);

        let card_click = GestureClick::new();
        card_click.set_button(1);
        card_click.connect_pressed(|gesture, _, _, _| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
        });
        card.add_controller(card_click);

        let backdrop = gtk4::Box::new(Orientation::Vertical, 0);
        backdrop.add_css_class("neotv-confirm-backdrop");
        backdrop.set_hexpand(true);
        backdrop.set_vexpand(true);
        backdrop.set_halign(Align::Fill);
        backdrop.set_valign(Align::Fill);

        let center_wrap = gtk4::Box::new(Orientation::Vertical, 0);
        center_wrap.set_hexpand(true);
        center_wrap.set_vexpand(true);
        center_wrap.set_halign(Align::Center);
        center_wrap.set_valign(Align::Center);
        center_wrap.append(&card);
        backdrop.append(&center_wrap);

        let confirm_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::Crossfade)
            .transition_duration(180)
            .reveal_child(false)
            .visible(false)
            .can_target(false)
            .hexpand(true)
            .vexpand(true)
            .halign(Align::Fill)
            .valign(Align::Fill)
            .child(&backdrop)
            .build();

        confirm_revealer.connect_child_revealed_notify(|rev| {
            if !rev.is_child_revealed() && !rev.reveals_child() {
                rev.set_visible(false);
            }
        });

        let rows_rc = Rc::new(rows);
        let focused_idx = Rc::new(Cell::new(0));
        let confirm_yes_focused = Rc::new(Cell::new(false));
        let confirm_gen = Rc::new(Cell::new(0u64));

        let menu = Self {
            revealer,
            arrow_up,
            arrow_down,
            rows: rows_rc,
            focused_idx,
            confirm_revealer,
            confirm_no_btn,
            confirm_yes_btn,
            confirm_yes_focused,
            confirm_gen,
        };
        apply_focus(&menu.rows, 0);
        apply_confirm_focus(&menu.confirm_no_btn, &menu.confirm_yes_btn, false);

        for row in menu.rows.iter() {
            let menu_c = menu.clone();
            let action = row.action;
            let needs_confirm = row.needs_confirm;
            row.btn.connect_clicked(move |_| {
                menu_c.revealer.set_reveal_child(false);
                if needs_confirm {
                    menu_c.open_confirm();
                } else {
                    action();
                }
            });
        }

        let bd_click = GestureClick::new();
        bd_click.set_button(1);
        let menu_bd = menu.clone();
        bd_click.connect_pressed(move |_, _, _, _| {
            menu_bd.close_confirm();
        });
        backdrop.add_controller(bd_click);

        let menu_no = menu.clone();
        menu.confirm_no_btn.connect_clicked(move |_| {
            menu_no.close_confirm();
        });

        let menu_yes = menu.clone();
        menu.confirm_yes_btn.connect_clicked(move |_| {
            menu_yes.close_confirm();
            telemetry::run_power_shutdown();
        });

        menu
    }

    pub fn widget(&self) -> &Revealer {
        &self.revealer
    }

    pub fn confirm_widget(&self) -> &Revealer {
        &self.confirm_revealer
    }

    pub fn is_revealed(&self) -> bool {
        self.revealer.reveals_child()
    }

    pub fn is_confirm_open(&self) -> bool {
        self.confirm_revealer.reveals_child()
    }

    pub fn open_at_x(&self, anchor_center_x: i32, screen_w: i32) {
        self.close_confirm();
        self.focused_idx.set(0);
        apply_focus(&self.rows, 0);
        let max_start = (screen_w - POWER_MENU_WIDTH_EST - 16).max(16);
        let start_x = (anchor_center_x - POWER_MENU_WIDTH_EST / 2).clamp(16, max_start);
        let chevron_x = (anchor_center_x - start_x - 8).clamp(18, POWER_MENU_WIDTH_EST - 30);
        self.arrow_up.set_visible(false);
        self.arrow_down.set_visible(true);
        self.arrow_down.set_margin_start(chevron_x);
        self.revealer.set_valign(Align::End);
        self.revealer.set_margin_start(start_x);
        self.revealer.set_margin_top(0);
        self.revealer.set_margin_bottom(108);
        self.revealer.set_reveal_child(true);
    }

    pub fn open_below_bar(&self, anchor_center_x: i32, screen_w: i32, top_y: i32) {
        self.close_confirm();
        self.focused_idx.set(0);
        apply_focus(&self.rows, 0);
        let max_start = (screen_w - POWER_MENU_WIDTH_EST - 16).max(16);
        let start_x = (anchor_center_x - POWER_MENU_WIDTH_EST / 2).clamp(16, max_start);
        let chevron_x = (anchor_center_x - start_x - 8).clamp(18, POWER_MENU_WIDTH_EST - 30);
        self.arrow_down.set_visible(false);
        self.arrow_up.set_visible(true);
        self.arrow_up.set_margin_start(chevron_x);
        self.revealer.set_valign(Align::Start);
        self.revealer.set_margin_start(start_x);
        self.revealer.set_margin_bottom(0);
        self.revealer.set_margin_top(top_y.max(24));
        self.revealer.set_reveal_child(true);
    }

    pub fn close(&self) {
        self.revealer.set_reveal_child(false);
        self.close_confirm();
    }

    pub fn open_confirm(&self) {
        self.revealer.set_reveal_child(false);
        self.confirm_gen.set(self.confirm_gen.get().wrapping_add(1));
        self.confirm_yes_focused.set(false);
        apply_confirm_focus(&self.confirm_no_btn, &self.confirm_yes_btn, false);
        self.confirm_revealer.set_visible(true);
        self.confirm_revealer.set_can_target(true);
        self.confirm_revealer.set_reveal_child(true);
    }

    pub fn close_confirm(&self) {
        if !self.confirm_revealer.is_visible() && !self.confirm_revealer.reveals_child() {
            return;
        }
        let ticket = self.confirm_gen.get().wrapping_add(1);
        self.confirm_gen.set(ticket);
        self.confirm_revealer.set_can_target(false);
        self.confirm_revealer.set_reveal_child(false);
        let gen_c = Rc::clone(&self.confirm_gen);
        let rev_c = self.confirm_revealer.clone();
        glib::timeout_add_local_once(Duration::from_millis(220), move || {
            if gen_c.get() == ticket && !rev_c.reveals_child() {
                rev_c.set_visible(false);
            }
        });
    }

    pub fn set_confirm_choice(&self, yes: bool) {
        self.confirm_yes_focused.set(yes);
        apply_confirm_focus(&self.confirm_no_btn, &self.confirm_yes_btn, yes);
    }

    pub fn toggle_confirm_choice(&self) {
        let next = !self.confirm_yes_focused.get();
        self.set_confirm_choice(next);
    }

    pub fn activate_confirm(&self) {
        let yes = self.confirm_yes_focused.get();
        self.close_confirm();
        if yes {
            telemetry::run_power_shutdown();
        }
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
            self.revealer.set_reveal_child(false);
            if row.needs_confirm {
                self.open_confirm();
            } else {
                (row.action)();
            }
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

fn apply_confirm_focus(no_btn: &Button, yes_btn: &Button, yes_focused: bool) {
    if yes_focused {
        no_btn.remove_css_class("is-focused");
        yes_btn.add_css_class("is-focused");
    } else {
        yes_btn.remove_css_class("is-focused");
        no_btn.add_css_class("is-focused");
    }
}
