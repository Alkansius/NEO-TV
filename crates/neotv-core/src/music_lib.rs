//! Music library scanner supporting `<Artist>/<Album>/<Track>` hierarchy + sidecar/embedded art.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::music_meta as metadata;
use crate::music_tags as tags;

const AUDIO_EXTS: &[&str] = &[
    "mp3", "flac", "ogg", "opus", "m4a", "aac", "wav", "wma", "wv", "ape",
];

const ALBUM_COVERS: &[&str] = &[
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "cover.webp",
    "folder.jpg",
    "folder.png",
    "front.jpg",
    "front.png",
    "album.jpg",
];

const ARTIST_PHOTOS: &[&str] = &[
    "artist.jpg",
    "artist.jpeg",
    "artist.png",
    "artist.webp",
    "backdrop.jpg",
    "backdrop.jpeg",
    "backdrop.png",
    "backdrop.webp",
    "fanart.jpg",
    "fanart.png",
    "folder.jpg",
    "folder.png",
    "folder.webp",
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "cover.webp",
];

const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp"];

#[derive(Debug, Clone)]
pub struct Track {
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub year: Option<u32>,
    pub track_number: u32,
    pub cover_path: Option<PathBuf>,
    pub backdrop_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct GroupEntry {
    pub title: String,
    pub subtitle: String,
    pub image_path: Option<PathBuf>,
    pub backdrop_path: Option<PathBuf>,
    pub tracks: Vec<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct MusicLibrary {
    pub roots: Vec<PathBuf>,
    pub tracks: Vec<Track>,
    pub artists: Vec<GroupEntry>,
    pub albums: Vec<GroupEntry>,
    pub genres: Vec<GroupEntry>,
    pub years: Vec<GroupEntry>,
}

const MUSIC_FOLDER_NAMES: &[&str] = &["Музика", "Music", "music"];
const MEDIA_DIR_NAMES: &[&str] = &["media", "Media"];

fn push_unique_dir(out: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>, path: PathBuf) {
    if !path.is_dir() {
        return;
    }
    let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    if seen.insert(key) {
        out.push(path);
    }
}

fn push_music_candidates(out: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>, base: &Path) {
    // Strict `Media/Music` isolation: never scan non-`Media/` folders.
    for media_name in MEDIA_DIR_NAMES {
        let media_dir = base.join(media_name);
        if media_dir.is_dir() {
            for name in MUSIC_FOLDER_NAMES {
                push_unique_dir(out, seen, media_dir.join(name));
            }
        }
    }
}

/// Automatically discovers music folders, checking unified `media/music` first across
/// `$HOME`, `/`, and external HDD mounts (`/mnt/*`, `/media/*`, `/run/media/<user>/*`).
pub fn discover_music_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();

    if let Ok(env_dirs) = std::env::var("NEOTV_MUSIC_DIRS") {
        for part in env_dirs.split(':').filter(|s| !s.trim().is_empty()) {
            push_unique_dir(&mut roots, &mut seen, PathBuf::from(part.trim()));
        }
        if !roots.is_empty() {
            return roots;
        }
    }

    if let Ok(saved) = fs::read_to_string(config_path()) {
        let p = PathBuf::from(saved.trim());
        push_unique_dir(&mut roots, &mut seen, p);
    }

    let home = home_dir();
    push_music_candidates(&mut roots, &mut seen, &home);
    push_music_candidates(&mut roots, &mut seen, Path::new("/"));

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
        // Direct mounts like /mnt/media/music or /mnt/music
        push_music_candidates(&mut roots, &mut seen, &base);
        // Sub-mounted HDDs like /mnt/hdd/media/music or /run/media/neotv/DISK/Music
        if let Ok(mounts) = fs::read_dir(&base) {
            for mount in mounts.flatten() {
                let mp = mount.path();
                if !mp.is_dir() {
                    continue;
                }
                push_music_candidates(&mut roots, &mut seen, &mp);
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

/// Fast directory-metadata fingerprint so background polling detects HDD mounts and file changes
/// without reading audio tags or exhausting inotify watches.
pub fn library_fingerprint(roots: &[PathBuf]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for root in roots {
        hash_dir_tree(root, &mut hasher);
    }
    hasher.finish()
}

pub fn config_path() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("neotv").join("music.conf")
}

pub fn cache_covers_dir() -> PathBuf {
    let base = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"));
    base.join("neotv-music").join("covers")
}

#[allow(dead_code)]
pub fn default_music_root() -> PathBuf {
    if let Ok(saved) = fs::read_to_string(config_path()) {
        let p = PathBuf::from(saved.trim());
        if p.is_dir() {
            return p;
        }
    }
    let home = home_dir();
    for candidate in [
        home.join("Музика"),
        home.join("Music"),
        PathBuf::from("/mnt/music"),
    ] {
        if candidate.is_dir() {
            return candidate;
        }
    }
    home
}

pub fn save_music_root(path: &Path) {
    let cfg = config_path();
    if let Some(parent) = cfg.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(cfg, format!("{}\n", path.display()));
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn find_sidecar(dir: &Path, names: &[&str]) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if names.iter().any(|&n| lower == n) {
            return Some(p);
        }
    }
    None
}

fn find_any_image(dir: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && let Some(ext) = p.extension().and_then(|e| e.to_str())
            && IMAGE_EXTS.iter().any(|&i| ext.eq_ignore_ascii_case(i))
        {
            candidates.push(p);
        }
    }
    candidates.sort();
    candidates.into_iter().next()
}

fn collect_audio_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with('.') {
                dirs.push(path);
            }
        } else if path.is_file()
            && let Some(ext) = path.extension().and_then(|e| e.to_str())
            && AUDIO_EXTS.iter().any(|&a| ext.eq_ignore_ascii_case(a))
        {
            out.push(path);
        }
    }
    dirs.sort();
    for d in dirs {
        collect_audio_files(&d, out);
    }
}

fn parse_filename_track(stem: &str) -> (u32, String) {
    let trimmed = stem.trim();
    // Handle "2-03 Title", "03 - Title", "03. Title", "03 Title".
    let bytes = trimmed.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() && (bytes[idx].is_ascii_digit() || bytes[idx] == b'-') {
        idx += 1;
    }
    if idx > 0 && idx < bytes.len() && matches!(bytes[idx], b' ' | b'.' | b'_') {
        let num_str = &trimmed[..idx];
        let num = num_str
            .split('-')
            .next_back()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let rest = trimmed[idx..].trim_start_matches([' ', '.', '_', '-']);
        if !rest.is_empty() {
            return (num, rest.to_string());
        }
    }
    (0, trimmed.to_string())
}

#[allow(dead_code)]
pub fn scan_library(root: &Path, unknown_label: &str) -> MusicLibrary {
    scan_libraries(&[root.to_path_buf()], unknown_label)
}

pub fn scan_libraries(roots: &[PathBuf], unknown_label: &str) -> MusicLibrary {
    let mut tagged_files: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();
    for root in roots {
        let mut found = Vec::new();
        collect_audio_files(root, &mut found);
        found.sort();
        for file in found {
            let canon = fs::canonicalize(&file).unwrap_or_else(|_| file.clone());
            if seen_files.insert(canon) {
                tagged_files.push((root.clone(), file));
            }
        }
    }

    let cache_dir = cache_covers_dir();
    let mut dir_covers: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    let mut dir_backdrops: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    let mut tracks = Vec::with_capacity(tagged_files.len());

    for (root, file) in tagged_files {
        let root = root.as_path();
        let parent = file.parent().unwrap_or(root).to_path_buf();
        let grandparent = parent.parent().unwrap_or(root).to_path_buf();

        let sidecar_cover = dir_covers
            .entry(parent.clone())
            .or_insert_with(|| find_sidecar(&parent, ALBUM_COVERS))
            .clone();

        let sidecar_backdrop = dir_backdrops
            .entry(grandparent.clone())
            .or_insert_with(|| {
                if grandparent != root && grandparent.starts_with(root) {
                    find_sidecar(&grandparent, ARTIST_PHOTOS)
                        .or_else(|| find_any_image(&grandparent))
                } else {
                    None
                }
            })
            .clone();

        let (tag, embedded_cover) = tags::read_tags_and_cover(&file, &cache_dir, sidecar_cover.is_none());
        let mut cover_path = sidecar_cover.or(embedded_cover);

        let stem = file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Track");
        let (fn_num, fn_title) = parse_filename_track(stem);

        let folder_album = if parent != root {
            parent
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(unknown_label)
                .to_string()
        } else {
            unknown_label.to_string()
        };

        let folder_artist = if grandparent != root && grandparent.starts_with(root) {
            grandparent
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(unknown_label)
                .to_string()
        } else {
            folder_album.clone()
        };

        let artist = tag
            .album_artist
            .or(tag.artist)
            .unwrap_or(folder_artist);
        let album = tag.album.unwrap_or(folder_album);
        let title = tag.title.unwrap_or(fn_title);
        let cached_album = metadata::cached_album_meta(&artist, &album, roots);
        if cover_path.is_none() {
            cover_path = cached_album.cover_path;
        }
        let backdrop_path = sidecar_backdrop
            .or_else(|| metadata::cached_artist_photo(&artist, roots))
            .or_else(|| cover_path.clone());
        let genre = tag
            .genre
            .or(cached_album.genre)
            .unwrap_or_else(|| unknown_label.to_string());
        let year = tag.year.or(cached_album.year);
        let track_number = tag.track_number.unwrap_or(fn_num);

        tracks.push(Track {
            path: file,
            title,
            artist,
            album,
            genre,
            year,
            track_number,
            cover_path,
            backdrop_path,
        });
    }

    // Build grouped views (BTreeMap for deterministic alphabetical sorting).
    let mut artist_map: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut album_map: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut genre_map: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut year_map: BTreeMap<String, Vec<usize>> = BTreeMap::new();

    for (idx, t) in tracks.iter().enumerate() {
        artist_map.entry(t.artist.clone()).or_default().push(idx);
        album_map.entry(t.album.clone()).or_default().push(idx);
        genre_map.entry(t.genre.clone()).or_default().push(idx);
        let year_key = t
            .year
            .map(|y| y.to_string())
            .unwrap_or_else(|| unknown_label.to_string());
        year_map.entry(year_key).or_default().push(idx);
    }

    let make_groups = |map: BTreeMap<String, Vec<usize>>, tracks: &[Track], show_artist: bool| -> Vec<GroupEntry> {
        map.into_iter()
            .map(|(title, mut idxs)| {
                idxs.sort_by(|&a, &b| {
                    let ta = &tracks[a];
                    let tb = &tracks[b];
                    ta.album
                        .cmp(&tb.album)
                        .then(ta.track_number.cmp(&tb.track_number))
                        .then(ta.title.cmp(&tb.title))
                });
                let first = &tracks[idxs[0]];
                let subtitle = if show_artist {
                    first.artist.clone()
                } else {
                    format!("{}", idxs.len())
                };
                GroupEntry {
                    title,
                    subtitle,
                    image_path: idxs.iter().find_map(|&i| tracks[i].cover_path.clone()),
                    backdrop_path: idxs.iter().find_map(|&i| tracks[i].backdrop_path.clone()),
                    tracks: idxs,
                }
            })
            .collect()
    };

    let artists = make_groups(artist_map, &tracks, false);
    let artist_backdrops: HashMap<String, PathBuf> = artists
        .iter()
        .filter_map(|a| a.backdrop_path.clone().map(|bp| (a.title.clone(), bp)))
        .collect();

    let mut albums = make_groups(album_map, &tracks, true);
    for album in &mut albums {
        if let Some(artist_bp) = artist_backdrops.get(&album.subtitle) {
            album.backdrop_path = Some(artist_bp.clone());
        }
    }

    let genres = make_groups(genre_map, &tracks, false);
    let mut years = make_groups(year_map, &tracks, false);
    years.sort_by(|a, b| b.title.cmp(&a.title));

    MusicLibrary {
        roots: roots.to_vec(),
        tracks,
        artists,
        albums,
        genres,
        years,
    }
}
