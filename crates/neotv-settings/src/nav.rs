//! Deterministic 2D TV-remote (D-pad) navigation engine for neotv-settings detail panels.
//!
//! Collects visible, sensitive, mapped interactive leaf widgets inside the active detail
//! container, clusters them into visual rows by Y-overlap, and handles Up/Down/Left/Right/
//! OK/Back/PageUp/PageDown cleanly across cards, separators, sliders, FlowBoxes, and popovers.

use std::cell::RefCell;
use std::rc::Rc;

use gtk4::gdk::{Key, ModifierType};
use gtk4::glib;
use gtk4::graphene::Rect;
use gtk4::prelude::*;
use gtk4::{
    Button, CheckButton, DropDown, Entry, PasswordEntry, Popover, Scale, ScrolledWindow, Switch,
    Widget,
};
use libadwaita as adw;

#[derive(Clone, Default)]
pub struct DetailNav {
    last_widget: Rc<RefCell<Option<Widget>>>,
    last_row: Rc<RefCell<Option<Widget>>>,
}

fn is_interactive_leaf(w: &Widget) -> bool {
    w.is::<DropDown>()
        || w.is::<Switch>()
        || w.is::<CheckButton>()
        || w.is::<Scale>()
        || w.is::<Entry>()
        || w.is::<PasswordEntry>()
        || w.is::<Button>()
}

fn collect_leaves_recursive(w: &Widget, root: &Widget, out: &mut Vec<(Widget, Rect)>) {
    if !w.is_visible() || !w.is_sensitive() || !w.is_mapped() {
        return;
    }
    if is_interactive_leaf(w) {
        if let Some(rect) = w.compute_bounds(root)
            && rect.width() > 0.0
            && rect.height() > 0.0
        {
            out.push((w.clone(), rect));
        }
        return;
    }
    let mut child = w.first_child();
    while let Some(c) = child {
        collect_leaves_recursive(&c, root, out);
        child = c.next_sibling();
    }
}

fn collect_rows(root: &Widget) -> Vec<Vec<(Widget, Rect)>> {
    let mut leaves = Vec::new();
    collect_leaves_recursive(root, root, &mut leaves);
    if leaves.is_empty() {
        return Vec::new();
    }

    leaves.sort_by(|(_, a), (_, b)| {
        let acy = a.y() + a.height() * 0.5;
        let bcy = b.y() + b.height() * 0.5;
        let acx = a.x() + a.width() * 0.5;
        let bcx = b.x() + b.width() * 0.5;
        acy.total_cmp(&bcy).then_with(|| acx.total_cmp(&bcx))
    });

    let mut rows: Vec<Vec<(Widget, Rect)>> = Vec::new();
    for item in leaves {
        let iy0 = item.1.y();
        let iy1 = iy0 + item.1.height();
        let icy = (iy0 + iy1) * 0.5;

        let mut join = false;
        if let Some(cur_row) = rows.last() {
            let mut min_y = f32::INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            let mut sum_cy = 0.0f32;
            for (_, r) in cur_row {
                min_y = min_y.min(r.y());
                max_y = max_y.max(r.y() + r.height());
                sum_cy += r.y() + r.height() * 0.5;
            }
            let row_cy = sum_cy / cur_row.len() as f32;
            let row_h = (max_y - min_y).max(0.0);
            let overlap = (max_y.min(iy1) - min_y.max(iy0)).max(0.0);
            let min_h = row_h.min(item.1.height()).max(1.0);
            if overlap >= min_h * 0.2 || (icy - row_cy).abs() <= 14.0 {
                join = true;
            }
        }

        if join {
            rows.last_mut().unwrap().push(item);
        } else {
            rows.push(vec![item]);
        }
    }

    for row in &mut rows {
        row.sort_by(|(_, a), (_, b)| a.x().total_cmp(&b.x()));
    }
    rows
}

fn first_interactive_widget(w: &Widget) -> Option<Widget> {
    if !w.is_visible() || !w.is_sensitive() {
        return None;
    }
    if is_interactive_leaf(w) {
        return Some(w.clone());
    }
    let mut child = w.first_child();
    while let Some(c) = child {
        if let Some(found) = first_interactive_widget(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

fn find_current_leaf(rows: &[Vec<(Widget, Rect)>], focus: &Widget) -> Option<(usize, usize)> {
    for (r_idx, row) in rows.iter().enumerate() {
        for (c_idx, (leaf, _)) in row.iter().enumerate() {
            if focus == leaf || focus.is_ancestor(leaf) {
                return Some((r_idx, c_idx));
            }
        }
    }
    None
}

fn closest_in_row(row: &[(Widget, Rect)], target_cx: f32) -> usize {
    let mut best_idx = 0usize;
    let mut best_dist = f32::INFINITY;
    for (idx, (_, rect)) in row.iter().enumerate() {
        let cx = rect.x() + rect.width() * 0.5;
        let dist = (cx - target_cx).abs();
        if dist < best_dist {
            best_dist = dist;
            best_idx = idx;
        }
    }
    best_idx
}

fn scroll_into_view(scroll: &ScrolledWindow, root: &Widget, target: &Widget, is_first_row: bool) {
    let adj = scroll.vadjustment();
    let page = adj.page_size();
    if page <= 0.0 {
        return;
    }
    let max_v = (adj.upper() - page).max(0.0);
    let Some(rect) = target.compute_bounds(root) else {
        return;
    };
    let y0 = rect.y() as f64;
    let y1 = (rect.y() + rect.height()) as f64;
    if is_first_row && y0 < page * 0.6 {
        adj.set_value(0.0);
    } else if y0 < adj.value() + 84.0 || y1 > adj.value() + page - 84.0 {
        let center = (y0 + y1) * 0.5;
        adj.set_value((center - page * 0.42).clamp(0.0, max_v));
    }
}

fn scroll_by(scroll: &ScrolledWindow, delta: f64) {
    let adj = scroll.vadjustment();
    let max_v = (adj.upper() - adj.page_size()).max(0.0);
    adj.set_value((adj.value() + delta).clamp(0.0, max_v));
}

fn is_text_editable(w: &Widget) -> bool {
    w.is::<gtk4::Text>()
        || w.is::<Entry>()
        || w.is::<PasswordEntry>()
        || w.ancestor(Entry::static_type()).is_some()
        || w.ancestor(PasswordEntry::static_type()).is_some()
}

fn step_scale(scale: &Scale, dir: f64) {
    let adj = scale.adjustment();
    let lower = adj.lower();
    let upper = adj.upper();
    let range = (upper - lower).max(0.0);
    let base_step = adj.step_increment();
    let step = if base_step >= range / 30.0 {
        base_step
    } else {
        (range / 20.0).max(base_step)
    };
    let next = (scale.value() + dir * step).clamp(lower, upper);
    scale.set_value(next);
}

fn activate_leaf(w: &Widget) {
    if let Some(b) = w.downcast_ref::<Button>() {
        b.emit_clicked();
    } else if let Some(s) = w.downcast_ref::<Switch>() {
        s.activate();
    } else if let Some(cb) = w.downcast_ref::<CheckButton>() {
        cb.set_active(!cb.is_active());
    } else if let Some(dd) = w.downcast_ref::<DropDown>() {
        dd.activate();
    } else if let Some(e) = w.downcast_ref::<Entry>() {
        e.emit_activate();
    } else if let Some(p) = w.downcast_ref::<PasswordEntry>() {
        p.emit_by_name::<()>("activate", &[]);
    }
}

impl DetailNav {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear_highlight(&self) {
        if let Some(prev) = self.last_widget.borrow_mut().take() {
            prev.remove_css_class("is-remote-focused");
        }
        if let Some(prev_row) = self.last_row.borrow_mut().take() {
            prev_row.remove_css_class("is-row-focused");
        }
    }

    pub fn apply_highlight(&self, root: &Widget, target: Option<&Widget>) {
        self.clear_highlight();
        let Some(w) = target else {
            return;
        };
        w.add_css_class("is-remote-focused");
        *self.last_widget.borrow_mut() = Some(w.clone());

        let mut cur = w.parent();
        while let Some(node) = cur {
            if node.has_css_class("eon-row") {
                node.add_css_class("is-row-focused");
                *self.last_row.borrow_mut() = Some(node);
                break;
            }
            if &node == root {
                break;
            }
            cur = node.parent();
        }
    }

    pub fn sync_from_window(&self, win: &adw::ApplicationWindow, root: &Widget) {
        let Some(focus) = GtkWindowExt::focus(win) else {
            self.clear_highlight();
            return;
        };
        if focus.ancestor(Popover::static_type()).is_some() {
            return;
        }
        let rows = collect_rows(root);
        if let Some((r, c)) = find_current_leaf(&rows, &focus) {
            self.apply_highlight(root, Some(&rows[r][c].0));
        } else {
            self.clear_highlight();
        }
    }

    pub fn focus_widget(
        &self,
        root: &Widget,
        scroll: &ScrolledWindow,
        w: &Widget,
        is_first_row: bool,
    ) {
        w.grab_focus();
        self.apply_highlight(root, Some(w));
        scroll_into_view(scroll, root, w, is_first_row);
    }

    pub fn focus_first(&self, root: &Widget, scroll: &ScrolledWindow) {
        scroll.vadjustment().set_value(0.0);
        let rows = collect_rows(root);
        if let Some((first, _)) = rows.first().and_then(|r| r.first()) {
            self.focus_widget(root, scroll, first, true);
        } else if let Some(first) = first_interactive_widget(root) {
            first.grab_focus();
            self.apply_highlight(root, Some(&first));
        } else {
            self.clear_highlight();
        }
    }

    pub fn handle_detail_key(
        &self,
        win: &adw::ApplicationWindow,
        root: &Widget,
        scroll: &ScrolledWindow,
        key: Key,
        mods: ModifierType,
        go_home: &dyn Fn(),
    ) -> glib::Propagation {
        let key = neotv_core::remote::normalize_remote_key(key);
        let win_focus = GtkWindowExt::focus(win);

        // 1. Open Popover guard (e.g., DropDown menu open)
        if let Some(popover) = win_focus
            .as_ref()
            .and_then(|f| f.ancestor(Popover::static_type()))
            .and_then(|p| p.downcast::<Popover>().ok())
        {
            match key {
                Key::Escape | Key::Back => {
                    popover.popdown();
                    return glib::Propagation::Stop;
                }
                Key::Select => {
                    if let Some(f) = win_focus {
                        f.activate();
                    }
                    return glib::Propagation::Stop;
                }
                _ => return glib::Propagation::Proceed,
            }
        }

        // 2. Detect text input focus
        let text_focused = win_focus.as_ref().is_some_and(is_text_editable);

        // 3. Back to Settings Home
        let go_back = key == Key::Escape
            || key == Key::Back
            || (key == Key::BackSpace && !text_focused)
            || (key == Key::Left && mods.contains(ModifierType::ALT_MASK));
        if go_back {
            go_home();
            return glib::Propagation::Stop;
        }

        // 4. Collect visual rows of interactive leaves
        let rows = collect_rows(root);
        if rows.is_empty() {
            return match key {
                Key::Up | Key::KP_Up | Key::Page_Up | Key::ChannelUp => {
                    scroll_by(scroll, -180.0);
                    glib::Propagation::Stop
                }
                Key::Down | Key::KP_Down | Key::Page_Down | Key::ChannelDown => {
                    scroll_by(scroll, 180.0);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            };
        }

        // 5. Recover cleanly if focus is missing or invalidated after an async rebuild
        let cur_pos = win_focus.as_ref().and_then(|f| find_current_leaf(&rows, f));
        let Some((r, c)) = cur_pos else {
            return match key {
                Key::Up | Key::KP_Up | Key::Left | Key::KP_Left => {
                    let last_r = rows.len() - 1;
                    if let Some((w, _)) = rows[last_r].last() {
                        self.focus_widget(root, scroll, w, last_r == 0);
                    }
                    glib::Propagation::Stop
                }
                Key::Down
                | Key::KP_Down
                | Key::Right
                | Key::KP_Right
                | Key::Return
                | Key::KP_Enter
                | Key::Select => {
                    if let Some((w, _)) = rows[0].first() {
                        self.focus_widget(root, scroll, w, true);
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            };
        };

        let (ref cur, ref cur_rect) = rows[r][c];
        let cur_cx = cur_rect.x() + cur_rect.width() * 0.5;

        match key {
            Key::Up | Key::KP_Up => {
                if r > 0 {
                    let next_r = r - 1;
                    let next_c = closest_in_row(&rows[next_r], cur_cx);
                    self.focus_widget(root, scroll, &rows[next_r][next_c].0, next_r == 0);
                } else if scroll.vadjustment().value() > 2.0 {
                    scroll_by(scroll, -180.0);
                } else {
                    let last_r = rows.len() - 1;
                    let next_c = closest_in_row(&rows[last_r], cur_cx);
                    self.focus_widget(root, scroll, &rows[last_r][next_c].0, last_r == 0);
                }
                glib::Propagation::Stop
            }
            Key::Down | Key::KP_Down => {
                if r + 1 < rows.len() {
                    let next_r = r + 1;
                    let next_c = closest_in_row(&rows[next_r], cur_cx);
                    self.focus_widget(root, scroll, &rows[next_r][next_c].0, false);
                } else {
                    let adj = scroll.vadjustment();
                    let max_v = (adj.upper() - adj.page_size()).max(0.0);
                    if adj.value() < max_v - 2.0 {
                        scroll_by(scroll, 180.0);
                    } else {
                        let next_c = closest_in_row(&rows[0], cur_cx);
                        self.focus_widget(root, scroll, &rows[0][next_c].0, true);
                    }
                }
                glib::Propagation::Stop
            }
            Key::Page_Up | Key::ChannelUp => {
                if r > 0 {
                    let next_r = r.saturating_sub(4);
                    let next_c = closest_in_row(&rows[next_r], cur_cx);
                    self.focus_widget(root, scroll, &rows[next_r][next_c].0, next_r == 0);
                } else {
                    scroll_by(scroll, -180.0);
                }
                glib::Propagation::Stop
            }
            Key::Page_Down | Key::ChannelDown => {
                if r + 1 < rows.len() {
                    let next_r = (r + 4).min(rows.len() - 1);
                    let next_c = closest_in_row(&rows[next_r], cur_cx);
                    self.focus_widget(root, scroll, &rows[next_r][next_c].0, false);
                } else {
                    scroll_by(scroll, 180.0);
                }
                glib::Propagation::Stop
            }
            Key::Left | Key::KP_Left => {
                if let Some(scale) = cur.downcast_ref::<Scale>() {
                    step_scale(scale, -1.0);
                    return glib::Propagation::Stop;
                }
                if let Some(e) = cur.downcast_ref::<Entry>() {
                    if e.position() > 0 {
                        return glib::Propagation::Proceed;
                    }
                    if c > 0 {
                        self.focus_widget(root, scroll, &rows[r][c - 1].0, r == 0);
                    }
                    return glib::Propagation::Stop;
                }
                if let Some(p) = cur.downcast_ref::<PasswordEntry>() {
                    if p.position() > 0 {
                        return glib::Propagation::Proceed;
                    }
                    if c > 0 {
                        self.focus_widget(root, scroll, &rows[r][c - 1].0, r == 0);
                    }
                    return glib::Propagation::Stop;
                }
                if rows[r].len() > 1 {
                    let next_c = (c + rows[r].len() - 1) % rows[r].len();
                    self.focus_widget(root, scroll, &rows[r][next_c].0, r == 0);
                } else if let Some(sw) = cur.downcast_ref::<Switch>()
                    && sw.is_active()
                {
                    sw.activate();
                }
                glib::Propagation::Stop
            }
            Key::Right | Key::KP_Right => {
                if let Some(scale) = cur.downcast_ref::<Scale>() {
                    step_scale(scale, 1.0);
                    return glib::Propagation::Stop;
                }
                if let Some(e) = cur.downcast_ref::<Entry>() {
                    if (e.position().max(0) as usize) < e.text().chars().count() {
                        return glib::Propagation::Proceed;
                    }
                    if c + 1 < rows[r].len() {
                        self.focus_widget(root, scroll, &rows[r][c + 1].0, r == 0);
                    }
                    return glib::Propagation::Stop;
                }
                if let Some(p) = cur.downcast_ref::<PasswordEntry>() {
                    if (p.position().max(0) as usize) < p.text().chars().count() {
                        return glib::Propagation::Proceed;
                    }
                    if c + 1 < rows[r].len() {
                        self.focus_widget(root, scroll, &rows[r][c + 1].0, r == 0);
                    }
                    return glib::Propagation::Stop;
                }
                if rows[r].len() > 1 {
                    let next_c = (c + 1) % rows[r].len();
                    self.focus_widget(root, scroll, &rows[r][next_c].0, r == 0);
                } else if let Some(sw) = cur.downcast_ref::<Switch>()
                    && !sw.is_active()
                {
                    sw.activate();
                }
                glib::Propagation::Stop
            }
            Key::Return | Key::KP_Enter | Key::Select => {
                activate_leaf(cur);
                glib::Propagation::Stop
            }
            Key::space if !text_focused => {
                activate_leaf(cur);
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    }
}
