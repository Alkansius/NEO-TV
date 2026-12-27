//! Remote-navigable + mouse-clickable dark-glass context menu anchored beside the NeoTV dock.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Align, Button, EventControllerMotion, Label, Orientation, Revealer, RevealerTransitionType,
};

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
    panel: gtk4::Box,
    rows: Rc<RefCell<Vec<MenuRow>>>,
    focused_idx: Rc<Cell<usize>>,
}

impl DockContextMenu {
    pub fn new() -> Self {
        let arrow = Label::new(Some("‹"));
        arrow.add_css_class("neotv-ctx-arrow");
        arrow.set_valign(Align::Start);
        arrow.set_margin_top(16);

        let panel = gtk4::Box::new(Orientation::Vertical, 2);
        panel.add_css_class("neotv-ctx-menu");
        panel.set_valign(Align::Start);

        let wrap = gtk4::Box::new(Orientation::Horizontal, 4);
        wrap.add_css_class("neotv-ctx-wrap");
        wrap.set_halign(Align::Start);
        wrap.set_valign(Align::Start);
        wrap.append(&arrow);
        wrap.append(&panel);

        let revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::Crossfade)
            .transition_duration(140)
            .reveal_child(false)
            .halign(Align::Start)
            .valign(Align::Start)
            .margin_start(86)
            .margin_top(120)
            .child(&wrap)
            .build();

        Self {
            revealer,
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

    pub fn open_at(&self, margin_top: i32, items: Vec<ContextMenuAction>) {
        while let Some(child) = self.panel.first_child() {
            self.panel.remove(&child);
        }
        self.rows.borrow_mut().clear();

        let rev_c = self.revealer.clone();
        let rows_rc = self.rows.clone();
        let focused_rc = self.focused_idx.clone();

        for (idx, item) in items.into_iter().enumerate() {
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

            let motion = EventControllerMotion::new();
            let rows_m = rows_rc.clone();
            let focused_m = focused_rc.clone();
            motion.connect_enter(move |_, _, _| {
                focused_m.set(idx);
                apply_focus(&rows_m.borrow(), idx);
            });
            btn.add_controller(motion);

            self.panel.append(&btn);
            self.rows.borrow_mut().push(MenuRow { btn, action: act });
        }

        self.focused_idx.set(0);
        apply_focus(&self.rows.borrow(), 0);
        self.revealer.set_margin_top(margin_top.max(24));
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
