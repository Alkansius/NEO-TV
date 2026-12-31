//! Shared video library discovery, scanning, natural numeric sorting, and
//! folder-based TV Show Series/Season grouping for `neotv-shell` and `neotv-video`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::i18n::{Lang, pick};
use crate::video_meta::{self, VideoMetaKind};

const VIDEO_EXTS: &[&str] = &[
    "mp4", "mkv", "avi", "webm", "mov", "m4v", "ts", "mpg", "mpeg", "wmv", "flv",
];

const MEDIA_DIR_NAMES: &[&str] = &["media", "Media"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoKind {
    Movie,
    MusicVideo,
    TvShow,
    Video,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoRoot {
    pub path: PathBuf,
    pub kind: VideoKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoTab {
    Movies,
    MusicVideo,
    TvShow,
    Videos,
}

impl VideoTab {
    pub const ALL: [Self; 4] = [Self::Movies, Self::MusicVideo, Self::TvShow, Self::Videos];

    pub fn index(self) -> usize {
        match self {
            Self::Movies => 0,
            Self::MusicVideo => 1,
            Self::TvShow => 2,
            Self::Videos => 3,
        }
    }

    pub fn stack_name(self) -> &'static str {
        match self {
            Self::Movies => "movies",
            Self::MusicVideo => "music-video",
            Self::TvShow => "tv-show",
            Self::Videos => "videos",
        }
    }

    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            Self::Movies => pick(lang, "Movies", "Фільми", "Filmy", "Filme", "Films"),
            Self::MusicVideo => pick(
                lang,
                "Music video",
                "Музичні відео",
                "Teledyski",
                "Musikvideos",
                "Clips musicaux",
            ),
            Self::TvShow => pick(lang, "TV Show", "Серіали", "Seriale", "Serien", "Séries"),
            Self::Videos => pick(lang, "Videos", "Відео", "Wideo", "Videos", "Vidéos"),
        }
    }

    pub fn matches(self, kind: VideoKind) -> bool {
        match self {
            Self::Movies => kind == VideoKind::Movie,
            Self::MusicVideo => kind == VideoKind::MusicVideo,
            Self::TvShow => kind == VideoKind::TvShow,
            Self::Videos => kind == VideoKind::Video,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VideoItem {
    pub path: PathBuf,
    pub title: String,
    pub raw_stem: String,
    pub query_key: String,
    pub hint_year: Option<u32>,
    pub folder: String,
    pub series_name: Option<String>,
    pub season_name: Option<String>,
    pub poster_path: Option<PathBuf>,
    pub kind: VideoKind,
}

impl VideoItem {
    pub fn is_music_video(&self) -> bool {
        self.kind == VideoKind::MusicVideo
    }

    pub fn meta_kind(&self) -> VideoMetaKind {
        match self.kind {
            VideoKind::MusicVideo => VideoMetaKind::MusicVideo,
            VideoKind::TvShow => VideoMetaKind::TvShow,
            VideoKind::Movie | VideoKind::Video => VideoMetaKind::Movie,
        }
    }

    pub fn episode_display_title(&self, lang: Lang) -> String {
        if self.kind == VideoKind::TvShow {
            let trimmed = self.raw_stem.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
                let stripped = trimmed.trim_start_matches('0');
                let num = if stripped.is_empty() { "0" } else { stripped };
                return match lang {
                    Lang::Uk => format!("Серія {num}"),
                    Lang::Pl => format!("Odcinek {num}"),
                    Lang::De => format!("Folge {num}"),
                    Lang::Fr => format!("Épisode {num}"),
                    Lang::En => format!("Episode {num}"),
                };
            }
            return trimmed.to_string();
        }
        self.title.clone()
    }
}

#[derive(Debug, Clone)]
pub struct TvSeasonGroup {
    pub name: String,
    pub folder_path: PathBuf,
    pub episodes: Vec<usize>,
}

#[derive(Debug, Clone)]
pub struct TvSeriesGroup {
    pub name: String,
    pub query_key: String,
    pub hint_year: Option<u32>,
    pub folder_path: PathBuf,
    pub poster_path: Option<PathBuf>,
    pub seasons: Vec<TvSeasonGroup>,
}

impl TvSeriesGroup {
    pub fn is_single_level(&self) -> bool {
        self.seasons.len() == 1 && self.seasons[0].name.is_empty()
    }

    pub fn total_episodes(&self) -> usize {
        self.seasons.iter().map(|s| s.episodes.len()).sum()
    }
}

#[derive(Debug, Clone, Default)]
pub struct VideoLibrary {
    pub roots: Vec<VideoRoot>,
    pub items: Vec<VideoItem>,
    pub tv_series: Vec<TvSeriesGroup>,
    pub tv_loose: Vec<usize>,
}

/// Natural numeric ordering so `"1"`, `"2"`, ..., `"9"`, `"10"` and
/// `"Season 1"`, `"Season 2"`, `"Season 10"` sort intuitively.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut i = 0usize;
    let mut j = 0usize;
    while i < ab.len() && j < bb.len() {
        let ad = ab[i].is_ascii_digit();
        let bd = bb[j].is_ascii_digit();
        if ad && bd {
            let si = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let sj = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let an = std::str::from_utf8(&ab[si..i]).unwrap_or("0");
            let bn = std::str::from_utf8(&bb[sj..j]).unwrap_or("0");
            let av = an.parse::<u128>().unwrap_or(0);
            let bv = bn.parse::<u128>().unwrap_or(0);
            match av.cmp(&bv) {
                Ordering::Equal => match (i - si).cmp(&(j - sj)) {
                    Ordering::Equal => {}
                    other => return other,
                },
                other => return other,
            }
        } else {
            let ac = ab[i].to_ascii_lowercase();
            let bc = bb[j].to_ascii_lowercase();
            match ac.cmp(&bc) {
                Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                other => return other,
            }
        }
    }
    ab.len().cmp(&bb.len())
}

pub fn format_tv_count(
    lang: Lang,
    seasons_count: usize,
    ep_count: usize,
    is_single_level: bool,
) -> String {
    let ep_word = |n: usize| match lang {
        Lang::Uk => {
            let r100 = n % 100;
            let r10 = n % 10;
            if (11..=14).contains(&r100) {
                "серій"
            } else if r10 == 1 {
                "серія"
            } else if (2..=4).contains(&r10) {
                "серії"
            } else {
                "серій"
            }
        }
        Lang::Pl => {
            let r100 = n % 100;
            let r10 = n % 10;
            if n == 1 {
                "odcinek"
            } else if !(12..=14).contains(&r100) && (2..=4).contains(&r10) {
                "odcinki"
            } else {
                "odcinków"
            }
        }
        Lang::De => {
            if n == 1 {
                "Folge"
            } else {
                "Folgen"
            }
        }
        Lang::Fr => {
            if n == 1 {
                "épisode"
            } else {
                "épisodes"
            }
        }
        Lang::En => {
            if n == 1 {
                "episode"
            } else {
                "episodes"
            }
        }
    };
    let ep_part = format!("{ep_count} {}", ep_word(ep_count));
    if is_single_level || seasons_count <= 1 {
        return ep_part;
    }
    let s_word = match lang {
        Lang::Uk => {
            let r100 = seasons_count % 100;
            let r10 = seasons_count % 10;
            if (11..=14).contains(&r100) {
                "сезонів"
            } else if r10 == 1 {
                "сезон"
            } else if (2..=4).contains(&r10) {
                "сезони"
            } else {
                "сезонів"
            }
        }
        Lang::Pl => {
            let r100 = seasons_count % 100;
            let r10 = seasons_count % 10;
            if seasons_count == 1 {
                "sezon"
            } else if !(12..=14).contains(&r100) && (2..=4).contains(&r10) {
                "sezony"
            } else {
                "sezonów"
            }
        }
        Lang::De => {
            if seasons_count == 1 {
                "Staffel"
            } else {
                "Staffeln"
            }
        }
        Lang::Fr => {
            if seasons_count == 1 {
                "saison"
            } else {
                "saisons"
            }
        }
        Lang::En => {
            if seasons_count == 1 {
                "season"
            } else {
                "seasons"
            }
        }
    };
    format!("{seasons_count} {s_word} · {ep_part}")
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn config_path() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("neotv").join("video.conf")
}

pub fn save_video_root(path: &Path) {
    let cfg = config_path();
    if let Some(parent) = cfg.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(cfg, format!("{}\n", path.display()));
}

fn push_unique_root(
    out: &mut Vec<VideoRoot>,
    seen: &mut HashSet<PathBuf>,
    path: PathBuf,
    kind: VideoKind,
) {
    if !path.is_dir() {
        return;
    }
    let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    if seen.insert(key) {
        out.push(VideoRoot { path, kind });
    }
}

pub fn match_media_subdir_kind(name: &str) -> Option<VideoKind> {
    let lower = name.trim().to_lowercase();
    if matches!(lower.as_str(), "movies" | "movie" | "films" | "фільми") {
        Some(VideoKind::Movie)
    } else if matches!(
        lower.as_str(),
        "music video"
            | "music videos"
            | "muscic video"
            | "music-video"
            | "clips"
            | "музичні відео"
            | "музичні кліпи"
            | "кліпи"
    ) {
        Some(VideoKind::MusicVideo)
    } else if matches!(
        lower.as_str(),
        "tv show" | "tv shows" | "tv-shows" | "series" | "shows" | "серіали"
    ) {
        Some(VideoKind::TvShow)
    } else if matches!(lower.as_str(), "videos" | "video" | "відео") {
        Some(VideoKind::Video)
    } else {
        None
    }
}

fn push_media_subroots(out: &mut Vec<VideoRoot>, seen: &mut HashSet<PathBuf>, base: &Path) {
    // Strict `Media/` isolation: only inspect `<base>/{Media,media}/`.
    for media_name in MEDIA_DIR_NAMES {
        let media_dir = base.join(media_name);
        if !media_dir.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&media_dir) else {
            continue;
        };
        let mut video_parents = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            if let Some(kind) = match_media_subdir_kind(&entry.file_name().to_string_lossy()) {
                if kind == VideoKind::Video {
                    let mut has_explicit_videos_sub = false;
                    if let Ok(sub_entries) = fs::read_dir(&p) {
                        for sub in sub_entries.flatten() {
                            let sp = sub.path();
                            if sp.is_dir()
                                && let Some(sub_kind) =
                                    match_media_subdir_kind(&sub.file_name().to_string_lossy())
                            {
                                if sub_kind == VideoKind::Video {
                                    has_explicit_videos_sub = true;
                                }
                                push_unique_root(out, seen, sp, sub_kind);
                            }
                        }
                    }
                    if !has_explicit_videos_sub {
                        video_parents.push(p);
                    }
                } else {
                    push_unique_root(out, seen, p, kind);
                }
            }
        }
        for vp in video_parents {
            push_unique_root(out, seen, vp, VideoKind::Video);
        }
    }
}

pub fn discover_video_roots() -> Vec<VideoRoot> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();

    if let Ok(env_dirs) = std::env::var("NEOTV_VIDEO_DIRS") {
        for part in env_dirs.split(':').filter(|s| !s.trim().is_empty()) {
            push_unique_root(
                &mut roots,
                &mut seen,
                PathBuf::from(part.trim()),
                VideoKind::Video,
            );
        }
        if !roots.is_empty() {
            return roots;
        }
    }

    if let Ok(saved) = fs::read_to_string(config_path()) {
        push_unique_root(
            &mut roots,
            &mut seen,
            PathBuf::from(saved.trim()),
            VideoKind::Video,
        );
    }

    let home = home_dir();
    push_media_subroots(&mut roots, &mut seen, &home);
    push_media_subroots(&mut roots, &mut seen, Path::new("/"));
    push_media_subroots(&mut roots, &mut seen, Path::new("/hdd"));

    let mut mount_bases = vec![PathBuf::from("/mnt"), PathBuf::from("/media")];
    if let Ok(user) = std::env::var("USER")
        && !user.trim().is_empty()
    {
        mount_bases.push(PathBuf::from("/run/media").join(user.trim()));
    }
    if let Ok(entries) = fs::read_dir("/run/media") {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                mount_bases.push(p);
            }
        }
    }

    for base in mount_bases {
        if !base.is_dir() {
            continue;
        }
        push_media_subroots(&mut roots, &mut seen, &base);
        if let Ok(mounts) = fs::read_dir(&base) {
            for mount in mounts.flatten() {
                let mp = mount.path();
                if mp.is_dir() {
                    push_media_subroots(&mut roots, &mut seen, &mp);
                }
            }
        }
    }

    roots
}

fn hash_dir_tree(dir: &Path, hasher: &mut std::collections::hash_map::DefaultHasher) {
    let Ok(meta) = fs::metadata(dir) else {
        return;
    };
    dir.hash(hasher);
    if let Ok(modified) = meta.modified()
        && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
    {
        dur.as_secs().hash(hasher);
        dur.subsec_nanos().hash(hasher);
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    let mut count = 0u64;
    for entry in entries.flatten() {
        count += 1;
        let p = entry.path();
        if p.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with('.') {
                subdirs.push(p);
            }
        }
    }
    count.hash(hasher);
    subdirs.sort();
    for d in subdirs {
        hash_dir_tree(&d, hasher);
    }
}

pub fn video_fingerprint(roots: &[VideoRoot]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for root in roots {
        hash_dir_tree(&root.path, &mut hasher);
    }
    hasher.finish()
}

fn classify_video(root_kind: VideoKind, folder: &str) -> VideoKind {
    if root_kind != VideoKind::Video {
        return root_kind;
    }
    let f = folder.to_lowercase();
    if f.contains("music video")
        || f.contains("muscic video")
        || f.contains("music-video")
        || f.contains("музичні")
        || f.contains("кліпи")
    {
        return VideoKind::MusicVideo;
    }
    if f.contains("tv show") || f.contains("tv-shows") || f.contains("серіал") {
        return VideoKind::TvShow;
    }
    if f.contains("movie") || f.contains("фільм") {
        return VideoKind::Movie;
    }
    VideoKind::Video
}

fn collect_videos(
    root: &VideoRoot,
    dir: &Path,
    explicit_non_video_roots: &HashSet<PathBuf>,
    plain_roots: &[PathBuf],
    out: &mut Vec<VideoItem>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if root.kind == VideoKind::Video {
                let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if explicit_non_video_roots.contains(&canon) {
                    continue;
                }
                if let Some(sub_kind) = match_media_subdir_kind(&name)
                    && sub_kind != VideoKind::Video
                {
                    continue;
                }
            }
            subdirs.push(path);
        } else if path.is_file()
            && let Some(ext) = path.extension().and_then(|e| e.to_str())
            && VIDEO_EXTS.iter().any(|&v| ext.eq_ignore_ascii_case(v))
        {
            let raw_stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Video")
                .to_string();
            let folder = path
                .parent()
                .and_then(|p| p.strip_prefix(&root.path).ok())
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .filter(|s| !s.is_empty())
                .unwrap_or_default();
            let kind = classify_video(root.kind, &folder);
            let is_mv = kind == VideoKind::MusicVideo;
            let is_tv = kind == VideoKind::TvShow;

            let (series_name, season_name) = if is_tv && !folder.is_empty() {
                if let Some((first, rest)) = folder.split_once('/') {
                    let s_name = first.trim().to_string();
                    let sea = rest.trim().replace('/', " / ");
                    (
                        Some(s_name),
                        if sea.is_empty() { None } else { Some(sea) },
                    )
                } else {
                    (Some(folder.clone()), None)
                }
            } else {
                (None, None)
            };

            let query_key = if is_mv {
                video_meta::extract_clip_artist(&raw_stem, &folder)
            } else if is_tv {
                if let Some(ref sn) = series_name {
                    video_meta::clean_tv_show_query(sn)
                } else {
                    video_meta::clean_tv_show_query(&raw_stem)
                }
            } else {
                video_meta::clean_movie_query(&raw_stem)
            };

            let hint_year = if is_mv {
                None
            } else if is_tv {
                series_name
                    .as_deref()
                    .and_then(video_meta::extract_movie_year)
                    .or_else(|| video_meta::extract_movie_year(&raw_stem))
            } else {
                video_meta::extract_movie_year(&raw_stem)
            };

            let meta_kind = match kind {
                VideoKind::MusicVideo => VideoMetaKind::MusicVideo,
                VideoKind::TvShow => VideoMetaKind::TvShow,
                VideoKind::Movie | VideoKind::Video => VideoMetaKind::Movie,
            };
            let cached = video_meta::cached_video_meta(meta_kind, &query_key, plain_roots);

            let local_poster = if is_mv {
                None
            } else if is_tv {
                let series_dir = series_name.as_ref().map(|sn| root.path.join(sn));
                series_dir
                    .as_deref()
                    .and_then(|d| video_meta::local_folder_sidecars(d).0)
                    .or_else(|| {
                        path.parent()
                            .and_then(|d| video_meta::local_folder_sidecars(d).0)
                    })
                    .or_else(|| video_meta::local_movie_sidecars(&path).0)
            } else {
                video_meta::local_movie_sidecars(&path).0
            };

            // Never overwrite TV episode titles with the series name from cache.
            let title = if is_tv {
                raw_stem.clone()
            } else {
                cached.title.unwrap_or_else(|| {
                    if kind == VideoKind::Video || is_mv {
                        raw_stem.clone()
                    } else {
                        video_meta::clean_movie_query(&raw_stem)
                    }
                })
            };

            out.push(VideoItem {
                path,
                title,
                raw_stem,
                query_key,
                hint_year,
                folder,
                series_name,
                season_name,
                poster_path: local_poster.or(cached.poster_path),
                kind,
            });
        }
    }
    subdirs.sort();
    for d in subdirs {
        collect_videos(root, &d, explicit_non_video_roots, plain_roots, out);
    }
}

fn build_tv_series(items: &[VideoItem]) -> (Vec<TvSeriesGroup>, Vec<usize>) {
    // Map: series_name -> (query_key, hint_year, folder_path, poster_path, BTreeMap<season_name, (season_dir, Vec<item_idx>)>)
    struct Acc {
        query_key: String,
        hint_year: Option<u32>,
        folder_path: PathBuf,
        poster_path: Option<PathBuf>,
        seasons: BTreeMap<String, (PathBuf, Vec<usize>)>,
    }

    let mut map: BTreeMap<String, Acc> = BTreeMap::new();
    let mut loose = Vec::new();

    for (idx, item) in items.iter().enumerate() {
        if item.kind != VideoKind::TvShow {
            continue;
        }
        let Some(ref s_name) = item.series_name else {
            loose.push(idx);
            continue;
        };
        let season_key = item.season_name.clone().unwrap_or_default();
        let parent_dir = item.path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let series_dir = if season_key.is_empty() {
            parent_dir.clone()
        } else {
            let depth = season_key.split(" / ").count();
            let mut cur = parent_dir.clone();
            for _ in 0..depth {
                if let Some(p) = cur.parent() {
                    cur = p.to_path_buf();
                }
            }
            cur
        };

        let acc = map.entry(s_name.clone()).or_insert_with(|| Acc {
            query_key: item.query_key.clone(),
            hint_year: item.hint_year,
            folder_path: series_dir.clone(),
            poster_path: item.poster_path.clone(),
            seasons: BTreeMap::new(),
        });
        if acc.poster_path.is_none() && item.poster_path.is_some() {
            acc.poster_path = item.poster_path.clone();
        }
        acc.seasons
            .entry(season_key)
            .or_insert_with(|| (parent_dir, Vec::new()))
            .1
            .push(idx);
    }

    let mut series_vec: Vec<TvSeriesGroup> = map
        .into_iter()
        .map(|(name, acc)| {
            let mut seasons: Vec<TvSeasonGroup> = acc
                .seasons
                .into_iter()
                .map(|(s_name, (folder_path, mut episodes))| {
                    episodes.sort_by(|&a, &b| natural_cmp(&items[a].raw_stem, &items[b].raw_stem));
                    TvSeasonGroup {
                        name: s_name,
                        folder_path,
                        episodes,
                    }
                })
                .collect();
            seasons.sort_by(|a, b| natural_cmp(&a.name, &b.name));
            TvSeriesGroup {
                name,
                query_key: acc.query_key,
                hint_year: acc.hint_year,
                folder_path: acc.folder_path,
                poster_path: acc.poster_path,
                seasons,
            }
        })
        .collect();

    series_vec.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    loose.sort_by(|&a, &b| natural_cmp(&items[a].raw_stem, &items[b].raw_stem));
    (series_vec, loose)
}

pub fn scan_video_library(roots: &[VideoRoot]) -> VideoLibrary {
    let plain_roots: Vec<PathBuf> = roots.iter().map(|r| r.path.clone()).collect();
    let explicit_non_video_roots: HashSet<PathBuf> = roots
        .iter()
        .filter(|r| r.kind != VideoKind::Video)
        .map(|r| fs::canonicalize(&r.path).unwrap_or_else(|_| r.path.clone()))
        .collect();

    let mut items = Vec::new();
    let mut seen = HashSet::new();
    // Scan explicit categorized roots first so TV Shows/Movies/MusicVideos win over generic Videos.
    let mut ordered: Vec<&VideoRoot> = roots.iter().collect();
    ordered.sort_by_key(|r| if r.kind == VideoKind::Video { 1 } else { 0 });

    for root in ordered {
        let mut found = Vec::new();
        collect_videos(root, &root.path, &explicit_non_video_roots, &plain_roots, &mut found);
        for item in found {
            let canon = fs::canonicalize(&item.path).unwrap_or_else(|_| item.path.clone());
            if seen.insert(canon) {
                items.push(item);
            }
        }
    }
    items.sort_by(|a, b| {
        natural_cmp(&a.folder, &b.folder).then_with(|| natural_cmp(&a.title, &b.title))
    });

    let (tv_series, tv_loose) = build_tv_series(&items);
    VideoLibrary {
        roots: roots.to_vec(),
        items,
        tv_series,
        tv_loose,
    }
}
