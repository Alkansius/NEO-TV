//! Top-centered horizontal volume pill OSD rendered on `Layer::Overlay`
//! so it floats cleanly above fullscreen players, browsers, and the shell.

use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk4::cairo;
use gtk4::gdk::Monitor;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, DrawingArea, Image, Label, Orientation, Revealer, RevealerTransitionType, Window};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use libadwaita as adw;

const REVEAL_MS: u32 = 200;
const AUTO_HIDE_MS: u64 = 2200;
const FALLBACK_HIDE_MS: u64 = 250;
const BAR_ANIM_MS: f64 = 140.0;

struct OsdBarState {
    current_level: f64,
    target_level: f64,
    anim_from: f64,
    anim_started: Instant,
    tick_active: bool,
    accent_rgb: (f64, f64, f64),
    muted: bool,
}

#[derive(Clone)]
pub struct VolumeOsd {
    window: Window,
    revealer: Revealer,
    pill: gtk4::Box,
    icon: Image,
    pct_label: Label,
    bar_area: DrawingArea,
    bar_state: Rc<RefCell<OsdBarState>>,
    hide_gen: Rc<Cell<u64>>,
    anim_gen: Rc<Cell<u64>>,
}

fn ease_out_cubic(t: f64) -> f64 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

fn draw_pill(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let r = (h * 0.5).min(w * 0.5);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI * 0.5, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI * 0.5);
    cr.arc(x + r, y + h - r, r, PI * 0.5, PI);
    cr.arc(x + r, y + r, r, PI, PI * 1.5);
    cr.close_path();
}

fn volume_icon_name(pct: u8, muted: bool) -> &'static str {
    if muted || pct == 0 {
        "audio-volume-muted-symbolic"
    } else if pct <= 33 {
        "audio-volume-low-symbolic"
    } else if pct <= 66 {
        "audio-volume-medium-symbolic"
    } else {
        "audio-volume-high-symbolic"
    }
}

impl VolumeOsd {
    pub fn new(app: &adw::Application, monitor: Option<&Monitor>) -> Self {
        let window = Window::builder()
            .application(app)
            .title("NeoTV Volume OSD")
            .decorated(false)
            .visible(false)
            .build();
        window.add_css_class("neotv-volume-osd-window");

        if gtk4_layer_shell::is_supported() {
            window.init_layer_shell();
            window.set_namespace(Some("neotv-volume-osd"));
            window.set_layer(Layer::Overlay);
            if let Some(mon) = monitor {
                window.set_monitor(Some(mon));
            }
            window.set_anchor(Edge::Top, true);
            window.set_margin(Edge::Top, 0);
            window.set_exclusive_zone(0);
            window.set_keyboard_mode(KeyboardMode::None);
        }

        let icon = Image::from_icon_name("audio-volume-high-symbolic");
        icon.set_pixel_size(24);
        icon.set_valign(Align::Center);
        icon.add_css_class("neotv-vol-icon");

        let bar_state = Rc::new(RefCell::new(OsdBarState {
            current_level: 0.0,
            target_level: 0.0,
            anim_from: 0.0,
            anim_started: Instant::now(),
            tick_active: false,
            accent_rgb: neotv_core::accent::current_accent().bright_rgb,
            muted: false,
        }));

        let bar_area = DrawingArea::builder()
            .content_width(230)
            .content_height(14)
            .build();
        bar_area.set_hexpand(true);
        bar_area.set_valign(Align::Center);
        bar_area.set_can_target(false);

        let bar_draw = Rc::clone(&bar_state);
        bar_area.set_draw_func(move |_area, cr, w, h| {
            if w <= 0 || h <= 0 {
                return;
            }
            let st = bar_draw.borrow();
            let wf = w as f64;
            let hf = h as f64;
            let track_h = 8.0_f64.min(hf);
            let track_y = (hf - track_h) * 0.5;

            cr.set_antialias(cairo::Antialias::Best);

            // Track background
            draw_pill(cr, 0.0, track_y, wf, track_h);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.20);
            let _ = cr.fill();

            // Active fill
            let level = st.current_level.clamp(0.0, 1.0);
            if level > 0.004 {
                let fill_w = (wf * level).max(track_h).min(wf);
                let (r, g, b) = if st.muted {
                    (0.973, 0.443, 0.443)
                } else {
                    st.accent_rgb
                };

                // Subtle glow stroke around active fill
                draw_pill(cr, 0.0, track_y, fill_w, track_h);
                cr.set_source_rgba(r, g, b, 0.28);
                cr.set_line_width(3.0);
                let _ = cr.stroke();

                draw_pill(cr, 0.0, track_y, fill_w, track_h);
                cr.set_source_rgba(r, g, b, 0.96);
                let _ = cr.fill();
            }
        });

        let pct_label = Label::new(Some("0%"));
        pct_label.add_css_class("neotv-vol-pct");
        pct_label.set_width_chars(4);
        pct_label.set_xalign(1.0);
        pct_label.set_valign(Align::Center);

        let pill = gtk4::Box::new(Orientation::Horizontal, 14);
        pill.add_css_class("neotv-vol-pill");
        pill.set_valign(Align::Center);
        pill.set_halign(Align::Center);
        pill.set_can_target(false);
        pill.append(&icon);
        pill.append(&bar_area);
        pill.append(&pct_label);

        let revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(REVEAL_MS)
            .reveal_child(false)
            .halign(Align::Center)
            .valign(Align::Start)
            .child(&pill)
            .build();
        revealer.set_can_target(false);

        let outer = gtk4::Box::new(Orientation::Vertical, 0);
        outer.add_css_class("neotv-vol-osd-outer");
        outer.set_halign(Align::Center);
        outer.set_valign(Align::Start);
        outer.set_can_target(false);
        outer.append(&revealer);
        window.set_child(Some(&outer));

        let win_hide = window.clone();
        revealer.connect_child_revealed_notify(move |rev| {
            if !rev.is_child_revealed() && !rev.reveals_child() {
                win_hide.set_visible(false);
            }
        });

        let bar_state_acc = Rc::clone(&bar_state);
        let bar_area_acc = bar_area.clone();
        neotv_core::accent::watch_accent(move |palette| {
            bar_state_acc.borrow_mut().accent_rgb = palette.bright_rgb;
            bar_area_acc.queue_draw();
        });

        Self {
            window,
            revealer,
            pill,
            icon,
            pct_label,
            bar_area,
            bar_state,
            hide_gen: Rc::new(Cell::new(0)),
            anim_gen: Rc::new(Cell::new(0)),
        }
    }

    pub fn show(&self, pct: u8, muted: bool) {
        let clamped_pct = pct.min(100);
        let target = if muted {
            0.0
        } else {
            f64::from(clamped_pct) / 100.0
        };

        self.icon.set_icon_name(Some(volume_icon_name(clamped_pct, muted)));
        self.pct_label.set_text(&format!("{clamped_pct}%"));
        if muted {
            self.pill.add_css_class("is-muted");
        } else {
            self.pill.remove_css_class("is-muted");
        }

        let need_tick = {
            let mut st = self.bar_state.borrow_mut();
            st.muted = muted;
            st.anim_from = st.current_level;
            st.target_level = target;
            st.anim_started = Instant::now();
            if (target - st.current_level).abs() <= 0.002 {
                st.current_level = target;
                false
            } else if st.tick_active {
                false
            } else {
                st.tick_active = true;
                true
            }
        };
        self.bar_area.queue_draw();

        if need_tick {
            let state_t = Rc::clone(&self.bar_state);
            let area_t = self.bar_area.clone();
            glib::timeout_add_local(Duration::from_millis(16), move || {
                let done = {
                    let mut st = state_t.borrow_mut();
                    let elapsed_ms = st.anim_started.elapsed().as_secs_f64() * 1000.0;
                    let raw = (elapsed_ms / BAR_ANIM_MS).clamp(0.0, 1.0);
                    let eased = ease_out_cubic(raw);
                    st.current_level = st.anim_from + (st.target_level - st.anim_from) * eased;
                    if raw >= 1.0 {
                        st.current_level = st.target_level;
                        st.tick_active = false;
                        true
                    } else {
                        false
                    }
                };
                area_t.queue_draw();
                if done {
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            });
        }

        let anim_ticket = self.anim_gen.get().wrapping_add(1);
        self.anim_gen.set(anim_ticket);

        if gtk4_layer_shell::is_supported() {
            self.window.set_layer(Layer::Overlay);
        }

        if !self.window.is_visible() {
            self.revealer.set_transition_duration(0);
            self.revealer.set_reveal_child(false);
            self.revealer.set_transition_duration(REVEAL_MS);
            self.window.set_visible(true);
            self.window.present();

            let rev = self.revealer.clone();
            let anim_gen_c = Rc::clone(&self.anim_gen);
            let ticks = Cell::new(0u8);
            self.window.add_tick_callback(move |_, _| {
                if anim_gen_c.get() != anim_ticket {
                    return glib::ControlFlow::Break;
                }
                let n = ticks.get().saturating_add(1);
                ticks.set(n);
                if n >= 2 {
                    rev.set_reveal_child(true);
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            });
        } else {
            self.revealer.set_reveal_child(true);
        }

        let hide_ticket = self.hide_gen.get().wrapping_add(1);
        self.hide_gen.set(hide_ticket);
        let hide_gen_c = Rc::clone(&self.hide_gen);
        let rev_h = self.revealer.clone();
        let win_h = self.window.clone();
        glib::timeout_add_local_once(Duration::from_millis(AUTO_HIDE_MS), move || {
            if hide_gen_c.get() != hide_ticket {
                return;
            }
            rev_h.set_reveal_child(false);
            let hide_gen_fb = Rc::clone(&hide_gen_c);
            let rev_fb = rev_h.clone();
            let win_fb = win_h.clone();
            glib::timeout_add_local_once(Duration::from_millis(FALLBACK_HIDE_MS), move || {
                if hide_gen_fb.get() == hide_ticket && !rev_fb.reveals_child() {
                    win_fb.set_visible(false);
                }
            });
        });
    }
}
