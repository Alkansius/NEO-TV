//! Shared playing-media backdrop state & toggle between `neotv-music`, `neotv-video`,
//! `neotv-shell`, and `neotv-settings`.
//!
//! Config toggle: `~/.config/neotv/wallpaper-playing-media` (`1` = enabled [default], `0` = off).
//! Runtime state: `~/.cache/neotv/now-playing.json`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NowPlayingState {
    pub kind: String,
    pub playing: bool,
    pub pid: u32,
    pub key: String,
    pub photo_dirs: Vec<PathBuf>,
    pub fallback_image: Option<PathBuf>,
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

fn toggle_path() -> PathBuf {
    xdg_config_home()
        .join("neotv")
        .join("wallpaper-playing-media")
}

fn refresh_path() -> PathBuf {
    xdg_config_home().join("neotv").join("wallpaper-refresh")
}

fn state_path() -> PathBuf {
    xdg_cache_home().join("neotv").join("now-playing.json")
}

pub fn sync_backdrop_enabled() -> bool {
    match fs::read_to_string(toggle_path()) {
        Ok(raw) => {
            let trimmed = raw.trim().to_ascii_lowercase();
            !matches!(trimmed.as_str(), "0" | "false" | "off" | "no")
        }
        Err(_) => true,
    }
}

pub fn set_sync_backdrop_enabled(enabled: bool) {
    let p = toggle_path();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&p, if enabled { "1\n" } else { "0\n" });

    let rf = refresh_path();
    if let Some(parent) = rf.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let _ = fs::write(&rf, format!("{nanos}\n"));
}

pub fn write_state(state: &NowPlayingState) {
    let p = state_path();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let dirs: Vec<String> = state
        .photo_dirs
        .iter()
        .map(|d| d.to_string_lossy().to_string())
        .collect();
    let payload = json!({
        "kind": state.kind,
        "playing": state.playing,
        "pid": state.pid,
        "key": state.key,
        "photo_dirs": dirs,
        "fallback_image": state.fallback_image.as_ref().map(|f| f.to_string_lossy().to_string()),
    });
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return;
    };
    let tmp = p.with_extension("json.tmp");
    if fs::write(&tmp, bytes).is_ok() {
        let _ = fs::rename(&tmp, &p);
    } else {
        let _ = fs::remove_file(&tmp);
    }
}

pub fn clear_if_owner() {
    let p = state_path();
    let Ok(raw) = fs::read_to_string(&p) else {
        return;
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    if v.get("pid").and_then(Value::as_u64) == Some(std::process::id() as u64) {
        let _ = fs::remove_file(&p);
    }
}

pub fn read_active() -> Option<NowPlayingState> {
    let raw = fs::read_to_string(state_path()).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let playing = v.get("playing").and_then(Value::as_bool).unwrap_or(false);
    if !playing {
        return None;
    }
    let pid = v.get("pid").and_then(Value::as_u64)? as u32;
    if pid == 0 || !Path::new(&format!("/proc/{pid}")).exists() {
        return None;
    }
    let key = v
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if key.is_empty() {
        return None;
    }
    let kind = v
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("music")
        .to_string();
    let photo_dirs = v
        .get("photo_dirs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default();
    let fallback_image = v
        .get("fallback_image")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    Some(NowPlayingState {
        kind,
        playing,
        pid,
        key,
        photo_dirs,
        fallback_image,
    })
}

/// Returns the latest now-playing state for `kind` (`"video"` or `"music"`)
/// whose PID is still alive, even if playback is currently paused.
pub fn read_latest_alive_for(target_kind: &str) -> Option<NowPlayingState> {
    let raw = fs::read_to_string(state_path()).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let kind = v.get("kind").and_then(Value::as_str)?.trim();
    if kind != target_kind {
        return None;
    }
    let pid = v.get("pid").and_then(Value::as_u64)? as u32;
    if pid == 0 || !Path::new(&format!("/proc/{pid}")).exists() {
        return None;
    }
    let playing = v.get("playing").and_then(Value::as_bool).unwrap_or(false);
    let key = v
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let photo_dirs = v
        .get("photo_dirs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default();
    let fallback_image = v
        .get("fallback_image")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    Some(NowPlayingState {
        kind: kind.to_string(),
        playing,
        pid,
        key,
        photo_dirs,
        fallback_image,
    })
}

/// Returns the kind (`"video"` or `"music"`) of the most recent now-playing owner
/// whose PID is still alive, even if playback is currently paused.
pub fn read_latest_alive_kind() -> Option<String> {
    let raw = fs::read_to_string(state_path()).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let pid = v.get("pid").and_then(Value::as_u64)? as u32;
    if pid == 0 || !Path::new(&format!("/proc/{pid}")).exists() {
        return None;
    }
    let kind = v.get("kind").and_then(Value::as_str)?.trim().to_string();
    if kind.is_empty() {
        None
    } else {
        Some(kind)
    }
}

pub fn collect_photos(state: &NowPlayingState) -> Vec<PathBuf> {
    let mut seen_names = HashSet::new();
    let mut seen_canons = HashSet::new();
    let mut out = Vec::new();

    for dir in &state.photo_dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<(String, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if !p.is_file() {
                    return None;
                }
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                if name == "poster.jpg" {
                    return None;
                }
                let is_img = name.ends_with(".img")
                    || name.ends_with(".jpg")
                    || name.ends_with(".jpeg")
                    || name.ends_with(".png")
                    || name.ends_with(".webp");
                if !is_img {
                    return None;
                }
                if fs::metadata(&p).ok()?.len() < 4096 {
                    return None;
                }
                Some((name, p))
            })
            .collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));

        for (name, p) in files {
            let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if seen_names.insert(name) && seen_canons.insert(canon) {
                out.push(p);
            }
        }
    }

    if out.is_empty()
        && let Some(ref fb) = state.fallback_image
        && fb.is_file()
    {
        out.push(fb.clone());
    }
    out
}
