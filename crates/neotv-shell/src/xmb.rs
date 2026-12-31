//! Inline PlayStation 3 XrossMediaBar (XMB) content shelf for `neotv-shell`.
//!
//! Renders Music (`Artist`, `Albums`, `Songs`, `Genres`, `Year` [+ `Now Playing`]),
//! Video (`Movies`, `Music video`, `TV Show` with Series -> Season -> Episode folder grouping,
//! `Videos`), and clean inline action lists for `Home`, `Photos`, `Files`, `Settings`, and `Power`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime};

use gtk4::gdk::Texture;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Adjustment, Align, Button, ContentFit, GestureClick, Image, Label, ListBox, ListBoxRow,
    Orientation, Overflow, Picture, PolicyType, Revealer, RevealerTransitionType, ScrolledWindow,
    SelectionMode, pango,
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
}

#[derive(Clone)]
enum MusicDrill {
    None,
    Tracks { title: String, tracks: Vec<usize> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TvDrill {
    None,
    Seasons(usize),
    Episodes { series_idx: usize, season_idx: usize },
}

#[derive(Clone)]
enum RowAction {
    MusicGroup(GroupEntry),
    MusicPlay { queue: Vec<PathBuf>, pos: usize },
    VideoPlay { queue: Vec<PathBuf>, pos: usize },
    TvSeries(usize),
    TvSeason { series_idx: usize, season_idx: usize },
    Action(Rc<dyn Fn()>),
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
struct XmbGalleryLoader {
    enabled: Rc<Cell<bool>>,
    tx: mpsc::Sender<(u64, PathBuf, bool)>,
    generation: Rc<Cell<u64>>,
    current_key: Rc<RefCell<String>>,
}

impl XmbGalleryLoader {
    fn new(backdrop: ArtistBackdrop) -> Self {
        let (tx, rx) = mpsc::channel::<(u64, PathBuf, bool)>();
        let generation = Rc::new(Cell::new(0u64));
        let enabled = Rc::new(Cell::new(false));
        let first_for_ticket = Rc::new(Cell::new(0u64));

        let bd_c = backdrop;
        let gen_c = generation.clone();
        let en_c = enabled.clone();
        glib::timeout_add_local(Duration::from_millis(90), move || {
            if !en_c.get() {
                while rx.try_recv().is_ok() {}
                return glib::ControlFlow::Continue;
            }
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
                            let _ = tx.send((ticket, path, is_artist));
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
                            let _ = tx.send((ticket, path, is_bd));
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
    pub on_open_settings: Rc<dyn Fn(&str)>,
    pub on_open_photos: Rc<dyn Fn()>,
    pub on_open_files: Rc<dyn Fn()>,
    pub on_open_media_dir: Rc<dyn Fn(Option<&'static str>)>,
    pub on_open_disks: Rc<dyn Fn()>,
    pub on_power_confirm: Rc<dyn Fn()>,
}

struct XmbState {
    lang: Lang,
    section: XmbSection,
    music_lib: MusicLibrary,
    video_lib: VideoLibrary,
    music_loading: bool,
    video_loading: bool,
    music_tab: MusicTab,
    music_np_selected: bool,
    video_tab: VideoTab,
    music_drill: MusicDrill,
    tv_drill: TvDrill,
    music_tab_focus: [usize; 5],
    video_tab_focus: [usize; 4],
    music_drill_focus: usize,
    action_focus: usize,
    rows: Vec<RowAction>,
    list_focused: bool,
}

impl XmbState {
    fn focused_mut(&mut self) -> &mut usize {
        match self.section {
            XmbSection::Music => {
                if matches!(self.music_drill, MusicDrill::Tracks { .. }) {
                    &mut self.music_drill_focus
                } else {
                    &mut self.music_tab_focus[self.music_tab.index()]
                }
            }
            XmbSection::Video => &mut self.video_tab_focus[self.video_tab.index()],
            _ => &mut self.action_focus,
        }
    }

    fn focused(&self) -> usize {
        match self.section {
            XmbSection::Music => {
                if matches!(self.music_drill, MusicDrill::Tracks { .. }) {
                    self.music_drill_focus
                } else {
                    self.music_tab_focus[self.music_tab.index()]
                }
            }
            XmbSection::Video => self.video_tab_focus[self.video_tab.index()],
            _ => self.action_focus,
        }
    }

    fn is_in_drill(&self) -> bool {
        match self.section {
            XmbSection::Music => matches!(self.music_drill, MusicDrill::Tracks { .. }),
            XmbSection::Video => {
                self.video_tab == VideoTab::TvShow && self.tv_drill != TvDrill::None
            }
            _ => false,
        }
    }
}

#[derive(Clone)]
pub struct XmbContent {
    revealer: Revealer,
    tabs_row: gtk4::Box,
    crumb_lbl: Label,
    scroll: ScrolledWindow,
    list: ListBox,
    scroller: SmoothScroller,
    anim_parity: Rc<Cell<bool>>,
    empty_lbl: Label,
    state: Rc<RefCell<XmbState>>,
    callbacks: Rc<XmbCallbacks>,
    gallery: XmbGalleryLoader,
    music_rescan_tx: mpsc::Sender<()>,
    video_rescan_tx: mpsc::Sender<()>,
}

fn is_music_np_available() -> bool {
    neotv_core::now_playing::read_latest_alive_kind().as_deref() == Some("music")
}

impl XmbContent {
    pub fn new(lang: Lang, backdrop: ArtistBackdrop, callbacks: XmbCallbacks) -> Self {
        let tabs_row = gtk4::Box::new(Orientation::Horizontal, 22);
        tabs_row.add_css_class("neotv-xmb-tabs");
        tabs_row.set_halign(Align::Start);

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
        let scroller = SmoothScroller::new(scroll.vadjustment());

        let empty_lbl = Label::new(None);
        empty_lbl.add_css_class("neotv-xmb-empty");
        empty_lbl.set_halign(Align::Start);
        empty_lbl.set_margin_top(18);
        empty_lbl.set_visible(false);

        let content_box = gtk4::Box::new(Orientation::Vertical, 10);
        content_box.add_css_class("neotv-xmb-shelf");
        content_box.set_hexpand(true);
        content_box.set_vexpand(true);
        content_box.append(&tabs_row);
        content_box.append(&crumb_lbl);
        content_box.append(&scroll);
        content_box.append(&empty_lbl);

        let revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::Crossfade)
            .transition_duration(300)
            .reveal_child(false)
            .halign(Align::Fill)
            .valign(Align::Fill)
            .margin_start(76)
            .margin_end(380)
            .margin_top(260)
            .margin_bottom(32)
            .child(&content_box)
            .build();

        let state = Rc::new(RefCell::new(XmbState {
            lang,
            section: XmbSection::Music,
            music_lib: MusicLibrary::default(),
            video_lib: VideoLibrary::default(),
            music_loading: true,
            video_loading: true,
            music_tab: MusicTab::Artist,
            music_np_selected: false,
            video_tab: VideoTab::Movies,
            music_drill: MusicDrill::None,
            tv_drill: TvDrill::None,
            music_tab_focus: [0; 5],
            video_tab_focus: [0; 4],
            music_drill_focus: 0,
            action_focus: 0,
            rows: Vec::new(),
            list_focused: true,
        }));

        let gallery = XmbGalleryLoader::new(backdrop);
        let callbacks = Rc::new(callbacks);

        // Background Music scanner + 4s watcher + manual rescan trigger
        let (music_rescan_tx, music_rescan_rx) = mpsc::channel::<()>();
        let (music_tx, music_rx) = mpsc::channel::<MusicLibrary>();
        {
            let unk = pick(lang, "Unknown", "Невідомо", "Nieznany", "Unbekannt", "Inconnu")
                .to_string();
            let _ = thread::Builder::new()
                .name("neotv-xmb-music-scan".into())
                .spawn(move || {
                    let mut last_roots = music_lib::discover_music_roots();
                    let mut last_fp = music_lib::library_fingerprint(&last_roots);
                    let initial = music_lib::scan_libraries(&last_roots, &unk);
                    if music_tx.send(initial).is_err() {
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
                            if music_tx.send(scanned).is_err() {
                                break;
                            }
                        }
                    }
                });
        }

        // Background Video scanner + 4s watcher + manual rescan trigger
        let (video_rescan_tx, video_rescan_rx) = mpsc::channel::<()>();
        let (video_tx, video_rx) = mpsc::channel::<VideoLibrary>();
        {
            let _ = thread::Builder::new()
                .name("neotv-xmb-video-scan".into())
                .spawn(move || {
                    let mut last_roots = video_lib::discover_video_roots();
                    let mut last_fp = video_lib::video_fingerprint(&last_roots);
                    let initial = video_lib::scan_video_library(&last_roots);
                    if video_tx.send(initial).is_err() {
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
                            if video_tx.send(scanned).is_err() {
                                break;
                            }
                        }
                    }
                });
        }

        let xmb = Self {
            revealer,
            tabs_row,
            crumb_lbl,
            scroll,
            list,
            scroller,
            anim_parity: Rc::new(Cell::new(false)),
            empty_lbl,
            state,
            callbacks,
            gallery,
            music_rescan_tx,
            video_rescan_tx,
        };

        // Click breadcrumb to step back in drill-down.
        {
            let click = GestureClick::new();
            let xmb_b = xmb.clone();
            click.connect_released(move |_, _, _, _| {
                xmb_b.pop_drill();
            });
            xmb.crumb_lbl.add_controller(click);
        }

        // Poll background scan results on the GTK main loop.
        {
            let xmb_m = xmb.clone();
            let spawned_meta = Rc::new(Cell::new(false));
            glib::timeout_add_local(Duration::from_millis(350), move || {
                let mut latest = None;
                while let Ok(lib) = music_rx.try_recv() {
                    latest = Some(lib);
                }
                if let Some(new_lib) = latest {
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
                    if xmb_m.revealer.reveals_child()
                        && xmb_m.state.borrow().section == XmbSection::Music
                    {
                        xmb_m.rebuild(false);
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
                }
                glib::ControlFlow::Continue
            });
        }

        {
            let xmb_v = xmb.clone();
            let spawned_meta = Rc::new(Cell::new(false));
            glib::timeout_add_local(Duration::from_millis(350), move || {
                let mut latest = None;
                while let Ok(lib) = video_rx.try_recv() {
                    latest = Some(lib);
                }
                if let Some(new_lib) = latest {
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
                    if xmb_v.revealer.reveals_child()
                        && xmb_v.state.borrow().section == XmbSection::Video
                    {
                        xmb_v.rebuild(false);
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
                }
                glib::ControlFlow::Continue
            });
        }

        xmb
    }

    pub fn widget(&self) -> &Revealer {
        &self.revealer
    }

    pub fn set_top_margin(&self, top_px: i32) {
        let clamped = top_px.max(94);
        if self.revealer.margin_top() != clamped {
            self.revealer.set_margin_top(clamped);
        }
    }

    pub fn set_revealed(&self, revealed: bool) {
        self.revealer.set_reveal_child(revealed);
        if !revealed {
            self.gallery.set_enabled(false);
        }
    }

    pub fn set_list_focused(&self, list_focused: bool) {
        self.state.borrow_mut().list_focused = list_focused;
        if list_focused {
            self.list.remove_css_class("is-bar-focus");
        } else {
            self.list.add_css_class("is-bar-focus");
        }
    }

    pub fn show_section(&self, section: XmbSection) {
        {
            let mut st = self.state.borrow_mut();
            let changed = st.section != section;
            st.section = section;
            if changed && !matches!(section, XmbSection::Music | XmbSection::Video) {
                st.action_focus = 0;
            }
        }
        let is_media = matches!(section, XmbSection::Music | XmbSection::Video);
        self.gallery.set_enabled(is_media);
        self.rebuild(is_media);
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

    pub fn is_at_top_root_row(&self) -> bool {
        let st = self.state.borrow();
        !st.is_in_drill() && st.focused() == 0
    }

    pub fn has_list_items(&self) -> bool {
        !self.state.borrow().rows.is_empty()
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
        self.update_backdrop_preview();
    }

    pub fn jump_rows(&self, delta: i32) {
        self.move_row(delta, true);
    }

    pub fn step_tab(&self, delta: i32) -> bool {
        let section = self.state.borrow().section;
        match section {
            XmbSection::Music => {
                if self.state.borrow().is_in_drill() {
                    return false;
                }
                let has_np = is_music_np_available();
                {
                    let mut st = self.state.borrow_mut();
                    let len = (MusicTab::ALL.len() + usize::from(has_np)) as i32;
                    let cur = if st.music_np_selected && has_np {
                        MusicTab::ALL.len() as i32
                    } else {
                        st.music_np_selected = false;
                        st.music_tab.index() as i32
                    };
                    let next = (cur + delta).rem_euclid(len) as usize;
                    if next == MusicTab::ALL.len() {
                        st.music_np_selected = true;
                    } else {
                        st.music_np_selected = false;
                        st.music_tab = MusicTab::ALL[next];
                    }
                }
                self.rebuild(true);
                self.play_slide(delta);
                true
            }
            XmbSection::Video => {
                if self.state.borrow().is_in_drill() {
                    return false;
                }
                {
                    let mut st = self.state.borrow_mut();
                    let len = VideoTab::ALL.len() as i32;
                    let i = (st.video_tab.index() as i32 + delta).rem_euclid(len) as usize;
                    st.video_tab = VideoTab::ALL[i];
                }
                self.rebuild(true);
                self.play_slide(delta);
                true
            }
            _ => false,
        }
    }

    pub fn pop_drill(&self) -> bool {
        let changed = {
            let mut st = self.state.borrow_mut();
            match st.section {
                XmbSection::Music if matches!(st.music_drill, MusicDrill::Tracks { .. }) => {
                    st.music_drill = MusicDrill::None;
                    true
                }
                XmbSection::Video if st.video_tab == VideoTab::TvShow => match st.tv_drill {
                    TvDrill::None => false,
                    TvDrill::Seasons(_) => {
                        st.tv_drill = TvDrill::None;
                        st.video_tab_focus[VideoTab::TvShow.index()] = 0;
                        true
                    }
                    TvDrill::Episodes { series_idx, .. } => {
                        let single = st
                            .video_lib
                            .tv_series
                            .get(series_idx)
                            .is_some_and(|s| s.is_single_level());
                        st.tv_drill = if single {
                            TvDrill::None
                        } else {
                            TvDrill::Seasons(series_idx)
                        };
                        st.video_tab_focus[VideoTab::TvShow.index()] = 0;
                        true
                    }
                },
                _ => false,
            }
        };
        if changed {
            self.rebuild(true);
            self.play_slide(-1);
        }
        changed
    }

    pub fn activate_focused(&self) {
        let open_np = {
            let st = self.state.borrow();
            st.section == XmbSection::Music
                && !st.is_in_drill()
                && st.music_np_selected
                && is_music_np_available()
        };
        if open_np {
            (self.callbacks.on_open_music_now_playing)();
            return;
        }
        let idx = self.state.borrow().focused();
        self.activate_index(idx);
    }

    fn activate_index(&self, idx: usize) {
        let action = self.state.borrow().rows.get(idx).cloned();
        let Some(act) = action else {
            return;
        };
        match act {
            RowAction::MusicGroup(group) => {
                {
                    let mut st = self.state.borrow_mut();
                    st.music_drill = MusicDrill::Tracks {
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
                    st.tv_drill = if single {
                        TvDrill::Episodes {
                            series_idx,
                            season_idx: 0,
                        }
                    } else {
                        TvDrill::Seasons(series_idx)
                    };
                    st.video_tab_focus[VideoTab::TvShow.index()] = 0;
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
                    st.tv_drill = TvDrill::Episodes {
                        series_idx,
                        season_idx,
                    };
                    st.video_tab_focus[VideoTab::TvShow.index()] = 0;
                }
                self.rebuild(true);
                self.play_slide(1);
            }
            RowAction::Action(f) => f(),
        }
    }

    pub fn refresh_now_playing_tab(&self) {
        if self.revealer.reveals_child() && self.state.borrow().section == XmbSection::Music {
            let stale_np = {
                let mut st = self.state.borrow_mut();
                if st.music_np_selected && !is_music_np_available() {
                    st.music_np_selected = false;
                    true
                } else {
                    false
                }
            };
            if stale_np {
                self.rebuild(true);
            } else {
                self.rebuild_tabs_only();
            }
        }
    }

    fn rebuild_tabs_only(&self) {
        while let Some(child) = self.tabs_row.first_child() {
            self.tabs_row.remove(&child);
        }
        let (section, lang, m_tab, m_np_sel, v_tab, in_drill) = {
            let st = self.state.borrow();
            (
                st.section,
                st.lang,
                st.music_tab,
                st.music_np_selected,
                st.video_tab,
                st.is_in_drill(),
            )
        };
        match section {
            XmbSection::Music => {
                self.tabs_row.set_visible(!in_drill);
                if in_drill {
                    return;
                }
                let music_alive = is_music_np_available();
                let np_active = m_np_sel && music_alive;
                for tab in MusicTab::ALL {
                    let btn = Button::with_label(tab.label(lang));
                    btn.add_css_class("neotv-xmb-tab-btn");
                    if tab == m_tab && !np_active {
                        btn.add_css_class("is-active");
                    }
                    btn.set_has_frame(false);
                    btn.set_can_focus(false);
                    let xmb_c = self.clone();
                    btn.connect_clicked(move |_| {
                        let prev = {
                            let st = xmb_c.state.borrow();
                            if st.music_np_selected {
                                MusicTab::ALL.len()
                            } else {
                                st.music_tab.index()
                            }
                        };
                        {
                            let mut st = xmb_c.state.borrow_mut();
                            st.music_np_selected = false;
                            st.music_tab = tab;
                            st.music_drill = MusicDrill::None;
                        }
                        xmb_c.rebuild(true);
                        if tab.index() != prev {
                            xmb_c.play_slide(if tab.index() > prev { 1 } else { -1 });
                        }
                    });
                    self.tabs_row.append(&btn);
                }
                if music_alive {
                    let np_btn = Button::with_label(pick(
                        lang,
                        "Now Playing",
                        "Зараз грає",
                        "Teraz odtwarzane",
                        "Läuft gerade",
                        "En cours",
                    ));
                    np_btn.add_css_class("neotv-xmb-tab-btn");
                    np_btn.add_css_class("is-np");
                    if np_active {
                        np_btn.add_css_class("is-active");
                    }
                    np_btn.set_has_frame(false);
                    np_btn.set_can_focus(false);
                    let cb = self.callbacks.on_open_music_now_playing.clone();
                    np_btn.connect_clicked(move |_| cb());
                    self.tabs_row.append(&np_btn);
                }
            }
            XmbSection::Video => {
                self.tabs_row.set_visible(!in_drill);
                if in_drill {
                    return;
                }
                for tab in VideoTab::ALL {
                    let btn = Button::with_label(tab.label(lang));
                    btn.add_css_class("neotv-xmb-tab-btn");
                    if tab == v_tab {
                        btn.add_css_class("is-active");
                    }
                    btn.set_has_frame(false);
                    btn.set_can_focus(false);
                    let xmb_c = self.clone();
                    btn.connect_clicked(move |_| {
                        let prev = xmb_c.state.borrow().video_tab.index();
                        xmb_c.state.borrow_mut().video_tab = tab;
                        xmb_c.state.borrow_mut().tv_drill = TvDrill::None;
                        xmb_c.rebuild(true);
                        if tab.index() != prev {
                            xmb_c.play_slide(if tab.index() > prev { 1 } else { -1 });
                        }
                    });
                    self.tabs_row.append(&btn);
                }
            }
            _ => {
                self.tabs_row.set_visible(false);
            }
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
        self.rebuild_tabs_only();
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

        if update_backdrop && matches!(section, XmbSection::Music | XmbSection::Video) {
            self.update_backdrop_preview();
        }
    }

    fn append_row(
        &self,
        vis_idx: usize,
        title_text: &str,
        subtitle_text: Option<&str>,
        thumb: Option<(Option<PathBuf>, i32, i32, &'static str, bool)>,
    ) {
        let hbox = gtk4::Box::new(Orientation::Horizontal, 16);
        hbox.add_css_class("neotv-xmb-row-inner");

        if let Some((img_path, w, h, fallback_icon, round)) = thumb {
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

            if let Some(ref p) = img_path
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
        row.set_can_focus(false);

        let click = GestureClick::new();
        let xmb_c = self.clone();
        click.connect_released(move |_, _, _, _| {
            *xmb_c.state.borrow_mut().focused_mut() = vis_idx;
            xmb_c.set_list_focused(true);
            xmb_c.highlight_row(vis_idx, false);
            xmb_c.activate_index(vis_idx);
        });
        row.add_controller(click);

        self.list.append(&row);
    }

    fn build_music_rows(&self) {
        enum Spec {
            Text { title: String, sub: Option<String> },
            Cover {
                title: String,
                sub: Option<String>,
                img: Option<PathBuf>,
                size: i32,
            },
        }
        let (specs, actions, crumb, empty_msg) = {
            let mut st = self.state.borrow_mut();
            let lang = st.lang;
            let mut specs = Vec::new();
            let mut acts = Vec::new();
            let mut crumb = None;

            match st.music_drill.clone() {
                MusicDrill::Tracks { title, tracks } => {
                    crumb = Some(format!("‹  {title}"));
                    let q_paths: Vec<PathBuf> = tracks
                        .iter()
                        .filter_map(|&ti| st.music_lib.tracks.get(ti).map(|t| t.path.clone()))
                        .collect();
                    for (pos, &ti) in tracks.iter().enumerate() {
                        if let Some(t) = st.music_lib.tracks.get(ti) {
                            specs.push(Spec::Cover {
                                title: t.title.clone(),
                                sub: Some(format!("{}  ·  {}", t.artist, t.album)),
                                img: t.cover_path.clone(),
                                size: 54,
                            });
                            acts.push(RowAction::MusicPlay {
                                queue: q_paths.clone(),
                                pos,
                            });
                        }
                    }
                }
                MusicDrill::None if st.music_np_selected => {
                    if let Some(np) = neotv_core::now_playing::read_active()
                        .filter(|n| n.kind == "music")
                        .or_else(|| {
                            is_music_np_available().then(|| neotv_core::now_playing::NowPlayingState {
                                kind: "music".to_string(),
                                playing: false,
                                pid: 0,
                                key: String::new(),
                                photo_dirs: Vec::new(),
                                fallback_image: None,
                            })
                        })
                    {
                        let title = pick(
                            lang,
                            "Open Now Playing",
                            "Відкрити «Зараз грає»",
                            "Otwórz Teraz odtwarzane",
                            "Läuft gerade öffnen",
                            "Ouvrir En cours",
                        )
                        .to_string();
                        let sub = if np.key.is_empty() {
                            Some(
                                pick(lang, "Paused", "На паузі", "Wstrzymano", "Pausiert", "En pause")
                                    .to_string(),
                            )
                        } else {
                            Some(np.key)
                        };
                        let cb = self.callbacks.on_open_music_now_playing.clone();
                        specs.push(Spec::Cover {
                            title,
                            sub,
                            img: np.fallback_image,
                            size: 96,
                        });
                        acts.push(RowAction::Action(cb));
                    } else {
                        st.music_np_selected = false;
                    }
                }
                MusicDrill::None => match st.music_tab {
                    MusicTab::Artist => {
                        for g in &st.music_lib.artists {
                            specs.push(Spec::Text {
                                title: g.title.clone(),
                                sub: None,
                            });
                            acts.push(RowAction::MusicGroup(g.clone()));
                        }
                    }
                    MusicTab::Albums => {
                        for g in &st.music_lib.albums {
                            specs.push(Spec::Cover {
                                title: g.title.clone(),
                                sub: Some(g.subtitle.clone()),
                                img: g.image_path.clone(),
                                size: 96,
                            });
                            acts.push(RowAction::MusicGroup(g.clone()));
                        }
                    }
                    MusicTab::Songs => {
                        let q_paths: Vec<PathBuf> =
                            st.music_lib.tracks.iter().map(|t| t.path.clone()).collect();
                        for (pos, t) in st.music_lib.tracks.iter().enumerate() {
                            specs.push(Spec::Text {
                                title: t.title.clone(),
                                sub: Some(format!("{}  ·  {}", t.artist, t.album)),
                            });
                            acts.push(RowAction::MusicPlay {
                                queue: q_paths.clone(),
                                pos,
                            });
                        }
                    }
                    MusicTab::Genres => {
                        for g in &st.music_lib.genres {
                            specs.push(Spec::Text {
                                title: g.title.clone(),
                                sub: Some(g.subtitle.clone()),
                            });
                            acts.push(RowAction::MusicGroup(g.clone()));
                        }
                    }
                    MusicTab::Year => {
                        for g in &st.music_lib.years {
                            specs.push(Spec::Text {
                                title: g.title.clone(),
                                sub: Some(g.subtitle.clone()),
                            });
                            acts.push(RowAction::MusicGroup(g.clone()));
                        }
                    }
                },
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

        if let Some(c) = crumb {
            self.crumb_lbl.set_text(&c);
            self.crumb_lbl.set_visible(true);
        } else {
            self.crumb_lbl.set_visible(false);
        }

        let empty = actions.is_empty();
        self.scroll.set_visible(!empty);
        self.empty_lbl.set_visible(empty);
        if empty {
            self.empty_lbl.set_text(&empty_msg);
            self.scroller.reset();
            return;
        }

        for (idx, s) in specs.into_iter().enumerate() {
            match s {
                Spec::Text { title, sub } => self.append_row(idx, &title, sub.as_deref(), None),
                Spec::Cover {
                    title,
                    sub,
                    img,
                    size,
                } => self.append_row(
                    idx,
                    &title,
                    sub.as_deref(),
                    Some((img, size, size, "audio-x-generic-symbolic", false)),
                ),
            }
        }
    }

    fn build_video_rows(&self) {
        struct VSpec {
            title: String,
            sub: Option<String>,
            img: Option<PathBuf>,
            w: i32,
            h: i32,
            icon: &'static str,
        }

        let (specs, actions, crumb, empty_msg) = {
            let mut st = self.state.borrow_mut();
            let lang = st.lang;
            let mut specs = Vec::new();
            let mut acts = Vec::new();
            let mut crumb = None;

            match st.video_tab {
                VideoTab::TvShow => {
                    match st.tv_drill {
                        TvDrill::Seasons(si) if si >= st.video_lib.tv_series.len() => {
                            st.tv_drill = TvDrill::None;
                        }
                        TvDrill::Episodes {
                            series_idx,
                            season_idx,
                        } if st
                            .video_lib
                            .tv_series
                            .get(series_idx)
                            .and_then(|s| s.seasons.get(season_idx))
                            .is_none() =>
                        {
                            st.tv_drill = TvDrill::None;
                        }
                        _ => {}
                    }
                    match st.tv_drill {
                        TvDrill::None => {
                            for (si, s) in st.video_lib.tv_series.iter().enumerate() {
                                specs.push(VSpec {
                                    title: s.name.clone(),
                                    sub: Some(video_lib::format_tv_count(
                                        lang,
                                        s.seasons.len(),
                                        s.total_episodes(),
                                        s.is_single_level(),
                                    )),
                                    img: s.poster_path.clone(),
                                    w: 56,
                                    h: 82,
                                    icon: "folder-videos-symbolic",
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
                                        img: it.poster_path.clone(),
                                        w: 56,
                                        h: 82,
                                        icon: "media-playback-start-symbolic",
                                    });
                                    acts.push(RowAction::VideoPlay {
                                        queue: loose_q.clone(),
                                        pos,
                                    });
                                }
                            }
                        }
                        TvDrill::Seasons(series_idx) => {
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
                                    img: s.poster_path.clone(),
                                    w: 56,
                                    h: 82,
                                    icon: "folder-videos-symbolic",
                                });
                                acts.push(RowAction::TvSeason {
                                    series_idx,
                                    season_idx: sea_i,
                                });
                            }
                        }
                        TvDrill::Episodes {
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
                                        img: it.poster_path.clone(),
                                        w: 56,
                                        h: 82,
                                        icon: "media-playback-start-symbolic",
                                    });
                                    acts.push(RowAction::VideoPlay {
                                        queue: q_paths.clone(),
                                        pos,
                                    });
                                }
                            }
                        }
                    }
                }
                tab => {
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
                            img: it.poster_path.clone(),
                            w,
                            h,
                            icon,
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

        if let Some(c) = crumb {
            self.crumb_lbl.set_text(&c);
            self.crumb_lbl.set_visible(true);
        } else {
            self.crumb_lbl.set_visible(false);
        }

        let empty = actions.is_empty();
        self.scroll.set_visible(!empty);
        self.empty_lbl.set_visible(empty);
        if empty {
            self.empty_lbl.set_text(&empty_msg);
            self.scroller.reset();
            return;
        }

        for (idx, s) in specs.into_iter().enumerate() {
            self.append_row(idx, &s.title, s.sub.as_deref(), Some((s.img, s.w, s.h, s.icon, false)));
        }
    }

    fn build_action_rows(&self, section: XmbSection) {
        self.crumb_lbl.set_visible(false);
        let lang = self.state.borrow().lang;
        let cb = &self.callbacks;
        let items: Vec<(String, Rc<dyn Fn()>)> = match section {
            XmbSection::Photos => vec![
                (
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
                    pick(lang, "Disks", "Диски", "Dyski", "Laufwerke", "Disques").to_string(),
                    cb.on_open_disks.clone(),
                ),
            ],
            XmbSection::Settings => vec![
                (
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
                    pick(lang, "Network", "Мережа", "Sieć", "Netzwerk", "Réseau").to_string(),
                    {
                        let f = cb.on_open_settings.clone();
                        Rc::new(move || f("wifi"))
                    },
                ),
                (
                    "Bluetooth".to_string(),
                    {
                        let f = cb.on_open_settings.clone();
                        Rc::new(move || f("bluetooth"))
                    },
                ),
                (
                    pick(lang, "Sound", "Звук", "Dźwięk", "Ton", "Son").to_string(),
                    {
                        let f = cb.on_open_settings.clone();
                        Rc::new(move || f("sound"))
                    },
                ),
                (
                    pick(lang, "Displays", "Екрани", "Ekrany", "Bildschirme", "Écrans").to_string(),
                    {
                        let f = cb.on_open_settings.clone();
                        Rc::new(move || f("displays"))
                    },
                ),
                (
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
                    pick(lang, "System", "Система", "System", "System", "Système").to_string(),
                    {
                        let f = cb.on_open_settings.clone();
                        Rc::new(move || f("system"))
                    },
                ),
            ],
            XmbSection::Power => vec![
                (
                    pick(lang, "Power Off", "Вимкнути", "Wyłącz", "Ausschalten", "Éteindre")
                        .to_string(),
                    cb.on_power_confirm.clone(),
                ),
                (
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
                    pick(lang, "Suspend", "Сон", "Uśpij", "Bereitschaft", "Mettre en veille")
                        .to_string(),
                    Rc::new(|| telemetry::run_power_suspend()),
                ),
                (
                    pick(lang, "Log Out", "Вийти", "Wyloguj", "Abmelden", "Se déconnecter")
                        .to_string(),
                    Rc::new(|| telemetry::run_power_logout()),
                ),
            ],
            XmbSection::Music | XmbSection::Video => Vec::new(),
        };

        let acts: Vec<RowAction> = items.iter().map(|(_, f)| RowAction::Action(f.clone())).collect();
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

        for (idx, (title, _)) in items.into_iter().enumerate() {
            self.append_row(idx, &title, None, None);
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
                        let artist = if st.music_tab == MusicTab::Artist {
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
