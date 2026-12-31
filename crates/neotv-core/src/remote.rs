//! Remote-first cursor auto-hide helper for NeoTV GTK4 windows.
//!
//! Keeps the pointer cursor hidden by default so the TV remote drives the UI cleanly.
//! A deliberate mouse move (>18 px delta) temporarily restores the default cursor for
//! 3 seconds; any key press from the remote hides it immediately again.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gtk4::gdk::{Cursor, Key};
use gtk4::glib;
use gtk4::glib::translate::IntoGlib;
use gtk4::prelude::*;
use gtk4::{EventControllerKey, EventControllerMotion, PropagationPhase};

const SHOW_DELTA_PX: f64 = 18.0;
const AUTO_HIDE_SECS: u64 = 3;

/// Normalize TV-remote / BLE HOGP keysyms (DNA Hubi BT, Samsung Tizen Smart Remote, etc.)
/// into standard GTK navigation keys used across all NeoTV apps.
pub fn normalize_remote_key(key: Key) -> Key {
    let raw: u32 = key.into_glib();
    match raw {
        0x1008_1160 | 0x1008_1161 => return Key::Return, // XF86OK / XF86Select
        _ => {}
    }
    match key {
        Key::Select | Key::SelectButton | Key::Execute => Key::Return,
        Key::MenuKB | Key::MenuPB | Key::ContextMenu => Key::Menu,
        Key::Cancel | Key::BackForward => Key::Back,
        Key::HomePage => Key::Home,
        other => other,
    }
}

pub fn install_remote_first_cursor(window: &impl IsA<gtk4::Widget>) {
    let widget = window.as_ref();
    let hidden_cursor = Cursor::from_name("none", None);
    widget.set_cursor(hidden_cursor.as_ref());

    let cursor_gen = Rc::new(Cell::new(0u64));
    let last_pos: Rc<Cell<Option<(f64, f64)>>> = Rc::new(Cell::new(None));

    // Any key press hides the cursor immediately and invalidates pending timers.
    let key_ctrl = EventControllerKey::new();
    key_ctrl.set_propagation_phase(PropagationPhase::Capture);
    {
        let w = widget.clone();
        let hidden = hidden_cursor.clone();
        let gen_rc = cursor_gen.clone();
        key_ctrl.connect_key_pressed(move |_, _, _, _| {
            gen_rc.set(gen_rc.get().wrapping_add(1));
            w.set_cursor(hidden.as_ref());
            glib::Propagation::Proceed
        });
    }
    widget.add_controller(key_ctrl);

    // Only deliberate mouse motion (>18 px from the previous recorded position) reveals the cursor.
    let motion_ctrl = EventControllerMotion::new();
    motion_ctrl.set_propagation_phase(PropagationPhase::Capture);
    {
        let w = widget.clone();
        let hidden = hidden_cursor;
        let gen_rc = cursor_gen;
        let last_pos_c = last_pos;
        motion_ctrl.connect_motion(move |_, x, y| {
            let prev = last_pos_c.get();
            last_pos_c.set(Some((x, y)));
            let Some((px, py)) = prev else {
                // Ignore the initial synthetic position report on window map/enter.
                return;
            };
            if (x - px).hypot(y - py) <= SHOW_DELTA_PX {
                return;
            }
            w.set_cursor(None::<&Cursor>);
            let ticket = gen_rc.get().wrapping_add(1);
            gen_rc.set(ticket);

            let w_t = w.clone();
            let hidden_t = hidden.clone();
            let gen_t = gen_rc.clone();
            glib::timeout_add_local_once(Duration::from_secs(AUTO_HIDE_SECS), move || {
                if gen_t.get() == ticket {
                    w_t.set_cursor(hidden_t.as_ref());
                }
            });
        });
    }
    widget.add_controller(motion_ctrl);
}
