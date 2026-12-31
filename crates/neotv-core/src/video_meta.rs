//! Movie & Music Video metadata fetcher + offline per-item cache folders.
//!
//! Dedicated offline folder layout:
//! - Movies: `~/.cache/neotv/video/movies/<SanitizedTitle>/{meta.json, poster.jpg, 00.img..19.img}`
//! - Music Videos: `~/.cache/neotv/video/music-videos/<SanitizedArtist>/{meta.json, 00.img..19.img}`
//!   (also reads shared `~/.cache/neotv/music/artists/<SanitizedArtist>/` galleries!)
//! Mirrors to `<media_root>/.neotv-meta/video/...` when writable.
//!
//! Sources (zero key required by default):
//! - Movies: local Kodi sidecars (`<stem>-{fanart,landscape,backdrop,poster}.*`),
//!   TMDB (when `tmdb_api_key` is set in `~/.config/neotv/metadata.conf`),
//!   IMDb Suggest API (`uk`/`en`, year-aware, `qid=movie`) + Cinemeta HD 16:9 fanart/poster/meta,
//!   Ukrainian/English Wikipedia search -> Wikidata `P345` IMDb ID -> Cinemeta,
//!   strictly disambiguated Wikipedia `(film)` / `(фільм)` pages (never bare franchise titles!),
//!   and iTunes Movies Search fallback for poster/year/genre.
//! - Music Videos: TheAudioDB, Wikipedia, Wikimedia Commons, Deezer, MusicBrainz/Wikidata P18.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

const USER_AGENT: &str = "NeoTV-Video/0.1 (https://github.com/alkansius/NeoTV)";
const MISS_TTL_SECS: u64 = 12 * 3600;
const MAX_GALLERY_PHOTOS: usize = 24;
const FETCH_MARKER: &str = ".fetched-v5";

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn video_fetch_lock(key: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let map_mtx = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = map_mtx.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(key.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn hash_file_bytes(path: &Path) -> Option<u64> {
    let data = fs::read(path).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    data.len().hash(&mut hasher);
    data.hash(&mut hasher);
    Some(hasher.finish())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoMetaKind {
    Movie,
    TvShow,
    MusicVideo,
}

#[derive(Debug, Clone, Default)]
pub struct CachedVideoMeta {
    pub title: Option<String>,
    pub year: Option<u32>,
    pub genre: Option<String>,
    pub poster_path: Option<PathBuf>,
    pub first_backdrop: Option<PathBuf>,
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn cache_neotv() -> PathBuf {
    let base = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"));
    base.join("neotv")
}

fn load_tmdb_key() -> String {
    let cfg_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    let path = cfg_home.join("neotv").join("metadata.conf");
    if let Ok(text) = fs::read_to_string(path) {
        for raw in text.lines() {
            let line = raw.trim();
            if let Some((k, v)) = line.split_once('=')
                && k.trim() == "tmdb_api_key"
            {
                return v.trim().to_string();
            }
        }
    }
    String::new()
}

pub fn sanitize_dir_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        let forbidden = matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            || ch.is_control();
        if forbidden {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim().trim_matches('.');
    let limited: String = trimmed.chars().take(110).collect();
    if limited.is_empty() {
        "Unknown".to_string()
    } else {
        limited
    }
}

pub fn extract_movie_year(stem: &str) -> Option<u32> {
    let spaced = stem.replace(['.', '_'], " ");
    let mut seen_title_token = false;
    for tok in spaced.split_whitespace() {
        let cleaned = tok.trim_matches(['(', ')', '[', ']', '{', '}']);
        if cleaned.len() == 4
            && cleaned.chars().all(|c| c.is_ascii_digit())
            && let Ok(y) = cleaned.parse::<u32>()
            && (1920..=2035).contains(&y)
            && seen_title_token
        {
            return Some(y);
        }
        seen_title_token = true;
    }
    None
}

pub fn local_movie_sidecars(video_path: &Path) -> (Option<PathBuf>, Vec<PathBuf>) {
    let Some(parent) = video_path.parent() else {
        return (None, Vec::new());
    };
    let Some(stem) = video_path.file_stem().and_then(|s| s.to_str()) else {
        return (None, Vec::new());
    };
    let mut poster = None;
    let mut backdrops = Vec::new();
    for ext in ["jpg", "jpeg", "png", "webp"] {
        if poster.is_none() {
            let p = parent.join(format!("{stem}-poster.{ext}"));
            if p.is_file() {
                poster = Some(p);
            }
        }
        for suffix in ["fanart", "landscape", "backdrop"] {
            let p = parent.join(format!("{stem}-{suffix}.{ext}"));
            if p.is_file() {
                backdrops.push(p);
            }
        }
    }
    (poster, backdrops)
}

pub fn local_folder_sidecars(dir: &Path) -> (Option<PathBuf>, Vec<PathBuf>) {
    if !dir.is_dir() {
        return (None, Vec::new());
    }
    let mut poster = None;
    let mut backdrops = Vec::new();
    for ext in ["jpg", "jpeg", "png", "webp"] {
        if poster.is_none() {
            for name in ["poster", "folder", "cover"] {
                let p = dir.join(format!("{name}.{ext}"));
                if p.is_file() {
                    poster = Some(p);
                    break;
                }
            }
        }
        for name in ["fanart", "backdrop", "landscape"] {
            let p = dir.join(format!("{name}.{ext}"));
            if p.is_file() {
                backdrops.push(p);
            }
        }
    }
    (poster, backdrops)
}

pub fn clean_tv_show_query(folder_name: &str) -> String {
    let spaced = folder_name.replace(['.', '_'], " ");
    let mut tokens: Vec<&str> = Vec::new();
    let raw_tokens: Vec<&str> = spaced.split_whitespace().collect();
    let mut i = 0;
    while i < raw_tokens.len() {
        let tok = raw_tokens[i];
        let cleaned = tok.trim_matches(['(', ')', '[', ']', '{', '}']);
        let lower = cleaned.to_lowercase();
        let is_season_word = matches!(lower.as_str(), "season" | "сезон" | "sezon" | "staffel" | "saison");
        if is_season_word && !tokens.is_empty() {
            break;
        }
        if lower.len() >= 2
            && lower.starts_with('s')
            && lower[1..].chars().all(|c| c.is_ascii_digit())
            && !tokens.is_empty()
        {
            break;
        }
        let is_tag = matches!(
            lower.as_str(),
            "1080p" | "720p" | "2160p" | "4k" | "bluray" | "bdrip" | "webrip" | "web-dl"
                | "hdrip" | "dvdrip" | "x264" | "x265" | "hevc" | "aac" | "ac3" | "dts"
                | "ukr" | "eng" | "remux" | "h264" | "h265" | "complete"
        );
        if is_tag && !tokens.is_empty() {
            break;
        }
        if cleaned.len() == 4
            && cleaned.chars().all(|c| c.is_ascii_digit())
            && !tokens.is_empty()
            && cleaned.parse::<u32>().is_ok_and(|y| (1920..=2035).contains(&y))
        {
            break;
        }
        if !cleaned.is_empty() {
            tokens.push(cleaned);
        }
        i += 1;
    }
    let q = tokens.join(" ").trim_matches(['-', ' ']).to_string();
    if q.is_empty() {
        folder_name.trim().to_string()
    } else {
        q
    }
}

pub fn clean_movie_query(stem: &str) -> String {
    let spaced = stem.replace(['.', '_'], " ");
    let mut tokens = Vec::new();
    for tok in spaced.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        let stop = matches!(
            lower.as_str(),
            "1080p" | "720p" | "2160p" | "4k" | "bluray" | "bdrip" | "webrip" | "web-dl" | "hdrip"
                | "dvdrip" | "x264" | "x265" | "hevc" | "aac" | "ac3" | "dts" | "ukr" | "eng"
                | "remux" | "h264" | "h265"
        );
        if stop {
            break;
        }
        let cleaned = tok.trim_matches(['(', ')', '[', ']']);
        if cleaned.len() == 4
            && cleaned.chars().all(|c| c.is_ascii_digit())
            && !tokens.is_empty()
        {
            break;
        }
        tokens.push(cleaned);
    }
    let q = tokens.join(" ").trim().to_string();
    if q.is_empty() {
        stem.trim().to_string()
    } else {
        q
    }
}

pub fn extract_clip_artist(stem: &str, folder: &str) -> String {
    if let Some((artist, _)) = stem.split_once(" - ") {
        let a = artist.trim();
        if a.len() >= 2 {
            return a.to_string();
        }
    }
    if let Some(last) = folder.rsplit('/').next() {
        let l = last.trim();
        if !l.is_empty() {
            return l.to_string();
        }
    }
    clean_movie_query(stem)
}

fn item_rel_dir(kind: VideoMetaKind, key: &str) -> PathBuf {
    let bucket = match kind {
        VideoMetaKind::Movie => "movies",
        VideoMetaKind::TvShow => "tv-shows",
        VideoMetaKind::MusicVideo => "music-videos",
    };
    Path::new(bucket).join(sanitize_dir_name(key))
}

fn item_cache_dir(kind: VideoMetaKind, key: &str) -> PathBuf {
    cache_neotv().join("video").join(item_rel_dir(kind, key))
}

pub fn video_photo_dirs(kind: VideoMetaKind, key: &str, roots: &[PathBuf]) -> Vec<PathBuf> {
    let rel = item_rel_dir(kind, key);
    let mut dirs = Vec::new();
    for root in roots {
        dirs.push(root.join(".neotv-meta").join("video").join(&rel));
    }
    dirs.push(item_cache_dir(kind, key));
    if kind == VideoMetaKind::MusicVideo {
        dirs.push(
            cache_neotv()
                .join("music")
                .join("artists")
                .join(sanitize_dir_name(key)),
        );
    }
    dirs
}

fn mirror_to_writable_root(roots: &[PathBuf], rel: &Path, src_file: &Path) {
    let Some(file_name) = src_file.file_name() else {
        return;
    };
    for root in roots {
        let dir = root.join(".neotv-meta").join("video").join(rel);
        if fs::create_dir_all(&dir).is_ok() {
            let dst = dir.join(file_name);
            if !dst.is_file() {
                let _ = fs::copy(src_file, dst);
            }
        }
    }
}

pub fn cached_video_meta(
    kind: VideoMetaKind,
    key: &str,
    roots: &[PathBuf],
) -> CachedVideoMeta {
    let mut out = CachedVideoMeta::default();
    let rel = item_rel_dir(kind, key);
    let mut dirs = Vec::new();
    for root in roots {
        dirs.push(root.join(".neotv-meta").join("video").join(&rel));
    }
    dirs.push(item_cache_dir(kind, key));
    if kind == VideoMetaKind::MusicVideo {
        dirs.push(
            cache_neotv()
                .join("music")
                .join("artists")
                .join(sanitize_dir_name(key)),
        );
    }

    for dir in dirs {
        if out.poster_path.is_none() {
            let p = dir.join("poster.jpg");
            if p.is_file() {
                out.poster_path = Some(p);
            }
        }
        if out.first_backdrop.is_none() {
            let s0 = dir.join("00.img");
            if s0.is_file() {
                out.first_backdrop = Some(s0);
            }
        }
        let meta = dir.join("meta.json");
        if (out.genre.is_none() || out.year.is_none() || out.title.is_none())
            && let Ok(text) = fs::read_to_string(&meta)
            && let Ok(v) = serde_json::from_str::<Value>(&text)
        {
            if out.title.is_none() {
                out.title = v.get("title").and_then(Value::as_str).map(ToString::to_string);
            }
            if out.genre.is_none() {
                out.genre = v.get("genre").and_then(Value::as_str).map(ToString::to_string);
            }
            if out.year.is_none() {
                out.year = v
                    .get("year")
                    .and_then(Value::as_u64)
                    .map(|y| y as u32)
                    .filter(|&y| (1900..=2100).contains(&y));
            }
        }
    }
    if out.poster_path.is_none() {
        out.poster_path = out.first_backdrop.clone();
    }
    out
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn curl_json(url: &str, saw_online: &mut bool) -> Option<Value> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "6",
            "-A",
            USER_AGENT,
            "-H",
            "Accept: application/json",
            url,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    *saw_online = true;
    serde_json::from_slice(&out.stdout).ok()
}

fn curl_download_unique(url: &str, dest: &Path, seen_hashes: &mut HashSet<u64>) -> bool {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dest.with_extension(format!("{seq}.tmp"));
    let ok = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "10",
            "-A",
            USER_AGENT,
            "-o",
            &tmp.to_string_lossy(),
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if ok
        && let Ok(meta) = fs::metadata(&tmp)
        && meta.len() >= 4096
        && let Some(h) = hash_file_bytes(&tmp)
        && seen_hashes.insert(h)
        && fs::rename(&tmp, dest).is_ok()
    {
        return true;
    }
    let _ = fs::remove_file(&tmp);
    false
}

fn curl_download(url: &str, dest: &Path) -> bool {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dest.with_extension(format!("{seq}.tmp"));
    let ok = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "10",
            "-A",
            USER_AGENT,
            "-o",
            &tmp.to_string_lossy(),
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if ok
        && let Ok(meta) = fs::metadata(&tmp)
        && meta.len() >= 4096
        && fs::rename(&tmp, dest).is_ok()
    {
        return true;
    }
    let _ = fs::remove_file(&tmp);
    false
}

fn is_good_photo_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("http") {
        return false;
    }
    for bad in [
        ".svg", ".gif", ".ogg", ".webm", ".pdf", "disambig", "flag_of_", "commons-logo",
        "wiki-logo", "ambox", "question_book", "symbol_", "map_of_", "logo", "wordmark",
        "football", "soccer", "fifa", "uefa", "stadium", "jersey", "nwfb", "kmb_", "mtr_",
        "bus_", "tram_", "train_", "locomotive", "aircraft", "boeing", "airbus",
        "coat_of_arms", "diagram", "chart",
    ] {
        if lower.contains(bad) {
            return false;
        }
    }
    true
}

fn extract_wikimedia_pages(json: &Value, require_landscape: bool, urls: &mut Vec<String>) {
    let Some(pages) = json
        .get("query")
        .and_then(|q| q.get("pages"))
        .and_then(Value::as_object)
    else {
        return;
    };
    for page in pages.values() {
        let Some(info) = page
            .get("imageinfo")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        else {
            continue;
        };
        let mime = info.get("mime").and_then(Value::as_str).unwrap_or("");
        if !matches!(mime, "image/jpeg" | "image/png" | "image/webp") {
            continue;
        }
        let w = info.get("width").and_then(Value::as_u64).unwrap_or(0);
        let h = info.get("height").and_then(Value::as_u64).unwrap_or(0);
        if w < 550 || h < 350 {
            continue;
        }
        if require_landscape && (w < 640 || w * 10 < h * 11) {
            continue;
        }
        let chosen = info
            .get("thumburl")
            .and_then(Value::as_str)
            .or_else(|| info.get("url").and_then(Value::as_str))
            .unwrap_or("");
        if is_good_photo_url(chosen) {
            urls.push(chosen.to_string());
        }
    }
}

fn is_concert_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    [
        "concert", "festival", "crowd", "audience", "stage_", "_stage", "onstage",
        "performing", "gig_", "_live_", "live_at", "live_in", "tour_",
    ]
    .iter()
    .any(|bad| lower.contains(bad))
}

fn fetch_wikimedia_category(artist: &str, saw_online: &mut bool) -> Vec<String> {
    let mut urls = Vec::new();
    for cat in [
        format!("{artist} (band)"),
        format!("{artist} (musical group)"),
        format!("{artist} (musician)"),
        format!("{artist} (singer)"),
    ] {
        let enc = percent_encode(&cat.replace(' ', "_"));
        let url = format!(
            "https://commons.wikimedia.org/w/api.php?action=query&generator=categorymembers&gcmtitle=Category:{enc}&gcmtype=file&gcmlimit=24&prop=imageinfo&iiprop=url%7Cmime%7Csize&iiurlwidth=1280&format=json"
        );
        if let Some(json) = curl_json(&url, saw_online) {
            extract_wikimedia_pages(&json, false, &mut urls);
        }
        if urls.len() >= 14 {
            break;
        }
    }
    urls.retain(|u| !is_concert_url(u));
    urls
}

fn fetch_wikimedia_query(
    query: &str,
    limit: usize,
    require_landscape: bool,
    saw_online: &mut bool,
    wikimedia_errored: &mut bool,
) -> Vec<String> {
    let mut urls = Vec::new();
    let url = format!(
        "https://commons.wikimedia.org/w/api.php?action=query&generator=search&gsrnamespace=6&gsrsearch={}&gsrlimit={limit}&prop=imageinfo&iiprop=url%7Cmime%7Csize&iiurlwidth=1280&format=json",
        percent_encode(query)
    );
    let Some(json) = curl_json(&url, saw_online) else {
        return urls;
    };
    if json.get("error").is_some() {
        *wikimedia_errored = true;
        return urls;
    }
    extract_wikimedia_pages(&json, require_landscape, &mut urls);
    urls
}

#[derive(Default)]
struct ImdbMatch {
    id: String,
    title: Option<String>,
    year: Option<u32>,
    poster_url: Option<String>,
}

fn fetch_imdb_entry(
    query: &str,
    is_tv: bool,
    hint_year: Option<u32>,
    saw_online: &mut bool,
) -> Option<ImdbMatch> {
    let mut queries = Vec::new();
    if let Some(y) = hint_year {
        queries.push(format!("{query} {y}"));
    }
    queries.push(query.to_string());

    for q in queries {
        let url = format!(
            "https://v3.sg.media-imdb.com/suggestion/x/{}.json",
            percent_encode(&q)
        );
        let Some(json) = curl_json(&url, saw_online) else {
            continue;
        };
        let Some(arr) = json.get("d").and_then(Value::as_array) else {
            continue;
        };
        let mut best: Option<(i32, ImdbMatch)> = None;
        for (idx, item) in arr.iter().enumerate() {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            if !id.starts_with("tt") {
                continue;
            }
            let qid = item.get("qid").and_then(Value::as_str).unwrap_or("");
            if !matches!(
                qid,
                "movie" | "tvMovie" | "video" | "tvSeries" | "tvMiniSeries" | "short"
            ) {
                continue;
            }
            let year = item
                .get("y")
                .and_then(Value::as_u64)
                .map(|y| y as u32)
                .filter(|&y| (1900..=2100).contains(&y));
            let mut score = if is_tv {
                match qid {
                    "tvSeries" | "tvMiniSeries" => 120,
                    "tvMovie" => 60,
                    "movie" => 30,
                    _ => 20,
                }
            } else {
                match qid {
                    "movie" => 100,
                    "tvMovie" => 80,
                    "short" => 50,
                    "tvSeries" | "tvMiniSeries" => 40,
                    _ => 25,
                }
            };
            if let (Some(hy), Some(iy)) = (hint_year, year) {
                let diff = hy.abs_diff(iy);
                if diff == 0 {
                    score += 120;
                } else if diff == 1 {
                    score += 40;
                } else {
                    score -= (diff.min(40)) as i32 * 2;
                }
            }
            score -= (idx as i32) * 8;
            let cand = ImdbMatch {
                id: id.to_string(),
                title: item.get("l").and_then(Value::as_str).map(ToString::to_string),
                year,
                poster_url: item
                    .get("i")
                    .and_then(|i| i.get("imageUrl"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
            };
            if best.as_ref().is_none_or(|(bs, _)| score > *bs) {
                best = Some((score, cand));
            }
        }
        if let Some((_, m)) = best {
            return Some(m);
        }
    }
    None
}

fn fetch_imdb_id_via_wiki_wikidata(
    query: &str,
    is_tv: bool,
    hint_year: Option<u32>,
    saw_online: &mut bool,
) -> Option<String> {
    let has_non_ascii = !query.is_ascii();
    let ys = hint_year.map(|y| format!(" {y}")).unwrap_or_default();
    let searches: Vec<(&str, String)> = if is_tv {
        if has_non_ascii {
            vec![
                ("uk", format!("{query}{ys} серіал")),
                ("uk", format!("{query} телесеріал")),
                ("en", format!("{query}{ys} TV series")),
                ("en", format!("{query} TV series")),
            ]
        } else {
            vec![
                ("en", format!("{query}{ys} TV series")),
                ("en", format!("{query} TV series")),
                ("en", format!("{query} miniseries")),
            ]
        }
    } else if has_non_ascii {
        vec![
            ("uk", format!("{query}{ys} фільм")),
            ("uk", format!("{query} фільм")),
            ("en", format!("{query}{ys} film")),
        ]
    } else {
        vec![
            ("en", format!("{query}{ys} film")),
            ("en", format!("{query} film")),
        ]
    };

    for (lang, term) in searches {
        let wurl = format!(
            "https://{lang}.wikipedia.org/w/api.php?action=query&generator=search&gsrsearch={}&gsrlimit=2&prop=pageprops&ppprop=wikibase_item&format=json",
            percent_encode(&term)
        );
        let Some(wjson) = curl_json(&wurl, saw_online) else {
            continue;
        };
        let Some(pages) = wjson
            .get("query")
            .and_then(|q| q.get("pages"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        let mut ordered: Vec<&Value> = pages.values().collect();
        ordered.sort_by_key(|p| p.get("index").and_then(Value::as_u64).unwrap_or(99));
        for page in ordered {
            let Some(qid) = page
                .get("pageprops")
                .and_then(|pp| pp.get("wikibase_item"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let wd_url = format!(
                "https://www.wikidata.org/w/api.php?action=wbgetclaims&entity={}&property=P345&format=json",
                percent_encode(qid)
            );
            if let Some(wd) = curl_json(&wd_url, saw_online)
                && let Some(imdb_id) = wd
                    .pointer("/claims/P345/0/mainsnak/datavalue/value")
                    .and_then(Value::as_str)
                && imdb_id.starts_with("tt")
            {
                return Some(imdb_id.to_string());
            }
        }
    }
    None
}

#[derive(Default)]
struct CinemetaMeta {
    title: Option<String>,
    year: Option<u32>,
    genre: Option<String>,
    poster_url: Option<String>,
    backdrops: Vec<String>,
}

fn fetch_cinemeta(imdb_id: &str, is_tv: bool, saw_online: &mut bool) -> Option<CinemetaMeta> {
    let types: &[&str] = if is_tv {
        &["series", "movie"]
    } else {
        &["movie"]
    };
    let mut meta_val = None;
    for kind in types {
        let url = format!("https://v3-cinemeta.strem.io/meta/{kind}/{imdb_id}.json");
        if let Some(json) = curl_json(&url, saw_online)
            && let Some(m) = json.get("meta")
            && !m.is_null()
        {
            meta_val = Some(m.clone());
            break;
        }
    }
    let meta = meta_val?;
    let mut out = CinemetaMeta::default();
    out.title = meta.get("name").and_then(Value::as_str).map(ToString::to_string);
    out.year = meta
        .get("year")
        .and_then(Value::as_str)
        .and_then(|s| s.get(..4))
        .and_then(|s| s.parse::<u32>().ok())
        .or_else(|| {
            meta.get("released")
                .and_then(Value::as_str)
                .and_then(|s| s.get(..4))
                .and_then(|s| s.parse::<u32>().ok())
        });
    out.genre = meta
        .get("genre")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .take(3)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|s| !s.is_empty());
    if let Some(p) = meta.get("poster").and_then(Value::as_str) {
        out.poster_url = Some(p.replace("/poster/small/", "/poster/medium/"));
    }
    out.backdrops.push(format!(
        "https://images.metahub.space/background/large/{imdb_id}/img"
    ));
    if let Some(bg) = meta.get("background").and_then(Value::as_str)
        && bg.starts_with("http")
        && !out.backdrops.iter().any(|b| b == bg)
    {
        out.backdrops.push(bg.to_string());
    }
    if is_tv
        && let Some(videos) = meta.get("videos").and_then(Value::as_array)
    {
        for v in videos {
            if let Some(thumb) = v.get("thumbnail").and_then(Value::as_str)
                && thumb.starts_with("http")
                && !out.backdrops.iter().any(|b| b == thumb)
            {
                out.backdrops.push(thumb.to_string());
                if out.backdrops.len() >= MAX_GALLERY_PHOTOS {
                    break;
                }
            }
        }
    }
    Some(out)
}

fn fetch_tvmaze_images(query: &str, saw_online: &mut bool) -> Vec<String> {
    let mut backgrounds = Vec::new();
    let mut posters = Vec::new();
    let url = format!(
        "https://api.tvmaze.com/singlesearch/shows?q={}&embed=images",
        percent_encode(query)
    );
    let Some(json) = curl_json(&url, saw_online) else {
        return backgrounds;
    };
    let Some(images) = json
        .pointer("/_embedded/images")
        .and_then(Value::as_array)
    else {
        return backgrounds;
    };
    for img in images {
        let img_type = img.get("type").and_then(Value::as_str).unwrap_or("");
        if img_type == "banner" {
            continue;
        }
        let Some(orig) = img.pointer("/resolutions/original") else {
            continue;
        };
        let Some(u) = orig.get("url").and_then(Value::as_str) else {
            continue;
        };
        let w = orig.get("width").and_then(Value::as_u64).unwrap_or(0);
        if w < 500 || !is_good_photo_url(u) {
            continue;
        }
        if img_type == "background" {
            backgrounds.push(u.to_string());
        } else if img_type == "poster" {
            posters.push(u.to_string());
        }
    }
    backgrounds.extend(posters);
    backgrounds
}

fn fetch_theaudiodb(artist: &str, saw_online: &mut bool) -> Vec<String> {
    let mut urls = Vec::new();
    let url = format!(
        "https://www.theaudiodb.com/api/v1/json/123/search.php?s={}",
        percent_encode(artist)
    );
    let Some(json) = curl_json(&url, saw_online) else {
        return urls;
    };
    let Some(first) = json
        .get("artists")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    else {
        return urls;
    };
    for field in [
        "strArtistFanart",
        "strArtistFanart2",
        "strArtistFanart3",
        "strArtistFanart4",
        "strArtistWideThumb",
        "strArtistThumb",
    ] {
        if let Some(u) = first.get(field).and_then(Value::as_str)
            && is_good_photo_url(u.trim())
        {
            urls.push(u.trim().to_string());
        }
    }
    urls
}

fn is_music_wikipedia_summary(json: &Value) -> bool {
    let desc = json
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let extract = json
        .get("extract")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let first_sentence = extract.split('.').next().unwrap_or("");
    let combined = format!("{desc} {first_sentence}");

    const MUSIC_TERMS: &[&str] = &[
        "band", "music", "musician", "singer", "songwriter", "rapper", "composer",
        "vocalist", "guitarist", "drummer", "pianist", "producer", "dj", "orchestra",
        "ensemble", "duo", "duet", "trio", "quartet", "rock", "metal", "hip hop",
        "hip-hop", "electronic", "jazz", "punk", "opera", "soundtrack", "recording artist",
        "гурт", "музик", "співа", "вокаліст", "композитор", "репер", "виконав",
        "оркестр", "ансамбл", "дует", "рок", "метал", "діджей",
    ];
    const BAD_TERMS: &[&str] = &[
        "football", "footballer", "soccer", "midfielder", "striker", "goalkeeper",
        "defender", "winger", "athlete", "basketball", "tennis", "boxer", "swimmer",
        "cyclist", "hockey", "cricket", "baseball", "rugby", "politician", "bus route",
        "railway", "train station", "video game",
        "футбол", "футболіст", "спортсмен", "баскетбол", "хокей", "теніс", "політик",
    ];

    let has_music = MUSIC_TERMS.iter().any(|t| combined.contains(t));
    let has_bad = BAD_TERMS.iter().any(|t| desc.contains(t));
    if has_bad && !MUSIC_TERMS.iter().any(|t| desc.contains(t)) {
        return false;
    }
    has_music
}

fn fetch_wikipedia_for_title(
    lang: &str,
    raw_title: &str,
    require_music: bool,
    saw_online: &mut bool,
) -> Option<Vec<String>> {
    let title = percent_encode(&raw_title.replace(' ', "_"));
    let sum_url = format!("https://{lang}.wikipedia.org/api/rest_v1/page/summary/{title}");
    let json = curl_json(&sum_url, saw_online)?;
    if json.get("type").and_then(Value::as_str) == Some("disambiguation") {
        return None;
    }
    if require_music && !is_music_wikipedia_summary(&json) {
        return None;
    }
    let mut urls = Vec::new();
    if let Some(src) = json
        .get("originalimage")
        .and_then(|o| o.get("source"))
        .and_then(Value::as_str)
        && is_good_photo_url(src)
    {
        urls.push(src.to_string());
    }
    let media_url = format!("https://{lang}.wikipedia.org/api/rest_v1/page/media-list/{title}");
    if let Some(mjson) = curl_json(&media_url, saw_online)
        && let Some(items) = mjson.get("items").and_then(Value::as_array)
    {
        for item in items {
            if item.get("type").and_then(Value::as_str) != Some("image") {
                continue;
            }
            if let Some(srcset) = item.get("srcset").and_then(Value::as_array)
                && let Some(best) = srcset
                    .last()
                    .and_then(|e| e.get("src"))
                    .and_then(Value::as_str)
            {
                let full = if best.starts_with("//") {
                    format!("https:{best}")
                } else {
                    best.to_string()
                };
                if is_good_photo_url(&full) {
                    urls.push(full);
                }
            }
        }
    }
    Some(urls)
}

fn fetch_wikipedia_media(
    query: &str,
    kind: VideoMetaKind,
    hint_year: Option<u32>,
    saw_online: &mut bool,
) -> Vec<String> {
    let is_music_video = kind == VideoMetaKind::MusicVideo;
    let is_tv = kind == VideoMetaKind::TvShow;
    let mut urls = Vec::new();
    let en_cands: Vec<String> = if is_music_video {
        vec![
            format!("{query} (band)"),
            format!("{query} (musician)"),
            format!("{query} (singer)"),
            format!("{query} (rapper)"),
            query.to_string(),
        ]
    } else if is_tv {
        let mut c = Vec::new();
        if let Some(y) = hint_year {
            c.push(format!("{query} ({y} TV series)"));
        }
        c.push(format!("{query} (TV series)"));
        c.push(format!("{query} (miniseries)"));
        c
    } else {
        // Strictly disambiguated film pages ONLY — never bare franchise titles (e.g. Mortal Kombat video game).
        let mut c = Vec::new();
        if let Some(y) = hint_year {
            c.push(format!("{query} ({y} film)"));
        }
        c.push(format!("{query} (film)"));
        c
    };
    let uk_cands: Vec<String> = if is_music_video {
        vec![
            format!("{query} (гурт)"),
            format!("{query} (співак)"),
            format!("{query} (співачка)"),
            query.to_string(),
        ]
    } else if is_tv {
        let mut c = Vec::new();
        if let Some(y) = hint_year {
            c.push(format!("{query} (телесеріал, {y})"));
        }
        c.push(format!("{query} (телесеріал)"));
        c.push(format!("{query} (мінісеріал)"));
        c
    } else {
        let mut c = Vec::new();
        if let Some(y) = hint_year {
            c.push(format!("{query} (фільм, {y})"));
        }
        c.push(format!("{query} (фільм)"));
        c
    };
    for (lang, cands) in [("en", en_cands.as_slice()), ("uk", uk_cands.as_slice())] {
        for cand in cands {
            if let Some(mut found) =
                fetch_wikipedia_for_title(lang, cand, is_music_video, saw_online)
            {
                if is_music_video {
                    found.retain(|u| !is_concert_url(u));
                }
                let got_any = !found.is_empty();
                urls.extend(found);
                if got_any {
                    break;
                }
            }
        }
        if urls.len() >= 10 {
            break;
        }
    }
    urls
}

/// Resolves up to 20 rotating backdrop photos (plus poster/meta.json for movies & TV shows)
/// into dedicated per-item offline folders, emitting each path live via `on_photo`.
pub fn resolve_video_gallery<F>(
    kind: VideoMetaKind,
    query_key: &str,
    hint_year: Option<u32>,
    video_path: Option<&Path>,
    roots: &[PathBuf],
    mut on_photo: F,
) where
    F: FnMut(PathBuf, bool),
{
    let is_music_video = kind == VideoMetaKind::MusicVideo;
    let is_tv = kind == VideoMetaKind::TvShow;
    let rel = item_rel_dir(kind, query_key);
    let lock = video_fetch_lock(&rel.to_string_lossy());
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());

    let dir = item_cache_dir(kind, query_key);
    let _ = fs::create_dir_all(&dir);

    let marker = dir.join(FETCH_MARKER);
    let marker_exists = marker.is_file();

    let mut emitted = HashSet::new();
    let mut seen_hashes = HashSet::new();
    let mut used_slots = [false; MAX_GALLERY_PHOTOS];
    let mut cached_count = 0usize;

    // 0. Prefer local Kodi-style sidecars next to the video file or inside TV show/season folders.
    let mut local_poster: Option<PathBuf> = None;
    let mut has_local_sidecar_bd = false;
    if !is_music_video
        && let Some(vp) = video_path
    {
        let (lp, bds) = if is_tv {
            let folder = if vp.is_dir() {
                Some(vp)
            } else {
                vp.parent()
            };
            let mut found_poster = None;
            let mut found_bds = Vec::new();
            if let Some(d) = folder {
                let (p, b) = local_folder_sidecars(d);
                found_poster = p;
                found_bds.extend(b);
            }
            if !vp.is_dir() {
                let (p2, b2) = local_movie_sidecars(vp);
                if found_poster.is_none() {
                    found_poster = p2;
                }
                found_bds.extend(b2);
            }
            (found_poster, found_bds)
        } else {
            local_movie_sidecars(vp)
        };
        local_poster = lp;
        for bd in bds {
            if hash_file_bytes(&bd).is_some_and(|h| seen_hashes.insert(h)) {
                on_photo(bd, true);
                has_local_sidecar_bd = true;
                cached_count += 1;
            }
        }
    }

    // 1. Check writable HDD mirrors, local video cache, and shared music artist cache.
    // For movies without `.fetched-v3`, skip legacy cached slots so poisoned game/wiki images get replaced.
    let mut search_dirs = Vec::new();
    for root in roots {
        search_dirs.push(root.join(".neotv-meta").join("video").join(&rel));
    }
    search_dirs.push(dir.clone());
    if is_music_video {
        search_dirs.push(
            cache_neotv()
                .join("music")
                .join("artists")
                .join(sanitize_dir_name(query_key)),
        );
    }

    for sd in &search_dirs {
        for (i, slot_used) in used_slots.iter_mut().enumerate() {
            let fname = format!("{i:02}.img");
            let p = sd.join(&fname);
            if p.is_file() && emitted.insert(fname) {
                *slot_used = true;
                if hash_file_bytes(&p).is_some_and(|h| seen_hashes.insert(h)) {
                    on_photo(p, true);
                    cached_count += 1;
                }
            }
        }
    }

    let poster_file = dir.join("poster.jpg");
    if has_local_sidecar_bd || cached_count >= MAX_GALLERY_PHOTOS {
        return;
    }

    let recently_fetched = marker_exists
        && fs::metadata(&marker)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age < Duration::from_secs(MISS_TTL_SECS));
    if recently_fetched {
        if cached_count == 0 {
            if let Some(lp) = local_poster {
                on_photo(lp, false);
            } else if poster_file.is_file() {
                on_photo(poster_file, false);
            }
        }
        return;
    }

    let mut saw_online = false;
    let mut wikimedia_errored = false;
    let mut seen_urls = HashSet::new();
    let mut candidates = Vec::new();
    let push_u = |u: String, seen: &mut HashSet<String>, out: &mut Vec<String>| {
        if seen.insert(u.clone()) {
            out.push(u);
        }
    };

    let mut meta_title: Option<String> = None;
    let mut meta_year: Option<u32> = None;
    let mut meta_genre: Option<String> = None;
    let mut meta_imdb_id: Option<String> = None;
    let mut poster_url: Option<String> = None;

    if is_music_video {
        for u in fetch_theaudiodb(query_key, &mut saw_online) {
            push_u(u, &mut seen_urls, &mut candidates);
        }
        for u in fetch_wikipedia_media(query_key, VideoMetaKind::MusicVideo, None, &mut saw_online) {
            push_u(u, &mut seen_urls, &mut candidates);
        }
        for u in fetch_wikimedia_category(query_key, &mut saw_online) {
            push_u(u, &mut seen_urls, &mut candidates);
        }
        if candidates.len() < 10 {
            let mut found = fetch_wikimedia_query(
                &format!("\"{query_key}\" (band OR musician OR singer) (portrait OR promo OR publicity OR photoshoot OR press OR studio OR poster)"),
                24,
                false,
                &mut saw_online,
                &mut wikimedia_errored,
            );
            found.retain(|u| !is_concert_url(u));
            for u in found {
                push_u(u, &mut seen_urls, &mut candidates);
            }
        }
    } else {
        // 1. Optional TMDB API (when user provides `tmdb_api_key` in `~/.config/neotv/metadata.conf`).
        let tmdb_key = load_tmdb_key();
        if !tmdb_key.is_empty() {
            let endpoint = if is_tv { "tv" } else { "movie" };
            let mut url = format!(
                "https://api.themoviedb.org/3/search/{endpoint}?api_key={}&query={}",
                percent_encode(&tmdb_key),
                percent_encode(query_key)
            );
            if let Some(y) = hint_year {
                let yparam = if is_tv { "first_air_date_year" } else { "year" };
                url.push_str(&format!("&{yparam}={y}"));
            }
            if let Some(json) = curl_json(&url, &mut saw_online)
                && let Some(first) = json
                    .get("results")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
            {
                let title_field = if is_tv { "name" } else { "title" };
                let date_field = if is_tv { "first_air_date" } else { "release_date" };
                meta_title = first.get(title_field).and_then(Value::as_str).map(ToString::to_string);
                if let Some(rel_date) = first.get(date_field).and_then(Value::as_str)
                    && rel_date.len() >= 4
                {
                    meta_year = rel_date[..4].parse::<u32>().ok();
                }
                if let Some(pp) = first.get("poster_path").and_then(Value::as_str) {
                    poster_url = Some(format!("https://image.tmdb.org/t/p/w780{pp}"));
                }
                if let Some(bp) = first.get("backdrop_path").and_then(Value::as_str) {
                    push_u(
                        format!("https://image.tmdb.org/t/p/w1280{bp}"),
                        &mut seen_urls,
                        &mut candidates,
                    );
                }
                if let Some(mid) = first.get("id").and_then(Value::as_u64) {
                    let img_url = format!(
                        "https://api.themoviedb.org/3/{endpoint}/{mid}/images?api_key={}",
                        percent_encode(&tmdb_key)
                    );
                    if let Some(imgs) = curl_json(&img_url, &mut saw_online) {
                        if let Some(bds) = imgs.get("backdrops").and_then(Value::as_array) {
                            for b in bds.iter().take(MAX_GALLERY_PHOTOS) {
                                if let Some(fp) = b.get("file_path").and_then(Value::as_str) {
                                    push_u(
                                        format!("https://image.tmdb.org/t/p/w1280{fp}"),
                                        &mut seen_urls,
                                        &mut candidates,
                                    );
                                }
                            }
                        }
                        if candidates.len() < MAX_GALLERY_PHOTOS
                            && let Some(ps) = imgs.get("posters").and_then(Value::as_array)
                        {
                            for p in ps.iter().take(MAX_GALLERY_PHOTOS) {
                                if let Some(fp) = p.get("file_path").and_then(Value::as_str) {
                                    push_u(
                                        format!("https://image.tmdb.org/t/p/w780{fp}"),
                                        &mut seen_urls,
                                        &mut candidates,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. Keyless scraper: IMDb Suggest (supports uk & en titles + year) -> Cinemeta HD 16:9 fanart.
        if candidates.len() < MAX_GALLERY_PHOTOS || meta_title.is_none() || poster_url.is_none() {
            let imdb_match = fetch_imdb_entry(query_key, is_tv, hint_year, &mut saw_online);
            let imdb_id = imdb_match
                .as_ref()
                .map(|m| m.id.clone())
                .or_else(|| fetch_imdb_id_via_wiki_wikidata(query_key, is_tv, hint_year, &mut saw_online));

            if let Some(m) = imdb_match {
                if meta_title.is_none() {
                    meta_title = m.title;
                }
                if meta_year.is_none() {
                    meta_year = m.year;
                }
                if let Some(ref pu) = m.poster_url {
                    if poster_url.is_none() {
                        poster_url = Some(pu.clone());
                    }
                    push_u(pu.clone(), &mut seen_urls, &mut candidates);
                }
            }
            if let Some(iid) = imdb_id {
                meta_imdb_id = Some(iid.clone());
                if let Some(cm) = fetch_cinemeta(&iid, is_tv, &mut saw_online) {
                    if meta_title.is_none() {
                        meta_title = cm.title;
                    }
                    if meta_year.is_none() {
                        meta_year = cm.year;
                    }
                    if meta_genre.is_none() {
                        meta_genre = cm.genre;
                    }
                    if let Some(ref pu) = cm.poster_url {
                        if poster_url.is_none() {
                            poster_url = Some(pu.clone());
                        }
                        push_u(pu.clone(), &mut seen_urls, &mut candidates);
                    }
                    for bd in cm.backdrops {
                        push_u(bd, &mut seen_urls, &mut candidates);
                    }
                } else {
                    push_u(
                        format!("https://images.metahub.space/background/large/{iid}/img"),
                        &mut seen_urls,
                        &mut candidates,
                    );
                }
            }
        }

        // 2b. Keyless TVMaze API for TV shows (returns rich HD backgrounds & posters).
        if is_tv && candidates.len() < MAX_GALLERY_PHOTOS {
            let tv_query = meta_title.as_deref().unwrap_or(query_key);
            for u in fetch_tvmaze_images(tv_query, &mut saw_online) {
                push_u(u, &mut seen_urls, &mut candidates);
            }
            if tv_query != query_key && candidates.len() < MAX_GALLERY_PHOTOS {
                for u in fetch_tvmaze_images(query_key, &mut saw_online) {
                    push_u(u, &mut seen_urls, &mut candidates);
                }
            }
        }

        // 3. Keyless iTunes Search fallback for poster, year & genre when still missing art.
        if poster_url.is_none() || meta_year.is_none() || candidates.len() < MAX_GALLERY_PHOTOS {
            let media_param = if is_tv { "tvShow" } else { "movie" };
            let itunes_term = meta_title.as_deref().unwrap_or(query_key);
            let url = format!(
                "https://itunes.apple.com/search?media={media_param}&limit=8&term={}",
                percent_encode(itunes_term)
            );
            if let Some(json) = curl_json(&url, &mut saw_online)
                && let Some(results) = json.get("results").and_then(Value::as_array)
            {
                if let Some(first) = results.first() {
                    if meta_title.is_none() {
                        meta_title = first
                            .get(if is_tv { "collectionName" } else { "trackName" })
                            .or_else(|| first.get("trackName"))
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                    }
                    if meta_genre.is_none() {
                        meta_genre = first
                            .get("primaryGenreName")
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                    }
                    if meta_year.is_none()
                        && let Some(date) = first.get("releaseDate").and_then(Value::as_str)
                        && date.len() >= 4
                    {
                        meta_year = date[..4].parse::<u32>().ok();
                    }
                    if poster_url.is_none()
                        && let Some(art) = first.get("artworkUrl100").and_then(Value::as_str)
                    {
                        poster_url = Some(art.replace("100x100bb", "600x900bb"));
                    }
                }
                for item in results {
                    if candidates.len() >= MAX_GALLERY_PHOTOS {
                        break;
                    }
                    if let Some(art) = item.get("artworkUrl100").and_then(Value::as_str) {
                        push_u(
                            art.replace("100x100bb", "1200x1200bb"),
                            &mut seen_urls,
                            &mut candidates,
                        );
                    }
                }
            }
        }

        // 4. Strictly disambiguated Wikipedia pages (using canonical IMDb English title when available)
        // to top up movie/series galleries toward MAX_GALLERY_PHOTOS.
        if candidates.len() < MAX_GALLERY_PHOTOS {
            let eff_year = hint_year.or(meta_year);
            if let Some(ref mt) = meta_title {
                for u in fetch_wikipedia_media(mt, kind, eff_year, &mut saw_online) {
                    push_u(u, &mut seen_urls, &mut candidates);
                }
            }
            if candidates.len() < MAX_GALLERY_PHOTOS {
                for u in fetch_wikipedia_media(query_key, kind, eff_year, &mut saw_online) {
                    push_u(u, &mut seen_urls, &mut candidates);
                }
            }
        }
        if candidates.len() < MAX_GALLERY_PHOTOS {
            let suffix = if is_tv { "TV series" } else { "film" };
            let eff_title = meta_title.as_deref().unwrap_or(query_key);
            let eff_year = hint_year.or(meta_year);
            let q = if let Some(y) = eff_year {
                format!("\"{eff_title}\" {y} {suffix}")
            } else {
                format!("\"{eff_title}\" {suffix}")
            };
            for u in fetch_wikimedia_query(
                &q,
                MAX_GALLERY_PHOTOS,
                false,
                &mut saw_online,
                &mut wikimedia_errored,
            ) {
                push_u(u, &mut seen_urls, &mut candidates);
            }
        }
    }

    if local_poster.is_none()
        && let Some(pu) = poster_url
        && (is_music_video || !marker_exists || !poster_file.is_file())
        && curl_download(&pu, &poster_file)
    {
        mirror_to_writable_root(roots, &rel, &poster_file);
    }

    if meta_title.is_some() || meta_year.is_some() || meta_genre.is_some() || meta_imdb_id.is_some()
    {
        let meta_path = dir.join("meta.json");
        let payload = json!({
            "title": meta_title,
            "year": meta_year,
            "genre": meta_genre,
            "imdb_id": meta_imdb_id,
        });
        if fs::write(&meta_path, payload.to_string()).is_ok() {
            mirror_to_writable_root(roots, &rel, &meta_path);
        }
    }

    // Keep any already-cached valid image slots when topping up toward MAX_GALLERY_PHOTOS (24).

    let mut next_slot = 0usize;
    for img_url in candidates {
        while next_slot < MAX_GALLERY_PHOTOS && used_slots[next_slot] {
            next_slot += 1;
        }
        if next_slot >= MAX_GALLERY_PHOTOS {
            break;
        }
        let dest = dir.join(format!("{next_slot:02}.img"));
        if curl_download_unique(&img_url, &dest, &mut seen_hashes) {
            mirror_to_writable_root(roots, &rel, &dest);
            on_photo(dest, true);
            used_slots[next_slot] = true;
            next_slot += 1;
            cached_count += 1;
        }
    }

    if saw_online && (cached_count >= 1 || !is_music_video || !wikimedia_errored) {
        if is_music_video && cached_count < 4 && wikimedia_errored {
            // Leave marker unset so music galleries retry when Wikimedia recovers.
        } else {
            let _ = fs::write(&marker, b"ok");
        }
    }
    if cached_count == 0 {
        // Offline fallback: show local poster or any legacy cached backdrop if present.
        if let Some(lp) = local_poster {
            on_photo(lp, false);
        } else if poster_file.is_file() {
            on_photo(poster_file, false);
        } else if !is_music_video {
            let s0 = dir.join("00.img");
            if s0.is_file() {
                on_photo(s0, true);
            }
        }
    }
}
