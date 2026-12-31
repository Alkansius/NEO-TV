//! Inline PlayStation 3 XrossMediaBar (XMB) vertical content shelf for `neotv-shell`.
//!
//! Renders vertical PS3-style sub-categories directly under the active top-bar icon
//! (no horizontal tab strip): Music (`Now Playing`, `Artist`, `Albums`, `Songs`, `Genres`, `Year`),
//! Video (`Movies`, `Music video`, `TV Show` with Series -> Season -> Episode folder grouping,
//! `Videos`), and vertical action lists for `Photos`, `Files`, `Settings`, and `Power`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use gtk4::gdk::Texture;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Adjustment, Align, ContentFit, GestureClick, Image, Label, ListBox, ListBoxRow,
    Orientation, Overflow, Picture, PolicyType, ScrolledWindow, SelectionMode, pango,
};
use neotv_core::artist_backdrop::ArtistBackdrop;
use neotv_core::i18n::{Lang, pick};
use neotv_core::music_lib::{self, GroupEntry, MusicLibrary};
use neotv_core::music_meta;
use neotv_core::telemetry;
use neotv_core::video_lib::{self, VideoKind, VideoLibrary, VideoTab};
use neotv_core::video_meta::{self, VideoMetaKind};
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XmbSection {
    Video,
    Music,
    Photos,
    Files,
    Settings,
    Power,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MusicTab {
    Artist,
    Albums,
    Songs,
    Genres,
    Year,
}

impl MusicTab {
    const ALL: [Self; 5] = [
        Self::Artist,
        Self::Albums,
        Self::Songs,
        Self::Genres,
        Self::Year,
    ];

    fn index(self) -> usize {
        match self {
            Self::Artist => 0,
            Self::Albums => 1,
            Self::Songs => 2,
            Self::Genres => 3,
            Self::Year => 4,
        }
    }

    fn label(self, lang: Lang) -> &'static str {
        match self {
            Self::Artist => pick(lang, "Artist", "Виконавці", "Artyści", "Künstler", "Artistes"),
            Self::Albums => pick(lang, "Albums", "Альбоми", "Albumy", "Alben", "Albums"),
            Self::Songs => pick(lang, "Songs", "Пісні", "Utwory", "Titel", "Titres"),
            Self::Genres => pick(lang, "Genres", "Жанри", "Gatunki", "Genres", "Genres"),
            Self::Year => pick(lang, "Year", "Рік", "Rok", "Jahr", "Année"),
        }
    }

    fn icon_name(self) -> &'static str {
        match self {
            Self::Artist => "avatar-default-symbolic",
            Self::Albums => "media-optical-symbolic",
            Self::Songs => "audio-x-generic-symbolic",
            Self::Genres => "folder-music-symbolic",
            Self::Year => "x-office-calendar-symbolic",
        }
    }
}

fn video_tab_icon(tab: VideoTab) -> &'static str {
    match tab {
        VideoTab::Movies => "video-x-generic-symbolic",
        VideoTab::MusicVideo => "multimedia-audio-player-symbolic",
        VideoTab::TvShow => "video-display-symbolic",
        VideoTab::Videos => "folder-videos-symbolic",
    }
}

#[derive(Clone)]
enum MusicDrill {
    Categories,
    Category(MusicTab),
    Tracks {
        from_tab: MusicTab,
        title: String,
        tracks: Vec<usize>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VideoDrill {
    Categories,
    Category(VideoTab),
    TvSeasons(usize),
    TvEpisodes { series_idx: usize, season_idx: usize },
}

#[derive(Clone)]
enum RowAction {
    MusicCategory(MusicTab),
    VideoCategory(VideoTab),
    MusicGroup(GroupEntry),
    MusicPlay { queue: Vec<PathBuf>, pos: usize },
    VideoPlay { queue: Vec<PathBuf>, pos: usize },
    TvSeries(usize),
    TvSeason { series_idx: usize, season_idx: usize },
    Action(Rc<dyn Fn()>),
}

enum RowLeading {
    IconBadge(&'static str),
    Thumb {
        img: Option<PathBuf>,
        w: i32,
        h: i32,
        fallback_icon: &'static str,
        round: bool,
    },
}

#[derive(Clone)]
struct SmoothScroller {
    scroll: ScrolledWindow,
    adj: Adjustment,
    target: Rc<Cell<Option<f64>>>,
    running: Rc<Cell<bool>>,
    last_frame_us: Rc<Cell<Option<i64>>>,
}

impl SmoothScroller {
    fn new(scroll: &ScrolledWindow) -> Self {
        Self {
            scroll: scroll.clone(),
            adj: scroll.vadjustment(),
            target: Rc::new(Cell::new(None)),
            running: Rc::new(Cell::new(false)),
            last_frame_us: Rc::new(Cell::new(None)),
        }
    }

    fn reset(&self) {
        self.target.set(None);
        self.running.set(false);
        self.last_frame_us.set(None);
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
        self.last_frame_us.set(None);
        let adj = self.adj.clone();
        let target = self.target.clone();
        let running = self.running.clone();
        let last_frame_us = self.last_frame_us.clone();
        self.scroll.add_tick_callback(move |_, clock| {
            let Some(tgt) = target.get() else {
                running.set(false);
                last_frame_us.set(None);
                return glib::ControlFlow::Break;
            };
            let now = clock.frame_time();
            let dt = match last_frame_us.replace(Some(now)) {
                Some(prev) => ((now - prev) as f64 / 1_000_000.0).clamp(0.001, 0.05),
                None => 0.016,
            };
            let max_v = (adj.upper() - adj.page_size()).max(0.0);
            let tgt = tgt.clamp(0.0, max_v);
            let cur = adj.value();
            let diff = tgt - cur;
            if diff.abs() < 0.75 {
                adj.set_value(tgt);
                target.set(None);
                running.set(false);
                last_frame_us.set(None);
                return glib::ControlFlow::Break;
            }
            let alpha = 1.0 - (-dt * 18.0).exp();
            adj.set_value(cur + diff * alpha);
            glib::ControlFlow::Continue
        });
    }
}

#[derive(Clone)]
struct XmbGalleryLoader {
    enabled: Rc<Cell<bool>>,
    tx: neotv_core::ui_channel::UiSender<(u64, PathBuf, Texture, bool)>,
    generation: Rc<Cell<u64>>,
    current_key: Rc<RefCell<String>>,
}

impl XmbGalleryLoader {
    fn new(backdrop: ArtistBackdrop) -> Self {
        let generation = Rc::new(Cell::new(0u64));
        let enabled = Rc::new(Cell::new(false));
        let first_for_ticket = Rc::new(Cell::new(0u64));

        let bd_c = backdrop;
        let gen_c = generation.clone();
        let en_c = enabled.clone();
        let tx = neotv_core::ui_channel::channel(move |(ticket, path, tex, is_bd): (u64, PathBuf, Texture, bool)| {
            if !en_c.get() || ticket != gen_c.get() {
                return;
            }
            if first_for_ticket.get() != ticket {
                first_for_ticket.set(ticket);
                bd_c.set_first_texture(&path, tex, is_bd);
            } else if is_bd {
                bd_c.push_gallery_texture(&path, tex);
            }
        });

        Self {
            enabled,
            tx,
            generation,
            current_key: Rc::new(RefCell::new(String::new())),
        }
    }

    fn set_enabled(&self, on: bool) {
        self.enabled.set(on);
        if !on {
            self.cancel();
        }
    }

    fn cancel(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.current_key.borrow_mut().clear();
    }

    fn request_music(
        &self,
        artist: String,
        song_path: Option<PathBuf>,
        cover_fallback: Option<PathBuf>,
        roots: Vec<PathBuf>,
    ) {
        if !self.enabled.get() || artist.trim().is_empty() {
            return;
        }
        let key = format!("music:{artist}");
        if *self.current_key.borrow() == key {
            return;
        }
        *self.current_key.borrow_mut() = key;
        let ticket = self.generation.get().wrapping_add(1);
        self.generation.set(ticket);

        let tx = self.tx.clone();
        let gen_c = self.generation.clone();
        let en_c = self.enabled.clone();
        glib::timeout_add_local_once(Duration::from_millis(120), move || {
            if !en_c.get() || gen_c.get() != ticket {
                return;
            }
            thread::Builder::new()
                .name("neotv-xmb-music-art".into())
                .spawn(move || {
                    music_meta::resolve_artist_gallery(
                        &artist,
                        song_path.as_deref(),
                        cover_fallback.as_deref(),
                        &roots,
                        |path, is_artist| {
                            if let Ok(tex) = Texture::from_filename(&path) {
                                let _ = tx.send((ticket, path, tex, is_artist));
                            }
                        },
                    );
                })
                .ok();
        });
    }

    fn request_video(
        &self,
        kind: VideoMetaKind,
        query_key: String,
        hint_year: Option<u32>,
        video_path: Option<PathBuf>,
        roots: Vec<PathBuf>,
    ) {
        if !self.enabled.get() || query_key.trim().is_empty() {
            return;
        }
        let key = format!("video:{kind:?}:{query_key}:{hint_year:?}");
        if *self.current_key.borrow() == key {
            return;
        }
        *self.current_key.borrow_mut() = key;
        let ticket = self.generation.get().wrapping_add(1);
        self.generation.set(ticket);

        let tx = self.tx.clone();
        let gen_c = self.generation.clone();
        let en_c = self.enabled.clone();
        glib::timeout_add_local_once(Duration::from_millis(120), move || {
            if !en_c.get() || gen_c.get() != ticket {
                return;
            }
            thread::Builder::new()
                .name("neotv-xmb-video-art".into())
                .spawn(move || {
                    video_meta::resolve_video_gallery(
                        kind,
                        &query_key,
                        hint_year,
                        video_path.as_deref(),
                        &roots,
                        |path, is_bd| {
                            if let Ok(tex) = Texture::from_filename(&path) {
                                let _ = tx.send((ticket, path, tex, is_bd));
                            }
                        },
                    );
                })
                .ok();
        });
    }
}

thread_local! {
    static THUMB_CACHE: RefCell<HashMap<(PathBuf, Option<SystemTime>, u64), Texture>> =
        RefCell::new(HashMap::new());
}

fn load_texture_cached(path: &Path) -> Option<Texture> {
    let meta = fs::metadata(path).ok()?;
    let key = (path.to_path_buf(), meta.modified().ok(), meta.len());
    if let Some(tex) = THUMB_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Some(tex);
    }
    let tex = Texture::from_filename(path).ok()?;
    THUMB_CACHE.with(|c| {
        if c.borrow().len() > 220 {
            c.borrow_mut().clear();
        }
        c.borrow_mut().insert(key, tex.clone());
    });
    Some(tex)
}

fn make_cover_picture(path: &Path, w: i32, h: i32) -> Option<Picture> {
    let tex = load_texture_cached(path)?;
    let pic = Picture::for_paintable(&tex);
    pic.set_content_fit(ContentFit::Cover);
    pic.set_can_shrink(true);
    pic.set_size_request(w, h);
    pic.set_hexpand(true);
    pic.set_vexpand(true);
    pic.set_halign(Align::Fill);
    pic.set_valign(Align::Fill);
    Some(pic)
}

fn write_launch_manifest(file_name: &str, paths: &[PathBuf], index: usize) {
    let cache_base = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let h = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
            PathBuf::from(h).join(".cache")
        });
    let dir = cache_base.join("neotv");
    let _ = fs::create_dir_all(&dir);
    let path_strs: Vec<String> = paths
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    let payload = json!({
        "player_only": true,
        "index": index,
        "paths": path_strs,
    });
    let dest = dir.join(file_name);
    let tmp = dest.with_extension("json.tmp");
    if let Ok(bytes) = serde_json::to_vec(&payload)
        && fs::write(&tmp, bytes).is_ok()
    {
        let _ = fs::rename(&tmp, &dest);
    }
}

pub struct XmbCallbacks {
    pub on_launch_music: Rc<dyn Fn()>,
    pub on_open_music_now_playing: Rc<dyn Fn()>,
    pub on_launch_video: Rc<dyn Fn()>,
    pub on_open_video_player: Rc<dyn Fn()>,
    pub on_open_settings: Rc<dyn Fn(&str)>,
    pub on_open_photos: Rc<dyn Fn()>,
    pub on_open_files: Rc<dyn Fn()>,
    pub on_open_media_dir: Rc<dyn Fn(Option<&'static str>)>,
    pub on_open_disks: Rc<dyn Fn()>,
    pub on_power_confirm: Rc<dyn Fn()>,
    pub on_drill_changed: Rc<dyn Fn(bool)>,
}

struct XmbState {
    lang: Lang,
    section: XmbSection,
    music_lib: MusicLibrary,
    video_lib: VideoLibrary,
    music_loading: bool,
    video_loading: bool,
    music_drill: MusicDrill,
    video_drill: VideoDrill,
    music_cat_focus: usize,
    music_tab_focus: [usize; 5],
    music_drill_focus: usize,
    video_cat_focus: usize,
    video_tab_focus: [usize; 4],
    tv_season_focus: usize,
    tv_episode_focus: usize,
    action_focus: usize,
    rows: Vec<RowAction>,
}

impl XmbState {
    fn focused_mut(&mut self) -> &mut usize {
        match self.section {
            XmbSection::Music => match self.music_drill {
                MusicDrill::Categories => &mut self.music_cat_focus,
                MusicDrill::Category(tab) => &mut self.music_tab_focus[tab.index()],
                MusicDrill::Tracks { .. } => &mut self.music_drill_focus,
            },
            XmbSection::Video => match self.video_drill {
                VideoDrill::Categories => &mut self.video_cat_focus,
                VideoDrill::Category(tab) => &mut self.video_tab_focus[tab.index()],
                VideoDrill::TvSeasons(_) => &mut self.tv_season_focus,
                VideoDrill::TvEpisodes { .. } => &mut self.tv_episode_focus,
            },
            _ => &mut self.action_focus,
        }
    }

    fn focused(&self) -> usize {
        match self.section {
            XmbSection::Music => match self.music_drill {
                MusicDrill::Categories => self.music_cat_focus,
                MusicDrill::Category(tab) => self.music_tab_focus[tab.index()],
                MusicDrill::Tracks { .. } => self.music_drill_focus,
            },
            XmbSection::Video => match self.video_drill {
                VideoDrill::Categories => self.video_cat_focus,
                VideoDrill::Category(tab) => self.video_tab_focus[tab.index()],
                VideoDrill::TvSeasons(_) => self.tv_season_focus,
                VideoDrill::TvEpisodes { .. } => self.tv_episode_focus,
            },
            _ => self.action_focus,
        }
    }

    fn is_in_drill(&self) -> bool {
        match self.section {
            XmbSection::Music => !matches!(self.music_drill, MusicDrill::Categories),
            XmbSection::Video => !matches!(self.video_drill, VideoDrill::Categories),
            _ => false,
        }
    }
}

#[derive(Clone)]
pub struct XmbContent {
    content_box: gtk4::Box,
    crumb_lbl: Label,
    scroll: ScrolledWindow,
    list: ListBox,
    scroller: SmoothScroller,
    anim_parity: Rc<Cell<bool>>,
    crumb_parity: Rc<Cell<bool>>,
    empty_lbl: Label,
    state: Rc<RefCell<XmbState>>,
    callbacks: Rc<XmbCallbacks>,
    gallery: XmbGalleryLoader,
    last_np_sig: Rc<RefCell<(bool, String)>>,
    last_video_np_sig: Rc<RefCell<(bool, String)>>,
    music_running: Rc<Cell<bool>>,
    video_running: Rc<Cell<bool>>,
    last_in_drill: Rc<Cell<bool>>,
    last_activate_at: Rc<Cell<Option<Instant>>>,
    music_rescan_tx: mpsc::Sender<()>,
    video_rescan_tx: mpsc::Sender<()>,
}

impl XmbContent {
    pub fn new(lang: Lang, backdrop: ArtistBackdrop, callbacks: XmbCallbacks) -> Self {
        let crumb_lbl = Label::new(None);
        crumb_lbl.add_css_class("neotv-xmb-crumb");
        crumb_lbl.set_halign(Align::Start);
        crumb_lbl.set_visible(false);

        let list = ListBox::new();
        list.set_selection_mode(SelectionMode::None);
        list.set_can_focus(false);
        list.add_css_class("neotv-xmb-list");

        let scroll = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .vexpand(true)
            .hexpand(true)
            .can_focus(false)
            .child(&list)
            .build();
        scroll.add_css_class("neotv-xmb-scroll");
        let scroller = SmoothScroller::new(&scroll);

        let empty_lbl = Label::new(None);
        empty_lbl.add_css_class("neotv-xmb-empty");
        empty_lbl.set_halign(Align::Start);
        empty_lbl.set_margin_top(18);
        empty_lbl.set_visible(false);

        let content_box = gtk4::Box::new(Orientation::Vertical, 10);
        content_box.add_css_class("neotv-xmb-shelf");
        content_box.set_hexpand(true);
        content_box.set_vexpand(true);
        content_box.set_halign(Align::Fill);
        content_box.set_valign(Align::Fill);
        content_box.set_margin_start(112);
        content_box.set_margin_end(380);
        content_box.set_margin_top(260);
        content_box.set_margin_bottom(32);
        content_box.append(&crumb_lbl);
        content_box.append(&scroll);
        content_box.append(&empty_lbl);

        let state = Rc::new(RefCell::new(XmbState {
            lang,
            section: XmbSection::Music,
            music_lib: MusicLibrary::default(),
            video_lib: VideoLibrary::default(),
            music_loading: true,
            video_loading: true,
            music_drill: MusicDrill::Categories,
            video_drill: VideoDrill::Categories,
            music_cat_focus: 0,
            music_tab_focus: [0; 5],
            music_drill_focus: 0,
            video_cat_focus: 0,
            video_tab_focus: [0; 4],
            tv_season_focus: 0,
            tv_episode_focus: 0,
            action_focus: 0,
            rows: Vec::new(),
        }));

        let gallery = XmbGalleryLoader::new(backdrop);
        let callbacks = Rc::new(callbacks);

        // Background Music & Video scanners pushing updates strictly on change (0 Hz at idle).
        let (music_rescan_tx, music_rescan_rx) = mpsc::channel::<()>();
        let (video_rescan_tx, video_rescan_rx) = mpsc::channel::<()>();

        let xmb = Self {
            content_box,
            crumb_lbl,
            scroll,
            list,
            scroller,
            anim_parity: Rc::new(Cell::new(false)),
            crumb_parity: Rc::new(Cell::new(false)),
            empty_lbl,
            state,
            callbacks,
            gallery,
            last_np_sig: Rc::new(RefCell::new((false, String::new()))),
            last_video_np_sig: Rc::new(RefCell::new((false, String::new()))),
            music_running: Rc::new(Cell::new(false)),
            video_running: Rc::new(Cell::new(false)),
            last_in_drill: Rc::new(Cell::new(false)),
            last_activate_at: Rc::new(Cell::new(None)),
            music_rescan_tx,
            video_rescan_tx,
        };

        {
            let xmb_m = xmb.clone();
            let spawned_meta = Rc::new(Cell::new(false));
            let music_tx = neotv_core::ui_channel::channel_latest(move |new_lib: MusicLibrary| {
                let trigger_meta = !spawned_meta.replace(true);
                let meta_jobs: Vec<(String, String, bool)> = if trigger_meta {
                    new_lib
                        .albums
                        .iter()
                        .map(|a| (a.subtitle.clone(), a.title.clone(), a.image_path.is_none()))
                        .collect()
                } else {
                    Vec::new()
                };
                let meta_roots = new_lib.roots.clone();
                {
                    let mut st = xmb_m.state.borrow_mut();
                    st.music_lib = new_lib;
                    st.music_loading = false;
                }
                let (in_music, in_drill) = {
                    let st = xmb_m.state.borrow();
                    (st.section == XmbSection::Music, st.is_in_drill())
                };
                if in_music {
                    xmb_m.rebuild(in_drill);
                    xmb_m.notify_drill_changed();
                }
                if trigger_meta && !meta_jobs.is_empty() {
                    let tx_r = xmb_m.music_rescan_tx.clone();
                    let _ = thread::Builder::new()
                        .name("neotv-xmb-music-meta".into())
                        .spawn(move || {
                            let cfg = music_meta::load_config();
                            let mut updated = false;
                            for (artist, album, need_cover) in meta_jobs {
                                if music_meta::fetch_album_metadata(
                                    &artist,
                                    &album,
                                    need_cover,
                                    &meta_roots,
                                    &cfg,
                                ) {
                                    updated = true;
                                }
                                thread::sleep(Duration::from_millis(1100));
                            }
                            if updated {
                                let _ = tx_r.send(());
                            }
                        });
                }
            });
            let unk = pick(lang, "Unknown", "Невідомо", "Nieznany", "Unbekannt", "Inconnu")
                .to_string();
            let _ = thread::Builder::new()
                .name("neotv-xmb-music-scan".into())
                .spawn(move || {
                    let mut last_roots = music_lib::discover_music_roots();
                    let mut last_fp = music_lib::library_fingerprint(&last_roots);
                    let initial = music_lib::scan_libraries(&last_roots, &unk);
                    if !music_tx.send(initial) {
                        return;
                    }
                    loop {
                        let forced = music_rescan_rx
                            .recv_timeout(Duration::from_secs(4))
                            .is_ok();
                        while music_rescan_rx.try_recv().is_ok() {}
                        let cur_roots = music_lib::discover_music_roots();
                        let cur_fp = music_lib::library_fingerprint(&cur_roots);
                        if forced || cur_roots != last_roots || cur_fp != last_fp {
                            let scanned = music_lib::scan_libraries(&cur_roots, &unk);
                            last_roots = cur_roots;
                            last_fp = cur_fp;
                            if !music_tx.send(scanned) {
                                break;
                            }
                        }
                    }
                });
        }

        {
            let xmb_v = xmb.clone();
            let spawned_meta = Rc::new(Cell::new(false));
            let video_tx = neotv_core::ui_channel::channel_latest(move |new_lib: VideoLibrary| {
                let trigger_meta = !spawned_meta.replace(true);
                let meta_jobs: Vec<(VideoMetaKind, String, Option<u32>, PathBuf)> =
                    if trigger_meta {
                        let mut seen = HashSet::new();
                        let mut jobs = Vec::new();
                        for s in &new_lib.tv_series {
                            if seen.insert((VideoMetaKind::TvShow, s.query_key.clone())) {
                                jobs.push((
                                    VideoMetaKind::TvShow,
                                    s.query_key.clone(),
                                    s.hint_year,
                                    s.folder_path.clone(),
                                ));
                            }
                        }
                        for item in &new_lib.items {
                            if item.kind != VideoKind::Video && item.kind != VideoKind::TvShow {
                                let mk = item.meta_kind();
                                if seen.insert((mk, item.query_key.clone())) {
                                    jobs.push((
                                        mk,
                                        item.query_key.clone(),
                                        item.hint_year,
                                        item.path.clone(),
                                    ));
                                }
                            }
                        }
                        jobs
                    } else {
                        Vec::new()
                    };
                let plain_roots: Vec<PathBuf> =
                    new_lib.roots.iter().map(|r| r.path.clone()).collect();
                {
                    let mut st = xmb_v.state.borrow_mut();
                    st.video_lib = new_lib;
                    st.video_loading = false;
                }
                let (in_video, in_drill) = {
                    let st = xmb_v.state.borrow();
                    (st.section == XmbSection::Video, st.is_in_drill())
                };
                if in_video {
                    xmb_v.rebuild(in_drill);
                    xmb_v.notify_drill_changed();
                }
                if trigger_meta && !meta_jobs.is_empty() {
                    let tx_r = xmb_v.video_rescan_tx.clone();
                    let _ = thread::Builder::new()
                        .name("neotv-xmb-video-meta".into())
                        .spawn(move || {
                            for (mk, qk, hy, vp) in meta_jobs {
                                video_meta::resolve_video_gallery(
                                    mk,
                                    &qk,
                                    hy,
                                    Some(&vp),
                                    &plain_roots,
                                    |_, _| {},
                                );
                                thread::sleep(Duration::from_millis(600));
                            }
                            let _ = tx_r.send(());
                        });
                }
            });
            let _ = thread::Builder::new()
                .name("neotv-xmb-video-scan".into())
                .spawn(move || {
                    let mut last_roots = video_lib::discover_video_roots();
                    let mut last_fp = video_lib::video_fingerprint(&last_roots);
                    let initial = video_lib::scan_video_library(&last_roots);
                    if !video_tx.send(initial) {
                        return;
                    }
                    loop {
                        let forced = video_rescan_rx
                            .recv_timeout(Duration::from_secs(4))
                            .is_ok();
                        while video_rescan_rx.try_recv().is_ok() {}
                        let cur_roots = video_lib::discover_video_roots();
                        let cur_fp = video_lib::video_fingerprint(&cur_roots);
                        if forced || cur_roots != last_roots || cur_fp != last_fp {
                            let scanned = video_lib::scan_video_library(&cur_roots);
                            last_roots = cur_roots;
                            last_fp = cur_fp;
                            if !video_tx.send(scanned) {
                                break;
                            }
                        }
                    }
                });
        }

        // Click breadcrumb to step back in drill-down.
        {
            let click = GestureClick::new();
            let xmb_b = xmb.clone();
            click.connect_released(move |_, _, _, _| {
                xmb_b.pop_drill();
            });
            xmb.crumb_lbl.add_controller(click);
        }

        xmb
    }

    pub fn widget(&self) -> &gtk4::Box {
        &self.content_box
    }

    pub fn set_top_margin(&self, top_px: i32) {
        let clamped = top_px.max(94);
        if self.content_box.margin_top() != clamped {
            self.content_box.set_margin_top(clamped);
        }
    }

    fn notify_drill_changed(&self) {
        let cur = self.state.borrow().is_in_drill();
        if self.last_in_drill.replace(cur) != cur {
            (self.callbacks.on_drill_changed)(cur);
        }
    }

    pub fn show_section(&self, section: XmbSection, slide_dir: i32) {
        {
            let mut st = self.state.borrow_mut();
            let changed = st.section != section;
            st.section = section;
            st.music_drill = MusicDrill::Categories;
            st.video_drill = VideoDrill::Categories;
            if changed && !matches!(section, XmbSection::Music | XmbSection::Video) {
                st.action_focus = 0;
            }
        }
        self.gallery.set_enabled(false);
        self.rebuild(false);
        self.play_slide(slide_dir);
        self.notify_drill_changed();
    }

    pub fn reset_to_root(&self) {
        if !self.state.borrow().is_in_drill() {
            return;
        }
        {
            let mut st = self.state.borrow_mut();
            st.music_drill = MusicDrill::Categories;
            st.video_drill = VideoDrill::Categories;
        }
        self.gallery.set_enabled(false);
        self.rebuild(false);
        self.play_slide(-1);
        self.notify_drill_changed();
    }

    pub fn cancel_preview(&self) {
        self.gallery.set_enabled(false);
    }

    pub fn rescan_music(&self) {
        let _ = self.music_rescan_tx.send(());
    }

    pub fn rescan_video(&self) {
        let _ = self.video_rescan_tx.send(());
    }

    pub fn is_in_drill(&self) -> bool {
        self.state.borrow().is_in_drill()
    }

    pub fn move_row(&self, delta: i32, center_scroll: bool) {
        let next = {
            let mut st = self.state.borrow_mut();
            let len = st.rows.len() as i32;
            if len == 0 {
                return;
            }
            let cur = st.focused() as i32;
            let n = (cur + delta).clamp(0, len - 1) as usize;
            *st.focused_mut() = n;
            n
        };
        self.highlight_row(next, center_scroll);
        if self.state.borrow().is_in_drill() {
            self.update_backdrop_preview();
        }
    }

    pub fn jump_rows(&self, delta: i32) {
        self.move_row(delta, true);
    }

    pub fn pop_drill(&self) -> bool {
        let (changed, still_drilled) = {
            let mut st = self.state.borrow_mut();
            match st.section {
                XmbSection::Music => match st.music_drill.clone() {
                    MusicDrill::Categories => (false, false),
                    MusicDrill::Category(_) => {
                        st.music_drill = MusicDrill::Categories;
                        (true, false)
                    }
                    MusicDrill::Tracks { from_tab, .. } => {
                        st.music_drill = MusicDrill::Category(from_tab);
                        (true, true)
                    }
                },
                XmbSection::Video => match st.video_drill {
                    VideoDrill::Categories => (false, false),
                    VideoDrill::Category(_) => {
                        st.video_drill = VideoDrill::Categories;
                        (true, false)
                    }
                    VideoDrill::TvSeasons(_) => {
                        st.video_drill = VideoDrill::Category(VideoTab::TvShow);
                        (true, true)
                    }
                    VideoDrill::TvEpisodes { series_idx, .. } => {
                        let single = st
                            .video_lib
                            .tv_series
                            .get(series_idx)
                            .is_some_and(|s| s.is_single_level());
                        st.video_drill = if single {
                            VideoDrill::Category(VideoTab::TvShow)
                        } else {
                            VideoDrill::TvSeasons(series_idx)
                        };
                        (true, true)
                    }
                },
                _ => (false, false),
            }
        };
        if changed {
            if !still_drilled {
                self.gallery.set_enabled(false);
            }
            self.rebuild(still_drilled);
            self.play_slide(-1);
            self.notify_drill_changed();
        }
        changed
    }

    pub fn activate_focused(&self) {
        let idx = self.state.borrow().focused();
        self.activate_index(idx);
    }

    fn activate_index(&self, idx: usize) {
        if self
            .last_activate_at
            .get()
            .is_some_and(|t| t.elapsed() < Duration::from_millis(180))
        {
            return;
        }
        self.last_activate_at.set(Some(Instant::now()));
        let action = self.state.borrow().rows.get(idx).cloned();
        let Some(act) = action else {
            return;
        };
        match act {
            RowAction::MusicCategory(tab) => {
                self.state.borrow_mut().music_drill = MusicDrill::Category(tab);
                self.gallery.set_enabled(true);
                self.rebuild(true);
                self.play_slide(1);
                self.notify_drill_changed();
            }
            RowAction::VideoCategory(tab) => {
                self.state.borrow_mut().video_drill = VideoDrill::Category(tab);
                self.gallery.set_enabled(true);
                self.rebuild(true);
                self.play_slide(1);
                self.notify_drill_changed();
            }
            RowAction::MusicGroup(group) => {
                {
                    let mut st = self.state.borrow_mut();
                    let from_tab = match st.music_drill {
                        MusicDrill::Category(t) => t,
                        MusicDrill::Tracks { from_tab, .. } => from_tab,
                        MusicDrill::Categories => MusicTab::Artist,
                    };
                    st.music_drill = MusicDrill::Tracks {
                        from_tab,
                        title: group.title,
                        tracks: group.tracks,
                    };
                    st.music_drill_focus = 0;
                }
                self.rebuild(true);
                self.play_slide(1);
            }
            RowAction::MusicPlay { queue, pos } => {
                write_launch_manifest("music-launch.json", &queue, pos);
                (self.callbacks.on_launch_music)();
            }
            RowAction::VideoPlay { queue, pos } => {
                write_launch_manifest("video-launch.json", &queue, pos);
                (self.callbacks.on_launch_video)();
            }
            RowAction::TvSeries(series_idx) => {
                let single = self
                    .state
                    .borrow()
                    .video_lib
                    .tv_series
                    .get(series_idx)
                    .is_some_and(|s| s.is_single_level());
                {
                    let mut st = self.state.borrow_mut();
                    if single {
                        st.video_drill = VideoDrill::TvEpisodes {
                            series_idx,
                            season_idx: 0,
                        };
                        st.tv_episode_focus = 0;
                    } else {
                        st.video_drill = VideoDrill::TvSeasons(series_idx);
                        st.tv_season_focus = 0;
                    }
                }
                self.rebuild(true);
                self.play_slide(1);
            }
            RowAction::TvSeason {
                series_idx,
                season_idx,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    st.video_drill = VideoDrill::TvEpisodes {
                        series_idx,
                        season_idx,
                    };
                    st.tv_episode_focus = 0;
                }
                self.rebuild(true);
                self.play_slide(1);
            }
            RowAction::Action(f) => f(),
        }
    }

    fn set_crumb(&self, crumb: Option<&str>) {
        match crumb {
            Some(c) => {
                let was_visible = self.crumb_lbl.is_visible();
                let changed = !was_visible || self.crumb_lbl.text().as_str() != c;
                self.crumb_lbl.set_text(c);
                self.crumb_lbl.set_visible(true);
                if changed {
                    self.crumb_lbl.remove_css_class("is-fade-a");
                    self.crumb_lbl.remove_css_class("is-fade-b");
                    let p = !self.crumb_parity.get();
                    self.crumb_parity.set(p);
                    self.crumb_lbl
                        .add_css_class(if p { "is-fade-a" } else { "is-fade-b" });
                }
            }
            None => {
                self.crumb_lbl.set_visible(false);
            }
        }
    }

    pub fn set_running_players(&self, music: bool, video: bool) {
        let mc = self.music_running.replace(music) != music;
        let vc = self.video_running.replace(video) != video;
        if mc || vc {
            self.refresh_now_playing();
        }
    }

    pub fn refresh_resume_items(&self) {
        self.refresh_now_playing();
    }

    fn resume_state_for(&self, kind: &str, running: bool) -> Option<neotv_core::now_playing::NowPlayingState> {
        if let Some(np) = neotv_core::now_playing::read_latest_alive_for(kind) {
            return Some(np);
        }
        if running {
            return Some(neotv_core::now_playing::NowPlayingState {
                kind: kind.to_string(),
                playing: false,
                pid: 0,
                key: String::new(),
                photo_dirs: Vec::new(),
                fallback_image: None,
            });
        }
        None
    }

    pub fn refresh_now_playing(&self) {
        let (section, at_cats) = {
            let st = self.state.borrow();
            let cats = match st.section {
                XmbSection::Music => matches!(st.music_drill, MusicDrill::Categories),
                XmbSection::Video => matches!(st.video_drill, VideoDrill::Categories),
                _ => false,
            };
            (st.section, cats)
        };
        if !at_cats {
            return;
        }
        match section {
            XmbSection::Music => {
                let sig = self
                    .resume_state_for("music", self.music_running.get())
                    .map(|n| (true, n.key))
                    .unwrap_or((false, String::new()));
                if *self.last_np_sig.borrow() != sig {
                    self.rebuild(false);
                }
            }
            XmbSection::Video => {
                let sig = self
                    .resume_state_for("video", self.video_running.get())
                    .map(|n| (true, n.key))
                    .unwrap_or((false, String::new()));
                if *self.last_video_np_sig.borrow() != sig {
                    self.rebuild(false);
                }
            }
            _ => {}
        }
    }

    fn play_slide(&self, dir: i32) {
        if dir == 0 {
            return;
        }
        for cls in [
            "is-slide-right-a",
            "is-slide-right-b",
            "is-slide-left-a",
            "is-slide-left-b",
        ] {
            self.list.remove_css_class(cls);
        }
        let parity = !self.anim_parity.get();
        self.anim_parity.set(parity);
        let cls = match (dir > 0, parity) {
            (true, true) => "is-slide-right-a",
            (true, false) => "is-slide-right-b",
            (false, true) => "is-slide-left-a",
            (false, false) => "is-slide-left-b",
        };
        self.list.add_css_class(cls);
    }

    fn rebuild(&self, update_backdrop: bool) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }

        let section = self.state.borrow().section;
        match section {
            XmbSection::Music => self.build_music_rows(),
            XmbSection::Video => self.build_video_rows(),
            _ => self.build_action_rows(section),
        }

        let focused = self.state.borrow().focused();
        if focused == 0 {
            self.scroller.reset();
        }
        self.highlight_row(focused, false);

        if update_backdrop && self.state.borrow().is_in_drill() {
            self.update_backdrop_preview();
        }
    }

    fn append_row(
        &self,
        vis_idx: usize,
        title_text: &str,
        subtitle_text: Option<&str>,
        leading: Option<RowLeading>,
        extra_css: Option<&'static str>,
    ) {
        let hbox = gtk4::Box::new(Orientation::Horizontal, 16);
        hbox.add_css_class("neotv-xmb-row-inner");

        match leading {
            Some(RowLeading::IconBadge(icon_name)) => {
                let badge = gtk4::Box::new(Orientation::Vertical, 0);
                badge.set_size_request(42, 42);
                badge.set_halign(Align::Center);
                badge.set_valign(Align::Center);
                badge.set_hexpand(false);
                badge.set_vexpand(false);
                badge.add_css_class("neotv-xmb-cat-badge");

                let icon = Image::from_icon_name(icon_name);
                icon.set_pixel_size(22);
                icon.set_halign(Align::Center);
                icon.set_valign(Align::Center);
                icon.set_hexpand(true);
                icon.set_vexpand(true);
                icon.add_css_class("neotv-xmb-cat-icon");
                badge.append(&icon);
                hbox.append(&badge);
            }
            Some(RowLeading::Thumb {
                img,
                w,
                h,
                fallback_icon,
                round,
            }) => {
                let box_clip = gtk4::Box::new(Orientation::Vertical, 0);
                box_clip.set_size_request(w, h);
                box_clip.set_halign(Align::Center);
                box_clip.set_valign(Align::Center);
                box_clip.set_hexpand(false);
                box_clip.set_vexpand(false);
                box_clip.set_overflow(Overflow::Hidden);
                box_clip.add_css_class(if round {
                    "neotv-xmb-avatar"
                } else {
                    "neotv-xmb-thumb"
                });

                if let Some(ref p) = img
                    && let Some(pic) = make_cover_picture(p, w, h)
                {
                    box_clip.append(&pic);
                } else {
                    let icon = Image::from_icon_name(fallback_icon);
                    icon.set_pixel_size((w.min(h) / 2).max(24));
                    icon.set_halign(Align::Center);
                    icon.set_valign(Align::Center);
                    icon.set_hexpand(true);
                    icon.set_vexpand(true);
                    icon.add_css_class("neotv-xmb-placeholder-icon");
                    box_clip.append(&icon);
                }
                hbox.append(&box_clip);
            }
            None => {}
        }

        let col = gtk4::Box::new(Orientation::Vertical, 2);
        col.set_valign(Align::Center);
        col.set_hexpand(true);

        let title = Label::new(Some(title_text));
        title.set_halign(Align::Start);
        title.set_ellipsize(pango::EllipsizeMode::End);
        title.add_css_class("neotv-xmb-row-title");
        col.append(&title);

        if let Some(sub) = subtitle_text
            && !sub.is_empty()
        {
            let sub_lbl = Label::new(Some(sub));
            sub_lbl.set_halign(Align::Start);
            sub_lbl.set_ellipsize(pango::EllipsizeMode::End);
            sub_lbl.add_css_class("neotv-xmb-row-sub");
            col.append(&sub_lbl);
        }

        hbox.append(&col);

        let row = ListBoxRow::new();
        row.set_child(Some(&hbox));
        row.add_css_class("neotv-xmb-row");
        if let Some(cls) = extra_css {
            row.add_css_class(cls);
        }
        row.set_can_focus(false);

        let click = GestureClick::new();
        let xmb_c = self.clone();
        click.connect_released(move |_, _, _, _| {
            *xmb_c.state.borrow_mut().focused_mut() = vis_idx;
            xmb_c.highlight_row(vis_idx, false);
            xmb_c.activate_index(vis_idx);
        });
        row.add_controller(click);

        self.list.append(&row);
    }

    fn build_music_rows(&self) {
        struct MSpec {
            title: String,
            sub: Option<String>,
            leading: Option<RowLeading>,
            extra_css: Option<&'static str>,
        }
        let (specs, actions, crumb, empty_msg) = {
            let mut st = self.state.borrow_mut();
            let lang = st.lang;
            let mut specs = Vec::new();
            let mut acts = Vec::new();
            let mut crumb = None;

            match st.music_drill.clone() {
                MusicDrill::Categories => {
                    let np_state = self.resume_state_for("music", self.music_running.get());
                    *self.last_np_sig.borrow_mut() = np_state
                        .as_ref()
                        .map(|n| (true, n.key.clone()))
                        .unwrap_or((false, String::new()));

                    if let Some(np) = np_state {
                        let title = pick(
                            lang,
                            "Return to Playback",
                            "Повернутись до відтворення",
                            "Wróć do odtwarzania",
                            "Zur Wiedergabe zurück",
                            "Reprendre la lecture",
                        )
                        .to_string();
                        let sub = if np.key.is_empty() {
                            Some(
                                pick(
                                    lang,
                                    if np.playing { "Playing" } else { "Paused" },
                                    if np.playing { "Відтворюється" } else { "На паузі" },
                                    if np.playing { "Odtwarzanie" } else { "Wstrzymano" },
                                    if np.playing { "Wiedergabe" } else { "Pausiert" },
                                    if np.playing { "Lecture" } else { "En pause" },
                                )
                                .to_string(),
                            )
                        } else {
                            Some(np.key)
                        };
                        let leading = if np.fallback_image.is_some() {
                            RowLeading::Thumb {
                                img: np.fallback_image,
                                w: 42,
                                h: 42,
                                fallback_icon: "media-playback-start-symbolic",
                                round: false,
                            }
                        } else {
                            RowLeading::IconBadge("media-playback-start-symbolic")
                        };
                        specs.push(MSpec {
                            title,
                            sub,
                            leading: Some(leading),
                            extra_css: Some("is-np-row"),
                        });
                        acts.push(RowAction::Action(self.callbacks.on_open_music_now_playing.clone()));
                    }

                    for tab in MusicTab::ALL {
                        let count = match tab {
                            MusicTab::Artist => st.music_lib.artists.len(),
                            MusicTab::Albums => st.music_lib.albums.len(),
                            MusicTab::Songs => st.music_lib.tracks.len(),
                            MusicTab::Genres => st.music_lib.genres.len(),
                            MusicTab::Year => st.music_lib.years.len(),
                        };
                        let sub = if st.music_loading {
                            None
                        } else {
                            Some(count.to_string())
                        };
                        specs.push(MSpec {
                            title: tab.label(lang).to_string(),
                            sub,
                            leading: Some(RowLeading::IconBadge(tab.icon_name())),
                            extra_css: None,
                        });
                        acts.push(RowAction::MusicCategory(tab));
                    }
                }
                MusicDrill::Tracks { title, tracks, .. } => {
                    crumb = Some(format!("‹  {title}"));
                    let q_paths: Vec<PathBuf> = tracks
                        .iter()
                        .filter_map(|&ti| st.music_lib.tracks.get(ti).map(|t| t.path.clone()))
                        .collect();
                    for (pos, &ti) in tracks.iter().enumerate() {
                        if let Some(t) = st.music_lib.tracks.get(ti) {
                            specs.push(MSpec {
                                title: t.title.clone(),
                                sub: Some(format!("{}  ·  {}", t.artist, t.album)),
                                leading: Some(RowLeading::Thumb {
                                    img: t.cover_path.clone(),
                                    w: 54,
                                    h: 54,
                                    fallback_icon: "audio-x-generic-symbolic",
                                    round: false,
                                }),
                                extra_css: None,
                            });
                            acts.push(RowAction::MusicPlay {
                                queue: q_paths.clone(),
                                pos,
                            });
                        }
                    }
                }
                MusicDrill::Category(tab) => {
                    crumb = Some(format!("‹  {}", tab.label(lang)));
                    match tab {
                        MusicTab::Artist => {
                            for g in &st.music_lib.artists {
                                specs.push(MSpec {
                                    title: g.title.clone(),
                                    sub: None,
                                    leading: None,
                                    extra_css: None,
                                });
                                acts.push(RowAction::MusicGroup(g.clone()));
                            }
                        }
                        MusicTab::Albums => {
                            for g in &st.music_lib.albums {
                                specs.push(MSpec {
                                    title: g.title.clone(),
                                    sub: Some(g.subtitle.clone()),
                                    leading: Some(RowLeading::Thumb {
                                        img: g.image_path.clone(),
                                        w: 96,
                                        h: 96,
                                        fallback_icon: "audio-x-generic-symbolic",
                                        round: false,
                                    }),
                                    extra_css: None,
                                });
                                acts.push(RowAction::MusicGroup(g.clone()));
                            }
                        }
                        MusicTab::Songs => {
                            let q_paths: Vec<PathBuf> =
                                st.music_lib.tracks.iter().map(|t| t.path.clone()).collect();
                            for (pos, t) in st.music_lib.tracks.iter().enumerate() {
                                specs.push(MSpec {
                                    title: t.title.clone(),
                                    sub: Some(format!("{}  ·  {}", t.artist, t.album)),
                                    leading: None,
                                    extra_css: None,
                                });
                                acts.push(RowAction::MusicPlay {
                                    queue: q_paths.clone(),
                                    pos,
                                });
                            }
                        }
                        MusicTab::Genres => {
                            for g in &st.music_lib.genres {
                                specs.push(MSpec {
                                    title: g.title.clone(),
                                    sub: Some(g.subtitle.clone()),
                                    leading: None,
                                    extra_css: None,
                                });
                                acts.push(RowAction::MusicGroup(g.clone()));
                            }
                        }
                        MusicTab::Year => {
                            for g in &st.music_lib.years {
                                specs.push(MSpec {
                                    title: g.title.clone(),
                                    sub: Some(g.subtitle.clone()),
                                    leading: None,
                                    extra_css: None,
                                });
                                acts.push(RowAction::MusicGroup(g.clone()));
                            }
                        }
                    }
                }
            }

            let clamped = if acts.is_empty() {
                0
            } else {
                st.focused().min(acts.len() - 1)
            };
            *st.focused_mut() = clamped;
            st.rows = acts.clone();

            let msg = if st.music_loading {
                pick(
                    lang,
                    "Scanning music library...",
                    "Сканування медіатеки...",
                    "Skanowanie biblioteki muzycznej...",
                    "Musikbibliothek wird gescannt...",
                    "Analyse de la bibliothèque musicale...",
                )
                .to_string()
            } else {
                pick(
                    lang,
                    "Add music to Media/Music",
                    "Додайте музику у папку Media/Music",
                    "Dodaj muzykę do folderu Media/Music",
                    "Musik in Media/Music hinzufügen",
                    "Ajoutez de la musique dans Media/Music",
                )
                .to_string()
            };
            (specs, acts, crumb, msg)
        };

        self.set_crumb(crumb.as_deref());

        let empty = actions.is_empty();
        self.scroll.set_visible(!empty);
        self.empty_lbl.set_visible(empty);
        if empty {
            self.empty_lbl.set_text(&empty_msg);
            self.scroller.reset();
            return;
        }

        for (idx, s) in specs.into_iter().enumerate() {
            self.append_row(idx, &s.title, s.sub.as_deref(), s.leading, s.extra_css);
        }
    }

    fn build_video_rows(&self) {
        struct VSpec {
            title: String,
            sub: Option<String>,
            leading: Option<RowLeading>,
            extra_css: Option<&'static str>,
        }

        let (specs, actions, crumb, empty_msg) = {
            let mut st = self.state.borrow_mut();
            let lang = st.lang;
            let mut specs = Vec::new();
            let mut acts = Vec::new();
            let mut crumb = None;

            match st.video_drill {
                VideoDrill::TvSeasons(si) if si >= st.video_lib.tv_series.len() => {
                    st.video_drill = VideoDrill::Category(VideoTab::TvShow);
                }
                VideoDrill::TvEpisodes {
                    series_idx,
                    season_idx,
                } if st
                    .video_lib
                    .tv_series
                    .get(series_idx)
                    .and_then(|s| s.seasons.get(season_idx))
                    .is_none() =>
                {
                    st.video_drill = VideoDrill::Category(VideoTab::TvShow);
                }
                _ => {}
            }

            match st.video_drill {
                VideoDrill::Categories => {
                    let np_state = self.resume_state_for("video", self.video_running.get());
                    *self.last_video_np_sig.borrow_mut() = np_state
                        .as_ref()
                        .map(|n| (true, n.key.clone()))
                        .unwrap_or((false, String::new()));

                    if let Some(np) = np_state {
                        let title = pick(
                            lang,
                            "Return to Playback",
                            "Повернутись до відтворення",
                            "Wróć do odtwarzania",
                            "Zur Wiedergabe zurück",
                            "Reprendre la lecture",
                        )
                        .to_string();
                        let sub = if np.key.is_empty() {
                            Some(
                                pick(
                                    lang,
                                    if np.playing { "Playing" } else { "Paused" },
                                    if np.playing { "Відтворюється" } else { "На паузі" },
                                    if np.playing { "Odtwarzanie" } else { "Wstrzymano" },
                                    if np.playing { "Wiedergabe" } else { "Pausiert" },
                                    if np.playing { "Lecture" } else { "En pause" },
                                )
                                .to_string(),
                            )
                        } else {
                            Some(np.key)
                        };
                        let leading = if np.fallback_image.is_some() {
                            RowLeading::Thumb {
                                img: np.fallback_image,
                                w: 42,
                                h: 58,
                                fallback_icon: "media-playback-start-symbolic",
                                round: false,
                            }
                        } else {
                            RowLeading::IconBadge("media-playback-start-symbolic")
                        };
                        specs.push(VSpec {
                            title,
                            sub,
                            leading: Some(leading),
                            extra_css: Some("is-np-row"),
                        });
                        acts.push(RowAction::Action(self.callbacks.on_open_video_player.clone()));
                    }

                    for tab in VideoTab::ALL {
                        let count = if tab == VideoTab::TvShow {
                            st.video_lib.tv_series.len() + st.video_lib.tv_loose.len()
                        } else {
                            st.video_lib
                                .items
                                .iter()
                                .filter(|it| tab.matches(it.kind))
                                .count()
                        };
                        let sub = if st.video_loading {
                            None
                        } else {
                            Some(count.to_string())
                        };
                        specs.push(VSpec {
                            title: tab.label(lang).to_string(),
                            sub,
                            leading: Some(RowLeading::IconBadge(video_tab_icon(tab))),
                            extra_css: None,
                        });
                        acts.push(RowAction::VideoCategory(tab));
                    }
                }
                VideoDrill::Category(VideoTab::TvShow) => {
                    crumb = Some(format!("‹  {}", VideoTab::TvShow.label(lang)));
                    for (si, s) in st.video_lib.tv_series.iter().enumerate() {
                        specs.push(VSpec {
                            title: s.name.clone(),
                            sub: Some(video_lib::format_tv_count(
                                lang,
                                s.seasons.len(),
                                s.total_episodes(),
                                s.is_single_level(),
                            )),
                            leading: Some(RowLeading::Thumb {
                                img: s.poster_path.clone(),
                                w: 56,
                                h: 82,
                                fallback_icon: "folder-videos-symbolic",
                                round: false,
                            }),
                            extra_css: None,
                        });
                        acts.push(RowAction::TvSeries(si));
                    }
                    let loose_q: Vec<PathBuf> = st
                        .video_lib
                        .tv_loose
                        .iter()
                        .filter_map(|&ei| st.video_lib.items.get(ei).map(|i| i.path.clone()))
                        .collect();
                    for (pos, &ei) in st.video_lib.tv_loose.iter().enumerate() {
                        if let Some(it) = st.video_lib.items.get(ei) {
                            specs.push(VSpec {
                                title: it.episode_display_title(lang),
                                sub: None,
                                leading: Some(RowLeading::Thumb {
                                    img: it.poster_path.clone(),
                                    w: 56,
                                    h: 82,
                                    fallback_icon: "media-playback-start-symbolic",
                                    round: false,
                                }),
                                extra_css: None,
                            });
                            acts.push(RowAction::VideoPlay {
                                queue: loose_q.clone(),
                                pos,
                            });
                        }
                    }
                }
                VideoDrill::TvSeasons(series_idx) => {
                    let s = &st.video_lib.tv_series[series_idx];
                    crumb = Some(format!("‹  {}", s.name));
                    for (sea_i, sea) in s.seasons.iter().enumerate() {
                        let label = if sea.name.is_empty() {
                            s.name.clone()
                        } else {
                            sea.name.clone()
                        };
                        specs.push(VSpec {
                            title: label,
                            sub: Some(video_lib::format_tv_count(
                                lang,
                                1,
                                sea.episodes.len(),
                                true,
                            )),
                            leading: Some(RowLeading::Thumb {
                                img: s.poster_path.clone(),
                                w: 56,
                                h: 82,
                                fallback_icon: "folder-videos-symbolic",
                                round: false,
                            }),
                            extra_css: None,
                        });
                        acts.push(RowAction::TvSeason {
                            series_idx,
                            season_idx: sea_i,
                        });
                    }
                }
                VideoDrill::TvEpisodes {
                    series_idx,
                    season_idx,
                } => {
                    let s = &st.video_lib.tv_series[series_idx];
                    let sea = &s.seasons[season_idx];
                    crumb = Some(if sea.name.is_empty() {
                        format!("‹  {}", s.name)
                    } else {
                        format!("‹  {}  ·  {}", s.name, sea.name)
                    });
                    let q_paths: Vec<PathBuf> = sea
                        .episodes
                        .iter()
                        .filter_map(|&ei| st.video_lib.items.get(ei).map(|i| i.path.clone()))
                        .collect();
                    for (pos, &ei) in sea.episodes.iter().enumerate() {
                        if let Some(it) = st.video_lib.items.get(ei) {
                            specs.push(VSpec {
                                title: it.episode_display_title(lang),
                                sub: None,
                                leading: Some(RowLeading::Thumb {
                                    img: it.poster_path.clone(),
                                    w: 56,
                                    h: 82,
                                    fallback_icon: "media-playback-start-symbolic",
                                    round: false,
                                }),
                                extra_css: None,
                            });
                            acts.push(RowAction::VideoPlay {
                                queue: q_paths.clone(),
                                pos,
                            });
                        }
                    }
                }
                VideoDrill::Category(tab) => {
                    crumb = Some(format!("‹  {}", tab.label(lang)));
                    let indices: Vec<usize> = st
                        .video_lib
                        .items
                        .iter()
                        .enumerate()
                        .filter(|(_, it)| tab.matches(it.kind))
                        .map(|(i, _)| i)
                        .collect();
                    let q_paths: Vec<PathBuf> = indices
                        .iter()
                        .filter_map(|&i| st.video_lib.items.get(i).map(|it| it.path.clone()))
                        .collect();
                    for (pos, idx) in indices.into_iter().enumerate() {
                        let it = &st.video_lib.items[idx];
                        let (w, h, icon) = match it.kind {
                            VideoKind::Movie | VideoKind::TvShow => {
                                (56, 82, "multimedia-video-player-symbolic")
                            }
                            VideoKind::MusicVideo => (86, 52, "multimedia-audio-player-symbolic"),
                            VideoKind::Video => (86, 52, "video-x-generic-symbolic"),
                        };
                        let sub = if it.kind == VideoKind::Video && !it.folder.is_empty() {
                            Some(it.folder.clone())
                        } else {
                            None
                        };
                        specs.push(VSpec {
                            title: it.title.clone(),
                            sub,
                            leading: Some(RowLeading::Thumb {
                                img: it.poster_path.clone(),
                                w,
                                h,
                                fallback_icon: icon,
                                round: false,
                            }),
                            extra_css: None,
                        });
                        acts.push(RowAction::VideoPlay {
                            queue: q_paths.clone(),
                            pos,
                        });
                    }
                }
            }

            let clamped = if acts.is_empty() {
                0
            } else {
                st.focused().min(acts.len() - 1)
            };
            *st.focused_mut() = clamped;
            st.rows = acts.clone();

            let msg = if st.video_loading {
                pick(
                    lang,
                    "Scanning video library...",
                    "Сканування відеотеки...",
                    "Skanowanie biblioteki wideo...",
                    "Videobibliothek wird gescannt...",
                    "Analyse de la bibliothèque vidéo...",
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
            };
            (specs, acts, crumb, msg)
        };

        self.set_crumb(crumb.as_deref());

        let empty = actions.is_empty();
        self.scroll.set_visible(!empty);
        self.empty_lbl.set_visible(empty);
        if empty {
            self.empty_lbl.set_text(&empty_msg);
            self.scroller.reset();
            return;
        }

        for (idx, s) in specs.into_iter().enumerate() {
            self.append_row(idx, &s.title, s.sub.as_deref(), s.leading, s.extra_css);
        }
    }

    fn build_action_rows(&self, section: XmbSection) {
        self.crumb_lbl.set_visible(false);
        let lang = self.state.borrow().lang;
        let cb = &self.callbacks;
        let items: Vec<(&'static str, String, Rc<dyn Fn()>)> = match section {
            XmbSection::Photos => vec![
                (
                    "image-x-generic-symbolic",
                    pick(
                        lang,
                        "Open Photos (Shotwell)",
                        "Відкрити Зображення",
                        "Otwórz Zdjęcia",
                        "Fotos öffnen",
                        "Ouvrir Photos",
                    )
                    .to_string(),
                    cb.on_open_photos.clone(),
                ),
                (
                    "folder-pictures-symbolic",
                    pick(
                        lang,
                        "Pictures folder",
                        "Папка зображень",
                        "Folder zdjęć",
                        "Bilderordner",
                        "Dossier Images",
                    )
                    .to_string(),
                    {
                        let f = cb.on_open_media_dir.clone();
                        Rc::new(move || f(Some("Pictures")))
                    },
                ),
            ],
            XmbSection::Files => vec![
                (
                    "system-file-manager-symbolic",
                    pick(
                        lang,
                        "Open Files",
                        "Відкрити Файли",
                        "Otwórz Pliki",
                        "Dateien öffnen",
                        "Ouvrir Fichiers",
                    )
                    .to_string(),
                    cb.on_open_files.clone(),
                ),
                (
                    "folder-symbolic",
                    pick(
                        lang,
                        "Media folder",
                        "Папка Media",
                        "Folder Media",
                        "Media-Ordner",
                        "Dossier Media",
                    )
                    .to_string(),
                    {
                        let f = cb.on_open_media_dir.clone();
                        Rc::new(move || f(None))
                    },
                ),
                (
                    "drive-harddisk-symbolic",
                    pick(lang, "Disks", "Диски", "Dyski", "Laufwerke", "Disques").to_string(),
                    cb.on_open_disks.clone(),
                ),
            ],
            XmbSection::Settings => vec![
                (
                    "preferences-system-symbolic",
                    pick(
                        lang,
                        "All Settings",
                        "Усі налаштування",
                        "Wszystkie ustawienia",
                        "Alle Einstellungen",
                        "Tous les paramètres",
                    )
                    .to_string(),
                    {
                        let f = cb.on_open_settings.clone();
                        Rc::new(move || f(""))
                    },
                ),
                (
                    "network-wireless-symbolic",
                    pick(lang, "Network", "Мережа", "Sieć", "Netzwerk", "Réseau").to_string(),
                    {
                        let f = cb.on_open_settings.clone();
                        Rc::new(move || f("wifi"))
                    },
                ),
                (
                    "bluetooth-active-symbolic",
                    "Bluetooth".to_string(),
                    {
                        let f = cb.on_open_settings.clone();
                        Rc::new(move || f("bluetooth"))
                    },
                ),
                (
                    "audio-volume-high-symbolic",
                    pick(lang, "Sound", "Звук", "Dźwięk", "Ton", "Son").to_string(),
                    {
                        let f = cb.on_open_settings.clone();
                        Rc::new(move || f("sound"))
                    },
                ),
                (
                    "video-display-symbolic",
                    pick(lang, "Displays", "Екрани", "Ekrany", "Bildschirme", "Écrans").to_string(),
                    {
                        let f = cb.on_open_settings.clone();
                        Rc::new(move || f("displays"))
                    },
                ),
                (
                    "preferences-desktop-wallpaper-symbolic",
                    pick(
                        lang,
                        "Personalization",
                        "Персоналізація",
                        "Personalizacja",
                        "Personalisierung",
                        "Personnalisation",
                    )
                    .to_string(),
                    {
                        let f = cb.on_open_settings.clone();
                        Rc::new(move || f("personalization"))
                    },
                ),
                (
                    "computer-symbolic",
                    pick(lang, "System", "Система", "System", "System", "Système").to_string(),
                    {
                        let f = cb.on_open_settings.clone();
                        Rc::new(move || f("system"))
                    },
                ),
            ],
            XmbSection::Power => vec![
                (
                    "system-shutdown-symbolic",
                    pick(lang, "Power Off", "Вимкнути", "Wyłącz", "Ausschalten", "Éteindre")
                        .to_string(),
                    cb.on_power_confirm.clone(),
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
                    )
                    .to_string(),
                    Rc::new(|| telemetry::run_power_reboot()),
                ),
                (
                    "weather-clear-night-symbolic",
                    pick(lang, "Suspend", "Сон", "Uśpij", "Bereitschaft", "Mettre en veille")
                        .to_string(),
                    Rc::new(|| telemetry::run_power_suspend()),
                ),
                (
                    "system-log-out-symbolic",
                    pick(lang, "Log Out", "Вийти", "Wyloguj", "Abmelden", "Se déconnecter")
                        .to_string(),
                    Rc::new(|| telemetry::run_power_logout()),
                ),
            ],
            XmbSection::Music | XmbSection::Video => Vec::new(),
        };

        let acts: Vec<RowAction> = items
            .iter()
            .map(|(_, _, f)| RowAction::Action(f.clone()))
            .collect();
        {
            let mut st = self.state.borrow_mut();
            let clamped = if acts.is_empty() {
                0
            } else {
                st.action_focus.min(acts.len() - 1)
            };
            st.action_focus = clamped;
            st.rows = acts;
        }
        self.scroll.set_visible(true);
        self.empty_lbl.set_visible(false);

        for (idx, (icon_name, title, _)) in items.into_iter().enumerate() {
            self.append_row(
                idx,
                &title,
                None,
                Some(RowLeading::IconBadge(icon_name)),
                None,
            );
        }
    }

    fn highlight_row(&self, focused: usize, center_scroll: bool) {
        let mut i = 0usize;
        let mut child = self.list.first_child();
        while let Some(node) = child {
            if let Some(row) = node.downcast_ref::<ListBoxRow>() {
                if i == focused {
                    row.add_css_class("is-focused");
                    if center_scroll
                        && let Some(bounds) = row.compute_bounds(&self.list)
                    {
                        let row_center = bounds.y() as f64 + bounds.height() as f64 * 0.5;
                        let target = row_center - self.scroll.vadjustment().page_size() * 0.42;
                        self.scroller.scroll_to(target);
                    }
                } else {
                    row.remove_css_class("is-focused");
                }
                i += 1;
            }
            child = node.next_sibling();
        }
    }

    pub fn update_backdrop_preview(&self) {
        let st = self.state.borrow();
        let focused = st.focused();
        match st.section {
            XmbSection::Music => {
                let roots = st.music_lib.roots.clone();
                match st.rows.get(focused) {
                    Some(RowAction::MusicGroup(g)) => {
                        let artist = if matches!(
                            st.music_drill,
                            MusicDrill::Category(MusicTab::Artist)
                        ) {
                            g.title.clone()
                        } else {
                            g.tracks
                                .first()
                                .and_then(|&ti| st.music_lib.tracks.get(ti))
                                .map(|t| t.artist.clone())
                                .unwrap_or_else(|| g.subtitle.clone())
                        };
                        let song_p = g
                            .tracks
                            .first()
                            .and_then(|&ti| st.music_lib.tracks.get(ti))
                            .map(|t| t.path.clone());
                        let fallback = g.backdrop_path.clone().or_else(|| g.image_path.clone());
                        self.gallery.request_music(artist, song_p, fallback, roots);
                    }
                    Some(RowAction::MusicPlay { queue, pos }) => {
                        if let Some(path) = queue.get(*pos)
                            && let Some(track) = st.music_lib.tracks.iter().find(|t| &t.path == path)
                        {
                            let fallback = track
                                .backdrop_path
                                .clone()
                                .or_else(|| track.cover_path.clone());
                            self.gallery.request_music(
                                track.artist.clone(),
                                Some(track.path.clone()),
                                fallback,
                                roots,
                            );
                        }
                    }
                    _ => {}
                }
            }
            XmbSection::Video => {
                let plain_roots: Vec<PathBuf> =
                    st.video_lib.roots.iter().map(|r| r.path.clone()).collect();
                match st.rows.get(focused) {
                    Some(RowAction::TvSeries(si)) => {
                        if let Some(s) = st.video_lib.tv_series.get(*si) {
                            self.gallery.request_video(
                                VideoMetaKind::TvShow,
                                s.query_key.clone(),
                                s.hint_year,
                                Some(s.folder_path.clone()),
                                plain_roots,
                            );
                        }
                    }
                    Some(RowAction::TvSeason { series_idx, .. }) => {
                        if let Some(s) = st.video_lib.tv_series.get(*series_idx) {
                            self.gallery.request_video(
                                VideoMetaKind::TvShow,
                                s.query_key.clone(),
                                s.hint_year,
                                Some(s.folder_path.clone()),
                                plain_roots,
                            );
                        }
                    }
                    Some(RowAction::VideoPlay { queue, pos }) => {
                        if let Some(path) = queue.get(*pos)
                            && let Some(it) = st.video_lib.items.iter().find(|i| &i.path == path)
                        {
                            self.gallery.request_video(
                                it.meta_kind(),
                                it.query_key.clone(),
                                it.hint_year,
                                Some(it.path.clone()),
                                plain_roots,
                            );
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}
