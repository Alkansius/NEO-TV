//! NeoTV Music — 10-foot TV music player matching the Figma mockups, backed by `mpv` JSON IPC.
//!
//! Views:
//! - Library view: full-bleed artist/album backdrop, `Music` header, horizontal tabs
//!   (`Artist`, `Albums`, `Songs`, `Genres`, `Year`), circular artist avatars / square covers,
//!   and floating bottom-right mini-player.
//! - Now Playing view: full-bleed artwork, top-left circular Back (`<`), Artist & Track,
//!   right-aligned album cover, full-width thin cyan seek bar, bottom circular transport row,
//!   and slide-out Queue overlay.

mod mpv;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use gtk4::gdk::{Key, Texture};
use gtk4::gio::prelude::FileExt;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Button, CenterBox, ContentFit, EventControllerKey, FileDialog, Image, Label,
    ListBox, ListBoxRow, Orientation, Overlay, Overflow, Picture, PolicyType, Popover,
    PropagationPhase, Range, Revealer, RevealerTransitionType, Scale, ScrolledWindow, SelectionMode,
    Stack, StackTransitionType, gio, pango,
};
use libadwaita as adw;
use libadwaita::prelude::AdwApplicationWindowExt;
use neotv_core::i18n::{Lang, current_lang, pick};
use neotv_core::telemetry;

use neotv_core::artist_backdrop::ArtistBackdrop;
use neotv_core::music_lib::{self as library, GroupEntry, MusicLibrary, Track};
use neotv_core::music_meta as metadata;
use neotv_core::music_tags as tags;
use mpv::{MpvEngine, MpvEvent};

const APP_ID: &str = "org.neotv.Music";
const MUSIC_CSS: &str = include_str!("../style.css");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LibraryTab {
    Artist,
    Albums,
    Songs,
    Genres,
}

impl LibraryTab {
    const ALL: [Self; 4] = [
        Self::Artist,
        Self::Albums,
        Self::Songs,
        Self::Genres,
    ];

    fn index(self) -> usize {
        match self {
            Self::Artist => 0,
            Self::Albums => 1,
            Self::Songs => 2,
            Self::Genres => 3,
        }
    }

    fn stack_name(self) -> &'static str {
        match self {
            Self::Artist => "tab-0",
            Self::Albums => "tab-1",
            Self::Songs => "tab-2",
            Self::Genres => "tab-3",
        }
    }

    fn label(self, lang: Lang) -> &'static str {
        match self {
            Self::Artist => pick(lang, "Artist", "Виконавці", "Artyści", "Künstler", "Artistes"),
            Self::Albums => pick(lang, "Albums", "Альбоми", "Albumy", "Alben", "Albums"),
            Self::Songs => pick(lang, "Songs", "Пісні", "Utwory", "Titel", "Titres"),
            Self::Genres => pick(lang, "Genres", "Жанри", "Gatunki", "Genres", "Genres"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepeatMode {
    Off,
    All,
    One,
}

impl RepeatMode {
    fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    fn icon_name(self) -> &'static str {
        match self {
            Self::One => "media-playlist-repeat-song-symbolic",
            _ => "media-playlist-repeat-symbolic",
        }
    }
}

#[derive(Clone)]
enum DrillState {
    None,
    Tracks { title: String, tracks: Vec<usize> },
}

#[derive(Clone)]
enum RowAction {
    Group(GroupEntry),
    PlayTrack { queue: Vec<usize>, queue_pos: usize },
}

struct PlayerState {
    library: MusicLibrary,
    active_tab: LibraryTab,
    drill: DrillState,
    tab_rows: [Vec<RowAction>; 4],
    tab_focused: [usize; 4],
    drill_rows: Vec<RowAction>,
    drill_focused: usize,
    np_focus: usize,
    last_np_btn: usize,
    queue_focus: usize,

    queue: Vec<usize>,
    queue_pos: Option<usize>,
    paused: bool,
    position: f64,
    duration: f64,
    shuffle: bool,
    repeat: RepeatMode,
    shuffle_seed: u64,
    mpv_unavailable: Option<String>,
    seeking_guard: bool,
    lang: Lang,
}

impl PlayerState {
    fn in_drill(&self) -> bool {
        matches!(self.drill, DrillState::Tracks { .. })
    }

    fn active_rows(&self) -> &[RowAction] {
        if self.in_drill() {
            &self.drill_rows
        } else {
            &self.tab_rows[self.active_tab.index()]
        }
    }

    fn active_focused(&self) -> usize {
        if self.in_drill() {
            self.drill_focused
        } else {
            self.tab_focused[self.active_tab.index()]
        }
    }

    fn active_focused_mut(&mut self) -> &mut usize {
        if matches!(self.drill, DrillState::Tracks { .. }) {
            &mut self.drill_focused
        } else {
            let i = self.active_tab.index();
            &mut self.tab_focused[i]
        }
    }

    fn current_track(&self) -> Option<&Track> {
        let pos = self.queue_pos?;
        let idx = *self.queue.get(pos)?;
        self.library.tracks.get(idx)
    }

    fn next_seed(&mut self) -> u64 {
        // Simple deterministic xorshift64 PRNG for lightweight shuffle without extra crates.
        let mut x = self.shuffle_seed;
        if x == 0 {
            x = 0x9E37_79B9_7F4A_7C15;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.shuffle_seed = x;
        x
    }
}

#[derive(Clone)]
struct SmoothScroller {
    adj: gtk4::Adjustment,
    target: Rc<Cell<Option<f64>>>,
    running: Rc<Cell<bool>>,
}

impl SmoothScroller {
    fn new(adj: gtk4::Adjustment) -> Self {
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
    current_artist: Rc<RefCell<String>>,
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
            while let Ok((ticket, path, is_artist)) = rx.try_recv() {
                if ticket != cur_gen {
                    continue;
                }
                if first_for_ticket.get() != ticket {
                    first_for_ticket.set(ticket);
                    bd_c.set_first_photo(&path, is_artist);
                } else if is_artist {
                    bd_c.push_gallery_photo(&path);
                }
            }
            glib::ControlFlow::Continue
        });
        Self {
            backdrop,
            tx,
            generation,
            current_artist: Rc::new(RefCell::new(String::new())),
        }
    }

    fn widget(&self) -> &ArtistBackdrop {
        &self.backdrop
    }

    fn set_playing(&self, playing: bool) {
        self.backdrop.set_playing(playing);
    }

    fn request(
        &self,
        artist: String,
        song_path: Option<PathBuf>,
        cover_fallback: Option<PathBuf>,
        roots: Vec<PathBuf>,
        debounce_ms: u64,
    ) {
        if artist.is_empty()
            || (*self.current_artist.borrow() == artist && self.backdrop.gallery_len() > 1)
        {
            return;
        }
        *self.current_artist.borrow_mut() = artist.clone();
        let ticket = self.generation.get().wrapping_add(1);
        self.generation.set(ticket);

        let tx = self.tx.clone();
        let gen_c = self.generation.clone();
        let run_fetch = move || {
            if gen_c.get() != ticket {
                return;
            }
            thread::Builder::new()
                .name("neotv-artist-art".into())
                .spawn(move || {
                    metadata::resolve_artist_gallery(
                        &artist,
                        song_path.as_deref(),
                        cover_fallback.as_deref(),
                        &roots,
                        |path, is_artist| {
                            let _ = tx.send((ticket, path, is_artist));
                        },
                    );
                })
                .ok();
        };

        if debounce_ms == 0 {
            run_fetch();
        } else {
            glib::timeout_add_local_once(Duration::from_millis(debounce_ms), run_fetch);
        }
    }
}

#[derive(Clone)]
struct MusicTabPage {
    page_box: gtk4::Box,
    scroll: ScrolledWindow,
    list_box: ListBox,
    scroller: SmoothScroller,
    empty_label: Label,
}

#[derive(Clone)]
struct Widgets {
    window: adw::ApplicationWindow,
    stack: Stack,
    lib_backdrop: GalleryLoader,
    np_backdrop: GalleryLoader,

    tabs_row: gtk4::Box,
    tab_buttons: Rc<Vec<Button>>,
    now_playing_tab_btn: Button,
    drill_title: Label,
    cat_stack: Stack,
    tab_pages: Rc<[MusicTabPage; 4]>,
    drill_page: MusicTabPage,

    np_cover: Image,
    np_cover_fallback: Image,
    np_artist: Label,
    np_title: Label,
    np_time_cur: Label,
    np_time_tot: Label,
    np_seek: Scale,
    np_play_icon: Image,
    np_shuffle_btn: Button,
    np_repeat_btn: Button,
    np_repeat_icon: Image,
    np_transport_btns: Rc<[Button; 6]>,
    np_status_hint: Label,

    queue_revealer: Revealer,
    queue_scroll: ScrolledWindow,
    queue_scroller: SmoothScroller,
    queue_list: ListBox,
}

impl Widgets {
    fn active_page(&self, state: &PlayerState) -> &MusicTabPage {
        if state.in_drill() {
            &self.drill_page
        } else {
            &self.tab_pages[state.active_tab.index()]
        }
    }
}

fn format_time(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return "0:00".to_string();
    }
    let total = secs.floor() as u64;
    let m = total / 60;
    let s = total % 60;
    if m >= 60 {
        format!("{}:{:02}:{:02}", m / 60, m % 60, s)
    } else {
        format!("{m}:{s:02}")
    }
}

fn register_icon_paths() {
    if let Some(display) = gtk4::gdk::Display::default() {
        let theme = gtk4::IconTheme::for_display(&display);
        for dir in [
            "/workspace/build/share/icons",
            "/workspace/share/icons",
            "/usr/share/icons",
        ] {
            let p = Path::new(dir);
            if p.is_dir() {
                theme.add_search_path(p);
            }
        }
    }
}

thread_local! {
    static THUMB_CACHE: RefCell<HashMap<(PathBuf, Option<std::time::SystemTime>, u64), Texture>> =
        RefCell::new(HashMap::new());
}

fn load_square_texture(path: &Path, _size: i32) -> Option<Texture> {
    let meta = std::fs::metadata(path).ok()?;
    let key = (path.to_path_buf(), meta.modified().ok(), meta.len());
    if let Some(tex) = THUMB_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Some(tex);
    }
    let tex = Texture::from_filename(path).ok()?;
    THUMB_CACHE.with(|c| {
        c.borrow_mut().insert(key, tex.clone());
    });
    Some(tex)
}

fn make_cover_widget(path: Option<&Path>, size: i32, circular: bool) -> gtk4::Box {
    let frame = gtk4::Box::new(Orientation::Vertical, 0);
    frame.set_size_request(size, size);
    frame.set_halign(Align::Center);
    frame.set_valign(Align::Center);
    frame.set_hexpand(false);
    frame.set_vexpand(false);
    frame.set_overflow(Overflow::Hidden);
    frame.add_css_class(if circular {
        "neotv-avatar-clip"
    } else {
        "neotv-cover-clip"
    });

    if let Some(p) = path
        && let Some(tex) = load_square_texture(p, size)
    {
        let pic = Picture::for_paintable(&tex);
        pic.set_content_fit(ContentFit::Cover);
        pic.set_can_shrink(true);
        pic.set_size_request(size, size);
        pic.set_hexpand(true);
        pic.set_vexpand(true);
        pic.set_halign(Align::Fill);
        pic.set_valign(Align::Fill);
        frame.append(&pic);
    } else {
        let icon = Image::from_icon_name(if circular {
            "avatar-default-symbolic"
        } else {
            "audio-x-generic-symbolic"
        });
        icon.set_pixel_size((size / 2).max(20));
        icon.set_halign(Align::Center);
        icon.set_valign(Align::Center);
        icon.set_hexpand(true);
        icon.set_vexpand(true);
        icon.add_css_class("neotv-placeholder-icon");
        frame.append(&icon);
    }

    frame
}

fn make_round_btn(icon_name: &str, size: i32, icon_size: i32, extra_class: &str) -> (Button, Image) {
    let icon = Image::from_icon_name(icon_name);
    icon.set_pixel_size(icon_size);
    icon.set_halign(Align::Center);
    icon.set_valign(Align::Center);
    icon.add_css_class("neotv-transport-icon");

    let btn = Button::builder()
        .child(&icon)
        .has_frame(false)
        .can_focus(false)
        .halign(Align::Center)
        .valign(Align::Center)
        .build();
    btn.set_size_request(size, size);
    btn.add_css_class("neotv-round-btn");
    if !extra_class.is_empty() {
        btn.add_css_class(extra_class);
    }
    (btn, icon)
}

fn set_cover_image(img: &Image, fallback: &Image, path: Option<&Path>, size: i32) {
    if let Some(p) = path
        && let Some(tex) = load_square_texture(p, size)
    {
        img.set_paintable(Some(&tex));
        img.set_pixel_size(size);
        img.set_visible(true);
        fallback.set_visible(false);
    } else {
        img.set_paintable(None::<&Texture>);
        img.set_visible(false);
        fallback.set_visible(true);
    }
}

fn apply_np_focus(w: &Widgets, focus: usize) {
    for (i, btn) in w.np_transport_btns.iter().enumerate() {
        if i == focus {
            btn.add_css_class("is-focused");
        } else {
            btn.remove_css_class("is-focused");
        }
    }
    if focus == 6 {
        w.np_seek.add_css_class("is-focused");
    } else {
        w.np_seek.remove_css_class("is-focused");
    }
}

fn highlight_queue_row(w: &Widgets, focused: usize, center_scroll: bool) {
    let mut i = 0usize;
    let mut child = w.queue_list.first_child();
    while let Some(node) = child {
        if let Some(row) = node.downcast_ref::<ListBoxRow>() {
            if let Some(inner) = row.child() {
                if i == focused {
                    inner.add_css_class("is-focused");
                    if center_scroll
                        && let Some(bounds) = row.compute_bounds(&w.queue_list)
                    {
                        let row_center = bounds.y() as f64 + bounds.height() as f64 * 0.5;
                        let target = row_center - w.queue_scroll.vadjustment().page_size() * 0.45;
                        w.queue_scroller.scroll_to(target);
                    }
                } else {
                    inner.remove_css_class("is-focused");
                }
            }
            i += 1;
        }
        child = node.next_sibling();
    }
}

fn sync_now_playing_ui(state: &PlayerState, w: &Widgets) {
    let play_icon = if state.paused {
        "media-playback-start-symbolic"
    } else {
        "media-playback-pause-symbolic"
    };
    w.np_play_icon.set_icon_name(Some(play_icon));

    if state.shuffle {
        w.np_shuffle_btn.add_css_class("is-active");
    } else {
        w.np_shuffle_btn.remove_css_class("is-active");
    }
    w.np_repeat_icon.set_icon_name(Some(state.repeat.icon_name()));
    if state.repeat != RepeatMode::Off {
        w.np_repeat_btn.add_css_class("is-active");
    } else {
        w.np_repeat_btn.remove_css_class("is-active");
    }

    let has_active_playback = state.queue_pos.is_some();
    w.now_playing_tab_btn.set_visible(has_active_playback);
    if !has_active_playback && w.stack.visible_child_name().as_deref() == Some("now-playing") {
        w.queue_revealer.set_reveal_child(false);
        w.stack.set_visible_child_name("library");
    }

    w.np_backdrop.set_playing(!state.paused);
    if let Some(track) = state.current_track() {
        w.np_artist.set_text(&track.artist);
        w.np_title.set_text(&track.title);

        let cover = track.cover_path.as_deref();
        let fallback = cover.map(Path::to_path_buf).or_else(|| track.backdrop_path.clone());
        set_cover_image(&w.np_cover, &w.np_cover_fallback, cover, 316);
        w.np_backdrop.request(
            track.artist.clone(),
            Some(track.path.clone()),
            fallback,
            state.library.roots.clone(),
            0,
        );
    } else {
        let idle_artist = pick(
            state.lang,
            "Nothing Playing",
            "Не вибрано",
            "Nic nie gra",
            "Nichts wird abgespielt",
            "Aucune lecture",
        );
        w.np_artist.set_text(idle_artist);
        w.np_title.set_text(pick(
            state.lang,
            "Pick a track from your library",
            "Виберіть трек у бібліотеці",
            "Wybierz utwór z biblioteki",
            "Wähle einen Titel aus der Bibliothek",
            "Choisissez un titre dans la bibliothèque",
        ));
        w.np_cover.set_visible(false);
        w.np_cover_fallback.set_visible(true);
    }

    if let Some(ref msg) = state.mpv_unavailable {
        let hint = match state.lang {
            Lang::Uk => format!("mpv не знайдено ({msg})"),
            Lang::Pl => format!("Brak mpv ({msg})"),
            Lang::De => format!("mpv nicht verfügbar ({msg})"),
            Lang::Fr => format!("mpv indisponible ({msg})"),
            Lang::En => format!("mpv not available ({msg})"),
        };
        w.np_status_hint.set_text(&hint);
        w.np_status_hint.set_visible(true);
    } else {
        w.np_status_hint.set_visible(false);
    }

    publish_music_now_playing(state);
    update_backdrop_from_row(state, w);
    update_seek_ui(state, w);
}

fn update_seek_ui(state: &PlayerState, w: &Widgets) {
    w.np_time_cur.set_text(&format_time(state.position));
    w.np_time_tot.set_text(&format_time(state.duration));
    if !state.seeking_guard {
        let frac = if state.duration > 0.0 {
            (state.position / state.duration).clamp(0.0, 1.0)
        } else {
            0.0
        };
        w.np_seek.set_value(frac);
    }
}

fn rebuild_queue_list(state: &PlayerState, w: &Widgets, state_rc: &Rc<RefCell<PlayerState>>, engine: &Rc<MpvEngine>) {
    while let Some(child) = w.queue_list.first_child() {
        w.queue_list.remove(&child);
    }
    let active_pos = state.queue_pos;
    for (q_idx, &t_idx) in state.queue.iter().enumerate() {
        let Some(track) = state.library.tracks.get(t_idx) else {
            continue;
        };
        let box_row = gtk4::Box::new(Orientation::Vertical, 2);
        box_row.add_css_class("neotv-queue-item");
        if Some(q_idx) == active_pos {
            box_row.add_css_class("is-playing");
        }
        let title = Label::new(Some(&track.title));
        title.set_halign(Align::Start);
        title.set_ellipsize(pango::EllipsizeMode::End);
        title.add_css_class("neotv-queue-title");

        let sub = Label::new(Some(&format!("{} — {}", track.artist, track.album)));
        sub.set_halign(Align::Start);
        sub.set_ellipsize(pango::EllipsizeMode::End);
        sub.add_css_class("neotv-queue-sub");

        box_row.append(&title);
        box_row.append(&sub);

        let row = ListBoxRow::new();
        row.set_child(Some(&box_row));
        row.add_css_class("neotv-list-row");
        row.set_can_focus(false);

        let click = gtk4::GestureClick::new();
        let st_c = state_rc.clone();
        let w_c = w.clone();
        let eng_c = engine.clone();
        click.connect_released(move |_, _, _, _| {
            play_queue_index(&st_c, &w_c, &eng_c, q_idx);
            w_c.queue_revealer.set_reveal_child(false);
        });
        row.add_controller(click);
        w.queue_list.append(&row);
    }
}

fn highlight_library_row(page: &MusicTabPage, focused: usize, center_scroll: bool) {
    let mut i = 0usize;
    let mut child = page.list_box.first_child();
    while let Some(node) = child {
        if let Some(row) = node.downcast_ref::<ListBoxRow>() {
            if i == focused {
                row.add_css_class("is-focused");
                if center_scroll
                    && let Some(bounds) = row.compute_bounds(&page.list_box)
                {
                    let row_center = bounds.y() as f64 + bounds.height() as f64 * 0.5;
                    let target = row_center - page.scroll.vadjustment().page_size() * 0.45;
                    page.scroller.scroll_to(target);
                }
            } else {
                row.remove_css_class("is-focused");
            }
            i += 1;
        }
        child = node.next_sibling();
    }
}

fn publish_music_now_playing(state: &PlayerState) {
    if state.queue_pos.is_some()
        && !state.paused
        && let Some(track) = state.current_track()
    {
        let np = neotv_core::now_playing::NowPlayingState {
            kind: "music".to_string(),
            playing: true,
            pid: std::process::id(),
            key: metadata::primary_artist(&track.artist),
            photo_dirs: metadata::artist_photo_dirs(&track.artist, &state.library.roots),
            fallback_image: track.backdrop_path.clone().or_else(|| track.cover_path.clone()),
        };
        neotv_core::now_playing::write_state(&np);
    } else {
        neotv_core::now_playing::clear_if_owner();
    }
}

fn update_backdrop_from_row(state: &PlayerState, w: &Widgets) {
    if neotv_core::now_playing::sync_backdrop_enabled()
        && state.queue_pos.is_some()
        && !state.paused
        && let Some(track) = state.current_track()
    {
        w.lib_backdrop.request(
            track.artist.clone(),
            Some(track.path.clone()),
            track.backdrop_path.clone().or_else(|| track.cover_path.clone()),
            state.library.roots.clone(),
            0,
        );
        return;
    }
    let req: Option<(String, Option<PathBuf>, Option<PathBuf>)> =
        match state.active_rows().get(state.active_focused()) {
        Some(RowAction::Group(g)) => {
            let first_track = g.tracks.first().and_then(|&ti| state.library.tracks.get(ti));
            let artist_name = match state.active_tab {
                LibraryTab::Artist => g.title.clone(),
                LibraryTab::Albums => g.subtitle.clone(),
                _ => first_track
                    .map(|t| t.artist.clone())
                    .unwrap_or_else(|| g.title.clone()),
            };
            let song_path = first_track.map(|t| t.path.clone());
            let fallback = g.backdrop_path.clone().or_else(|| g.image_path.clone());
            Some((artist_name, song_path, fallback))
        }
        Some(RowAction::PlayTrack { queue, queue_pos }) => queue
            .get(*queue_pos)
            .and_then(|&ti| state.library.tracks.get(ti))
            .map(|t| {
                (
                    t.artist.clone(),
                    Some(t.path.clone()),
                    t.backdrop_path.clone().or_else(|| t.cover_path.clone()),
                )
            }),
        None => state.current_track().map(|t| {
            (
                t.artist.clone(),
                Some(t.path.clone()),
                t.backdrop_path.clone().or_else(|| t.cover_path.clone()),
            )
        }),
    };
    if let Some((artist, song_path, fallback)) = req {
        w.lib_backdrop
            .request(artist, song_path, fallback, state.library.roots.clone(), 120);
    }
}

fn apply_music_tab_chrome(w: &Widgets, active_tab: LibraryTab) {
    let active_idx = active_tab.index();
    for (idx, btn) in w.tab_buttons.iter().enumerate() {
        if idx == active_idx {
            btn.add_css_class("is-active");
        } else {
            btn.remove_css_class("is-active");
        }
    }
    for i in 0..4 {
        let cls = format!("is-tab-{i}");
        if i == active_idx {
            w.tabs_row.add_css_class(&cls);
        } else {
            w.tabs_row.remove_css_class(&cls);
        }
    }
}

fn populate_music_page(
    page: &MusicTabPage,
    actions: &[RowAction],
    active_tab: LibraryTab,
    is_artist_list: bool,
    circular: bool,
    is_drill: bool,
    state_rc: &Rc<RefCell<PlayerState>>,
    w: &Widgets,
    engine: &Rc<MpvEngine>,
) {
    while let Some(child) = page.list_box.first_child() {
        page.list_box.remove(&child);
    }

    let is_empty = actions.is_empty();
    page.empty_label.set_visible(is_empty);
    page.scroll.set_visible(!is_empty);

    if is_empty {
        let (root_disp, lang) = {
            let st = state_rc.borrow();
            let disp = st
                .library
                .roots
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            (disp, st.lang)
        };
        let empty_msg = match lang {
            Lang::Uk => format!("Музику не знайдено в {root_disp}\nВідкрийте меню зліва вгорі, щоб вибрати папку"),
            Lang::Pl => format!("Nie znaleziono muzyki w {root_disp}\nOtwórz menu w lewym górnym rogu, aby wybrać folder"),
            Lang::De => format!("Keine Musik in {root_disp} gefunden\nÖffne das Menü oben links, um einen Ordner zu wählen"),
            Lang::Fr => format!("Aucune musique trouvée dans {root_disp}\nOuvrez le menu en haut à gauche pour choisir un dossier"),
            Lang::En => format!("No music found in {root_disp}\nOpen the top-left menu to pick a folder"),
        };
        page.empty_label.set_text(&empty_msg);
        page.scroller.reset();
        return;
    }

    for (row_idx, act) in actions.iter().enumerate() {
        let (title_text, subtitle_text, art_path) = match act {
            RowAction::Group(g) => {
                let show_sub = !matches!(active_tab, LibraryTab::Artist | LibraryTab::Albums);
                let sub = if show_sub {
                    Some(g.subtitle.clone())
                } else {
                    None
                };
                (g.title.clone(), sub, g.image_path.clone())
            }
            RowAction::PlayTrack { queue, queue_pos } => {
                let st = state_rc.borrow();
                if let Some(t) = queue.get(*queue_pos).and_then(|&ti| st.library.tracks.get(ti)) {
                    let sub = format!("{} — {}", t.artist, t.album);
                    (t.title.clone(), Some(sub), t.cover_path.clone())
                } else {
                    continue;
                }
            }
        };

        let text_col = gtk4::Box::new(Orientation::Vertical, 4);
        text_col.set_valign(Align::Center);
        text_col.set_hexpand(true);

        let title_lbl = Label::new(Some(&title_text));
        title_lbl.set_halign(Align::Start);
        title_lbl.set_ellipsize(pango::EllipsizeMode::End);
        title_lbl.add_css_class("neotv-row-title");
        text_col.append(&title_lbl);

        if let Some(sub) = subtitle_text {
            let sub_lbl = Label::new(Some(&sub));
            sub_lbl.set_halign(Align::Start);
            sub_lbl.set_ellipsize(pango::EllipsizeMode::End);
            sub_lbl.add_css_class("neotv-row-sub");
            text_col.append(&sub_lbl);
        }

        let hbox = gtk4::Box::new(Orientation::Horizontal, 24);
        hbox.add_css_class("neotv-lib-row-inner");
        if !is_artist_list {
            let art_size = if active_tab == LibraryTab::Albums && !is_drill {
                128
            } else {
                76
            };
            let art = make_cover_widget(art_path.as_deref(), art_size, circular);
            hbox.append(&art);
        }
        hbox.append(&text_col);

        let row = ListBoxRow::new();
        row.set_child(Some(&hbox));
        row.add_css_class("neotv-list-row");
        row.set_can_focus(false);

        let click = gtk4::GestureClick::new();
        let st_c = state_rc.clone();
        let w_c = w.clone();
        let eng_c = engine.clone();
        let tab_idx = active_tab.index();
        click.connect_released(move |_, _, _, _| {
            {
                let mut st = st_c.borrow_mut();
                if is_drill {
                    st.drill_focused = row_idx;
                } else {
                    st.tab_focused[tab_idx] = row_idx;
                }
            }
            activate_library_row(&st_c, &w_c, &eng_c, row_idx);
        });
        row.add_controller(click);

        page.list_box.append(&row);
    }
}

fn switch_music_tab(
    state_rc: &Rc<RefCell<PlayerState>>,
    w: &Widgets,
    new_tab: LibraryTab,
    slide_left: bool,
) {
    let (focused, same_non_drill) = {
        let mut st = state_rc.borrow_mut();
        let was_drill = st.in_drill();
        let same = !was_drill && st.active_tab == new_tab;
        st.active_tab = new_tab;
        st.drill = DrillState::None;
        (st.tab_focused[new_tab.index()], same)
    };
    if same_non_drill {
        return;
    }
    apply_music_tab_chrome(w, new_tab);
    w.cat_stack.set_transition_type(if slide_left {
        StackTransitionType::SlideLeft
    } else {
        StackTransitionType::SlideRight
    });
    w.cat_stack.set_visible_child_name(new_tab.stack_name());
    highlight_library_row(&w.tab_pages[new_tab.index()], focused, false);
    update_backdrop_from_row(&state_rc.borrow(), w);
}

fn enter_drill(
    state_rc: &Rc<RefCell<PlayerState>>,
    w: &Widgets,
    engine: &Rc<MpvEngine>,
    title: String,
    tracks: Vec<usize>,
) {
    let active_tab = {
        let mut st = state_rc.borrow_mut();
        st.drill = DrillState::Tracks {
            title: title.clone(),
            tracks: tracks.clone(),
        };
        st.active_tab
    };
    let mut actions = Vec::with_capacity(tracks.len());
    for pos in 0..tracks.len() {
        actions.push(RowAction::PlayTrack {
            queue: tracks.clone(),
            queue_pos: pos,
        });
    }
    w.drill_title.set_text(&title);
    populate_music_page(&w.drill_page, &actions, active_tab, false, false, true, state_rc, w, engine);
    {
        let mut st = state_rc.borrow_mut();
        st.drill_rows = actions;
        st.drill_focused = 0;
    }
    w.drill_page.scroller.reset();
    highlight_library_row(&w.drill_page, 0, false);
    w.cat_stack.set_transition_type(StackTransitionType::SlideLeft);
    w.cat_stack.set_visible_child_name("drill");
    update_backdrop_from_row(&state_rc.borrow(), w);
}

fn exit_drill(state_rc: &Rc<RefCell<PlayerState>>, w: &Widgets) {
    let active_tab = {
        let mut st = state_rc.borrow_mut();
        if !st.in_drill() {
            return;
        }
        st.drill = DrillState::None;
        st.active_tab
    };
    w.cat_stack.set_transition_type(StackTransitionType::SlideRight);
    w.cat_stack.set_visible_child_name(active_tab.stack_name());
    update_backdrop_from_row(&state_rc.borrow(), w);
}

fn rebuild_library_list(
    state_rc: &Rc<RefCell<PlayerState>>,
    w: &Widgets,
    engine: &Rc<MpvEngine>,
) {
    let (active_tab, drill) = {
        let st = state_rc.borrow();
        (st.active_tab, st.drill.clone())
    };

    for (tab_idx, tab) in LibraryTab::ALL.into_iter().enumerate() {
        let (actions, circular) = {
            let st = state_rc.borrow();
            let mut list = Vec::new();
            let mut circ = false;
            match tab {
                LibraryTab::Artist => {
                    circ = true;
                    for g in &st.library.artists {
                        list.push(RowAction::Group(g.clone()));
                    }
                }
                LibraryTab::Albums => {
                    for g in &st.library.albums {
                        list.push(RowAction::Group(g.clone()));
                    }
                }
                LibraryTab::Genres => {
                    for g in &st.library.genres {
                        list.push(RowAction::Group(g.clone()));
                    }
                }
                LibraryTab::Songs => {
                    let queue: Vec<usize> = (0..st.library.tracks.len()).collect();
                    for pos in 0..queue.len() {
                        list.push(RowAction::PlayTrack {
                            queue: queue.clone(),
                            queue_pos: pos,
                        });
                    }
                }
            }
            (list, circ)
        };
        let is_artist_list = tab == LibraryTab::Artist;
        let page = &w.tab_pages[tab_idx];
        populate_music_page(page, &actions, tab, is_artist_list, circular, false, state_rc, w, engine);

        let focused = {
            let mut st = state_rc.borrow_mut();
            let clamped = if actions.is_empty() {
                0
            } else {
                st.tab_focused[tab_idx].min(actions.len() - 1)
            };
            st.tab_rows[tab_idx] = actions;
            st.tab_focused[tab_idx] = clamped;
            clamped
        };
        if focused == 0 {
            page.scroller.reset();
        }
        highlight_library_row(page, focused, false);
    }

    let visible_name = match drill {
        DrillState::None => active_tab.stack_name(),
        DrillState::Tracks { title, tracks } => {
            let mut actions = Vec::with_capacity(tracks.len());
            for pos in 0..tracks.len() {
                actions.push(RowAction::PlayTrack {
                    queue: tracks.clone(),
                    queue_pos: pos,
                });
            }
            w.drill_title.set_text(&title);
            populate_music_page(&w.drill_page, &actions, active_tab, false, false, true, state_rc, w, engine);
            let focused = {
                let mut st = state_rc.borrow_mut();
                let clamped = if actions.is_empty() {
                    0
                } else {
                    st.drill_focused.min(actions.len() - 1)
                };
                st.drill_rows = actions;
                st.drill_focused = clamped;
                clamped
            };
            if focused == 0 {
                w.drill_page.scroller.reset();
            }
            highlight_library_row(&w.drill_page, focused, false);
            "drill"
        }
    };

    apply_music_tab_chrome(w, active_tab);
    w.cat_stack.set_transition_type(StackTransitionType::None);
    w.cat_stack.set_visible_child_name(visible_name);
    update_backdrop_from_row(&state_rc.borrow(), w);
}

fn activate_library_row(
    state_rc: &Rc<RefCell<PlayerState>>,
    w: &Widgets,
    engine: &Rc<MpvEngine>,
    row_idx: usize,
) {
    let action = state_rc.borrow().active_rows().get(row_idx).cloned();
    match action {
        Some(RowAction::Group(g)) => {
            enter_drill(state_rc, w, engine, g.title, g.tracks);
        }
        Some(RowAction::PlayTrack { queue, queue_pos }) => {
            state_rc.borrow_mut().queue = queue;
            play_queue_index(state_rc, w, engine, queue_pos);
            w.stack.set_transition_type(StackTransitionType::Crossfade);
            w.stack.set_visible_child_name("now-playing");
        }
        None => {}
    }
}

fn play_queue_index(
    state_rc: &Rc<RefCell<PlayerState>>,
    w: &Widgets,
    engine: &Rc<MpvEngine>,
    queue_pos: usize,
) {
    let path_opt = {
        let mut st = state_rc.borrow_mut();
        if queue_pos >= st.queue.len() {
            return;
        }
        st.queue_pos = Some(queue_pos);
        st.paused = false;
        st.position = 0.0;
        st.duration = 0.0;
        st.current_track().map(|t| t.path.clone())
    };
    if let Some(p) = path_opt {
        engine.load(p);
    }
    let st = state_rc.borrow();
    sync_now_playing_ui(&st, w);
    drop(st);
    rebuild_queue_list(&state_rc.borrow(), w, state_rc, engine);
}

fn play_next(
    state_rc: &Rc<RefCell<PlayerState>>,
    w: &Widgets,
    engine: &Rc<MpvEngine>,
    from_eof: bool,
) {
    let next_idx = {
        let mut st = state_rc.borrow_mut();
        let len = st.queue.len();
        if len == 0 {
            return;
        }
        let cur = st.queue_pos.unwrap_or(0);
        if from_eof && st.repeat == RepeatMode::One {
            Some(cur)
        } else if st.shuffle && len > 1 {
            let r = (st.next_seed() as usize) % (len - 1);
            Some(if r >= cur { r + 1 } else { r })
        } else if cur + 1 < len {
            Some(cur + 1)
        } else if st.repeat == RepeatMode::All || !from_eof {
            Some(0)
        } else {
            st.paused = true;
            None
        }
    };
    if let Some(idx) = next_idx {
        play_queue_index(state_rc, w, engine, idx);
    } else {
        engine.stop();
        sync_now_playing_ui(&state_rc.borrow(), w);
    }
}

fn play_prev(state_rc: &Rc<RefCell<PlayerState>>, w: &Widgets, engine: &Rc<MpvEngine>) {
    let (restart, prev_idx) = {
        let st = state_rc.borrow();
        let len = st.queue.len();
        if len == 0 {
            return;
        }
        if st.position > 4.0 {
            (true, None)
        } else {
            let cur = st.queue_pos.unwrap_or(0);
            let p = if cur > 0 { cur - 1 } else { len - 1 };
            (false, Some(p))
        }
    };
    if restart {
        engine.seek_abs(0.0);
    } else if let Some(idx) = prev_idx {
        play_queue_index(state_rc, w, engine, idx);
    }
}

fn toggle_play_pause(state_rc: &Rc<RefCell<PlayerState>>, w: &Widgets, engine: &Rc<MpvEngine>) {
    let has_track = state_rc.borrow().queue_pos.is_some();
    if !has_track {
        // Start first track from library if nothing is queued yet.
        let first_track = if state_rc.borrow().library.tracks.is_empty() {
            None
        } else {
            let q: Vec<usize> = (0..state_rc.borrow().library.tracks.len()).collect();
            state_rc.borrow_mut().queue = q;
            Some(0)
        };
        if let Some(idx) = first_track {
            play_queue_index(state_rc, w, engine, idx);
        }
        return;
    }
    engine.toggle_pause();
    let mut st = state_rc.borrow_mut();
    st.paused = !st.paused;
    sync_now_playing_ui(&st, w);
}

fn music_launch_path() -> PathBuf {
    let cache_base = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let h = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
            PathBuf::from(h).join(".cache")
        });
    cache_base.join("neotv").join("music-launch.json")
}

fn consume_shell_launch(
    state_rc: &Rc<RefCell<PlayerState>>,
    w: &Widgets,
    eng: &Rc<MpvEngine>,
    player_only: &Rc<Cell<bool>>,
    unknown_lbl: &str,
) -> bool {
    let path = music_launch_path();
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
    let start_idx = v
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

    let cache_dir = library::cache_covers_dir();
    let queue: Vec<usize> = {
        let mut st = state_rc.borrow_mut();
        let mut lookup: HashMap<PathBuf, usize> = st
            .library
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| (fs::canonicalize(&t.path).unwrap_or_else(|_| t.path.clone()), i))
            .collect();
        let mut q = Vec::with_capacity(paths.len());
        for p in paths {
            let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if let Some(&idx) = lookup.get(&canon) {
                q.push(idx);
            } else if p.is_file() {
                let (tag, cover) = tags::read_tags_and_cover(&p, &cache_dir, true);
                let stem = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Track")
                    .to_string();
                let track = Track {
                    title: tag.title.unwrap_or(stem),
                    artist: tag
                        .album_artist
                        .or(tag.artist)
                        .unwrap_or_else(|| unknown_lbl.to_string()),
                    album: tag.album.unwrap_or_else(|| unknown_lbl.to_string()),
                    genre: tag.genre.unwrap_or_else(|| unknown_lbl.to_string()),
                    year: tag.year,
                    track_number: tag.track_number.unwrap_or(1),
                    cover_path: cover,
                    backdrop_path: None,
                    path: p,
                };
                let idx = st.library.tracks.len();
                st.library.tracks.push(track);
                lookup.insert(canon, idx);
                q.push(idx);
            }
        }
        q
    };
    if queue.is_empty() {
        return false;
    }
    let pos = start_idx.min(queue.len() - 1);
    player_only.set(p_only);
    state_rc.borrow_mut().queue = queue;
    play_queue_index(state_rc, w, eng, pos);
    state_rc.borrow_mut().np_focus = 2;
    apply_np_focus(w, 2);
    w.queue_revealer.set_reveal_child(false);
    w.stack.set_transition_type(StackTransitionType::None);
    w.stack.set_visible_child_name("now-playing");
    true
}

fn build_ui(
    app: &adw::Application,
    cli_paths: Vec<PathBuf>,
    from_shell: bool,
) -> Rc<dyn Fn(bool, bool, Vec<PathBuf>)> {
    neotv_core::init_dark_theme(MUSIC_CSS);
    register_icon_paths();

    let lang = current_lang();
    let unknown_lbl = pick(lang, "Unknown", "Невідомо", "Nieznany", "Unbekannt", "Inconnu");
    let music_roots = library::discover_music_roots();
    let initial_fp = library::library_fingerprint(&music_roots);
    let lib = library::scan_libraries(&music_roots, unknown_lbl);

    let engine = Rc::new(MpvEngine::spawn());

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(pick(
            lang,
            "NeoTV Music",
            "NeoTV Музика",
            "NeoTV Muzyka",
            "NeoTV Musik",
            "NeoTV Musique",
        ))
        .default_width(1280)
        .default_height(720)
        .build();
    window.add_css_class("neotv-music-window");
    neotv_core::remote::install_remote_first_cursor(&window);

    // ── View 1: Library (matches Figma Images 1 & 2) ──────────────────────
    let lib_bd_widget = ArtistBackdrop::default();
    lib_bd_widget.set_hexpand(true);
    lib_bd_widget.set_vexpand(true);
    lib_bd_widget.set_playing(true);
    let lib_backdrop = GalleryLoader::new(lib_bd_widget);

    let lib_scrim = gtk4::Box::new(Orientation::Vertical, 0);
    lib_scrim.add_css_class("neotv-music-scrim");
    lib_scrim.set_hexpand(true);
    lib_scrim.set_vexpand(true);
    lib_scrim.set_can_target(false);

    // Title-anchored library menu popover (matches Video layout; opens via Menu key or clicking title)
    let menu_box = gtk4::Box::new(Orientation::Vertical, 6);
    menu_box.add_css_class("neotv-pop-box");
    let pick_folder_btn = Button::with_label(pick(
        lang,
        "Choose Music Folder...",
        "Вибрати папку музики...",
        "Wybierz folder muzyki...",
        "Musikordner wählen...",
        "Choisir le dossier musical...",
    ));
    pick_folder_btn.add_css_class("neotv-pop-item");
    pick_folder_btn.set_can_focus(false);
    let rescan_btn = Button::with_label(pick(
        lang,
        "Rescan Library",
        "Оновити бібліотеку",
        "Odśwież bibliotekę",
        "Bibliothek neu scannen",
        "Actualiser la bibliothèque",
    ));
    rescan_btn.add_css_class("neotv-pop-item");
    rescan_btn.set_can_focus(false);
    let fetch_meta_btn = Button::with_label(pick(
        lang,
        "Fetch Tags & Covers (MusicBrainz / Last.fm)",
        "Підтягнути теги й обкладинки (MusicBrainz / Last.fm)",
        "Pobierz tagi i okładki (MusicBrainz / Last.fm)",
        "Tags & Cover laden (MusicBrainz / Last.fm)",
        "Récupérer tags et pochettes (MusicBrainz / Last.fm)",
    ));
    fetch_meta_btn.add_css_class("neotv-pop-item");
    fetch_meta_btn.set_can_focus(false);
    menu_box.append(&pick_folder_btn);
    menu_box.append(&rescan_btn);
    menu_box.append(&fetch_meta_btn);

    let pop_focus = Rc::new(Cell::new(0usize));
    let pop_buttons = Rc::new([
        pick_folder_btn.clone(),
        rescan_btn.clone(),
        fetch_meta_btn.clone(),
    ]);
    let apply_pop_focus = |btns: &[Button; 3], focused: usize| {
        for (i, b) in btns.iter().enumerate() {
            if i == focused {
                b.add_css_class("is-focused");
            } else {
                b.remove_css_class("is-focused");
            }
        }
    };

    let title_lbl = Label::new(Some(pick(lang, "Music", "Музика", "Muzyka", "Musik", "Musique")));
    title_lbl.add_css_class("neotv-music-title");
    title_lbl.set_halign(Align::Start);

    let menu_pop = Popover::new();
    menu_pop.set_parent(&title_lbl);
    menu_pop.set_child(Some(&menu_box));
    menu_pop.add_css_class("neotv-popover");

    {
        let click = gtk4::GestureClick::new();
        click.set_button(1);
        let pop_c = menu_pop.clone();
        let pf_c = pop_focus.clone();
        let pb_c = pop_buttons.clone();
        click.connect_released(move |_, _, _, _| {
            if pop_c.is_visible() {
                pop_c.popdown();
            } else {
                pf_c.set(0);
                apply_pop_focus(&pb_c, 0);
                pop_c.popup();
            }
        });
        title_lbl.add_controller(click);
    }

    let mut tab_btns = Vec::new();
    let tabs_row = gtk4::Box::new(Orientation::Horizontal, 36);
    tabs_row.add_css_class("neotv-tabs-row");
    for tab in LibraryTab::ALL {
        let btn = Button::with_label(tab.label(lang));
        btn.add_css_class("neotv-tab-btn");
        btn.set_has_frame(false);
        btn.set_can_focus(false);
        tabs_row.append(&btn);
        tab_btns.push(btn);
    }
    let now_playing_tab_btn = Button::with_label(pick(
        lang,
        "Now Playing",
        "Відтворюється зараз",
        "Teraz odtwarzane",
        "Wird abgespielt",
        "En cours",
    ));
    now_playing_tab_btn.add_css_class("neotv-tab-btn");
    now_playing_tab_btn.add_css_class("neotv-np-tab");
    now_playing_tab_btn.set_has_frame(false);
    now_playing_tab_btn.set_can_focus(false);
    now_playing_tab_btn.set_valign(Align::Center);
    now_playing_tab_btn.set_visible(false);
    tabs_row.append(&now_playing_tab_btn);
    let tab_buttons = Rc::new(tab_btns);

    // Drill-down header (placed inside the "drill" slide page so it slides with the tracks)
    let (drill_back_btn, _) = make_round_btn("go-previous-symbolic", 42, 22, "is-small");
    let drill_title = Label::new(None);
    drill_title.add_css_class("neotv-drill-title");
    drill_title.set_halign(Align::Start);
    let drill_header = gtk4::Box::new(Orientation::Horizontal, 16);
    drill_header.add_css_class("neotv-drill-header");
    drill_header.append(&drill_back_btn);
    drill_header.append(&drill_title);

    let make_music_page = |opt_header: Option<&gtk4::Box>| -> MusicTabPage {
        let list_box = ListBox::new();
        list_box.set_selection_mode(SelectionMode::None);
        list_box.set_can_focus(false);
        list_box.add_css_class("neotv-lib-list");

        let scroll = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .vexpand(true)
            .hexpand(true)
            .can_focus(false)
            .child(&list_box)
            .build();
        scroll.add_css_class("neotv-lib-scroll");
        let scroller = SmoothScroller::new(scroll.vadjustment());

        let empty_label = Label::new(None);
        empty_label.add_css_class("neotv-empty-label");
        empty_label.set_justify(gtk4::Justification::Center);
        empty_label.set_vexpand(true);
        empty_label.set_visible(false);

        let page_box = gtk4::Box::new(Orientation::Vertical, 4);
        page_box.set_hexpand(true);
        page_box.set_vexpand(true);
        if let Some(hdr) = opt_header {
            page_box.append(hdr);
        }
        page_box.append(&scroll);
        page_box.append(&empty_label);

        MusicTabPage {
            page_box,
            scroll,
            list_box,
            scroller,
            empty_label,
        }
    };

    let tab_pages = Rc::new([
        make_music_page(None),
        make_music_page(None),
        make_music_page(None),
        make_music_page(None),
    ]);
    let drill_page = make_music_page(Some(&drill_header));

    let cat_stack = Stack::new();
    cat_stack.set_hhomogeneous(true);
    cat_stack.set_vhomogeneous(true);
    cat_stack.set_interpolate_size(false);
    cat_stack.set_transition_duration(280);
    cat_stack.set_hexpand(true);
    cat_stack.set_vexpand(true);
    for (i, tab) in LibraryTab::ALL.into_iter().enumerate() {
        cat_stack.add_named(&tab_pages[i].page_box, Some(tab.stack_name()));
    }
    cat_stack.add_named(&drill_page.page_box, Some("drill"));

    let header_col = gtk4::Box::new(Orientation::Vertical, 10);
    header_col.add_css_class("neotv-lib-header");
    header_col.append(&title_lbl);
    header_col.append(&tabs_row);

    let lib_content = gtk4::Box::new(Orientation::Vertical, 8);
    lib_content.set_hexpand(true);
    lib_content.set_vexpand(true);
    lib_content.append(&header_col);
    lib_content.append(&cat_stack);

    let lib_overlay = Overlay::new();
    lib_overlay.set_hexpand(true);
    lib_overlay.set_vexpand(true);
    lib_overlay.set_child(Some(lib_backdrop.widget()));
    lib_overlay.add_overlay(&lib_scrim);
    lib_overlay.add_overlay(&lib_content);

    // ── View 2: Fullscreen Now Playing (matches Figma Image 3) ────────────
    let np_bd_widget = ArtistBackdrop::default();
    np_bd_widget.set_hexpand(true);
    np_bd_widget.set_vexpand(true);
    np_bd_widget.set_playing(false);
    let np_backdrop = GalleryLoader::new(np_bd_widget);

    let np_scrim = gtk4::Box::new(Orientation::Vertical, 0);
    np_scrim.add_css_class("neotv-np-scrim");
    np_scrim.set_hexpand(true);
    np_scrim.set_vexpand(true);
    np_scrim.set_can_target(false);

    let (np_back_btn, _) = make_round_btn("go-previous-symbolic", 44, 22, "is-np-back");
    np_back_btn.set_halign(Align::Start);
    np_back_btn.set_valign(Align::Start);

    let np_status_hint = Label::new(None);
    np_status_hint.add_css_class("neotv-status-hint");
    np_status_hint.set_halign(Align::End);
    np_status_hint.set_visible(false);

    let np_top_bar = CenterBox::new();
    np_top_bar.add_css_class("neotv-np-top");
    np_top_bar.add_css_class("neotv-np-chrome");
    np_top_bar.set_start_widget(Some(&np_back_btn));
    np_top_bar.set_end_widget(Some(&np_status_hint));

    let np_artist = Label::new(Some(pick(
        lang,
        "Nothing Playing",
        "Не вибрано",
        "Nic nie gra",
        "Nichts wird abgespielt",
        "Aucune lecture",
    )));
    np_artist.add_css_class("neotv-np-artist");
    np_artist.set_halign(Align::Start);
    np_artist.set_ellipsize(pango::EllipsizeMode::End);

    let np_title = Label::new(None);
    np_title.add_css_class("neotv-np-title");
    np_title.set_halign(Align::Start);
    np_title.set_ellipsize(pango::EllipsizeMode::End);

    let np_time_cur = Label::new(Some("0:00"));
    np_time_cur.add_css_class("neotv-np-time");
    let np_time_sep = Label::new(Some(" / "));
    np_time_sep.add_css_class("neotv-np-time");
    let np_time_tot = Label::new(Some("0:00"));
    np_time_tot.add_css_class("neotv-np-time");
    let np_times = gtk4::Box::new(Orientation::Horizontal, 0);
    np_times.set_margin_top(6);
    np_times.append(&np_time_cur);
    np_times.append(&np_time_sep);
    np_times.append(&np_time_tot);

    let np_meta_col = gtk4::Box::new(Orientation::Vertical, 4);
    np_meta_col.add_css_class("neotv-np-chrome");
    np_meta_col.set_valign(Align::End);
    np_meta_col.set_hexpand(true);
    np_meta_col.append(&np_artist);
    np_meta_col.append(&np_title);
    np_meta_col.append(&np_times);

    let np_cover = Image::new();
    np_cover.set_pixel_size(316);
    np_cover.set_size_request(316, 316);
    np_cover.set_halign(Align::Center);
    np_cover.set_valign(Align::Center);
    np_cover.set_hexpand(false);
    np_cover.set_vexpand(false);
    np_cover.set_visible(false);
    let np_cover_fallback = Image::from_icon_name("audio-x-generic-symbolic");
    np_cover_fallback.set_pixel_size(128);
    np_cover_fallback.set_halign(Align::Center);
    np_cover_fallback.set_valign(Align::Center);
    np_cover_fallback.set_hexpand(true);
    np_cover_fallback.set_vexpand(true);
    np_cover_fallback.add_css_class("neotv-placeholder-icon");
    let np_cover_box = gtk4::Box::new(Orientation::Vertical, 0);
    np_cover_box.set_size_request(316, 316);
    np_cover_box.set_hexpand(false);
    np_cover_box.set_vexpand(false);
    np_cover_box.set_overflow(Overflow::Hidden);
    np_cover_box.add_css_class("neotv-np-cover");
    np_cover_box.append(&np_cover);
    np_cover_box.append(&np_cover_fallback);

    let np_info_row = gtk4::Box::new(Orientation::Horizontal, 28);
    np_info_row.add_css_class("neotv-np-info");
    np_info_row.set_valign(Align::End);
    np_info_row.append(&np_meta_col);
    np_info_row.append(&np_cover_box);

    let np_seek = Scale::with_range(Orientation::Horizontal, 0.0, 1.0, 0.001);
    np_seek.set_draw_value(false);
    np_seek.set_hexpand(true);
    np_seek.add_css_class("neotv-np-seek");

    let (np_queue_btn, _) = make_round_btn("view-list-symbolic", 48, 22, "");
    let (np_prev_btn, _) = make_round_btn("media-skip-backward-symbolic", 50, 22, "");
    let (np_play_btn, np_play_icon) =
        make_round_btn("media-playback-start-symbolic", 68, 30, "is-primary");
    let (np_next_btn, _) = make_round_btn("media-skip-forward-symbolic", 50, 22, "");
    let (np_shuffle_btn, _) = make_round_btn("media-playlist-shuffle-symbolic", 48, 20, "");
    let (np_repeat_btn, np_repeat_icon) =
        make_round_btn("media-playlist-repeat-symbolic", 48, 20, "");

    let np_center_controls = gtk4::Box::new(Orientation::Horizontal, 26);
    np_center_controls.set_halign(Align::Center);
    np_center_controls.append(&np_prev_btn);
    np_center_controls.append(&np_play_btn);
    np_center_controls.append(&np_next_btn);

    let np_right_controls = gtk4::Box::new(Orientation::Horizontal, 18);
    np_right_controls.set_halign(Align::End);
    np_right_controls.append(&np_shuffle_btn);
    np_right_controls.append(&np_repeat_btn);

    let np_transport = CenterBox::new();
    np_transport.add_css_class("neotv-np-transport");
    np_transport.add_css_class("neotv-np-chrome");
    np_transport.set_start_widget(Some(&np_queue_btn));
    np_transport.set_center_widget(Some(&np_center_controls));
    np_transport.set_end_widget(Some(&np_right_controls));

    let np_bottom = gtk4::Box::new(Orientation::Vertical, 18);
    np_bottom.set_valign(Align::End);
    np_bottom.append(&np_info_row);
    np_bottom.append(&np_seek);
    np_bottom.append(&np_transport);

    let np_main_col = gtk4::Box::new(Orientation::Vertical, 0);
    np_main_col.set_hexpand(true);
    np_main_col.set_vexpand(true);
    let np_spacer = gtk4::Box::new(Orientation::Vertical, 0);
    np_spacer.set_vexpand(true);
    np_main_col.append(&np_top_bar);
    np_main_col.append(&np_spacer);
    np_main_col.append(&np_bottom);

    // Slide-out frosted Queue overlay
    let queue_title = Label::new(Some(pick(
        lang,
        "Up Next",
        "Черга відтворення",
        "Następne",
        "Als Nächstes",
        "À suivre",
    )));
    queue_title.add_css_class("neotv-queue-header");
    queue_title.set_halign(Align::Start);

    let queue_list = ListBox::new();
    queue_list.set_selection_mode(SelectionMode::None);
    queue_list.set_can_focus(false);
    queue_list.add_css_class("neotv-lib-list");
    let queue_scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .vexpand(true)
        .can_focus(false)
        .child(&queue_list)
        .build();
    let queue_scroller = SmoothScroller::new(queue_scroll.vadjustment());

    let queue_panel = gtk4::Box::new(Orientation::Vertical, 12);
    queue_panel.add_css_class("neotv-queue-panel");
    queue_panel.set_size_request(400, -1);
    queue_panel.append(&queue_title);
    queue_panel.append(&queue_scroll);

    let queue_revealer = Revealer::builder()
        .transition_type(RevealerTransitionType::SlideRight)
        .transition_duration(200)
        .reveal_child(false)
        .halign(Align::Start)
        .valign(Align::Fill)
        .child(&queue_panel)
        .build();

    let np_overlay = Overlay::new();
    np_overlay.set_hexpand(true);
    np_overlay.set_vexpand(true);
    np_overlay.set_child(Some(np_backdrop.widget()));
    np_overlay.add_overlay(&np_scrim);
    np_overlay.add_overlay(&np_main_col);
    np_overlay.add_overlay(&queue_revealer);

    let stack = Stack::new();
    stack.set_transition_type(StackTransitionType::Crossfade);
    stack.set_transition_duration(220);
    stack.add_named(&lib_overlay, Some("library"));
    stack.add_named(&np_overlay, Some("now-playing"));
    stack.set_visible_child_name("library");

    // Auto-hide Now Playing controls after 10s of inactivity, keeping album cover visible
    // and dropping both the cover and seek bar cleanly toward the bottom edge.
    let chrome_widgets: Rc<[gtk4::Widget; 3]> = Rc::new([
        np_top_bar.clone().upcast(),
        np_meta_col.clone().upcast(),
        np_transport.clone().upcast(),
    ]);
    let idle_gen = Rc::new(Cell::new(0u64));
    let poke_idle = {
        let chrome = chrome_widgets.clone();
        let seek_w = np_seek.clone();
        let cover_w = np_cover_box.clone();
        let gen_rc = idle_gen.clone();
        let q_rev = queue_revealer.clone();
        let stk = stack.clone();
        Rc::new(move || {
            for w in chrome.iter() {
                w.remove_css_class("is-idle");
                w.set_can_target(true);
            }
            seek_w.remove_css_class("is-idle");
            cover_w.remove_css_class("is-idle");
            let ticket = gen_rc.get().wrapping_add(1);
            gen_rc.set(ticket);
            if stk.visible_child_name().as_deref() != Some("now-playing") {
                return;
            }
            let chrome_t = chrome.clone();
            let seek_t = seek_w.clone();
            let cover_t = cover_w.clone();
            let gen_t = gen_rc.clone();
            let q_t = q_rev.clone();
            let stk_t = stk.clone();
            glib::timeout_add_local_once(Duration::from_secs(10), move || {
                if gen_t.get() == ticket
                    && stk_t.visible_child_name().as_deref() == Some("now-playing")
                    && !q_t.reveals_child()
                {
                    for w in chrome_t.iter() {
                        w.add_css_class("is-idle");
                        w.set_can_target(false);
                    }
                    seek_t.add_css_class("is-idle");
                    cover_t.add_css_class("is-idle");
                }
            });
        })
    };

    {
        let poke = poke_idle.clone();
        stack.connect_visible_child_name_notify(move |_| {
            poke();
        });
    }
    {
        let poke = poke_idle.clone();
        queue_revealer.connect_reveal_child_notify(move |_| {
            poke();
        });
    }
    {
        let click = gtk4::GestureClick::new();
        let poke = poke_idle.clone();
        click.connect_pressed(move |_, _, _, _| {
            poke();
        });
        np_overlay.add_controller(click);
    }

    window.set_content(Some(&stack));

    let state = Rc::new(RefCell::new(PlayerState {
        library: lib,
        active_tab: LibraryTab::Albums,
        drill: DrillState::None,
        tab_rows: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
        tab_focused: [0; 4],
        drill_rows: Vec::new(),
        drill_focused: 0,
        np_focus: 2,
        last_np_btn: 2,
        queue_focus: 0,
        queue: Vec::new(),
        queue_pos: None,
        paused: true,
        position: 0.0,
        duration: 0.0,
        shuffle: false,
        repeat: RepeatMode::Off,
        shuffle_seed: 0xC0FF_EE42_1234_5678,
        mpv_unavailable: None,
        seeking_guard: false,
        lang,
    }));

    let np_transport_btns = Rc::new([
        np_queue_btn.clone(),
        np_prev_btn.clone(),
        np_play_btn.clone(),
        np_next_btn.clone(),
        np_shuffle_btn.clone(),
        np_repeat_btn.clone(),
    ]);

    let widgets = Widgets {
        window: window.clone(),
        stack: stack.clone(),
        lib_backdrop,
        np_backdrop,
        tabs_row: tabs_row.clone(),
        tab_buttons: tab_buttons.clone(),
        now_playing_tab_btn: now_playing_tab_btn.clone(),
        drill_title,
        cat_stack,
        tab_pages,
        drill_page,
        np_cover,
        np_cover_fallback,
        np_artist,
        np_title,
        np_time_cur,
        np_time_tot,
        np_seek: np_seek.clone(),
        np_play_icon,
        np_shuffle_btn: np_shuffle_btn.clone(),
        np_repeat_btn: np_repeat_btn.clone(),
        np_repeat_icon,
        np_transport_btns,
        np_status_hint,
        queue_revealer: queue_revealer.clone(),
        queue_scroll,
        queue_scroller,
        queue_list,
    };

    apply_np_focus(&widgets, 2);

    rebuild_library_list(&state, &widgets, &engine);
    sync_now_playing_ui(&state.borrow(), &widgets);

    // Minimize instead of closing while actively playing so reopening restores the UI seamlessly.
    let force_quit = Rc::new(Cell::new(false));
    let player_only = Rc::new(Cell::new(false));
    {
        let fq_c = force_quit.clone();
        let st_c = state.clone();
        let eng_c = engine.clone();
        window.connect_close_request(move |win| {
            let playing = {
                let st = st_c.borrow();
                st.queue_pos.is_some() && !st.paused
            };
            if !fq_c.get() && playing {
                win.minimize();
                return glib::Propagation::Stop;
            }
            neotv_core::now_playing::clear_if_owner();
            eng_c.quit();
            glib::Propagation::Proceed
        });
    }

    let play_cli_files: Rc<dyn Fn(Vec<PathBuf>)> = {
        let st_f = state.clone();
        let w_f = widgets.clone();
        let eng_f = engine.clone();
        let unk_f = unknown_lbl.to_string();
        Rc::new(move |paths: Vec<PathBuf>| {
            if let Some(first_file) = paths.into_iter().find(|p| p.is_file()) {
                let track = Track {
                    title: first_file
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Track")
                        .to_string(),
                    artist: unk_f.clone(),
                    album: unk_f.clone(),
                    genre: unk_f.clone(),
                    year: None,
                    track_number: 1,
                    cover_path: None,
                    backdrop_path: None,
                    path: first_file,
                };
                let idx = {
                    let mut st = st_f.borrow_mut();
                    let i = st.library.tracks.len();
                    st.library.tracks.push(track);
                    st.queue = vec![i];
                    i
                };
                play_queue_index(&st_f, &w_f, &eng_f, 0.min(idx));
                st_f.borrow_mut().np_focus = 2;
                apply_np_focus(&w_f, 2);
                w_f.stack.set_visible_child_name("now-playing");
            }
        })
    };

    let reveal_fn: Rc<dyn Fn(bool, bool, Vec<PathBuf>)> = {
        let win_r = window.clone();
        let st_r = state.clone();
        let w_r = widgets.clone();
        let eng_r = engine.clone();
        let poke_r = poke_idle.clone();
        let play_r = play_cli_files.clone();
        let po_r = player_only.clone();
        let unk_r = unknown_lbl.to_string();
        Rc::new(move |prefer_now_playing: bool, launch_from_shell: bool, files: Vec<PathBuf>| {
            win_r.set_visible(true);
            win_r.unminimize();
            if launch_from_shell && consume_shell_launch(&st_r, &w_r, &eng_r, &po_r, &unk_r) {
                poke_r();
            } else if !files.is_empty() {
                po_r.set(false);
                play_r(files);
                poke_r();
            } else if prefer_now_playing || st_r.borrow().queue_pos.is_some() {
                st_r.borrow_mut().np_focus = 2;
                apply_np_focus(&w_r, 2);
                w_r.queue_revealer.set_reveal_child(false);
                w_r.stack.set_visible_child_name("now-playing");
                poke_r();
            }
            win_r.present();
        })
    };

    // Optional shell launch queue or CLI file playback support
    if from_shell && consume_shell_launch(&state, &widgets, &engine, &player_only, unknown_lbl) {
        poke_idle();
    } else if !cli_paths.is_empty() {
        play_cli_files(cli_paths);
    }

    // Wire tab clicks
    for (idx, btn) in tab_buttons.iter().enumerate() {
        let tab = LibraryTab::ALL[idx];
        let st_c = state.clone();
        let w_c = widgets.clone();
        btn.connect_clicked(move |_| {
            let (old_tab, in_drill) = {
                let st = st_c.borrow();
                (st.active_tab, st.in_drill())
            };
            if in_drill && old_tab == tab {
                exit_drill(&st_c, &w_c);
            } else {
                switch_music_tab(&st_c, &w_c, tab, tab.index() > old_tab.index());
            }
        });
    }

    // Wire drill-down back & Now Playing back
    {
        let st_c = state.clone();
        let w_c = widgets.clone();
        drill_back_btn.connect_clicked(move |_| {
            exit_drill(&st_c, &w_c);
        });
    }
    {
        let st_c = state.clone();
        let w_c = widgets.clone();
        let eng_c = engine.clone();
        let po_c = player_only.clone();
        let fq_c = force_quit.clone();
        np_back_btn.connect_clicked(move |_| {
            w_c.queue_revealer.set_reveal_child(false);
            if po_c.get() {
                let playing = {
                    let st = st_c.borrow();
                    st.queue_pos.is_some() && !st.paused
                };
                if playing {
                    w_c.window.minimize();
                } else {
                    neotv_core::now_playing::clear_if_owner();
                    fq_c.set(true);
                    eng_c.quit();
                    w_c.window.close();
                }
            } else {
                w_c.stack.set_transition_type(StackTransitionType::SlideRight);
                w_c.stack.set_visible_child_name("library");
            }
        });
    }
    {
        let st_c = state.clone();
        let w_c = widgets.clone();
        now_playing_tab_btn.connect_clicked(move |_| {
            st_c.borrow_mut().np_focus = 2;
            apply_np_focus(&w_c, 2);
            w_c.stack.set_transition_type(StackTransitionType::SlideLeft);
            w_c.stack.set_visible_child_name("now-playing");
        });
    }
    {
        let st_c = state.clone();
        let w_c = widgets.clone();
        let rev = queue_revealer.clone();
        np_queue_btn.connect_clicked(move |_| {
            let next_open = !rev.reveals_child();
            if next_open {
                let qf = st_c.borrow().queue_pos.unwrap_or(0);
                st_c.borrow_mut().queue_focus = qf;
                highlight_queue_row(&w_c, qf, true);
            }
            rev.set_reveal_child(next_open);
        });
    }

    // Wire Now Playing transport buttons
    {
        let st_c = state.clone();
        let w_c = widgets.clone();
        let eng_c = engine.clone();
        np_play_btn.connect_clicked(move |_| toggle_play_pause(&st_c, &w_c, &eng_c));
    }
    {
        let st_c = state.clone();
        let w_c = widgets.clone();
        let eng_c = engine.clone();
        np_next_btn.connect_clicked(move |_| play_next(&st_c, &w_c, &eng_c, false));
    }
    {
        let st_c = state.clone();
        let w_c = widgets.clone();
        let eng_c = engine.clone();
        np_prev_btn.connect_clicked(move |_| play_prev(&st_c, &w_c, &eng_c));
    }
    {
        let st_c = state.clone();
        let w_c = widgets.clone();
        np_shuffle_btn.connect_clicked(move |_| {
            let mut st = st_c.borrow_mut();
            st.shuffle = !st.shuffle;
            sync_now_playing_ui(&st, &w_c);
        });
    }
    {
        let st_c = state.clone();
        let w_c = widgets.clone();
        np_repeat_btn.connect_clicked(move |_| {
            let mut st = st_c.borrow_mut();
            st.repeat = st.repeat.next();
            sync_now_playing_ui(&st, &w_c);
        });
    }

    // Wire seek bar
    {
        let st_c = state.clone();
        let eng_c = engine.clone();
        let w_c = widgets.clone();
        let poke_s = poke_idle.clone();
        np_seek.connect_change_value(move |_: &Scale, _, val| {
            poke_s();
            let dur = st_c.borrow().duration;
            if dur > 0.0 {
                let target = (val.clamp(0.0, 1.0)) * dur;
                st_c.borrow_mut().position = target;
                eng_c.seek_abs(target);
                w_c.np_time_cur.set_text(&format_time(target));
            }
            glib::Propagation::Proceed
        });
    }

    // Wire hamburger menu actions (rescan, metadata enrichment & choose folder)
    let spawn_meta_sweep = {
        let st_s = state.clone();
        let w_s = widgets.clone();
        let eng_s = engine.clone();
        Rc::new(move || {
            let jobs: Vec<(String, String, bool)> = {
                let st = st_s.borrow();
                st.library
                    .albums
                    .iter()
                    .map(|a| (a.subtitle.clone(), a.title.clone(), a.image_path.is_none()))
                    .collect()
            };
            let roots = st_s.borrow().library.roots.clone();
            let unk = pick(
                st_s.borrow().lang,
                "Unknown",
                "Невідомо",
                "Nieznany",
                "Unbekannt",
                "Inconnu",
            )
            .to_string();
            let (tx, rx) = mpsc::channel::<MusicLibrary>();
            thread::Builder::new()
                .name("neotv-music-meta".into())
                .spawn(move || {
                    let cfg = metadata::load_config();
                    let mut any_updated = false;
                    for (artist, album, need_cover) in jobs {
                        if metadata::fetch_album_metadata(&artist, &album, need_cover, &roots, &cfg)
                        {
                            any_updated = true;
                        }
                        thread::sleep(Duration::from_millis(1100));
                    }
                    if any_updated {
                        let _ = tx.send(library::scan_libraries(&roots, &unk));
                    }
                })
                .ok();
            let st_r = st_s.clone();
            let w_r = w_s.clone();
            let eng_r = eng_s.clone();
            glib::timeout_add_local(Duration::from_millis(800), move || match rx.try_recv() {
                Ok(new_lib) => {
                    st_r.borrow_mut().library = new_lib;
                    rebuild_library_list(&st_r, &w_r, &eng_r);
                    sync_now_playing_ui(&st_r.borrow(), &w_r);
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
            });
        })
    };

    {
        let pop_c = menu_pop.clone();
        let sweep = spawn_meta_sweep.clone();
        fetch_meta_btn.connect_clicked(move |_| {
            pop_c.popdown();
            sweep();
        });
    }
    // Kick off a polite background MusicBrainz/Last.fm sweep automatically on startup.
    spawn_meta_sweep();

    {
        let pop_c = menu_pop.clone();
        let st_c = state.clone();
        let w_c = widgets.clone();
        let eng_c = engine.clone();
        rescan_btn.connect_clicked(move |_| {
            pop_c.popdown();
            let roots = library::discover_music_roots();
            let unk = pick(
                st_c.borrow().lang,
                "Unknown",
                "Невідомо",
                "Nieznany",
                "Unbekannt",
                "Inconnu",
            );
            st_c.borrow_mut().library = library::scan_libraries(&roots, unk);
            st_c.borrow_mut().drill = DrillState::None;
            rebuild_library_list(&st_c, &w_c, &eng_c);
        });
    }
    {
        let pop_c = menu_pop.clone();
        let st_c = state.clone();
        let w_c = widgets.clone();
        let eng_c = engine.clone();
        let win_c = window.clone();
        pick_folder_btn.connect_clicked(move |_| {
            pop_c.popdown();
            let dialog = FileDialog::builder()
                .title(pick(
                    st_c.borrow().lang,
                    "Select Music Folder",
                    "Виберіть папку з музикою",
                    "Wybierz folder z muzyką",
                    "Musikordner auswählen",
                    "Sélectionner le dossier de musique",
                ))
                .modal(true)
                .build();
            let st_d = st_c.clone();
            let w_d = w_c.clone();
            let eng_d = eng_c.clone();
            dialog.select_folder(Some(&win_c), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    library::save_music_root(&path);
                    let roots = library::discover_music_roots();
                    let unk = pick(
                        st_d.borrow().lang,
                        "Unknown",
                        "Невідомо",
                        "Nieznany",
                        "Unbekannt",
                        "Inconnu",
                    );
                    st_d.borrow_mut().library = library::scan_libraries(&roots, unk);
                    st_d.borrow_mut().drill = DrillState::None;
                    rebuild_library_list(&st_d, &w_d, &eng_d);
                }
            });
        });
    }

    // Wire TV remote / keyboard controls (Capture phase stops ScrolledWindow from hijacking Up/Down)
    let keys = EventControllerKey::new();
    keys.set_propagation_phase(PropagationPhase::Capture);
    let st_k = state.clone();
    let w_k = widgets.clone();
    let eng_k = engine.clone();
    let poke_k = poke_idle.clone();
    let fq_k = force_quit.clone();
    let po_k = player_only.clone();
    let menu_pop_k = menu_pop.clone();
    let pop_focus_k = pop_focus.clone();
    let pop_btns_k = pop_buttons.clone();
    keys.connect_key_pressed(move |_, key, _, _| {
        let key = neotv_core::remote::normalize_remote_key(key);
        let on_np = w_k.stack.visible_child_name().as_deref() == Some("now-playing");
        if on_np {
            poke_k();
        }
        if menu_pop_k.is_visible() {
            match key {
                Key::Up | Key::KP_Up | Key::k => {
                    let next = (pop_focus_k.get() + 3 - 1) % 3;
                    pop_focus_k.set(next);
                    apply_pop_focus(&pop_btns_k, next);
                    return glib::Propagation::Stop;
                }
                Key::Down | Key::KP_Down | Key::j => {
                    let next = (pop_focus_k.get() + 1) % 3;
                    pop_focus_k.set(next);
                    apply_pop_focus(&pop_btns_k, next);
                    return glib::Propagation::Stop;
                }
                Key::Return | Key::KP_Enter | Key::Select | Key::space => {
                    pop_btns_k[pop_focus_k.get().min(2)].emit_clicked();
                    return glib::Propagation::Stop;
                }
                Key::Escape | Key::Back | Key::BackSpace | Key::Menu | Key::Left | Key::KP_Left => {
                    menu_pop_k.popdown();
                    return glib::Propagation::Stop;
                }
                _ => return glib::Propagation::Stop,
            }
        }
        match key {
            Key::Menu | Key::m if !on_np => {
                pop_focus_k.set(0);
                apply_pop_focus(&pop_btns_k, 0);
                menu_pop_k.popup();
                glib::Propagation::Stop
            }
            Key::space | Key::AudioPlay | Key::AudioPause | Key::Pause => {
                toggle_play_pause(&st_k, &w_k, &eng_k);
                glib::Propagation::Stop
            }
            Key::AudioNext | Key::AudioForward => {
                play_next(&st_k, &w_k, &eng_k, false);
                glib::Propagation::Stop
            }
            Key::Page_Down | Key::ChannelDown if on_np => {
                play_next(&st_k, &w_k, &eng_k, false);
                glib::Propagation::Stop
            }
            Key::AudioPrev | Key::AudioRewind => {
                play_prev(&st_k, &w_k, &eng_k);
                glib::Propagation::Stop
            }
            Key::Page_Up | Key::ChannelUp if on_np => {
                play_prev(&st_k, &w_k, &eng_k);
                glib::Propagation::Stop
            }
            Key::AudioStop => {
                let playing = {
                    let st = st_k.borrow();
                    st.queue_pos.is_some() && !st.paused
                };
                if playing {
                    toggle_play_pause(&st_k, &w_k, &eng_k);
                }
                glib::Propagation::Stop
            }
            Key::AudioRaiseVolume => {
                thread::spawn(|| {
                    telemetry::step_volume(5);
                });
                glib::Propagation::Stop
            }
            Key::AudioLowerVolume => {
                thread::spawn(|| {
                    telemetry::step_volume(-5);
                });
                glib::Propagation::Stop
            }
            Key::AudioMute => {
                telemetry::toggle_mute();
                glib::Propagation::Stop
            }
            Key::s => {
                let mut st = st_k.borrow_mut();
                st.shuffle = !st.shuffle;
                sync_now_playing_ui(&st, &w_k);
                glib::Propagation::Stop
            }
            Key::r => {
                let mut st = st_k.borrow_mut();
                st.repeat = st.repeat.next();
                sync_now_playing_ui(&st, &w_k);
                glib::Propagation::Stop
            }
            Key::Tab | Key::n => {
                if on_np {
                    w_k.queue_revealer.set_reveal_child(false);
                    w_k.stack.set_visible_child_name("library");
                } else if st_k.borrow().queue_pos.is_some() {
                    st_k.borrow_mut().np_focus = 2;
                    apply_np_focus(&w_k, 2);
                    w_k.stack.set_visible_child_name("now-playing");
                }
                glib::Propagation::Stop
            }
            Key::Escape | Key::BackSpace | Key::Back => {
                if w_k.queue_revealer.reveals_child() {
                    w_k.queue_revealer.set_reveal_child(false);
                } else if on_np {
                    if po_k.get() {
                        let playing = {
                            let st = st_k.borrow();
                            st.queue_pos.is_some() && !st.paused
                        };
                        if playing {
                            w_k.window.minimize();
                        } else {
                            neotv_core::now_playing::clear_if_owner();
                            fq_k.set(true);
                            eng_k.quit();
                            w_k.window.close();
                        }
                    } else {
                        w_k.stack.set_transition_type(StackTransitionType::SlideRight);
                        w_k.stack.set_visible_child_name("library");
                    }
                } else if st_k.borrow().in_drill() {
                    exit_drill(&st_k, &w_k);
                } else {
                    let playing = {
                        let st = st_k.borrow();
                        st.queue_pos.is_some() && !st.paused
                    };
                    if playing {
                        w_k.window.minimize();
                    } else {
                        neotv_core::now_playing::clear_if_owner();
                        fq_k.set(true);
                        eng_k.quit();
                        w_k.window.close();
                    }
                }
                glib::Propagation::Stop
            }
            Key::Left | Key::KP_Left => {
                if on_np {
                    if w_k.queue_revealer.reveals_child() {
                        w_k.queue_revealer.set_reveal_child(false);
                    } else {
                        let focus = st_k.borrow().np_focus;
                        if focus == 6 {
                            eng_k.seek_rel(-10.0);
                        } else {
                            let next = (focus as i32 - 1).rem_euclid(6) as usize;
                            {
                                let mut st = st_k.borrow_mut();
                                st.np_focus = next;
                                st.last_np_btn = next;
                            }
                            apply_np_focus(&w_k, next);
                        }
                    }
                } else {
                    let action = {
                        let mut st = st_k.borrow_mut();
                        if st.in_drill() {
                            0u8 // exit_drill
                        } else if st.active_tab == LibraryTab::Artist && st.queue_pos.is_some() {
                            st.np_focus = 2;
                            1u8 // open now-playing
                        } else {
                            2u8 // prev tab
                        }
                    };
                    match action {
                        0 => exit_drill(&st_k, &w_k),
                        1 => {
                            apply_np_focus(&w_k, 2);
                            w_k.stack.set_transition_type(StackTransitionType::SlideRight);
                            w_k.stack.set_visible_child_name("now-playing");
                        }
                        _ => {
                            let prev_tab = {
                                let st = st_k.borrow();
                                let i = (st.active_tab.index() as i32 - 1).rem_euclid(4) as usize;
                                LibraryTab::ALL[i]
                            };
                            switch_music_tab(&st_k, &w_k, prev_tab, false);
                        }
                    }
                }
                glib::Propagation::Stop
            }
            Key::Right | Key::KP_Right => {
                if on_np {
                    if !w_k.queue_revealer.reveals_child() {
                        let focus = st_k.borrow().np_focus;
                        if focus == 6 {
                            eng_k.seek_rel(10.0);
                        } else {
                            let next = (focus + 1) % 6;
                            {
                                let mut st = st_k.borrow_mut();
                                st.np_focus = next;
                                st.last_np_btn = next;
                            }
                            apply_np_focus(&w_k, next);
                        }
                    }
                } else {
                    let open_np = {
                        let mut st = st_k.borrow_mut();
                        if !st.in_drill()
                            && st.active_tab == LibraryTab::Genres
                            && st.queue_pos.is_some()
                        {
                            st.np_focus = 2;
                            true
                        } else {
                            false
                        }
                    };
                    if open_np {
                        apply_np_focus(&w_k, 2);
                        w_k.stack.set_transition_type(StackTransitionType::SlideLeft);
                        w_k.stack.set_visible_child_name("now-playing");
                    } else {
                        let next_tab = {
                            let st = st_k.borrow();
                            let i = (st.active_tab.index() + 1) % 4;
                            LibraryTab::ALL[i]
                        };
                        switch_music_tab(&st_k, &w_k, next_tab, true);
                    }
                }
                glib::Propagation::Stop
            }
            Key::Up | Key::KP_Up | Key::k => {
                if on_np {
                    if w_k.queue_revealer.reveals_child() {
                        let qf = {
                            let mut st = st_k.borrow_mut();
                            let len = st.queue.len();
                            if len > 0 {
                                st.queue_focus = (st.queue_focus + len - 1) % len;
                            }
                            st.queue_focus
                        };
                        highlight_queue_row(&w_k, qf, true);
                    } else {
                        let next = {
                            let mut st = st_k.borrow_mut();
                            if st.np_focus == 6 {
                                st.np_focus = st.last_np_btn.min(5);
                            } else {
                                if st.np_focus < 6 {
                                    st.last_np_btn = st.np_focus;
                                }
                                st.np_focus = 6;
                            }
                            st.np_focus
                        };
                        apply_np_focus(&w_k, next);
                    }
                } else {
                    let next_idx = {
                        let mut st = st_k.borrow_mut();
                        let len = st.active_rows().len();
                        if len > 0 {
                            let f = st.active_focused_mut();
                            *f = (*f + len - 1) % len;
                        }
                        st.active_focused()
                    };
                    let st_ref = st_k.borrow();
                    highlight_library_row(w_k.active_page(&st_ref), next_idx, true);
                    update_backdrop_from_row(&st_ref, &w_k);
                }
                glib::Propagation::Stop
            }
            Key::Down | Key::KP_Down | Key::j => {
                if on_np {
                    if w_k.queue_revealer.reveals_child() {
                        let qf = {
                            let mut st = st_k.borrow_mut();
                            let len = st.queue.len();
                            if len > 0 {
                                st.queue_focus = (st.queue_focus + 1) % len;
                            }
                            st.queue_focus
                        };
                        highlight_queue_row(&w_k, qf, true);
                    } else {
                        let next = {
                            let mut st = st_k.borrow_mut();
                            if st.np_focus == 6 {
                                st.np_focus = st.last_np_btn.min(5);
                            } else {
                                if st.np_focus < 6 {
                                    st.last_np_btn = st.np_focus;
                                }
                                st.np_focus = 6;
                            }
                            st.np_focus
                        };
                        apply_np_focus(&w_k, next);
                    }
                } else {
                    let next_idx = {
                        let mut st = st_k.borrow_mut();
                        let len = st.active_rows().len();
                        if len > 0 {
                            let f = st.active_focused_mut();
                            *f = (*f + 1) % len;
                        }
                        st.active_focused()
                    };
                    let st_ref = st_k.borrow();
                    highlight_library_row(w_k.active_page(&st_ref), next_idx, true);
                    update_backdrop_from_row(&st_ref, &w_k);
                }
                glib::Propagation::Stop
            }
            Key::Page_Up | Key::ChannelUp if !on_np => {
                let next_idx = {
                    let mut st = st_k.borrow_mut();
                    let len = st.active_rows().len();
                    if len > 0 {
                        let step = 6.min(len);
                        let f = st.active_focused_mut();
                        *f = (*f + len - step) % len;
                    }
                    st.active_focused()
                };
                let st_ref = st_k.borrow();
                highlight_library_row(w_k.active_page(&st_ref), next_idx, true);
                update_backdrop_from_row(&st_ref, &w_k);
                glib::Propagation::Stop
            }
            Key::Page_Down | Key::ChannelDown if !on_np => {
                let next_idx = {
                    let mut st = st_k.borrow_mut();
                    let len = st.active_rows().len();
                    if len > 0 {
                        let f = st.active_focused_mut();
                        *f = (*f + 6) % len;
                    }
                    st.active_focused()
                };
                let st_ref = st_k.borrow();
                highlight_library_row(w_k.active_page(&st_ref), next_idx, true);
                update_backdrop_from_row(&st_ref, &w_k);
                glib::Propagation::Stop
            }
            Key::Return | Key::KP_Enter | Key::Select => {
                if on_np {
                    if w_k.queue_revealer.reveals_child() {
                        let qf = st_k.borrow().queue_focus;
                        play_queue_index(&st_k, &w_k, &eng_k, qf);
                        w_k.queue_revealer.set_reveal_child(false);
                    } else {
                        let focus = st_k.borrow().np_focus;
                        match focus {
                            0 => {
                                let qf = st_k.borrow().queue_pos.unwrap_or(0);
                                st_k.borrow_mut().queue_focus = qf;
                                highlight_queue_row(&w_k, qf, true);
                                w_k.queue_revealer.set_reveal_child(true);
                            }
                            1 => play_prev(&st_k, &w_k, &eng_k),
                            2 | 6 => toggle_play_pause(&st_k, &w_k, &eng_k),
                            3 => play_next(&st_k, &w_k, &eng_k, false),
                            4 => {
                                let mut st = st_k.borrow_mut();
                                st.shuffle = !st.shuffle;
                                sync_now_playing_ui(&st, &w_k);
                            }
                            5 => {
                                let mut st = st_k.borrow_mut();
                                st.repeat = st.repeat.next();
                                sync_now_playing_ui(&st, &w_k);
                            }
                            _ => {}
                        }
                    }
                } else {
                    let idx = st_k.borrow().active_focused();
                    activate_library_row(&st_k, &w_k, &eng_k, idx);
                }
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    window.add_controller(keys);

    // Poll mpv IPC events every 150ms for smooth seek bar & automatic track advance.
    {
        let st_p = state.clone();
        let w_p = widgets.clone();
        let eng_p = engine.clone();
        glib::timeout_add_local(Duration::from_millis(150), move || {
            let events = eng_p.poll();
            if events.is_empty() {
                return glib::ControlFlow::Continue;
            }
            let mut need_next = false;
            let mut need_sync = false;
            let mut need_seek = false;
            for evt in events {
                match evt {
                    MpvEvent::Paused(p) => {
                        let mut st = st_p.borrow_mut();
                        if st.paused != p {
                            st.paused = p;
                            need_sync = true;
                        }
                    }
                    MpvEvent::Position(pos) => {
                        st_p.borrow_mut().position = pos;
                        need_seek = true;
                    }
                    MpvEvent::Duration(dur) => {
                        st_p.borrow_mut().duration = dur;
                        need_seek = true;
                    }
                    MpvEvent::TrackEnded => {
                        need_next = true;
                    }
                    MpvEvent::Unavailable(msg) => {
                        st_p.borrow_mut().mpv_unavailable = Some(msg);
                        need_sync = true;
                    }
                }
            }
            if need_sync {
                sync_now_playing_ui(&st_p.borrow(), &w_p);
            } else if need_seek {
                update_seek_ui(&st_p.borrow(), &w_p);
            }
            if need_next {
                play_next(&st_p, &w_p, &eng_p, true);
            }
            glib::ControlFlow::Continue
        });
    }

    // Background auto-discovery & rescan thread (picks up newly mounted HDDs & added files automatically).
    {
        let (lib_tx, lib_rx) = mpsc::channel::<MusicLibrary>();
        let unk_owned = unknown_lbl.to_string();
        thread::Builder::new()
            .name("neotv-music-watcher".into())
            .spawn(move || {
                let mut last_fp = initial_fp;
                let mut last_roots = music_roots;
                loop {
                    thread::sleep(Duration::from_secs(4));
                    let roots = library::discover_music_roots();
                    let fp = library::library_fingerprint(&roots);
                    if roots != last_roots || fp != last_fp {
                        let scanned = library::scan_libraries(&roots, &unk_owned);
                        last_roots = roots;
                        last_fp = fp;
                        if lib_tx.send(scanned).is_err() {
                            break;
                        }
                    }
                }
            })
            .ok();

        let st_w = state.clone();
        let w_w = widgets.clone();
        let eng_w = engine.clone();
        glib::timeout_add_local(Duration::from_millis(500), move || {
            let mut latest = None;
            while let Ok(lib) = lib_rx.try_recv() {
                latest = Some(lib);
            }
            if let Some(new_lib) = latest {
                // Preserve active playback track/queue across live library updates.
                {
                    let mut st = st_w.borrow_mut();
                    let cur_path = st.current_track().map(|t| t.path.clone());
                    let old_queue_paths: Vec<PathBuf> = st
                        .queue
                        .iter()
                        .filter_map(|&ti| st.library.tracks.get(ti).map(|t| t.path.clone()))
                        .collect();
                    let path_to_idx: HashMap<PathBuf, usize> = new_lib
                        .tracks
                        .iter()
                        .enumerate()
                        .map(|(i, t)| (t.path.clone(), i))
                        .collect();
                    let new_queue: Vec<usize> = old_queue_paths
                        .into_iter()
                        .filter_map(|p| path_to_idx.get(&p).copied())
                        .collect();
                    let new_pos = cur_path
                        .and_then(|cp| path_to_idx.get(&cp).copied())
                        .and_then(|idx| new_queue.iter().position(|&q| q == idx));
                    st.library = new_lib;
                    st.queue = new_queue;
                    st.queue_pos = new_pos;
                    if matches!(st.drill, DrillState::Tracks { .. }) {
                        st.drill = DrillState::None;
                    }
                }
                rebuild_library_list(&st_w, &w_w, &eng_w);
                sync_now_playing_ui(&st_w.borrow(), &w_w);
                rebuild_queue_list(&st_w.borrow(), &w_w, &st_w, &eng_w);
            }
            glib::ControlFlow::Continue
        });
    }

    // External command-file listener (used by neotv-shell context menu & neotv-connect Sailfish remote)
    {
        let st_cmd = state.clone();
        let w_cmd = widgets.clone();
        let eng_cmd = engine.clone();
        let win_cmd = window.clone();
        let poke_cmd = poke_idle.clone();
        let reveal_cmd = reveal_fn.clone();
        let fq_cmd = force_quit.clone();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let cache_base = std::env::var("XDG_CACHE_HOME")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    let h = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
                    PathBuf::from(h).join(".cache")
                });
            let cmd_path = cache_base.join("neotv").join("music-cmd");
            if let Ok(raw) = std::fs::read_to_string(&cmd_path) {
                let _ = std::fs::remove_file(&cmd_path);
                match raw.trim() {
                    "launch" => {
                        reveal_cmd(true, true, Vec::new());
                    }
                    "now-playing" => {
                        reveal_cmd(true, false, Vec::new());
                    }
                    "show" => {
                        reveal_cmd(false, false, Vec::new());
                    }
                    "quit" => {
                        neotv_core::now_playing::clear_if_owner();
                        fq_cmd.set(true);
                        eng_cmd.quit();
                        win_cmd.close();
                    }
                    "rescan" => {
                        let roots = library::discover_music_roots();
                        let unk = pick(
                            st_cmd.borrow().lang,
                            "Unknown",
                            "Невідомо",
                            "Nieznany",
                            "Unbekannt",
                            "Inconnu",
                        );
                        st_cmd.borrow_mut().library = library::scan_libraries(&roots, unk);
                        st_cmd.borrow_mut().drill = DrillState::None;
                        rebuild_library_list(&st_cmd, &w_cmd, &eng_cmd);
                    }
                    "play-pause" => {
                        toggle_play_pause(&st_cmd, &w_cmd, &eng_cmd);
                        poke_cmd();
                    }
                    "next" => {
                        play_next(&st_cmd, &w_cmd, &eng_cmd, false);
                        poke_cmd();
                    }
                    "previous" => {
                        play_prev(&st_cmd, &w_cmd, &eng_cmd);
                        poke_cmd();
                    }
                    "stop" => {
                        let playing = {
                            let st = st_cmd.borrow();
                            st.queue_pos.is_some() && !st.paused
                        };
                        if playing {
                            toggle_play_pause(&st_cmd, &w_cmd, &eng_cmd);
                            poke_cmd();
                        }
                    }
                    _ => {}
                }
            }
            glib::ControlFlow::Continue
        });
    }

    let _ = Range::static_type();
    window.present();
    reveal_fn
}

fn main() {
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gtk4::gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    let pending_paths: Rc<RefCell<Vec<PathBuf>>> = Rc::new(RefCell::new(Vec::new()));
    let pending_from_shell: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let reveal_ref: Rc<RefCell<Option<Rc<dyn Fn(bool, bool, Vec<PathBuf>)>>>> =
        Rc::new(RefCell::new(None));

    let pending_cmd = Rc::clone(&pending_paths);
    let pending_fs = Rc::clone(&pending_from_shell);
    app.connect_command_line(move |app, cmd| {
        let mut from_shell = false;
        let mut paths = Vec::new();
        for arg in cmd.arguments().into_iter().skip(1) {
            if arg.to_str() == Some("--from-shell") {
                from_shell = true;
            } else {
                paths.push(PathBuf::from(arg));
            }
        }
        if from_shell {
            pending_fs.set(true);
        }
        if !paths.is_empty() {
            *pending_cmd.borrow_mut() = paths;
        }
        app.activate();
        0.into()
    });

    app.connect_activate(move |app| {
        let from_shell = pending_from_shell.replace(false);
        let paths = std::mem::take(&mut *pending_paths.borrow_mut());
        if let Some(reveal) = reveal_ref.borrow().as_ref() {
            reveal(from_shell, from_shell, paths);
        } else {
            let reveal = build_ui(app, paths, from_shell);
            *reveal_ref.borrow_mut() = Some(reveal);
        }
    });
    app.run();
}
