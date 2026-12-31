//! Background 5-minute dynamic desktop wallpaper / screensaver rotator for NeoTV Shell.
//!
//! Modes stored in `~/.config/neotv/wallpaper-mode`:
//! - `static`   : Static user-selected wallpaper (default).
//! - `unsplash` : Rotating landscape photography (Unsplash API when `unsplash_access_key` is set,
//!                or keyless high-res Unsplash photo pool + Wikimedia Commons Featured Pictures).
//! - `movies`   : Rotating movie backdrops from offline cache (`~/.cache/neotv/video/movies/`)
//!                and online Wikimedia / iTunes high-res art.
//! - `music`    : Rotating music artist portraits from offline cache (`~/.cache/neotv/music/artists/`)
//!                and online Wikimedia / TheAudioDB / Deezer art.
//!
//! Caches up to 20 photos per mode under `~/.cache/neotv/wallpapers/<mode>/` for offline resilience.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

const ROTATE_INTERVAL_SECS: u64 = 300; // 5 minutes
const PLAYING_ROTATE_INTERVAL_SECS: u64 = 12;
const POLL_INTERVAL_SECS: u64 = 1;
const MAX_CACHED_PER_MODE: usize = 20;
const USER_AGENT: &str = "NeoTV-Shell/0.1 (https://github.com/alkansius/NeoTV)";

pub enum WallpaperUpdate {
    Path(PathBuf),
    RestoreStatic,
}

// Keyless high-res 1920px landscape Unsplash photo IDs (fallback when no API key is configured,
// since legacy `source.unsplash.com` was discontinued).
const UNSPLASH_CURATED: &[&str] = &[
    "https://images.unsplash.com/photo-1506744038136-46273834b3fb?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1469474968028-56623f02e42e?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1470071459604-3b5ec3a7fe05?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1501785888041-af3ef285b470?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1441974231531-c6227db76b6e?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1519681393784-d120267933ba?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1464822759023-fed622ff2c3b?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1507525428034-b723cf961d3e?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1493246507139-91e8fad9978e?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1511884642898-4c92249e20b6?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1472214103451-9374bd1c798e?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1500530855697-b586d89ba3ee?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1433086966358-54859d0ed716?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1475924156734-496f6cac6ec1?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1465146344425-f00d5f5c78f7?auto=format&fit=crop&w=1920&q=85",
    "https://images.unsplash.com/photo-1447752875215-b2761acb3c5d?auto=format&fit=crop&w=1920&q=85",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WpMode {
    Static,
    Unsplash,
    Movies,
    Music,
    Shuffle,
}

impl WpMode {
    fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "unsplash" => Self::Unsplash,
            "movies" | "movie" => Self::Movies,
            "music" | "artists" => Self::Music,
            "shuffle" | "random" => Self::Shuffle,
            _ => Self::Static,
        }
    }

    fn cache_subdir(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Unsplash => "unsplash",
            Self::Movies => "movies",
            Self::Music => "music",
            Self::Shuffle => "shuffle",
        }
    }
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn xdg_config_home() -> PathBuf {
    std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"))
}

fn xdg_cache_home() -> PathBuf {
    std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"))
}

fn mode_file() -> PathBuf {
    xdg_config_home().join("neotv").join("wallpaper-mode")
}

fn refresh_file() -> PathBuf {
    xdg_config_home().join("neotv").join("wallpaper-refresh")
}

fn read_mode() -> WpMode {
    fs::read_to_string(mode_file())
        .map(|s| WpMode::from_str(&s))
        .unwrap_or(WpMode::Static)
}

fn read_refresh_token() -> String {
    fs::read_to_string(refresh_file())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn read_conf_key(key: &str) -> String {
    let path = xdg_config_home().join("neotv").join("metadata.conf");
    if let Ok(text) = fs::read_to_string(path) {
        for raw in text.lines() {
            let line = raw.trim();
            if let Some((k, v)) = line.split_once('=')
                && k.trim() == key
            {
                return v.trim().to_string();
            }
        }
    }
    String::new()
}

fn curl_get(url: &str, header: Option<&str>) -> Option<Vec<u8>> {
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", "--max-time", "12", "-A", USER_AGENT]);
    if let Some(h) = header {
        cmd.args(["-H", h]);
    }
    let out = cmd
        .arg(url)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if out.status.success() && !out.stdout.is_empty() {
        Some(out.stdout)
    } else {
        None
    }
}

fn download_to(url: &str, dest: &Path) -> bool {
    let Some(bytes) = curl_get(url, None) else {
        return false;
    };
    if bytes.len() < 12_000 {
        return false;
    }
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = dest.with_extension("tmp");
    if fs::write(&tmp, &bytes).is_ok() && fs::rename(&tmp, dest).is_ok() {
        true
    } else {
        let _ = fs::remove_file(&tmp);
        false
    }
}

fn list_images_recursive(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth == 0 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            list_images_recursive(&p, out, depth - 1);
        } else if p.is_file() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let is_img = name.ends_with(".jpg")
                || name.ends_with(".jpeg")
                || name.ends_with(".png")
                || name.ends_with(".webp")
                || name.ends_with(".img");
            if is_img
                && name != "poster.jpg"
                && fs::metadata(&p).is_ok_and(|m| m.len() >= 18_000)
            {
                out.push(p);
            }
        }
    }
}

fn prune_cache_dir(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.is_file() {
                let m = fs::metadata(&p).ok()?.modified().ok()?;
                Some((m, p))
            } else {
                None
            }
        })
        .collect();
    if files.len() <= MAX_CACHED_PER_MODE {
        return;
    }
    files.sort_by_key(|(t, _)| *t);
    let drop_n = files.len() - MAX_CACHED_PER_MODE;
    for (_, p) in files.into_iter().take(drop_n) {
        let _ = fs::remove_file(p);
    }
}

fn stamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn fetch_unsplash_photo(cache_dir: &Path, cursor: usize) -> Option<PathBuf> {
    let _ = fs::create_dir_all(cache_dir);
    let key = read_conf_key("unsplash_access_key");
    if !key.is_empty() {
        let auth = format!("Authorization: Client-ID {key}");
        let url = "https://api.unsplash.com/photos/random?orientation=landscape&query=nature,landscape,cinematic";
        if let Some(body) = curl_get(url, Some(&auth))
            && let Ok(v) = serde_json::from_slice::<Value>(&body)
            && let Some(img_url) = v
                .pointer("/urls/full")
                .or_else(|| v.pointer("/urls/regular"))
                .and_then(Value::as_str)
        {
            let dest = cache_dir.join(format!("unsplash-{}.jpg", stamp()));
            if download_to(img_url, &dest) {
                prune_cache_dir(cache_dir);
                return Some(dest);
            }
        }
    }

    // Keyless high-res curated Unsplash landscape pool.
    let idx = cursor % UNSPLASH_CURATED.len();
    let dest = cache_dir.join(format!("curated-{idx:02}.jpg"));
    if dest.is_file() {
        return Some(dest);
    }
    if download_to(UNSPLASH_CURATED[idx], &dest) {
        return Some(dest);
    }
    None
}

fn fetch_wikimedia_photo(cache_dir: &Path, query: &str, cursor: usize) -> Option<PathBuf> {
    let _ = fs::create_dir_all(cache_dir);
    let encoded: String = query
        .bytes()
        .flat_map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                vec![b as char]
            }
            b' ' => vec!['+'],
            _ => format!("%{b:02X}").chars().collect(),
        })
        .collect();
    let url = format!(
        "https://commons.wikimedia.org/w/api.php?action=query&generator=search&gsrnamespace=6&gsrsearch={encoded}&gsrlimit=20&prop=imageinfo&iiprop=url|size&iiurlwidth=1920&format=json"
    );
    let body = curl_get(&url, None)?;
    let v: Value = serde_json::from_slice(&body).ok()?;
    let pages = v.pointer("/query/pages")?.as_object()?;
    let mut urls = Vec::new();
    for page in pages.values() {
        if let Some(info) = page.get("imageinfo").and_then(Value::as_array).and_then(|a| a.first()) {
            let w = info.get("width").and_then(Value::as_i64).unwrap_or(0);
            let h = info.get("height").and_then(Value::as_i64).unwrap_or(0);
            if w >= 900 && w >= h
                && let Some(u) = info
                    .get("thumburl")
                    .or_else(|| info.get("url"))
                    .and_then(Value::as_str)
            {
                urls.push(u.to_string());
            }
        }
    }
    if urls.is_empty() {
        return None;
    }
    let chosen = &urls[cursor % urls.len()];
    let dest = cache_dir.join(format!("wm-{:02}.jpg", cursor % MAX_CACHED_PER_MODE));
    if download_to(chosen, &dest) {
        prune_cache_dir(cache_dir);
        Some(dest)
    } else {
        None
    }
}

fn next_photo_for_mode(mode: WpMode, cursor: usize) -> Option<PathBuf> {
    let effective = if mode == WpMode::Shuffle {
        // Pseudo-random mix across Unsplash, Movies, and Music Artists using time + cursor.
        let pick = (stamp().wrapping_mul(2654435761) ^ (cursor as u64).wrapping_mul(40503)) % 3;
        match pick {
            0 => WpMode::Unsplash,
            1 => WpMode::Movies,
            _ => WpMode::Music,
        }
    } else {
        mode
    };
    let cache_dir = xdg_cache_home()
        .join("neotv")
        .join("wallpapers")
        .join(effective.cache_subdir());
    match effective {
        WpMode::Static | WpMode::Shuffle => None,
        WpMode::Unsplash => {
            if let Some(p) = fetch_unsplash_photo(&cache_dir, cursor) {
                return Some(p);
            }
            if let Some(p) = fetch_wikimedia_photo(&cache_dir, "featured landscape nature photography", cursor) {
                return Some(p);
            }
            let mut local = Vec::new();
            list_images_recursive(&cache_dir, &mut local, 1);
            if local.is_empty() {
                None
            } else {
                Some(local[cursor % local.len()].clone())
            }
        }
        WpMode::Movies => {
            let mut pool = Vec::new();
            list_images_recursive(&xdg_cache_home().join("neotv").join("video").join("movies"), &mut pool, 3);
            list_images_recursive(&xdg_cache_home().join("neotv").join("video").join("tv-shows"), &mut pool, 3);
            list_images_recursive(&cache_dir, &mut pool, 1);
            pool.sort();
            if pool.len() < 4
                && let Some(p) = fetch_wikimedia_photo(&cache_dir, "cinema film set movie scene", cursor)
            {
                pool.push(p);
            }
            if pool.is_empty() {
                None
            } else {
                Some(pool[cursor % pool.len()].clone())
            }
        }
        WpMode::Music => {
            let mut pool = Vec::new();
            list_images_recursive(&xdg_cache_home().join("neotv").join("music").join("artists"), &mut pool, 3);
            list_images_recursive(&xdg_cache_home().join("neotv").join("video").join("music-videos"), &mut pool, 3);
            list_images_recursive(&cache_dir, &mut pool, 1);
            pool.sort();
            if pool.len() < 4
                && let Some(p) = fetch_wikimedia_photo(&cache_dir, "rock concert musician stage live", cursor)
            {
                pool.push(p);
            }
            if pool.is_empty() {
                None
            } else {
                Some(pool[cursor % pool.len()].clone())
            }
        }
    }
}

#[allow(dead_code)]
pub fn trigger_next_wallpaper() {
    let path = refresh_file();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&path, format!("{}\n", stamp()));
}

pub fn spawn_wallpaper_rotator() -> Receiver<WallpaperUpdate> {
    let (tx, rx) = mpsc::channel::<WallpaperUpdate>();
    thread::Builder::new()
        .name("neotv-wp-rotator".into())
        .spawn(move || {
            let mut last_mode = read_mode();
            let mut last_refresh = read_refresh_token();
            let mut cursor: usize = (stamp() as usize) % 16;
            let mut last_switch = Instant::now() - Duration::from_secs(ROTATE_INTERVAL_SECS + 1);

            let mut was_playing_override = false;
            let mut active_key = String::new();
            let mut last_photo_count: usize = 0;
            let mut media_cursor: usize = 0;
            let mut last_media_switch =
                Instant::now() - Duration::from_secs(PLAYING_ROTATE_INTERVAL_SECS + 1);

            loop {
                let mode = read_mode();
                let refresh = read_refresh_token();
                let mode_changed = mode != last_mode;
                let force_next = refresh != last_refresh;
                last_mode = mode;
                last_refresh = refresh;

                if neotv_core::now_playing::sync_backdrop_enabled()
                    && let Some(active) = neotv_core::now_playing::read_active()
                {
                    let photos = neotv_core::now_playing::collect_photos(&active);
                    let key_changed = !was_playing_override || active.key != active_key;
                    let grew_gallery = last_photo_count <= 1 && photos.len() > 1;
                    let due = photos.len() > 1
                        && last_media_switch.elapsed()
                            >= Duration::from_secs(PLAYING_ROTATE_INTERVAL_SECS);
                    if key_changed {
                        media_cursor = 0;
                        active_key = active.key.clone();
                    }
                    if !photos.is_empty() && (key_changed || force_next || grew_gallery || due) {
                        let chosen = photos[media_cursor % photos.len()].clone();
                        if tx.send(WallpaperUpdate::Path(chosen)).is_err() {
                            break;
                        }
                        media_cursor = media_cursor.wrapping_add(1);
                        last_media_switch = Instant::now();
                    }
                    last_photo_count = photos.len();
                    was_playing_override = true;
                    thread::sleep(Duration::from_secs(POLL_INTERVAL_SECS));
                    continue;
                }

                if was_playing_override {
                    was_playing_override = false;
                    active_key.clear();
                    last_photo_count = 0;
                    if mode == WpMode::Static {
                        if tx.send(WallpaperUpdate::RestoreStatic).is_err() {
                            break;
                        }
                        last_switch = Instant::now();
                        thread::sleep(Duration::from_secs(POLL_INTERVAL_SECS));
                        continue;
                    } else if let Some(path) = next_photo_for_mode(mode, cursor) {
                        if tx.send(WallpaperUpdate::Path(path)).is_err() {
                            break;
                        }
                        cursor = cursor.wrapping_add(1);
                        last_switch = Instant::now();
                        thread::sleep(Duration::from_secs(POLL_INTERVAL_SECS));
                        continue;
                    }
                }

                let chosen_mode = if force_next && mode == WpMode::Static {
                    let mut locals = Vec::new();
                    list_images_recursive(Path::new("/usr/share/backgrounds/neotv"), &mut locals, 2);
                    list_images_recursive(Path::new("/workspace/assets/wallpapers"), &mut locals, 2);
                    if locals.len() > 1 {
                        locals.sort();
                        let next_wp = locals[cursor % locals.len()].clone();
                        if tx.send(WallpaperUpdate::Path(next_wp)).is_err() {
                            break;
                        }
                        cursor = cursor.wrapping_add(1);
                        last_switch = Instant::now();
                        thread::sleep(Duration::from_secs(POLL_INTERVAL_SECS));
                        continue;
                    }
                    WpMode::Unsplash
                } else {
                    mode
                };

                if chosen_mode != WpMode::Static
                    && (mode_changed
                        || force_next
                        || last_switch.elapsed() >= Duration::from_secs(ROTATE_INTERVAL_SECS))
                {
                    if let Some(path) = next_photo_for_mode(chosen_mode, cursor) {
                        if tx.send(WallpaperUpdate::Path(path)).is_err() {
                            break;
                        }
                    }
                    cursor = cursor.wrapping_add(1);
                    last_switch = Instant::now();
                }

                thread::sleep(Duration::from_secs(POLL_INTERVAL_SECS));
            }
        })
        .ok();
    rx
}
