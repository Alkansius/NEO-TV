//! Movie & Music Video metadata fetcher + offline per-item cache folders.
//!
//! Dedicated offline folder layout:
//! - Movies: `~/.cache/neotv/video/movies/<SanitizedTitle>/{meta.json, poster.jpg, 00.img..19.img}`
//! - Music Videos: `~/.cache/neotv/video/music-videos/<SanitizedArtist>/{meta.json, 00.img..19.img}`
//!   (also reads shared `~/.cache/neotv/music/artists/<SanitizedArtist>/` galleries!)
//! Mirrors to `<media_root>/.neotv-meta/video/...` when writable.
//!
//! Sources (zero key required by default):
//! - Movies: TMDB (when `tmdb_api_key` is set in `~/.config/neotv/metadata.conf`),
//!   iTunes Movies Search API (poster, year, genre, summary), Wikipedia (`uk`/`en`), Wikimedia Commons.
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
const MAX_GALLERY_PHOTOS: usize = 20;
const FETCH_MARKER: &str = ".fetched-v2";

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

fn item_rel_dir(is_music_video: bool, key: &str) -> PathBuf {
    let bucket = if is_music_video {
        "music-videos"
    } else {
        "movies"
    };
    Path::new(bucket).join(sanitize_dir_name(key))
}

fn item_cache_dir(is_music_video: bool, key: &str) -> PathBuf {
    cache_neotv().join("video").join(item_rel_dir(is_music_video, key))
}

pub fn video_photo_dirs(is_music_video: bool, key: &str, roots: &[PathBuf]) -> Vec<PathBuf> {
    let rel = item_rel_dir(is_music_video, key);
    let mut dirs = Vec::new();
    for root in roots {
        dirs.push(root.join(".neotv-meta").join("video").join(&rel));
    }
    dirs.push(item_cache_dir(is_music_video, key));
    if is_music_video {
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
    is_music_video: bool,
    key: &str,
    roots: &[PathBuf],
) -> CachedVideoMeta {
    let mut out = CachedVideoMeta::default();
    let rel = item_rel_dir(is_music_video, key);
    let mut dirs = Vec::new();
    for root in roots {
        dirs.push(root.join(".neotv-meta").join("video").join(&rel));
    }
    dirs.push(item_cache_dir(is_music_video, key));
    if is_music_video {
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
    ] {
        if lower.contains(bad) {
            return false;
        }
    }
    true
}

fn extract_wikimedia_pages(json: &Value, urls: &mut Vec<String>) {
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

fn fetch_wikimedia_category(artist: &str, saw_online: &mut bool) -> Vec<String> {
    let mut urls = Vec::new();
    for cat in [
        artist.to_string(),
        format!("{artist} (band)"),
        format!("{artist} (musical group)"),
    ] {
        let enc = percent_encode(&cat.replace(' ', "_"));
        let url = format!(
            "https://commons.wikimedia.org/w/api.php?action=query&generator=categorymembers&gcmtitle=Category:{enc}&gcmtype=file&gcmlimit=24&prop=imageinfo&iiprop=url%7Cmime%7Csize&iiurlwidth=1280&format=json"
        );
        if let Some(json) = curl_json(&url, saw_online) {
            extract_wikimedia_pages(&json, &mut urls);
        }
        if urls.len() >= 14 {
            break;
        }
    }
    urls
}

fn fetch_wikimedia_query(
    query: &str,
    limit: usize,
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
    extract_wikimedia_pages(&json, &mut urls);
    urls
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

fn fetch_wikipedia_for_title(lang: &str, raw_title: &str, saw_online: &mut bool) -> Option<Vec<String>> {
    let title = percent_encode(&raw_title.replace(' ', "_"));
    let sum_url = format!("https://{lang}.wikipedia.org/api/rest_v1/page/summary/{title}");
    let json = curl_json(&sum_url, saw_online)?;
    if json.get("type").and_then(Value::as_str) == Some("disambiguation") {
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

fn fetch_wikipedia_media(query: &str, is_music_video: bool, saw_online: &mut bool) -> Vec<String> {
    let mut urls = Vec::new();
    let en_cands: Vec<String> = if is_music_video {
        vec![
            query.to_string(),
            format!("{query} (band)"),
            format!("{query} (musician)"),
            format!("{query} (singer)"),
        ]
    } else {
        vec![query.to_string(), format!("{query} (film)")]
    };
    let uk_cands: Vec<String> = if is_music_video {
        vec![query.to_string(), format!("{query} (гурт)")]
    } else {
        vec![query.to_string(), format!("{query} (фільм)")]
    };
    for (lang, cands) in [("en", en_cands.as_slice()), ("uk", uk_cands.as_slice())] {
        for cand in cands {
            if let Some(found) = fetch_wikipedia_for_title(lang, cand, saw_online) {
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

/// Resolves up to 20 rotating backdrop photos (plus poster/meta.json for movies) into dedicated
/// per-item offline folders, emitting each path live via `on_photo`.
pub fn resolve_video_gallery<F>(
    is_music_video: bool,
    query_key: &str,
    roots: &[PathBuf],
    mut on_photo: F,
) where
    F: FnMut(PathBuf, bool),
{
    let rel = item_rel_dir(is_music_video, query_key);
    let lock = video_fetch_lock(&rel.to_string_lossy());
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());

    let dir = item_cache_dir(is_music_video, query_key);
    let _ = fs::create_dir_all(&dir);

    let mut emitted = HashSet::new();
    let mut seen_hashes = HashSet::new();
    let mut used_slots = [false; MAX_GALLERY_PHOTOS];
    let mut cached_count = 0usize;

    // 1. Check writable HDD mirrors, local video cache, and shared music artist cache (offline!).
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
    if cached_count >= 12 || (is_music_video && cached_count >= 14) {
        return;
    }

    let marker = dir.join(FETCH_MARKER);
    let recently_fetched = fs::metadata(&marker)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age < Duration::from_secs(MISS_TTL_SECS));
    if recently_fetched {
        if cached_count == 0 && poster_file.is_file() {
            on_photo(poster_file, false);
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
    let mut poster_url: Option<String> = None;

    if is_music_video {
        for u in fetch_theaudiodb(query_key, &mut saw_online) {
            push_u(u, &mut seen_urls, &mut candidates);
        }
        for u in fetch_wikipedia_media(query_key, true, &mut saw_online) {
            push_u(u, &mut seen_urls, &mut candidates);
        }
        for u in fetch_wikimedia_category(query_key, &mut saw_online) {
            push_u(u, &mut seen_urls, &mut candidates);
        }
        if candidates.len() < 14 {
            for u in fetch_wikimedia_query(
                &format!("\"{query_key}\""),
                24,
                &mut saw_online,
                &mut wikimedia_errored,
            ) {
                push_u(u, &mut seen_urls, &mut candidates);
            }
        }
    } else {
        let tmdb_key = load_tmdb_key();
        if !tmdb_key.is_empty() {
            let url = format!(
                "https://api.themoviedb.org/3/search/movie?api_key={}&query={}",
                percent_encode(&tmdb_key),
                percent_encode(query_key)
            );
            if let Some(json) = curl_json(&url, &mut saw_online)
                && let Some(first) = json
                    .get("results")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
            {
                meta_title = first.get("title").and_then(Value::as_str).map(ToString::to_string);
                if let Some(rel_date) = first.get("release_date").and_then(Value::as_str)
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
                        "https://api.themoviedb.org/3/movie/{mid}/images?api_key={}",
                        percent_encode(&tmdb_key)
                    );
                    if let Some(imgs) = curl_json(&img_url, &mut saw_online)
                        && let Some(bds) = imgs.get("backdrops").and_then(Value::as_array)
                    {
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
                }
            }
        }

        // Keyless iTunes Movies Search fallback for poster, year & genre.
        if poster_url.is_none() || meta_year.is_none() {
            let url = format!(
                "https://itunes.apple.com/search?media=movie&limit=1&term={}",
                percent_encode(query_key)
            );
            if let Some(json) = curl_json(&url, &mut saw_online)
                && let Some(first) = json
                    .get("results")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
            {
                if meta_title.is_none() {
                    meta_title = first
                        .get("trackName")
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
        }

        if candidates.len() < 10 {
            for u in fetch_wikipedia_media(query_key, false, &mut saw_online) {
                push_u(u, &mut seen_urls, &mut candidates);
            }
            for u in fetch_wikimedia_query(
                &format!("\"{query_key}\" film"),
                16,
                &mut saw_online,
                &mut wikimedia_errored,
            ) {
                push_u(u, &mut seen_urls, &mut candidates);
            }
        }
    }

    if !poster_file.is_file()
        && let Some(pu) = poster_url
        && curl_download(&pu, &poster_file)
    {
        mirror_to_writable_root(roots, &rel, &poster_file);
    }

    if meta_title.is_some() || meta_year.is_some() || meta_genre.is_some() {
        let meta_path = dir.join("meta.json");
        let payload = json!({
            "title": meta_title,
            "year": meta_year,
            "genre": meta_genre,
        });
        if fs::write(&meta_path, payload.to_string()).is_ok() {
            mirror_to_writable_root(roots, &rel, &meta_path);
        }
    }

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

    if saw_online && (cached_count >= 4 || !wikimedia_errored) {
        let _ = fs::write(&marker, b"ok");
    }
    if cached_count == 0 && poster_file.is_file() {
        on_photo(poster_file, false);
    }
}
