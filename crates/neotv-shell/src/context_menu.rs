//! Remote-navigable + mouse-clickable dark-glass context menu for the horizontal NeoTV XMB bar.
//! Opens **upward** above the focused icon (with a downward chevron `⌄`) when idle at the bottom,
//! or **downward** below the raised bar (with an upward chevron `⌃`) when expanded.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{Align, Button, Label, Orientation, Revealer, RevealerTransitionType};

const MENU_WIDTH_EST: i32 = 228;

pub struct ContextMenuAction {
    pub label_markup: String,
    pub action: Box<dyn Fn()>,
}

struct MenuRow {
    btn: Button,
    action: Rc<dyn Fn()>,
}

#[derive(Clone)]
pub struct DockContextMenu {
    revealer: Revealer,
    arrow_up: Label,
    arrow_down: Label,
    panel: gtk4::Box,
    rows: Rc<RefCell<Vec<MenuRow>>>,
    focused_idx: Rc<Cell<usize>>,
}

impl DockContextMenu {
    pub fn new() -> Self {
        let arrow_up = Label::new(Some("⌃"));
        arrow_up.add_css_class("neotv-ctx-arrow");
        arrow_up.set_halign(Align::Start);
        arrow_up.set_visible(false);

        let panel = gtk4::Box::new(Orientation::Vertical, 2);
        panel.add_css_class("neotv-ctx-menu");
        panel.set_halign(Align::Start);

        let arrow_down = Label::new(Some("⌄"));
        arrow_down.add_css_class("neotv-ctx-arrow");
        arrow_down.set_halign(Align::Start);

        let wrap = gtk4::Box::new(Orientation::Vertical, 2);
        wrap.add_css_class("neotv-ctx-wrap");
        wrap.set_halign(Align::Start);
        wrap.set_valign(Align::Start);
        wrap.append(&arrow_up);
        wrap.append(&panel);
        wrap.append(&arrow_down);

        let revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::Crossfade)
            .transition_duration(140)
            .reveal_child(false)
            .halign(Align::Start)
            .valign(Align::End)
            .margin_start(28)
            .margin_bottom(108)
            .child(&wrap)
            .build();

        Self {
            revealer,
            arrow_up,
            arrow_down,
            panel,
            rows: Rc::new(RefCell::new(Vec::new())),
            focused_idx: Rc::new(Cell::new(0)),
        }
    }

    pub fn widget(&self) -> &Revealer {
        &self.revealer
    }

    pub fn is_revealed(&self) -> bool {
        self.revealer.reveals_child()
    }

    fn populate(&self, items: Vec<ContextMenuAction>) {
        while let Some(child) = self.panel.first_child() {
            self.panel.remove(&child);
        }
        self.rows.borrow_mut().clear();

        let rev_c = self.revealer.clone();
        for item in items.into_iter() {
            let lbl = Label::new(None);
            lbl.set_markup(&item.label_markup);
            lbl.set_halign(Align::Start);
            lbl.set_hexpand(true);

            let btn = Button::builder()
                .child(&lbl)
                .has_frame(false)
                .can_focus(false)
                .build();
            btn.add_css_class("neotv-ctx-row");

            let act: Rc<dyn Fn()> = Rc::from(item.action);
            let act_click = act.clone();
            let rev_click = rev_c.clone();
            btn.connect_clicked(move |_| {
                rev_click.set_reveal_child(false);
                act_click();
            });

            self.panel.append(&btn);
            self.rows.borrow_mut().push(MenuRow { btn, action: act });
        }

        self.focused_idx.set(0);
        apply_focus(&self.rows.borrow(), 0);
    }

    pub fn open_above_bottom(
        &self,
        anchor_center_x: i32,
        screen_w: i32,
        items: Vec<ContextMenuAction>,
    ) {
        self.populate(items);
        let max_start = (screen_w - MENU_WIDTH_EST - 16).max(16);
        let start_x = (anchor_center_x - MENU_WIDTH_EST / 2).clamp(16, max_start);
        let chevron_x = (anchor_center_x - start_x - 8).clamp(18, MENU_WIDTH_EST - 30);
        self.arrow_up.set_visible(false);
        self.arrow_down.set_visible(true);
        self.arrow_down.set_margin_start(chevron_x);
        self.revealer.set_valign(Align::End);
        self.revealer.set_margin_start(start_x);
        self.revealer.set_margin_top(0);
        self.revealer.set_margin_bottom(108);
        self.revealer.set_reveal_child(true);
    }

    pub fn open_below_bar(
        &self,
        anchor_center_x: i32,
        screen_w: i32,
        top_y: i32,
        items: Vec<ContextMenuAction>,
    ) {
        self.populate(items);
        let max_start = (screen_w - MENU_WIDTH_EST - 16).max(16);
        let start_x = (anchor_center_x - MENU_WIDTH_EST / 2).clamp(16, max_start);
        let chevron_x = (anchor_center_x - start_x - 8).clamp(18, MENU_WIDTH_EST - 30);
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
    }

    pub fn move_focus(&self, delta: i32) {
        let len = self.rows.borrow().len() as i32;
        if len == 0 {
            return;
        }
        let cur = self.focused_idx.get() as i32;
        let next = (cur + delta).rem_euclid(len) as usize;
        self.focused_idx.set(next);
        apply_focus(&self.rows.borrow(), next);
    }

    pub fn activate_focused(&self) {
        let idx = self.focused_idx.get();
        let action = self.rows.borrow().get(idx).map(|r| r.action.clone());
        if let Some(act) = action {
            self.close();
            act();
        }
    }
}

fn apply_focus(rows: &[MenuRow], focused: usize) {
    for (i, row) in rows.iter().enumerate() {
        if i == focused {
            row.btn.add_css_class("is-focused");
        } else {
            row.btn.remove_css_class("is-focused");
        }
    }
}
