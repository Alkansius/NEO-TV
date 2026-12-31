//! NeoTV Video — 10-foot Movies & Music Videos library + 3-state fullscreen player
//! with runtime-embedded `libmpv.so.2` (`GLArea`, Wayland + PipeWire + VA-API),
//! simplified 5-way remote control wheel, rounded-pill cyan seek bar, vertical poster,
//! auto-hiding OSD, and frosted-glass Settings panel.

mod mpv_embed;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use gtk4::gdk::{Key, Texture};
use gtk4::gio::prelude::FileExt;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Adjustment, Align, Button, ContentFit, Entry, EventControllerKey, FileDialog,
    GestureClick, Image, Justification, Label, ListBox, ListBoxRow, Orientation, Overlay, Overflow,
    Picture, PolicyType, Popover, PropagationPhase, Revealer, RevealerTransitionType, Scale,
    ScrolledWindow, SelectionMode, Stack, StackTransitionType, gio, pango,
};
use libadwaita as adw;
use libadwaita::prelude::AdwApplicationWindowExt;
use neotv_core::artist_backdrop::ArtistBackdrop;
use neotv_core::i18n::{Lang, current_lang, pick};
use neotv_core::telemetry;
use neotv_core::video_lib::{self, VideoItem, VideoKind, VideoLibrary, VideoRoot, VideoTab};
use neotv_core::video_meta::{self as metadata, VideoMetaKind};

use mpv_embed::VideoBackend;

const APP_ID: &str = "org.neotv.Video";
const VIDEO_CSS: &str = include_str!("../style.css");

const SPEED_STEPS: &[f64] = &[0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0];
const HWDEC_MODES: &[&str] = &["auto-safe", "vaapi", "no"];
const ASPECT_MODES: &[&str] = &["auto", "16:9", "21:9", "4:3"];
const SETTINGS_ROW_COUNT: usize = 7;
const OSD_AUTO_HIDE_SECS: u64 = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TvDrill {
    None,
    Seasons(usize),
    Episodes { series_idx: usize, season_idx: usize },
}

#[derive(Clone)]
enum TvRowAction {
    Series(usize),
    Season { series_idx: usize, season_idx: usize },
    Episode(usize),
}

struct AppState {
    library: VideoLibrary,
    tab_items: [Vec<usize>; 4],
    tab_focused: [usize; 4],
    tv_drill: TvDrill,
    tv_actions: Vec<TvRowAction>,
    active_tab: VideoTab,
    hwdec_idx: usize,
    aspect_idx: usize,
    speed_idx: usize,
    lang: Lang,
    settings_open: bool,
    settings_focused: usize,
    transient_msg: Option<(String, Instant)>,
    current_item: Option<VideoItem>,
    playback_queue: Vec<PathBuf>,
    playback_pos: usize,
    is_playing: bool,
}

impl AppState {
    fn active_row_count(&self) -> usize {
        if self.active_tab == VideoTab::TvShow {
            self.tv_actions.len()
        } else {
            self.tab_items[self.active_tab.index()].len()
        }
    }

    fn active_items(&self) -> &[usize] {
        &self.tab_items[self.active_tab.index()]
    }

    fn active_focused(&self) -> usize {
        self.tab_focused[self.active_tab.index()]
    }

    fn active_focused_mut(&mut self) -> &mut usize {
        let i = self.active_tab.index();
        &mut self.tab_focused[i]
    }
}

#[derive(Clone)]
struct SmoothScroller {
    adj: Adjustment,
    target: Rc<Cell<Option<f64>>>,
    running: Rc<Cell<bool>>,
}

impl SmoothScroller {
    fn new(adj: Adjustment) -> Self {
        Self {
            adj,
            target: Rc::new(Cell::new(None)),
            running: Rc::new(Cell::new(false)),
        }
    }

    fn reset(&self) {
        self.target.set(None);
        self.running.set(false);
        self.adj.set_value(0.0);
    }

    fn scroll_to(&self, raw_target: f64) {
        let max_val = (self.adj.upper() - self.adj.page_size()).max(0.0);
        let clamped = raw_target.clamp(0.0, max_val);
        self.target.set(Some(clamped));
        if self.running.get() {
            return;
        }
        self.running.set(true);
        let adj = self.adj.clone();
        let target = self.target.clone();
        let running = self.running.clone();
        glib::timeout_add_local(Duration::from_millis(16), move || {
            let Some(tgt) = target.get() else {
                running.set(false);
                return glib::ControlFlow::Break;
            };
            let max_v = (adj.upper() - adj.page_size()).max(0.0);
            let tgt = tgt.clamp(0.0, max_v);
            let cur = adj.value();
            let diff = tgt - cur;
            if diff.abs() < 0.75 {
                adj.set_value(tgt);
                target.set(None);
                running.set(false);
                return glib::ControlFlow::Break;
            }
            adj.set_value(cur + diff * 0.24);
            glib::ControlFlow::Continue
        });
    }
}

#[derive(Clone)]
struct GalleryLoader {
    backdrop: ArtistBackdrop,
    tx: mpsc::Sender<(u64, PathBuf, bool)>,
    generation: Rc<Cell<u64>>,
    current_key: Rc<RefCell<String>>,
}

impl GalleryLoader {
    fn new(backdrop: ArtistBackdrop) -> Self {
        let (tx, rx) = mpsc::channel::<(u64, PathBuf, bool)>();
        let generation = Rc::new(Cell::new(0u64));
        let first_for_ticket = Rc::new(Cell::new(0u64));
        let bd_c = backdrop.clone();
        let gen_c = generation.clone();
        glib::timeout_add_local(Duration::from_millis(120), move || {
            let cur_gen = gen_c.get();
            while let Ok((ticket, path, is_bd)) = rx.try_recv() {
                if ticket != cur_gen {
                    continue;
                }
                if first_for_ticket.get() != ticket {
                    first_for_ticket.set(ticket);
                    bd_c.set_first_photo(&path, is_bd);
                } else if is_bd {
                    bd_c.push_gallery_photo(&path);
                }
            }
            glib::ControlFlow::Continue
        });
        Self {
            backdrop,
            tx,
            generation,
            current_key: Rc::new(RefCell::new(String::new())),
        }
    }

    fn widget(&self) -> &ArtistBackdrop {
        &self.backdrop
    }

    fn request(
        &self,
        kind: VideoMetaKind,
        query_key: String,
        hint_year: Option<u32>,
        video_path: Option<PathBuf>,
        roots: Vec<PathBuf>,
    ) {
        let full_key = format!("{kind:?}:{query_key}:{hint_year:?}");
        if query_key.is_empty()
            || (*self.current_key.borrow() == full_key && self.backdrop.gallery_len() > 1)
        {
            return;
        }
        *self.current_key.borrow_mut() = full_key;
        let ticket = self.generation.get().wrapping_add(1);
        self.generation.set(ticket);

        let tx = self.tx.clone();
        let gen_c = self.generation.clone();
        glib::timeout_add_local_once(Duration::from_millis(120), move || {
            if gen_c.get() != ticket {
                return;
            }
            thread::Builder::new()
                .name("neotv-video-art".into())
                .spawn(move || {
                    metadata::resolve_video_gallery(
                        kind,
                        &query_key,
                        hint_year,
                        video_path.as_deref(),
                        &roots,
                        |path, is_bd| {
                            let _ = tx.send((ticket, path, is_bd));
                        },
                    );
                })
                .ok();
        });
    }
}

thread_local! {
    static POSTER_CACHE: RefCell<HashMap<(PathBuf, Option<std::time::SystemTime>, u64), Texture>> =
        RefCell::new(HashMap::new());
}

fn load_texture_cached(path: &Path) -> Option<Texture> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta.modified().ok();
    let len = meta.len();
    let key = (path.to_path_buf(), mtime, len);
    if let Some(tex) = POSTER_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Some(tex);
    }
    let tex = Texture::from_filename(path).ok()?;
    POSTER_CACHE.with(|c| {
        c.borrow_mut().insert(key, tex.clone());
    });
    Some(tex)
}

fn make_cover_picture(tex: &Texture, pw: i32, ph: i32) -> Picture {
    let pic = Picture::for_paintable(tex);
    pic.set_content_fit(ContentFit::Cover);
    pic.set_can_shrink(true);
    pic.set_size_request(pw, ph);
    pic.set_hexpand(true);
    pic.set_vexpand(true);
    pic.set_halign(Align::Fill);
    pic.set_valign(Align::Fill);
    pic
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn decode_cli_target(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("neotv-video://") {
        if let Some(q_idx) = rest.find('?') {
            for pair in rest[q_idx + 1..].split('&') {
                if let Some(val) = pair.strip_prefix("url=") {
                    return percent_decode(val);
                }
            }
        }
        return percent_decode(rest.trim_start_matches("play/").trim_start_matches('/'));
    }
    if let Some(path) = trimmed.strip_prefix("file://") {
        return percent_decode(path);
    }
    trimmed.to_string()
}

fn format_hms(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

fn format_speed(speed: f64) -> String {
    if (speed - speed.round()).abs() < 0.01 {
        format!("{:.1}×", speed)
    } else {
        format!("{:.2}×", speed)
    }
}

fn highlight_row(
    list: &ListBox,
    scroll: &ScrolledWindow,
    scroller: &SmoothScroller,
    focused: usize,
    center_scroll: bool,
) {
    let mut i = 0usize;
    let mut child = list.first_child();
    while let Some(node) = child {
        if let Some(row) = node.downcast_ref::<ListBoxRow>() {
            if i == focused {
                row.add_css_class("is-focused");
                if center_scroll
                    && let Some(bounds) = row.compute_bounds(list)
                {
                    let row_center = bounds.y() as f64 + bounds.height() as f64 * 0.5;
                    let target = row_center - scroll.vadjustment().page_size() * 0.45;
                    scroller.scroll_to(target);
                }
            } else {
                row.remove_css_class("is-focused");
            }
            i += 1;
        }
        child = node.next_sibling();
    }
}

fn publish_video_now_playing(state: &AppState) {
    if let Some(ref it) = state.current_item {
        let plain_roots: Vec<PathBuf> = state.library.roots.iter().map(|r| r.path.clone()).collect();
        let np = neotv_core::now_playing::NowPlayingState {
            kind: "video".to_string(),
            playing: state.is_playing,
            pid: std::process::id(),
            key: it.query_key.clone(),
            photo_dirs: metadata::video_photo_dirs(it.meta_kind(), &it.query_key, &plain_roots),
            fallback_image: it.poster_path.clone(),
        };
        neotv_core::now_playing::write_state(&np);
    } else {
        neotv_core::now_playing::clear_if_owner();
    }
}

fn update_backdrop(state: &AppState, gallery: &GalleryLoader) {
    let plain_roots: Vec<PathBuf> = state.library.roots.iter().map(|r| r.path.clone()).collect();
    if neotv_core::now_playing::sync_backdrop_enabled()
        && state.is_playing
        && let Some(ref it) = state.current_item
    {
        gallery.request(
            it.meta_kind(),
            it.query_key.clone(),
            it.hint_year,
            Some(it.path.clone()),
            plain_roots,
        );
        return;
    }
    if state.active_tab == VideoTab::TvShow {
        if let Some(act) = state.tv_actions.get(state.active_focused()) {
            match act {
                TvRowAction::Series(si) => {
                    if let Some(s) = state.library.tv_series.get(*si) {
                        gallery.request(
                            VideoMetaKind::TvShow,
                            s.query_key.clone(),
                            s.hint_year,
                            Some(s.folder_path.clone()),
                            plain_roots,
                        );
                    }
                }
                TvRowAction::Season { series_idx, .. } => {
                    if let Some(s) = state.library.tv_series.get(*series_idx) {
                        gallery.request(
                            VideoMetaKind::TvShow,
                            s.query_key.clone(),
                            s.hint_year,
                            Some(s.folder_path.clone()),
                            plain_roots,
                        );
                    }
                }
                TvRowAction::Episode(item_idx) => {
                    if let Some(item) = state.library.items.get(*item_idx) {
                        gallery.request(
                            item.meta_kind(),
                            item.query_key.clone(),
                            item.hint_year,
                            Some(item.path.clone()),
                            plain_roots,
                        );
                    }
                }
            }
        }
        return;
    }
    if let Some(&item_idx) = state.active_items().get(state.active_focused())
        && let Some(item) = state.library.items.get(item_idx)
    {
        gallery.request(
            item.meta_kind(),
            item.query_key.clone(),
            item.hint_year,
            Some(item.path.clone()),
            plain_roots,
        );
    }
}

fn pulse_wheel_btn(btn: &Button) {
    btn.add_css_class("is-pulse");
    let b = btn.clone();
    glib::timeout_add_local_once(Duration::from_millis(220), move || {
        b.remove_css_class("is-pulse");
    });
}

#[derive(Clone)]
struct PlayerUi {
    window: adw::ApplicationWindow,
    player_only: Rc<Cell<bool>>,
    stack: Stack,
    backend: VideoBackend,
    player_gallery: GalleryLoader,
    lib_gallery: GalleryLoader,
    osd_layer: Overlay,
    osd_visible: Rc<Cell<bool>>,
    last_osd_activity: Rc<Cell<Instant>>,
    btn_play: Button,
    btn_up: Button,
    btn_down: Button,
    btn_left: Button,
    btn_right: Button,
    osd_pill: Label,
    seek_scale: Scale,
    seek_updating: Rc<Cell<bool>>,
    poster_holder: gtk4::Box,
    settings_revealer: Revealer,
    settings_rows: Rc<Vec<gtk4::Box>>,
    settings_vals: Rc<Vec<Label>>,
}

impl PlayerUi {
    fn wake_osd(&self) {
        self.last_osd_activity.set(Instant::now());
        if !self.osd_visible.replace(true) {
            self.osd_layer.remove_css_class("is-hidden");
            self.osd_layer.set_can_target(true);
        }
    }

    fn hide_osd(&self) {
        if self.osd_visible.replace(false) {
            self.osd_layer.add_css_class("is-hidden");
            self.osd_layer.set_can_target(false);
        }
    }

    fn set_settings_open(&self, state: &Rc<RefCell<AppState>>, open: bool) {
        state.borrow_mut().settings_open = open;
        self.settings_revealer.set_reveal_child(open);
        self.wake_osd();
        self.refresh_settings(state);
    }

    fn refresh_settings(&self, state: &Rc<RefCell<AppState>>) {
        let snap = self.backend.poll_state();
        let (focused, hwdec_idx, aspect_idx, speed_idx, lang) = {
            let st = state.borrow();
            (
                st.settings_focused,
                st.hwdec_idx,
                st.aspect_idx,
                st.speed_idx,
                st.lang,
            )
        };
        for (i, row) in self.settings_rows.iter().enumerate() {
            if i == focused {
                row.add_css_class("is-focused");
            } else {
                row.remove_css_class("is-focused");
            }
        }
        let audio_lbl = match lang {
            Lang::Uk => format!("#{}", snap.aid.max(1)),
            Lang::Pl => format!("Ścieżka {}", snap.aid.max(1)),
            Lang::De => format!("Spur {}", snap.aid.max(1)),
            Lang::Fr => format!("Piste {}", snap.aid.max(1)),
            Lang::En => format!("Track {}", snap.aid.max(1)),
        };
        let sub_lbl = if snap.sid <= 0 {
            pick(lang, "Off", "Вимк.", "Wył.", "Aus", "Désact.").to_string()
        } else {
            format!("#{}", snap.sid)
        };
        let hw_lbl = HWDEC_MODES[hwdec_idx].to_string();
        let spd_lbl = format_speed(SPEED_STEPS[speed_idx]);
        let asp_lbl = match ASPECT_MODES[aspect_idx] {
            "auto" => pick(lang, "Auto", "Авто", "Auto", "Auto", "Auto"),
            other => other,
        }
        .to_string();

        self.settings_vals[0].set_text(&audio_lbl);
        self.settings_vals[1].set_text(&sub_lbl);
        self.settings_vals[2].set_text(&hw_lbl);
        self.settings_vals[3].set_text(&spd_lbl);
        self.settings_vals[4].set_text(&asp_lbl);
        self.settings_vals[5].set_text("›");
        self.settings_vals[6].set_text("‹");
    }

    fn set_transient(&self, state: &Rc<RefCell<AppState>>, msg: String) {
        state.borrow_mut().transient_msg = Some((msg, Instant::now()));
        self.refresh_hud(state);
    }

    fn refresh_hud(&self, state: &Rc<RefCell<AppState>>) {
        let snap = self.backend.poll_state();
        if self.backend.is_live() {
            let changed = {
                let mut st = state.borrow_mut();
                let want = !snap.paused;
                if st.current_item.is_some() && st.is_playing != want {
                    st.is_playing = want;
                    true
                } else {
                    false
                }
            };
            if changed {
                let st = state.borrow();
                publish_video_now_playing(&st);
                update_backdrop(&st, &self.lib_gallery);
            }
        }
        self.btn_play.set_icon_name(if snap.paused {
            "media-playback-start-symbolic"
        } else {
            "media-playback-pause-symbolic"
        });

        let frac = (snap.position / snap.duration.max(1.0)).clamp(0.0, 1.0);
        self.seek_updating.set(true);
        self.seek_scale.set_value(frac);
        self.seek_updating.set(false);

        let (lang, transient) = {
            let mut st = state.borrow_mut();
            let msg = match &st.transient_msg {
                Some((m, t)) if t.elapsed() < Duration::from_millis(1400) => Some(m.clone()),
                _ => {
                    st.transient_msg = None;
                    None
                }
            };
            (st.lang, msg)
        };

        let text = if let Some(msg) = transient {
            msg
        } else {
            let mut parts = vec![format!(
                "{} / {}",
                format_hms(snap.position),
                format_hms(snap.duration)
            )];
            if (snap.speed - 1.0).abs() > 0.01 {
                parts.push(format_speed(snap.speed));
            }
            if snap.paused {
                parts.push(
                    pick(lang, "Paused", "Пауза", "Pauza", "Pause", "Pause").to_string(),
                );
            } else if !self.backend.is_live() {
                parts.push(
                    pick(lang, "Preview", "Превʼю", "Podgląd", "Vorschau", "Aperçu").to_string(),
                );
            }
            parts.join("   •   ")
        };
        self.osd_pill.set_text(&text);
    }

    fn set_poster(&self, item: Option<&VideoItem>, fallback_title: &str) {
        while let Some(child) = self.poster_holder.first_child() {
            self.poster_holder.remove(&child);
        }
        if let Some(it) = item
            && let Some(ref pp) = it.poster_path
            && let Some(tex) = load_texture_cached(pp)
        {
            let pic = make_cover_picture(&tex, 166, 248);
            self.poster_holder.append(&pic);
            return;
        }
        let icon = Image::from_icon_name(if item.is_some_and(VideoItem::is_music_video) {
            "multimedia-audio-player"
        } else {
            "multimedia-video-player"
        });
        icon.set_pixel_size(52);
        icon.set_halign(Align::Center);
        icon.set_valign(Align::Center);
        icon.set_vexpand(true);
        icon.add_css_class("neotv-video-icon");

        let title = Label::new(Some(item.map_or(fallback_title, |i| i.title.as_str())));
        title.set_wrap(true);
        title.set_wrap_mode(pango::WrapMode::WordChar);
        title.set_lines(3);
        title.set_ellipsize(pango::EllipsizeMode::End);
        title.set_justify(Justification::Center);
        title.set_margin_bottom(18);
        title.add_css_class("neotv-player-poster-fallback-title");

        self.poster_holder.append(&icon);
        self.poster_holder.append(&title);
    }

    fn open_target(&self, state: &Rc<RefCell<AppState>>, target: &str, item: Option<&VideoItem>) {
        let plain_roots: Vec<PathBuf> = state
            .borrow()
            .library
            .roots
            .iter()
            .map(|r| r.path.clone())
            .collect();
        {
            let mut st = state.borrow_mut();
            st.current_item = item.cloned();
            st.is_playing = true;
        }
        if let Some(it) = item {
            self.player_gallery.request(
                it.meta_kind(),
                it.query_key.clone(),
                it.hint_year,
                Some(it.path.clone()),
                plain_roots,
            );
        }
        {
            let st = state.borrow();
            publish_video_now_playing(&st);
            update_backdrop(&st, &self.lib_gallery);
        }
        let fallback_title = item.map_or_else(
            || {
                Path::new(target)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("NeoTV Video")
                    .to_string()
            },
            |i| i.title.clone(),
        );
        self.set_poster(item, &fallback_title);

        let hw_mode = HWDEC_MODES[state.borrow().hwdec_idx];
        let asp_mode = ASPECT_MODES[state.borrow().aspect_idx];
        let speed = SPEED_STEPS[state.borrow().speed_idx];
        self.backend.set_hwdec(hw_mode);
        self.backend.set_aspect(asp_mode);
        self.backend.set_speed(speed);
        self.backend.load(target);

        self.set_settings_open(state, false);
        self.stack.set_visible_child_name("player");
        self.wake_osd();
        self.refresh_hud(state);
        self.refresh_settings(state);
    }

    fn close_player(&self, state: &Rc<RefCell<AppState>>) {
        self.backend.stop();
        {
            let mut st = state.borrow_mut();
            st.is_playing = false;
            st.current_item = None;
        }
        neotv_core::now_playing::clear_if_owner();
        if self.player_only.get() {
            self.window.close();
            return;
        }
        update_backdrop(&state.borrow(), &self.lib_gallery);
        self.set_settings_open(state, false);
        self.stack.set_visible_child_name("library");
        self.wake_osd();
    }

    fn step_speed(&self, state: &Rc<RefCell<AppState>>, delta: isize) {
        let speed = {
            let mut st = state.borrow_mut();
            let max = (SPEED_STEPS.len() - 1) as isize;
            let next = (st.speed_idx as isize + delta).clamp(0, max) as usize;
            st.speed_idx = next;
            SPEED_STEPS[next]
        };
        self.backend.set_speed(speed);
        pulse_wheel_btn(if delta < 0 {
            &self.btn_left
        } else {
            &self.btn_right
        });
        self.wake_osd();
        self.set_transient(state, format_speed(speed));
        self.refresh_settings(state);
    }

    fn skip_percent(&self, state: &Rc<RefCell<AppState>>, delta_pct: f64) {
        self.backend.seek_percent_rel(delta_pct);
        pulse_wheel_btn(if delta_pct >= 0.0 {
            &self.btn_up
        } else {
            &self.btn_down
        });
        self.wake_osd();
        let label = if delta_pct >= 0.0 {
            format!("+{delta_pct:.0}%")
        } else {
            format!("{delta_pct:.0}%")
        };
        self.set_transient(state, label);
    }

    fn toggle_pause(&self, state: &Rc<RefCell<AppState>>) {
        let paused = self.backend.toggle_pause();
        {
            let mut st = state.borrow_mut();
            st.is_playing = !paused;
        }
        {
            let st = state.borrow();
            publish_video_now_playing(&st);
            update_backdrop(&st, &self.lib_gallery);
        }
        pulse_wheel_btn(&self.btn_play);
        self.wake_osd();
        let lang = state.borrow().lang;
        self.set_transient(
            state,
            if paused {
                pick(lang, "Paused", "Пауза", "Pauza", "Pause", "Pause")
            } else {
                pick(
                    lang,
                    "Playing",
                    "Відтворення",
                    "Odtwarzanie",
                    "Wiedergabe",
                    "Lecture",
                )
            }
            .to_string(),
        );
    }

    fn switch_relative_video(&self, state: &Rc<RefCell<AppState>>, delta: isize) {
        let queued = {
            let mut st = state.borrow_mut();
            if !st.playback_queue.is_empty() {
                let len = st.playback_queue.len() as isize;
                let next_pos = (st.playback_pos as isize + delta).rem_euclid(len) as usize;
                st.playback_pos = next_pos;
                let next_path = st.playback_queue[next_pos].clone();
                let next_canon = fs::canonicalize(&next_path).unwrap_or_else(|_| next_path.clone());
                let matched = st
                    .library
                    .items
                    .iter()
                    .find(|it| {
                        fs::canonicalize(&it.path).unwrap_or_else(|_| it.path.clone()) == next_canon
                    })
                    .cloned();
                Some((next_path, matched))
            } else {
                None
            }
        };
        if let Some((path, item_opt)) = queued {
            let p_str = path.to_string_lossy().to_string();
            self.open_target(state, &p_str, item_opt.as_ref());
            return;
        }

        let next_item = {
            let mut st = state.borrow_mut();
            let ti = st.active_tab.index();
            let len = st.tab_items[ti].len();
            if len == 0 {
                return;
            }
            st.tab_focused[ti] =
                (st.tab_focused[ti] as isize + delta).rem_euclid(len as isize) as usize;
            let fi = st.tab_focused[ti];
            st.tab_items[ti]
                .get(fi)
                .and_then(|&i| st.library.items.get(i))
                .cloned()
        };
        if let Some(item) = next_item {
            let path = item.path.to_string_lossy().to_string();
            self.open_target(state, &path, Some(&item));
        }
    }

    fn activate_settings_row(&self, state: &Rc<RefCell<AppState>>, row: usize, dir: isize) {
        match row {
            0 => {
                self.backend.cycle_audio();
                self.refresh_settings(state);
            }
            1 => {
                self.backend.cycle_sub();
                self.refresh_settings(state);
            }
            2 => {
                let mode = {
                    let mut st = state.borrow_mut();
                    let len = HWDEC_MODES.len() as isize;
                    st.hwdec_idx = (st.hwdec_idx as isize + dir).rem_euclid(len) as usize;
                    HWDEC_MODES[st.hwdec_idx]
                };
                self.backend.set_hwdec(mode);
                self.refresh_settings(state);
            }
            3 => {
                self.step_speed(state, dir);
            }
            4 => {
                let asp = {
                    let mut st = state.borrow_mut();
                    let len = ASPECT_MODES.len() as isize;
                    st.aspect_idx = (st.aspect_idx as isize + dir).rem_euclid(len) as usize;
                    ASPECT_MODES[st.aspect_idx]
                };
                self.backend.set_aspect(asp);
                self.refresh_settings(state);
            }
            5 => {
                if dir >= 0 {
                    self.switch_relative_video(state, 1);
                } else {
                    self.switch_relative_video(state, -1);
                }
            }
            6 => {
                self.close_player(state);
            }
            _ => {}
        }
        self.wake_osd();
    }
}

#[derive(Clone)]
struct VideoTabPage {
    page_box: gtk4::Box,
    crumb_lbl: Label,
    scroll: ScrolledWindow,
    list: ListBox,
    scroller: SmoothScroller,
    empty_lbl: Label,
}

#[derive(Clone)]
struct UiCtx {
    cat_stack: Stack,
    tabs_row: gtk4::Box,
    pages: Rc<[VideoTabPage; 4]>,
    tab_btns: Rc<[Button; 4]>,
    gallery: GalleryLoader,
    player: PlayerUi,
}

impl UiCtx {
    fn active_page(&self, tab: VideoTab) -> &VideoTabPage {
        &self.pages[tab.index()]
    }
}

fn apply_video_tab_chrome(ui: &UiCtx, active_tab: VideoTab) {
    let active_idx = active_tab.index();
    for (i, btn) in ui.tab_btns.iter().enumerate() {
        if i == active_idx {
            btn.add_css_class("is-active");
        } else {
            btn.remove_css_class("is-active");
        }
    }
    for i in 0..4 {
        let cls = format!("is-tab-{i}");
        if i == active_idx {
            ui.tabs_row.add_css_class(&cls);
        } else {
            ui.tabs_row.remove_css_class(&cls);
        }
    }
}

fn switch_video_tab(
    state: &Rc<RefCell<AppState>>,
    ui: &UiCtx,
    new_tab: VideoTab,
    slide_left: bool,
) {
    {
        let mut st = state.borrow_mut();
        if st.active_tab == new_tab {
            return;
        }
        st.active_tab = new_tab;
    }
    apply_video_tab_chrome(ui, new_tab);
    ui.cat_stack.set_transition_type(if slide_left {
        StackTransitionType::SlideLeft
    } else {
        StackTransitionType::SlideRight
    });
    ui.cat_stack.set_visible_child_name(new_tab.stack_name());
    update_backdrop(&state.borrow(), &ui.gallery);
}

fn video_launch_path() -> PathBuf {
    let cache_base = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let h = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
            PathBuf::from(h).join(".cache")
        });
    cache_base.join("neotv").join("video-launch.json")
}

fn consume_shell_launch(state: &Rc<RefCell<AppState>>, player_ui: &PlayerUi) -> bool {
    let path = video_launch_path();
    let Ok(raw) = fs::read_to_string(&path) else {
        return false;
    };
    let _ = fs::remove_file(&path);
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let p_only = v
        .get("player_only")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let idx = v
        .get("index")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as usize;
    let paths: Vec<PathBuf> = v
        .get("paths")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(serde_json::Value::as_str)
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default();
    if paths.is_empty() {
        return false;
    }
    let pos = idx.min(paths.len() - 1);
    let target = paths[pos].clone();
    let target_canon = fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
    let matched = {
        let mut st = state.borrow_mut();
        st.playback_queue = paths;
        st.playback_pos = pos;
        st.library
            .items
            .iter()
            .find(|it| {
                fs::canonicalize(&it.path).unwrap_or_else(|_| it.path.clone()) == target_canon
            })
            .cloned()
    };
    player_ui.player_only.set(p_only);
    let t_str = target.to_string_lossy().to_string();
    player_ui.open_target(state, &t_str, matched.as_ref());
    true
}

fn tv_drill_back(state: &Rc<RefCell<AppState>>, ui: &UiCtx) -> bool {
    let next_drill = {
        let st = state.borrow();
        if st.active_tab != VideoTab::TvShow {
            return false;
        }
        match st.tv_drill {
            TvDrill::None => return false,
            TvDrill::Seasons(_) => TvDrill::None,
            TvDrill::Episodes { series_idx, .. } => {
                if st
                    .library
                    .tv_series
                    .get(series_idx)
                    .is_some_and(|s| s.is_single_level())
                {
                    TvDrill::None
                } else {
                    TvDrill::Seasons(series_idx)
                }
            }
        }
    };
    {
        let mut st = state.borrow_mut();
        st.tv_drill = next_drill;
        st.tab_focused[VideoTab::TvShow.index()] = 0;
    }
    rebuild_list(state, ui);
    true
}

fn activate_tv_row(state: &Rc<RefCell<AppState>>, ui: &UiCtx, vis_idx: usize) {
    let action = {
        let st = state.borrow();
        st.tv_actions.get(vis_idx).cloned()
    };
    let Some(act) = action else {
        return;
    };
    match act {
        TvRowAction::Series(series_idx) => {
            let single = state
                .borrow()
                .library
                .tv_series
                .get(series_idx)
                .is_some_and(|s| s.is_single_level());
            {
                let mut st = state.borrow_mut();
                st.tv_drill = if single {
                    TvDrill::Episodes {
                        series_idx,
                        season_idx: 0,
                    }
                } else {
                    TvDrill::Seasons(series_idx)
                };
                st.tab_focused[VideoTab::TvShow.index()] = 0;
            }
            rebuild_list(state, ui);
        }
        TvRowAction::Season {
            series_idx,
            season_idx,
        } => {
            {
                let mut st = state.borrow_mut();
                st.tv_drill = TvDrill::Episodes {
                    series_idx,
                    season_idx,
                };
                st.tab_focused[VideoTab::TvShow.index()] = 0;
            }
            rebuild_list(state, ui);
        }
        TvRowAction::Episode(item_idx) => {
            let (item_opt, queue, q_pos) = {
                let st = state.borrow();
                let item = st.library.items.get(item_idx).cloned();
                let (q, p) = match st.tv_drill {
                    TvDrill::Episodes {
                        series_idx,
                        season_idx,
                    } => {
                        if let Some(season) = st
                            .library
                            .tv_series
                            .get(series_idx)
                            .and_then(|s| s.seasons.get(season_idx))
                        {
                            let paths: Vec<PathBuf> = season
                                .episodes
                                .iter()
                                .filter_map(|&ei| st.library.items.get(ei).map(|i| i.path.clone()))
                                .collect();
                            let pos = season
                                .episodes
                                .iter()
                                .position(|&ei| ei == item_idx)
                                .unwrap_or(0);
                            (paths, pos)
                        } else {
                            (Vec::new(), 0)
                        }
                    }
                    _ => (Vec::new(), 0),
                };
                (item, q, p)
            };
            if let Some(item) = item_opt {
                {
                    let mut st = state.borrow_mut();
                    st.playback_queue = queue;
                    st.playback_pos = q_pos;
                }
                let target_p = item.path.to_string_lossy().to_string();
                ui.player.open_target(state, &target_p, Some(&item));
            }
        }
    }
}

fn make_tv_row_widget(
    poster_path: Option<&Path>,
    pw: i32,
    ph: i32,
    icon_name: &str,
    title_text: &str,
    subtitle_text: Option<&str>,
) -> ListBoxRow {
    let poster_box = gtk4::Box::new(Orientation::Vertical, 0);
    poster_box.set_size_request(pw, ph);
    poster_box.set_halign(Align::Center);
    poster_box.set_valign(Align::Center);
    poster_box.set_hexpand(false);
    poster_box.set_vexpand(false);
    poster_box.set_overflow(Overflow::Hidden);
    poster_box.add_css_class("neotv-video-poster");

    if let Some(pp) = poster_path
        && let Some(tex) = load_texture_cached(pp)
    {
        poster_box.add_css_class("has-cover");
        let pic = make_cover_picture(&tex, pw, ph);
        poster_box.append(&pic);
    } else {
        let icon = Image::from_icon_name(icon_name);
        icon.set_pixel_size(34);
        icon.set_halign(Align::Center);
        icon.set_valign(Align::Center);
        icon.set_hexpand(true);
        icon.set_vexpand(true);
        icon.add_css_class("neotv-video-icon");
        poster_box.append(&icon);
    }

    let text_col = gtk4::Box::new(Orientation::Vertical, 4);
    text_col.set_valign(Align::Center);
    text_col.set_hexpand(true);

    let title = Label::new(Some(title_text));
    title.set_halign(Align::Start);
    title.set_valign(Align::Center);
    title.set_ellipsize(pango::EllipsizeMode::End);
    title.set_hexpand(true);
    title.add_css_class("neotv-video-title");
    text_col.append(&title);

    if let Some(sub) = subtitle_text
        && !sub.is_empty()
    {
        let sub_lbl = Label::new(Some(sub));
        sub_lbl.set_halign(Align::Start);
        sub_lbl.set_ellipsize(pango::EllipsizeMode::End);
        sub_lbl.add_css_class("neotv-video-subtitle");
        text_col.append(&sub_lbl);
    }

    let hbox = gtk4::Box::new(Orientation::Horizontal, 24);
    hbox.add_css_class("neotv-video-row-inner");
    hbox.append(&poster_box);
    hbox.append(&text_col);

    let row = ListBoxRow::new();
    row.set_child(Some(&hbox));
    row.add_css_class("neotv-video-row");
    row.set_can_focus(false);
    row
}

fn rebuild_list(state: &Rc<RefCell<AppState>>, ui: &UiCtx) {
    let (active_tab, roots_disp, lang) = {
        let st = state.borrow();
        let joined = st
            .library
            .roots
            .iter()
            .map(|r| r.path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        (st.active_tab, joined, st.lang)
    };

    for (tab_idx, tab) in VideoTab::ALL.into_iter().enumerate() {
        let page = &ui.pages[tab_idx];
        while let Some(child) = page.list.first_child() {
            page.list.remove(&child);
        }

        if tab == VideoTab::TvShow {
            let (actions, crumb, focused_idx) = {
                let mut st = state.borrow_mut();
                // Clamp stale drill indices after rescan.
                match st.tv_drill {
                    TvDrill::Seasons(si) if si >= st.library.tv_series.len() => {
                        st.tv_drill = TvDrill::None;
                    }
                    TvDrill::Episodes {
                        series_idx,
                        season_idx,
                    } if st
                        .library
                        .tv_series
                        .get(series_idx)
                        .and_then(|s| s.seasons.get(season_idx))
                        .is_none() =>
                    {
                        st.tv_drill = TvDrill::None;
                    }
                    _ => {}
                }
                let mut acts = Vec::new();
                let crumb_text = match st.tv_drill {
                    TvDrill::None => {
                        for i in 0..st.library.tv_series.len() {
                            acts.push(TvRowAction::Series(i));
                        }
                        for &item_idx in &st.library.tv_loose {
                            acts.push(TvRowAction::Episode(item_idx));
                        }
                        None
                    }
                    TvDrill::Seasons(series_idx) => {
                        let s = &st.library.tv_series[series_idx];
                        for sea_i in 0..s.seasons.len() {
                            acts.push(TvRowAction::Season {
                                series_idx,
                                season_idx: sea_i,
                            });
                        }
                        Some(format!("‹  {}", s.name))
                    }
                    TvDrill::Episodes {
                        series_idx,
                        season_idx,
                    } => {
                        let s = &st.library.tv_series[series_idx];
                        let sea = &s.seasons[season_idx];
                        for &ei in &sea.episodes {
                            acts.push(TvRowAction::Episode(ei));
                        }
                        if sea.name.is_empty() {
                            Some(format!("‹  {}", s.name))
                        } else {
                            Some(format!("‹  {}  ·  {}", s.name, sea.name))
                        }
                    }
                };
                let prev_focus = st.tab_focused[tab_idx];
                let clamped = if acts.is_empty() {
                    0
                } else {
                    prev_focus.min(acts.len() - 1)
                };
                st.tv_actions = acts.clone();
                st.tab_items[tab_idx] = st
                    .library
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| i.kind == VideoKind::TvShow)
                    .map(|(idx, _)| idx)
                    .collect();
                st.tab_focused[tab_idx] = clamped;
                (acts, crumb_text, clamped)
            };

            if let Some(text) = crumb {
                page.crumb_lbl.set_text(&text);
                page.crumb_lbl.set_visible(true);
            } else {
                page.crumb_lbl.set_visible(false);
            }

            let is_empty = actions.is_empty();
            page.empty_lbl.set_visible(is_empty);
            page.scroll.set_visible(!is_empty);
            if is_empty {
                let msg = if roots_disp.is_empty() {
                    pick(
                        lang,
                        "Add TV shows to Media/Videos/TV Shows",
                        "Додайте серіали у папку Media/Videos/Серіали",
                        "Dodaj seriale do folderu Media/Videos/TV Shows",
                        "Serien in Media/Videos/TV Shows hinzufügen",
                        "Ajoutez des séries dans Media/Videos/TV Shows",
                    )
                    .to_string()
                } else {
                    let tab_lbl = tab.label(lang);
                    match lang {
                        Lang::Uk => format!("Поки порожньо в «{tab_lbl}» ({roots_disp})"),
                        Lang::Pl => format!("Brak plików w „{tab_lbl}” ({roots_disp})"),
                        Lang::De => format!("Noch nichts in „{tab_lbl}“ ({roots_disp})"),
                        Lang::Fr => format!("Rien dans « {tab_lbl} » pour l'instant ({roots_disp})"),
                        Lang::En => format!("Nothing in {tab_lbl} yet ({roots_disp})"),
                    }
                };
                page.empty_lbl.set_text(&msg);
                page.scroller.reset();
                continue;
            }

            for (vis_idx, act) in actions.into_iter().enumerate() {
                let row = match act {
                    TvRowAction::Series(si) => {
                        let s = state.borrow().library.tv_series[si].clone();
                        let sub = video_lib::format_tv_count(
                            lang,
                            s.seasons.len(),
                            s.total_episodes(),
                            s.is_single_level(),
                        );
                        make_tv_row_widget(
                            s.poster_path.as_deref(),
                            78,
                            116,
                            "folder-videos-symbolic",
                            &s.name,
                            Some(&sub),
                        )
                    }
                    TvRowAction::Season {
                        series_idx,
                        season_idx,
                    } => {
                        let (s_poster, sea_name, ep_len) = {
                            let st = state.borrow();
                            let s = &st.library.tv_series[series_idx];
                            let sea = &s.seasons[season_idx];
                            let label = if sea.name.is_empty() {
                                s.name.clone()
                            } else {
                                sea.name.clone()
                            };
                            (s.poster_path.clone(), label, sea.episodes.len())
                        };
                        let sub = video_lib::format_tv_count(lang, 1, ep_len, true);
                        make_tv_row_widget(
                            s_poster.as_deref(),
                            78,
                            116,
                            "folder-videos-symbolic",
                            &sea_name,
                            Some(&sub),
                        )
                    }
                    TvRowAction::Episode(ei) => {
                        let item = state.borrow().library.items[ei].clone();
                        let ep_title = item.episode_display_title(lang);
                        make_tv_row_widget(
                            item.poster_path.as_deref(),
                            78,
                            116,
                            "media-playback-start-symbolic",
                            &ep_title,
                            None,
                        )
                    }
                };
                let click = GestureClick::new();
                let st_c = state.clone();
                let ui_c = ui.clone();
                click.connect_released(move |_, _, _, _| {
                    st_c.borrow_mut().tab_focused[tab_idx] = vis_idx;
                    activate_tv_row(&st_c, &ui_c, vis_idx);
                });
                row.add_controller(click);
                page.list.append(&row);
            }

            if focused_idx == 0 {
                page.scroller.reset();
            }
            highlight_row(&page.list, &page.scroll, &page.scroller, focused_idx, false);
            continue;
        }

        page.crumb_lbl.set_visible(false);
        let (filtered, focused_idx) = {
            let mut st = state.borrow_mut();
            let vis: Vec<usize> = st
                .library
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| tab.matches(item.kind))
                .map(|(i, _)| i)
                .collect();
            let prev_focus = st.tab_focused[tab_idx];
            let clamped = if vis.is_empty() {
                0
            } else {
                prev_focus.min(vis.len() - 1)
            };
            st.tab_items[tab_idx] = vis.clone();
            st.tab_focused[tab_idx] = clamped;
            (vis, clamped)
        };

        let is_empty = filtered.is_empty();
        page.empty_lbl.set_visible(is_empty);
        page.scroll.set_visible(!is_empty);
        if is_empty {
            let msg = if roots_disp.is_empty() {
                if tab == VideoTab::Movies {
                    pick(
                        lang,
                        "Add movies to Media/Videos/Movies",
                        "Додайте фільми у папку Media/Videos/Movies",
                        "Dodaj filmy do folderu Media/Videos/Movies",
                        "Filme in Media/Videos/Movies hinzufügen",
                        "Ajoutez des films dans Media/Videos/Movies",
                    )
                    .to_string()
                } else {
                    pick(
                        lang,
                        "Add videos to Media/Videos",
                        "Додайте відео у папку Media/Videos",
                        "Dodaj wideo do folderu Media/Videos",
                        "Videos in Media/Videos hinzufügen",
                        "Ajoutez des vidéos dans Media/Videos",
                    )
                    .to_string()
                }
            } else {
                let tab_lbl = tab.label(lang);
                match lang {
                    Lang::Uk => format!("Поки порожньо в «{tab_lbl}» ({roots_disp})"),
                    Lang::Pl => format!("Brak plików w „{tab_lbl}” ({roots_disp})"),
                    Lang::De => format!("Noch nichts in „{tab_lbl}“ ({roots_disp})"),
                    Lang::Fr => format!("Rien dans « {tab_lbl} » pour l'instant ({roots_disp})"),
                    Lang::En => format!("Nothing in {tab_lbl} yet ({roots_disp})"),
                }
            };
            page.empty_lbl.set_text(&msg);
            page.scroller.reset();
            continue;
        }

        for (vis_idx, item_idx) in filtered.into_iter().enumerate() {
            let item = state.borrow().library.items[item_idx].clone();
            let (pw, ph) = match item.kind {
                VideoKind::Movie | VideoKind::TvShow => (78, 116),
                VideoKind::MusicVideo | VideoKind::Video => (116, 74),
            };
            let row = make_tv_row_widget(
                item.poster_path.as_deref(),
                pw,
                ph,
                if item.is_music_video() {
                    "multimedia-audio-player"
                } else {
                    "multimedia-video-player"
                },
                &item.title,
                if item.kind == VideoKind::Video && !item.folder.is_empty() {
                    Some(&item.folder)
                } else {
                    None
                },
            );

            let click = GestureClick::new();
            let st_c = state.clone();
            let player_c = ui.player.clone();
            let item_c = item.clone();
            click.connect_released(move |_, _, _, _| {
                let paths: Vec<PathBuf> = {
                    let st = st_c.borrow();
                    st.tab_items[tab_idx]
                        .iter()
                        .filter_map(|&idx| st.library.items.get(idx).map(|i| i.path.clone()))
                        .collect()
                };
                {
                    let mut st = st_c.borrow_mut();
                    st.tab_focused[tab_idx] = vis_idx;
                    st.playback_queue = paths;
                    st.playback_pos = vis_idx;
                }
                let target_p = item_c.path.to_string_lossy().to_string();
                player_c.open_target(&st_c, &target_p, Some(&item_c));
            });
            row.add_controller(click);

            page.list.append(&row);
        }

        if focused_idx == 0 {
            page.scroller.reset();
        }
        highlight_row(&page.list, &page.scroll, &page.scroller, focused_idx, false);
    }

    apply_video_tab_chrome(ui, active_tab);
    ui.cat_stack.set_transition_type(StackTransitionType::None);
    ui.cat_stack.set_visible_child_name(active_tab.stack_name());
    update_backdrop(&state.borrow(), &ui.gallery);
}

fn build_player_ui(
    window: &adw::ApplicationWindow,
    player_only: &Rc<Cell<bool>>,
    state: &Rc<RefCell<AppState>>,
    stack: &Stack,
    lang: Lang,
    lib_gallery: &GalleryLoader,
) -> (Overlay, PlayerUi) {
    let (backend, gl_area) = VideoBackend::new();

    let player_bd = ArtistBackdrop::default();
    player_bd.set_hexpand(true);
    player_bd.set_vexpand(true);
    player_bd.set_playing(true);
    let player_gallery = GalleryLoader::new(player_bd);

    // Bottom-left simplified circular 5-way wheel (NO Home, NO Menu!)
    let wheel = Overlay::new();
    wheel.add_css_class("neotv-wheel");
    wheel.set_size_request(122, 122);
    wheel.set_halign(Align::Start);
    wheel.set_valign(Align::End);
    wheel.set_margin_start(22);
    wheel.set_margin_bottom(22);

    let btn_up = Button::with_label("+10%");
    btn_up.add_css_class("neotv-wheel-dir");
    btn_up.set_has_frame(false);
    btn_up.set_can_focus(false);
    btn_up.set_halign(Align::Center);
    btn_up.set_valign(Align::Start);
    btn_up.set_margin_top(4);

    let btn_down = Button::with_label("-10%");
    btn_down.add_css_class("neotv-wheel-dir");
    btn_down.set_has_frame(false);
    btn_down.set_can_focus(false);
    btn_down.set_halign(Align::Center);
    btn_down.set_valign(Align::End);
    btn_down.set_margin_bottom(4);

    let btn_left = Button::from_icon_name("media-seek-backward-symbolic");
    btn_left.add_css_class("neotv-wheel-dir");
    btn_left.set_has_frame(false);
    btn_left.set_can_focus(false);
    btn_left.set_halign(Align::Start);
    btn_left.set_valign(Align::Center);
    btn_left.set_margin_start(4);

    let btn_right = Button::from_icon_name("media-seek-forward-symbolic");
    btn_right.add_css_class("neotv-wheel-dir");
    btn_right.set_has_frame(false);
    btn_right.set_can_focus(false);
    btn_right.set_halign(Align::End);
    btn_right.set_valign(Align::Center);
    btn_right.set_margin_end(4);

    let btn_play = Button::from_icon_name("media-playback-pause-symbolic");
    btn_play.add_css_class("neotv-wheel-center");
    btn_play.set_has_frame(false);
    btn_play.set_can_focus(false);
    btn_play.set_halign(Align::Center);
    btn_play.set_valign(Align::Center);

    let wheel_anchor = gtk4::Box::new(Orientation::Vertical, 0);
    wheel_anchor.set_size_request(122, 122);
    wheel.set_child(Some(&wheel_anchor));
    wheel.add_overlay(&btn_up);
    wheel.add_overlay(&btn_down);
    wheel.add_overlay(&btn_left);
    wheel.add_overlay(&btn_right);
    wheel.add_overlay(&btn_play);

    // Bottom-center floating pill + cyan rounded-pill seek bar
    let osd_pill = Label::new(Some("00:00:00 / 00:00:00"));
    osd_pill.add_css_class("neotv-osd-pill");
    osd_pill.set_halign(Align::Center);

    let seek_adj = Adjustment::new(0.0, 0.0, 1.0, 0.01, 0.1, 0.0);
    let seek_scale = Scale::new(Orientation::Horizontal, Some(&seek_adj));
    seek_scale.add_css_class("neotv-video-seek");
    seek_scale.set_draw_value(false);
    seek_scale.set_can_focus(false);
    seek_scale.set_hexpand(true);

    let seek_box = gtk4::Box::new(Orientation::Vertical, 8);
    seek_box.set_halign(Align::Fill);
    seek_box.set_valign(Align::End);
    seek_box.set_hexpand(true);
    seek_box.set_margin_start(170);
    seek_box.set_margin_end(216);
    seek_box.set_margin_bottom(24);
    seek_box.append(&osd_pill);
    seek_box.append(&seek_scale);

    // Bottom-right vertical movie poster card (click toggles Settings)
    let poster_holder = gtk4::Box::new(Orientation::Vertical, 0);
    poster_holder.add_css_class("neotv-player-poster");
    poster_holder.set_size_request(166, 248);
    poster_holder.set_overflow(Overflow::Hidden);
    poster_holder.set_halign(Align::End);
    poster_holder.set_valign(Align::End);
    poster_holder.set_margin_end(24);
    poster_holder.set_margin_bottom(24);

    // Frosted-glass Settings panel floating above the wheel
    let settings_box = gtk4::Box::new(Orientation::Vertical, 6);
    settings_box.add_css_class("neotv-settings-panel");

    let settings_title = Label::new(Some(pick(
        lang,
        "Settings",
        "Налаштування",
        "Ustawienia",
        "Einstellungen",
        "Paramètres",
    )));
    settings_title.add_css_class("neotv-settings-title");
    settings_title.set_halign(Align::Start);
    settings_box.append(&settings_title);

    let row_labels: [&str; SETTINGS_ROW_COUNT] = [
        pick(lang, "Audio Track", "Аудіодоріжка", "Ścieżka audio", "Audiospur", "Piste audio"),
        pick(lang, "Subtitles", "Субтитри", "Napisy", "Untertitel", "Sous-titres"),
        "VA-API",
        pick(lang, "Speed", "Швидкість", "Prędkość", "Geschwindigkeit", "Vitesse"),
        pick(lang, "Aspect Ratio", "Співвідношення", "Proporcje", "Seitenverhältnis", "Format d'image"),
        pick(lang, "Next Video", "Наступне відео", "Następne wideo", "Nächstes Video", "Vidéo suivante"),
        pick(lang, "Video Library", "До відеотеки", "Biblioteka wideo", "Videobibliothek", "Bibliothèque vidéo"),
    ];

    let mut settings_rows_vec = Vec::with_capacity(SETTINGS_ROW_COUNT);
    let mut settings_vals_vec = Vec::with_capacity(SETTINGS_ROW_COUNT);

    for name in row_labels {
        let row = gtk4::Box::new(Orientation::Horizontal, 12);
        row.add_css_class("neotv-settings-row");

        let lbl = Label::new(Some(name));
        lbl.add_css_class("neotv-settings-label");
        lbl.set_halign(Align::Start);
        lbl.set_hexpand(true);

        let val = Label::new(None);
        val.add_css_class("neotv-settings-value");
        val.set_halign(Align::End);

        row.append(&lbl);
        row.append(&val);
        settings_box.append(&row);

        settings_rows_vec.push(row);
        settings_vals_vec.push(val);
    }

    let settings_rows = Rc::new(settings_rows_vec);
    let settings_vals = Rc::new(settings_vals_vec);

    let settings_revealer = Revealer::new();
    settings_revealer.set_transition_type(RevealerTransitionType::Crossfade);
    settings_revealer.set_transition_duration(200);
    settings_revealer.set_reveal_child(false);
    settings_revealer.set_halign(Align::Start);
    settings_revealer.set_valign(Align::End);
    settings_revealer.set_margin_start(22);
    settings_revealer.set_margin_bottom(162);
    settings_revealer.set_child(Some(&settings_box));

    let osd_layer = Overlay::new();
    osd_layer.add_css_class("neotv-osd-layer");
    osd_layer.set_hexpand(true);
    osd_layer.set_vexpand(true);
    let osd_spacer = gtk4::Box::new(Orientation::Vertical, 0);
    osd_spacer.set_hexpand(true);
    osd_spacer.set_vexpand(true);
    osd_spacer.set_can_target(false);
    osd_layer.set_child(Some(&osd_spacer));
    poster_holder.set_visible(false);
    osd_layer.add_overlay(&seek_box);
    osd_layer.add_overlay(&wheel);
    osd_layer.add_overlay(&settings_revealer);

    let player_root = Overlay::new();
    player_root.add_css_class("neotv-player-root");
    player_root.set_hexpand(true);
    player_root.set_vexpand(true);
    player_root.set_child(Some(player_gallery.widget()));
    player_root.add_overlay(&gl_area);
    player_root.add_overlay(&osd_layer);

    let player_ui = PlayerUi {
        window: window.clone(),
        player_only: player_only.clone(),
        stack: stack.clone(),
        backend,
        player_gallery,
        lib_gallery: lib_gallery.clone(),
        osd_layer,
        osd_visible: Rc::new(Cell::new(true)),
        last_osd_activity: Rc::new(Cell::new(Instant::now())),
        btn_play: btn_play.clone(),
        btn_up: btn_up.clone(),
        btn_down: btn_down.clone(),
        btn_left: btn_left.clone(),
        btn_right: btn_right.clone(),
        osd_pill,
        seek_scale: seek_scale.clone(),
        seek_updating: Rc::new(Cell::new(false)),
        poster_holder: poster_holder.clone(),
        settings_revealer,
        settings_rows: settings_rows.clone(),
        settings_vals,
    };

    // Wire 5-way wheel buttons
    {
        let p = player_ui.clone();
        let st = state.clone();
        btn_up.connect_clicked(move |_| p.skip_percent(&st, 10.0));
    }
    {
        let p = player_ui.clone();
        let st = state.clone();
        btn_down.connect_clicked(move |_| p.skip_percent(&st, -10.0));
    }
    {
        let p = player_ui.clone();
        let st = state.clone();
        btn_left.connect_clicked(move |_| p.step_speed(&st, -1));
    }
    {
        let p = player_ui.clone();
        let st = state.clone();
        btn_right.connect_clicked(move |_| p.step_speed(&st, 1));
    }
    {
        let p = player_ui.clone();
        let st = state.clone();
        btn_play.connect_clicked(move |_| p.toggle_pause(&st));
    }

    // Wire seek bar dragging/clicking
    {
        let p = player_ui.clone();
        let st = state.clone();
        seek_scale.connect_change_value(move |_, _, val| {
            if !p.seek_updating.get() {
                let dur = p.backend.poll_state().duration.max(1.0);
                p.backend.seek_abs(val.clamp(0.0, 1.0) * dur);
                p.wake_osd();
                p.refresh_hud(&st);
            }
            glib::Propagation::Proceed
        });
    }

    // Click poster card to toggle Settings panel
    {
        let click = GestureClick::new();
        let p = player_ui.clone();
        let st = state.clone();
        click.connect_released(move |_, _, _, _| {
            let open = !st.borrow().settings_open;
            p.set_settings_open(&st, open);
        });
        poster_holder.add_controller(click);
    }

    // Click settings rows
    for (idx, row) in settings_rows.iter().enumerate() {
        let click = GestureClick::new();
        let p = player_ui.clone();
        let st = state.clone();
        click.connect_released(move |_, _, _, _| {
            st.borrow_mut().settings_focused = idx;
            p.activate_settings_row(&st, idx, 1);
        });
        row.add_controller(click);
    }

    // Left-click anywhere on player wakes OSD; right-click toggles Settings panel
    {
        let left_click = GestureClick::new();
        left_click.set_button(1);
        let p = player_ui.clone();
        left_click.connect_pressed(move |_, _, _, _| {
            p.wake_osd();
        });
        player_root.add_controller(left_click);

        let right_click = GestureClick::new();
        right_click.set_button(3);
        let p = player_ui.clone();
        let st = state.clone();
        right_click.connect_pressed(move |_, _, _, _| {
            let open = !st.borrow().settings_open;
            p.set_settings_open(&st, open);
        });
        player_root.add_controller(right_click);
    }

    player_ui.refresh_settings(state);
    (player_root, player_ui)
}

fn build_ui(
    app: &adw::Application,
    cli_target: Option<String>,
    from_shell: bool,
) -> Rc<dyn Fn(Option<String>, bool)> {
    neotv_core::init_dark_theme(VIDEO_CSS);

    let lang = current_lang();
    let roots = video_lib::discover_video_roots();
    let initial_fp = video_lib::video_fingerprint(&roots);
    let lib = video_lib::scan_video_library(&roots);

    let initial_tab = VideoTab::ALL
        .into_iter()
        .find(|t| lib.items.iter().any(|item| t.matches(item.kind)))
        .unwrap_or(VideoTab::Movies);

    let state = Rc::new(RefCell::new(AppState {
        library: lib,
        tab_items: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
        tab_focused: [0; 4],
        tv_drill: TvDrill::None,
        tv_actions: Vec::new(),
        active_tab: initial_tab,
        hwdec_idx: 0,
        aspect_idx: 0,
        speed_idx: 3, // 1.0x
        lang,
        settings_open: false,
        settings_focused: 0,
        transient_msg: None,
        current_item: None,
        playback_queue: Vec::new(),
        playback_pos: 0,
        is_playing: false,
    }));

    let player_only = Rc::new(Cell::new(from_shell));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(pick(
            lang,
            "NeoTV Video",
            "NeoTV Відео",
            "NeoTV Wideo",
            "NeoTV Video",
            "NeoTV Vidéo",
        ))
        .default_width(1280)
        .default_height(720)
        .build();
    window.add_css_class("neotv-video-window");
    neotv_core::remote::install_remote_first_cursor(&window);

    let stack = Stack::new();
    stack.set_transition_type(StackTransitionType::Crossfade);
    stack.set_transition_duration(220);
    stack.set_hexpand(true);
    stack.set_vexpand(true);

    let bd_widget = ArtistBackdrop::default();
    bd_widget.set_hexpand(true);
    bd_widget.set_vexpand(true);
    bd_widget.set_playing(true);
    let gallery = GalleryLoader::new(bd_widget);

    let (player_root, player_ui) = build_player_ui(&window, &player_only, &state, &stack, lang, &gallery);

    let scrim = gtk4::Box::new(Orientation::Vertical, 0);
    scrim.add_css_class("neotv-video-scrim");
    scrim.set_hexpand(true);
    scrim.set_vexpand(true);
    scrim.set_can_target(false);

    let menu_box = gtk4::Box::new(Orientation::Vertical, 6);
    menu_box.add_css_class("neotv-v-pop-box");
    let pick_btn = Button::with_label(pick(
        lang,
        "Choose Video Folder...",
        "Вибрати папку відео...",
        "Wybierz folder wideo...",
        "Videoordner wählen...",
        "Choisir le dossier vidéo...",
    ));
    pick_btn.add_css_class("neotv-v-pop-item");
    pick_btn.set_can_focus(false);
    let rescan_btn = Button::with_label(pick(
        lang,
        "Rescan Folder",
        "Оновити список",
        "Odśwież folder",
        "Ordner neu scannen",
        "Actualiser le dossier",
    ));
    rescan_btn.add_css_class("neotv-v-pop-item");
    rescan_btn.set_can_focus(false);
    let fetch_meta_btn = Button::with_label(pick(
        lang,
        "Fetch Video Metadata",
        "Підтягнути метадані фільмів/кліпів",
        "Pobierz metadane wideo",
        "Video-Metadaten laden",
        "Récupérer les métadonnées vidéo",
    ));
    fetch_meta_btn.add_css_class("neotv-v-pop-item");
    fetch_meta_btn.set_can_focus(false);
    let hw_btn = Button::with_label("VA-API: auto-safe");
    hw_btn.add_css_class("neotv-v-pop-item");
    hw_btn.set_can_focus(false);
    let url_entry = Entry::builder()
        .placeholder_text(pick(
            lang,
            "Stream URL (Enter)",
            "URL / потік (Enter)",
            "URL strumienia (Enter)",
            "Stream-URL (Enter)",
            "URL du flux (Entrée)",
        ))
        .build();
    url_entry.add_css_class("neotv-url-entry");

    let vpop_focus = Rc::new(Cell::new(0usize));
    let vpop_btns = Rc::new([
        pick_btn.clone(),
        rescan_btn.clone(),
        fetch_meta_btn.clone(),
        hw_btn.clone(),
    ]);
    let apply_vpop_focus =
        |btns: &[Button; 4], url: &Entry, win: &adw::ApplicationWindow, focus: usize| {
            for (i, b) in btns.iter().enumerate() {
                if i == focus {
                    b.add_css_class("is-focused");
                } else {
                    b.remove_css_class("is-focused");
                }
            }
            if focus == 4 {
                url.add_css_class("is-focused");
                url.grab_focus();
            } else {
                url.remove_css_class("is-focused");
                gtk4::prelude::GtkWindowExt::set_focus(win, None::<&gtk4::Widget>);
            }
        };

    menu_box.append(&pick_btn);
    menu_box.append(&rescan_btn);
    menu_box.append(&fetch_meta_btn);
    menu_box.append(&hw_btn);
    menu_box.append(&url_entry);

    let title_lbl = Label::new(Some(pick(lang, "Video", "Відео", "Wideo", "Video", "Vidéo")));
    title_lbl.add_css_class("neotv-video-header-title");
    title_lbl.set_halign(Align::Start);

    let pop = Popover::new();
    pop.set_parent(&title_lbl);
    pop.set_child(Some(&menu_box));
    pop.add_css_class("neotv-v-popover");
    {
        let win_cl = window.clone();
        let url_cl = url_entry.clone();
        pop.connect_closed(move |_| {
            url_cl.remove_css_class("is-focused");
            if url_cl.has_focus() {
                gtk4::prelude::GtkWindowExt::set_focus(&win_cl, None::<&gtk4::Widget>);
            }
        });
    }

    {
        let click = GestureClick::new();
        click.set_button(1);
        let pop_c = pop.clone();
        let pf_c = vpop_focus.clone();
        let pb_c = vpop_btns.clone();
        let url_c = url_entry.clone();
        let win_c = window.clone();
        click.connect_released(move |_, _, _, _| {
            if pop_c.is_visible() {
                pop_c.popdown();
            } else {
                pf_c.set(0);
                apply_vpop_focus(&pb_c, &url_c, &win_c, 0);
                pop_c.popup();
            }
        });
        title_lbl.add_controller(click);
    }

    let tabs_row = gtk4::Box::new(Orientation::Horizontal, 36);
    tabs_row.add_css_class("neotv-v-tabs-row");
    let tab_movies = Button::with_label(VideoTab::Movies.label(lang));
    let tab_clips = Button::with_label(VideoTab::MusicVideo.label(lang));
    let tab_tv = Button::with_label(VideoTab::TvShow.label(lang));
    let tab_videos = Button::with_label(VideoTab::Videos.label(lang));
    for b in [&tab_movies, &tab_clips, &tab_tv, &tab_videos] {
        b.add_css_class("neotv-v-tab-btn");
        b.set_has_frame(false);
        b.set_can_focus(false);
        tabs_row.append(b);
    }
    let tab_btns = Rc::new([tab_movies, tab_clips, tab_tv, tab_videos]);

    let header = gtk4::Box::new(Orientation::Vertical, 10);
    header.add_css_class("neotv-video-header");
    header.append(&title_lbl);
    header.append(&tabs_row);

    let cat_stack = Stack::new();
    cat_stack.set_hhomogeneous(true);
    cat_stack.set_vhomogeneous(true);
    cat_stack.set_interpolate_size(false);
    cat_stack.set_transition_duration(280);
    cat_stack.set_hexpand(true);
    cat_stack.set_vexpand(true);

    let make_video_tab_page = || -> VideoTabPage {
        let crumb_lbl = Label::new(None);
        crumb_lbl.add_css_class("neotv-tv-crumb");
        crumb_lbl.set_halign(Align::Start);
        crumb_lbl.set_margin_start(132);
        crumb_lbl.set_margin_top(4);
        crumb_lbl.set_margin_bottom(6);
        crumb_lbl.set_visible(false);

        let list = ListBox::new();
        list.set_selection_mode(SelectionMode::None);
        list.set_can_focus(false);
        list.add_css_class("neotv-video-list");

        let scroll = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .vexpand(true)
            .hexpand(true)
            .can_focus(false)
            .child(&list)
            .build();
        scroll.add_css_class("neotv-video-scroll");
        let scroller = SmoothScroller::new(scroll.vadjustment());

        let empty_lbl = Label::new(None);
        empty_lbl.add_css_class("neotv-v-empty");
        empty_lbl.set_justify(Justification::Center);
        empty_lbl.set_vexpand(true);
        empty_lbl.set_visible(false);

        let page_box = gtk4::Box::new(Orientation::Vertical, 0);
        page_box.set_hexpand(true);
        page_box.set_vexpand(true);
        page_box.append(&crumb_lbl);
        page_box.append(&scroll);
        page_box.append(&empty_lbl);

        VideoTabPage {
            page_box,
            crumb_lbl,
            scroll,
            list,
            scroller,
            empty_lbl,
        }
    };

    let pages = Rc::new([
        make_video_tab_page(),
        make_video_tab_page(),
        make_video_tab_page(),
        make_video_tab_page(),
    ]);
    for (i, tab) in VideoTab::ALL.into_iter().enumerate() {
        cat_stack.add_named(&pages[i].page_box, Some(tab.stack_name()));
    }

    let root_box = gtk4::Box::new(Orientation::Vertical, 8);
    root_box.set_hexpand(true);
    root_box.set_vexpand(true);
    root_box.append(&header);
    root_box.append(&cat_stack);

    let lib_overlay = Overlay::new();
    lib_overlay.set_hexpand(true);
    lib_overlay.set_vexpand(true);
    lib_overlay.set_child(Some(gallery.widget()));
    lib_overlay.add_overlay(&scrim);
    lib_overlay.add_overlay(&root_box);

    stack.add_named(&lib_overlay, Some("library"));
    stack.add_named(&player_root, Some("player"));
    stack.set_visible_child_name("library");

    let ui = UiCtx {
        cat_stack,
        tabs_row: tabs_row.clone(),
        pages,
        tab_btns: tab_btns.clone(),
        gallery: gallery.clone(),
        player: player_ui.clone(),
    };

    window.set_content(Some(&stack));
    rebuild_list(&state, &ui);

    // Click breadcrumb to step back in TV Show drill-down
    {
        let tv_page = &ui.pages[VideoTab::TvShow.index()];
        let click = GestureClick::new();
        let st_b = state.clone();
        let ui_b = ui.clone();
        click.connect_released(move |_, _, _, _| {
            tv_drill_back(&st_b, &ui_b);
        });
        tv_page.crumb_lbl.add_controller(click);
    }

    if from_shell && consume_shell_launch(&state, &player_ui) {
        // Launched straight into fullscreen player from neotv-shell XMB.
    } else if let Some(target) = cli_target {
        let decoded = decode_cli_target(&target);
        if !decoded.is_empty() {
            player_only.set(false);
            player_ui.open_target(&state, &decoded, None);
        }
    }

    // Wire tabs
    for (idx, btn) in tab_btns.iter().enumerate() {
        let tab = VideoTab::ALL[idx];
        let st_t = state.clone();
        let ui_t = ui.clone();
        btn.connect_clicked(move |_| {
            let old_idx = st_t.borrow().active_tab.index();
            switch_video_tab(&st_t, &ui_t, tab, tab.index() > old_idx);
        });
    }

    // Metadata enrichment sweep (TMDB / IMDb+Cinemeta / iTunes / Wikipedia / Wikimedia / TheAudioDB)
    let spawn_video_meta = {
        let st_s = state.clone();
        let ui_s = ui.clone();
        Rc::new(move || {
            let (roots, jobs): (Vec<VideoRoot>, Vec<(VideoMetaKind, String, Option<u32>, PathBuf)>) = {
                let st = st_s.borrow();
                let mut seen = HashSet::new();
                let mut out = Vec::new();
                for s in &st.library.tv_series {
                    if seen.insert((VideoMetaKind::TvShow, s.query_key.clone())) {
                        out.push((
                            VideoMetaKind::TvShow,
                            s.query_key.clone(),
                            s.hint_year,
                            s.folder_path.clone(),
                        ));
                    }
                }
                for item in &st.library.items {
                    if item.kind != VideoKind::Video && item.kind != VideoKind::TvShow {
                        let mk = item.meta_kind();
                        if seen.insert((mk, item.query_key.clone())) {
                            out.push((mk, item.query_key.clone(), item.hint_year, item.path.clone()));
                        }
                    }
                }
                (st.library.roots.clone(), out)
            };
            let plain_roots: Vec<PathBuf> = roots.iter().map(|r| r.path.clone()).collect();
            let (tx, rx) = mpsc::channel::<VideoLibrary>();
            thread::Builder::new()
                .name("neotv-video-meta".into())
                .spawn(move || {
                    for (mk, qk, hy, vp) in jobs {
                        metadata::resolve_video_gallery(
                            mk,
                            &qk,
                            hy,
                            Some(&vp),
                            &plain_roots,
                            |_, _| {},
                        );
                        thread::sleep(Duration::from_millis(500));
                    }
                    let _ = tx.send(video_lib::scan_video_library(&roots));
                })
                .ok();
            let st_r = st_s.clone();
            let ui_r = ui_s.clone();
            glib::timeout_add_local(Duration::from_millis(800), move || match rx.try_recv() {
                Ok(new_lib) => {
                    st_r.borrow_mut().library = new_lib;
                    rebuild_list(&st_r, &ui_r);
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
            });
        })
    };

    {
        let pop_c = pop.clone();
        let sweep = spawn_video_meta.clone();
        fetch_meta_btn.connect_clicked(move |_| {
            pop_c.popdown();
            sweep();
        });
    }
    spawn_video_meta();

    // Library menu actions
    {
        let pop_c = pop.clone();
        let st_c = state.clone();
        let ui_c = ui.clone();
        rescan_btn.connect_clicked(move |_| {
            pop_c.popdown();
            let roots = video_lib::discover_video_roots();
            st_c.borrow_mut().library = video_lib::scan_video_library(&roots);
            rebuild_list(&st_c, &ui_c);
        });
    }
    {
        let st_c = state.clone();
        let hw_c = hw_btn.clone();
        let p_c = player_ui.clone();
        hw_btn.connect_clicked(move |_| {
            let next = {
                let mut st = st_c.borrow_mut();
                st.hwdec_idx = (st.hwdec_idx + 1) % HWDEC_MODES.len();
                HWDEC_MODES[st.hwdec_idx]
            };
            p_c.backend.set_hwdec(next);
            hw_c.set_label(&format!("VA-API: {next}"));
            p_c.refresh_settings(&st_c);
        });
    }
    {
        let pop_c = pop.clone();
        let st_c = state.clone();
        let p_c = player_ui.clone();
        url_entry.connect_activate(move |entry| {
            let url = entry.text().trim().to_string();
            if !url.is_empty() {
                pop_c.popdown();
                p_c.open_target(&st_c, &url, None);
                entry.set_text("");
            }
        });
    }
    {
        let pop_c = pop.clone();
        let st_c = state.clone();
        let win_c = window.clone();
        let ui_c = ui.clone();
        pick_btn.connect_clicked(move |_| {
            pop_c.popdown();
            let dialog = FileDialog::builder()
                .title(pick(
                    st_c.borrow().lang,
                    "Select Video Folder",
                    "Виберіть папку з відео",
                    "Wybierz folder z wideo",
                    "Videoordner auswählen",
                    "Sélectionner le dossier vidéo",
                ))
                .modal(true)
                .build();
            let st_d = st_c.clone();
            let ui_d = ui_c.clone();
            dialog.select_folder(Some(&win_c), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    video_lib::save_video_root(&path);
                    let roots = video_lib::discover_video_roots();
                    st_d.borrow_mut().library = video_lib::scan_video_library(&roots);
                    rebuild_list(&st_d, &ui_d);
                }
            });
        });
    }

    // Remote / keyboard controls (Capture phase stops ScrolledWindow jumps)
    let keys = EventControllerKey::new();
    keys.set_propagation_phase(PropagationPhase::Capture);
    let st_k = state.clone();
    let ui_k = ui.clone();
    let win_k = window.clone();
    let url_k = url_entry.clone();
    let pop_k = pop.clone();
    let vpop_focus_k = vpop_focus.clone();
    let vpop_btns_k = vpop_btns.clone();
    keys.connect_key_pressed(move |_, key, _, _| {
        let key = neotv_core::remote::normalize_remote_key(key);
        // Global media volume keys work everywhere
        match key {
            Key::AudioRaiseVolume => {
                thread::spawn(|| {
                    telemetry::step_volume(5);
                });
                return glib::Propagation::Stop;
            }
            Key::AudioLowerVolume => {
                thread::spawn(|| {
                    telemetry::step_volume(-5);
                });
                return glib::Propagation::Stop;
            }
            Key::AudioMute => {
                telemetry::toggle_mute();
                return glib::Propagation::Stop;
            }
            _ => {}
        }

        if pop_k.is_visible() {
            let cur = vpop_focus_k.get().min(4);
            if cur == 4 {
                return match key {
                    Key::Up | Key::KP_Up => {
                        vpop_focus_k.set(3);
                        apply_vpop_focus(&vpop_btns_k, &url_k, &win_k, 3);
                        glib::Propagation::Stop
                    }
                    Key::Down | Key::KP_Down => {
                        vpop_focus_k.set(0);
                        apply_vpop_focus(&vpop_btns_k, &url_k, &win_k, 0);
                        glib::Propagation::Stop
                    }
                    Key::Escape | Key::Back | Key::Menu => {
                        pop_k.popdown();
                        gtk4::prelude::GtkWindowExt::set_focus(&win_k, None::<&gtk4::Widget>);
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                };
            }
            return match key {
                Key::Up | Key::KP_Up | Key::k => {
                    let next = (cur + 5 - 1) % 5;
                    vpop_focus_k.set(next);
                    apply_vpop_focus(&vpop_btns_k, &url_k, &win_k, next);
                    glib::Propagation::Stop
                }
                Key::Down | Key::KP_Down | Key::j => {
                    let next = (cur + 1) % 5;
                    vpop_focus_k.set(next);
                    apply_vpop_focus(&vpop_btns_k, &url_k, &win_k, next);
                    glib::Propagation::Stop
                }
                Key::Return | Key::KP_Enter | Key::Select | Key::space => {
                    vpop_btns_k[cur].emit_clicked();
                    glib::Propagation::Stop
                }
                Key::Escape | Key::Back | Key::BackSpace | Key::Menu | Key::Left | Key::KP_Left => {
                    pop_k.popdown();
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Stop,
            };
        }

        if url_k.has_focus() {
            return glib::Propagation::Proceed;
        }

        let in_player = ui_k.player.stack.visible_child_name().as_deref() == Some("player");
        if in_player {
            let p = &ui_k.player;
            let was_visible = p.osd_visible.get();
            p.wake_osd();
            let settings_open = st_k.borrow().settings_open;
            if !was_visible && !settings_open {
                return glib::Propagation::Stop;
            }

            if settings_open {
                match key {
                    Key::Up | Key::KP_Up => {
                        {
                            let mut st = st_k.borrow_mut();
                            st.settings_focused =
                                (st.settings_focused + SETTINGS_ROW_COUNT - 1) % SETTINGS_ROW_COUNT;
                        }
                        p.refresh_settings(&st_k);
                        glib::Propagation::Stop
                    }
                    Key::Down | Key::KP_Down => {
                        {
                            let mut st = st_k.borrow_mut();
                            st.settings_focused = (st.settings_focused + 1) % SETTINGS_ROW_COUNT;
                        }
                        p.refresh_settings(&st_k);
                        glib::Propagation::Stop
                    }
                    Key::Left | Key::KP_Left => {
                        let row = st_k.borrow().settings_focused;
                        p.activate_settings_row(&st_k, row, -1);
                        glib::Propagation::Stop
                    }
                    Key::Right | Key::KP_Right | Key::Return | Key::KP_Enter | Key::Select | Key::space => {
                        let row = st_k.borrow().settings_focused;
                        p.activate_settings_row(&st_k, row, 1);
                        glib::Propagation::Stop
                    }
                    Key::Escape
                    | Key::BackSpace
                    | Key::Back
                    | Key::Menu
                    | Key::Tab
                    | Key::m
                    | Key::s
                    | Key::i => {
                        p.set_settings_open(&st_k, false);
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Stop,
                }
            } else {
                match key {
                    Key::Return | Key::KP_Enter | Key::Select | Key::space | Key::AudioPlay | Key::AudioPause | Key::Pause => {
                        p.toggle_pause(&st_k);
                        glib::Propagation::Stop
                    }
                    Key::Up | Key::KP_Up => {
                        p.skip_percent(&st_k, 10.0);
                        glib::Propagation::Stop
                    }
                    Key::Down | Key::KP_Down => {
                        p.skip_percent(&st_k, -10.0);
                        glib::Propagation::Stop
                    }
                    Key::Left | Key::KP_Left => {
                        p.step_speed(&st_k, -1);
                        glib::Propagation::Stop
                    }
                    Key::Right | Key::KP_Right => {
                        p.step_speed(&st_k, 1);
                        glib::Propagation::Stop
                    }
                    Key::r | Key::_0 => {
                        st_k.borrow_mut().speed_idx = 3; // 1.0x
                        p.backend.set_speed(1.0);
                        p.set_transient(&st_k, "1.0×".to_string());
                        p.refresh_settings(&st_k);
                        glib::Propagation::Stop
                    }
                    Key::Menu | Key::Tab | Key::m | Key::s | Key::i => {
                        p.set_settings_open(&st_k, true);
                        glib::Propagation::Stop
                    }
                    Key::Page_Up | Key::ChannelUp | Key::AudioPrev | Key::AudioRewind => {
                        p.switch_relative_video(&st_k, -1);
                        glib::Propagation::Stop
                    }
                    Key::Page_Down | Key::ChannelDown | Key::AudioNext | Key::AudioForward => {
                        p.switch_relative_video(&st_k, 1);
                        glib::Propagation::Stop
                    }
                    Key::Escape | Key::BackSpace | Key::Back | Key::Home | Key::AudioStop => {
                        p.close_player(&st_k);
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            }
        } else {
            // Library view navigation
            match key {
                Key::Left | Key::KP_Left => {
                    if tv_drill_back(&st_k, &ui_k) {
                        return glib::Propagation::Stop;
                    }
                    let prev_tab = {
                        let st = st_k.borrow();
                        let len = VideoTab::ALL.len() as i32;
                        let i = (st.active_tab.index() as i32 - 1).rem_euclid(len) as usize;
                        VideoTab::ALL[i]
                    };
                    switch_video_tab(&st_k, &ui_k, prev_tab, false);
                    glib::Propagation::Stop
                }
                Key::Right | Key::KP_Right => {
                    let next_tab = {
                        let st = st_k.borrow();
                        let i = (st.active_tab.index() + 1) % VideoTab::ALL.len();
                        VideoTab::ALL[i]
                    };
                    switch_video_tab(&st_k, &ui_k, next_tab, true);
                    glib::Propagation::Stop
                }
                Key::Up | Key::KP_Up | Key::k => {
                    let (active_tab, next) = {
                        let mut st = st_k.borrow_mut();
                        let tab = st.active_tab;
                        let len = st.active_row_count();
                        if len > 0 {
                            let f = st.active_focused_mut();
                            *f = (*f + len - 1) % len;
                        }
                        (tab, st.active_focused())
                    };
                    let page = ui_k.active_page(active_tab);
                    highlight_row(&page.list, &page.scroll, &page.scroller, next, true);
                    update_backdrop(&st_k.borrow(), &ui_k.gallery);
                    glib::Propagation::Stop
                }
                Key::Down | Key::KP_Down | Key::j => {
                    let (active_tab, next) = {
                        let mut st = st_k.borrow_mut();
                        let tab = st.active_tab;
                        let len = st.active_row_count();
                        if len > 0 {
                            let f = st.active_focused_mut();
                            *f = (*f + 1) % len;
                        }
                        (tab, st.active_focused())
                    };
                    let page = ui_k.active_page(active_tab);
                    highlight_row(&page.list, &page.scroll, &page.scroller, next, true);
                    update_backdrop(&st_k.borrow(), &ui_k.gallery);
                    glib::Propagation::Stop
                }
                Key::Return | Key::KP_Enter | Key::Select | Key::space => {
                    let is_tv = st_k.borrow().active_tab == VideoTab::TvShow;
                    if is_tv {
                        let fi = st_k.borrow().active_focused();
                        activate_tv_row(&st_k, &ui_k, fi);
                    } else {
                        let (item_opt, queue, q_pos) = {
                            let st = st_k.borrow();
                            let fi = st.active_focused();
                            let item = st
                                .active_items()
                                .get(fi)
                                .and_then(|&i| st.library.items.get(i))
                                .cloned();
                            let q: Vec<PathBuf> = st
                                .active_items()
                                .iter()
                                .filter_map(|&i| st.library.items.get(i).map(|it| it.path.clone()))
                                .collect();
                            (item, q, fi)
                        };
                        if let Some(item) = item_opt {
                            {
                                let mut st = st_k.borrow_mut();
                                st.playback_queue = queue;
                                st.playback_pos = q_pos;
                            }
                            let target = item.path.to_string_lossy().to_string();
                            ui_k.player.open_target(&st_k, &target, Some(&item));
                        }
                    }
                    glib::Propagation::Stop
                }
                Key::Page_Up | Key::ChannelUp => {
                    let (active_tab, next) = {
                        let mut st = st_k.borrow_mut();
                        let tab = st.active_tab;
                        let len = st.active_row_count();
                        if len > 0 {
                            let step = 6.min(len);
                            let f = st.active_focused_mut();
                            *f = (*f + len - step) % len;
                        }
                        (tab, st.active_focused())
                    };
                    let page = ui_k.active_page(active_tab);
                    highlight_row(&page.list, &page.scroll, &page.scroller, next, true);
                    update_backdrop(&st_k.borrow(), &ui_k.gallery);
                    glib::Propagation::Stop
                }
                Key::Page_Down | Key::ChannelDown => {
                    let (active_tab, next) = {
                        let mut st = st_k.borrow_mut();
                        let tab = st.active_tab;
                        let len = st.active_row_count();
                        if len > 0 {
                            let f = st.active_focused_mut();
                            *f = (*f + 6) % len;
                        }
                        (tab, st.active_focused())
                    };
                    let page = ui_k.active_page(active_tab);
                    highlight_row(&page.list, &page.scroll, &page.scroller, next, true);
                    update_backdrop(&st_k.borrow(), &ui_k.gallery);
                    glib::Propagation::Stop
                }
                Key::Menu | Key::Tab | Key::m | Key::s | Key::i => {
                    if pop_k.is_visible() {
                        pop_k.popdown();
                    } else {
                        vpop_focus_k.set(0);
                        apply_vpop_focus(&vpop_btns_k, &url_k, &win_k, 0);
                        pop_k.popup();
                    }
                    glib::Propagation::Stop
                }
                Key::Escape | Key::BackSpace | Key::Back => {
                    if pop_k.is_visible() {
                        pop_k.popdown();
                    } else if tv_drill_back(&st_k, &ui_k) {
                        // stepped back one TV drill level
                    } else {
                        win_k.close();
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        }
    });
    window.add_controller(keys);

    // Background auto-discovery & rescan thread (automatically picks up mounted HDDs & new files).
    {
        let (vid_tx, vid_rx) = mpsc::channel::<VideoLibrary>();
        thread::Builder::new()
            .name("neotv-video-watcher".into())
            .spawn(move || {
                let mut last_fp = initial_fp;
                let mut last_roots = roots;
                loop {
                    thread::sleep(Duration::from_secs(4));
                    let cur_roots = video_lib::discover_video_roots();
                    let cur_fp = video_lib::video_fingerprint(&cur_roots);
                    if cur_roots != last_roots || cur_fp != last_fp {
                        let scanned = video_lib::scan_video_library(&cur_roots);
                        last_roots = cur_roots;
                        last_fp = cur_fp;
                        if vid_tx.send(scanned).is_err() {
                            break;
                        }
                    }
                }
            })
            .ok();

        let st_w = state.clone();
        let ui_w = ui.clone();
        glib::timeout_add_local(Duration::from_millis(500), move || {
            let mut latest = None;
            while let Ok(update) = vid_rx.try_recv() {
                latest = Some(update);
            }
            if let Some(new_lib) = latest {
                st_w.borrow_mut().library = new_lib;
                rebuild_list(&st_w, &ui_w);
            }
            glib::ControlFlow::Continue
        });
    }

    // 250ms player HUD refresh & 6s OSD auto-hide timer
    {
        let st_p = state.clone();
        let p = player_ui.clone();
        glib::timeout_add_local(Duration::from_millis(250), move || {
            if p.stack.visible_child_name().as_deref() == Some("player") {
                p.refresh_hud(&st_p);
                let snap = p.backend.poll_state();
                let settings_open = st_p.borrow().settings_open;
                if !snap.paused
                    && !settings_open
                    && p.last_osd_activity.get().elapsed() >= Duration::from_secs(OSD_AUTO_HIDE_SECS)
                {
                    p.hide_osd();
                }
            }
            glib::ControlFlow::Continue
        });
    }

    // External command-file listener (used by neotv-shell context menu & neotv-connect Sailfish remote)
    {
        let st_cmd = state.clone();
        let ui_cmd = ui.clone();
        let p_cmd = player_ui.clone();
        let win_cmd = window.clone();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let cache_base = std::env::var("XDG_CACHE_HOME")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    let h = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
                    PathBuf::from(h).join(".cache")
                });
            let cmd_path = cache_base.join("neotv").join("video-cmd");
            if let Ok(raw) = fs::read_to_string(&cmd_path) {
                let _ = fs::remove_file(&cmd_path);
                match raw.trim() {
                    "launch" => {
                        win_cmd.set_visible(true);
                        win_cmd.unminimize();
                        consume_shell_launch(&st_cmd, &p_cmd);
                        win_cmd.present();
                    }
                    "player" => {
                        win_cmd.set_visible(true);
                        win_cmd.unminimize();
                        p_cmd.stack.set_visible_child_name("player");
                        p_cmd.wake_osd();
                        win_cmd.present();
                    }
                    "show" => {
                        win_cmd.set_visible(true);
                        win_cmd.unminimize();
                        win_cmd.present();
                    }
                    "quit" => {
                        win_cmd.close();
                    }
                    "rescan" => {
                        let roots = video_lib::discover_video_roots();
                        st_cmd.borrow_mut().library = video_lib::scan_video_library(&roots);
                        rebuild_list(&st_cmd, &ui_cmd);
                    }
                    "play-pause" => {
                        if p_cmd.stack.visible_child_name().as_deref() == Some("player") {
                            p_cmd.toggle_pause(&st_cmd);
                        }
                    }
                    "next" => {
                        if p_cmd.stack.visible_child_name().as_deref() == Some("player") {
                            p_cmd.switch_relative_video(&st_cmd, 1);
                        }
                    }
                    "previous" => {
                        if p_cmd.stack.visible_child_name().as_deref() == Some("player") {
                            p_cmd.switch_relative_video(&st_cmd, -1);
                        }
                    }
                    "stop" => {
                        if p_cmd.stack.visible_child_name().as_deref() == Some("player") {
                            p_cmd.close_player(&st_cmd);
                        }
                    }
                    _ => {}
                }
            }
            glib::ControlFlow::Continue
        });
    }

    let reveal_fn: Rc<dyn Fn(Option<String>, bool)> = {
        let win_r = window.clone();
        let st_r = state.clone();
        let p_r = player_ui.clone();
        Rc::new(move |target_opt: Option<String>, launch_from_shell: bool| {
            win_r.set_visible(true);
            win_r.unminimize();
            if launch_from_shell && consume_shell_launch(&st_r, &p_r) {
                // opened straight into fullscreen player
            } else if let Some(target) = target_opt {
                let decoded = decode_cli_target(&target);
                if !decoded.is_empty() {
                    p_r.player_only.set(false);
                    p_r.open_target(&st_r, &decoded, None);
                }
            }
            win_r.present();
        })
    };

    window.connect_close_request(|_| {
        neotv_core::now_playing::clear_if_owner();
        glib::Propagation::Proceed
    });

    window.present();
    reveal_fn
}

fn main() {
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gtk4::gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    let pending_target: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let pending_from_shell: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let reveal_ref: Rc<RefCell<Option<Rc<dyn Fn(Option<String>, bool)>>>> =
        Rc::new(RefCell::new(None));

    let pending_cmd = Rc::clone(&pending_target);
    let pending_fs = Rc::clone(&pending_from_shell);
    app.connect_command_line(move |app, cmd| {
        for arg in cmd.arguments().into_iter().skip(1) {
            if let Some(s) = arg.to_str() {
                if s == "--from-shell" {
                    pending_fs.set(true);
                } else {
                    *pending_cmd.borrow_mut() = Some(s.to_string());
                }
            }
        }
        app.activate();
        0.into()
    });

    app.connect_activate(move |app| {
        let from_shell = pending_from_shell.replace(false);
        let target = pending_target.borrow_mut().take();
        if let Some(reveal) = reveal_ref.borrow().as_ref() {
            reveal(target, from_shell);
        } else {
            let reveal = build_ui(app, target, from_shell);
            *reveal_ref.borrow_mut() = Some(reveal);
        }
    });
    app.run();
}
