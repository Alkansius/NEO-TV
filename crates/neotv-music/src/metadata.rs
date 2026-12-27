//! MusicBrainz + Cover Art Archive + Last.fm metadata fetcher & 20-photo offline artist gallery
//! (ported from EON-music, using `curl` + `serde_json` with zero extra Cargo dependencies).
//!
//! Dedicated offline folder layout:
//! - `~/.cache/neotv/music/artists/<SanitizedArtist>/{00.img..19.img, meta.json, .fetched-v1}`
//! - `~/.cache/neotv/music/albums/<SanitizedArtist> - <SanitizedAlbum>/{cover.jpg, meta.json, .fetched-v1}`
//! When a media root (e.g. an external HDD) is writable, new downloads are automatically mirrored to:
//! - `<media_root>/.neotv-meta/music/artists/<SanitizedArtist>/`
//! - `<media_root>/.neotv-meta/music/albums/<SanitizedArtist> - <SanitizedAlbum>/`

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

const USER_AGENT: &str = "NeoTV-Music/0.1 (https://github.com/alkansius/NeoTV)";
const MISS_TTL_SECS: u64 = 12 * 3600;
const MAX_GALLERY_PHOTOS: usize = 20;
const FETCH_MARKER: &str = ".fetched-v4";

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn artist_fetch_lock(key: &str) -> Arc<Mutex<()>> {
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
pub struct MetadataConfig {
    pub music_source: String,
    pub lastfm_api_key: String,
}

#[derive(Debug, Clone, Default)]
pub struct CachedAlbumMeta {
    pub genre: Option<String>,
    pub year: Option<u32>,
    pub cover_path: Option<PathBuf>,
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn cache_base() -> PathBuf {
    let base = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"));
    base.join("neotv").join("music")
}

pub fn load_config() -> MetadataConfig {
    let cfg_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    let path = cfg_home.join("neotv").join("metadata.conf");
    let mut cfg = MetadataConfig {
        music_source: "auto".to_string(),
        lastfm_api_key: String::new(),
    };
    if let Ok(text) = fs::read_to_string(path) {
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                match k.trim() {
                    "music_source" => cfg.music_source = v.trim().to_ascii_lowercase(),
                    "lastfm_api_key" => cfg.lastfm_api_key = v.trim().to_string(),
                    _ => {}
                }
            }
        }
    }
    cfg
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

pub fn primary_artist(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    for sep in [
        " feat. ", " Feat. ", " FEAT. ", " ft. ", " Ft. ", " FT. ", " featuring ", " & ", " x ",
        " × ", ";", "/",
    ] {
        if let Some((head, _)) = s.split_once(sep) {
            let h = head.trim();
            if h.len() >= 2 {
                s = h.to_string();
            }
        }
    }
    if let Some((head, _)) = s.split_once(',') {
        let h = head.trim();
        if h.len() >= 2 {
            s = h.to_string();
        }
    }
    s
}

pub fn is_usable_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    !lower.is_empty()
        && !matches!(
            lower.as_str(),
            "unknown artist"
                | "various artists"
                | "unknown"
                | "невідомо"
                | "невідомий виконавець"
                | "невідомий альбом"
        )
}

pub fn artist_cache_dir(artist: &str) -> PathBuf {
    cache_base()
        .join("artists")
        .join(sanitize_dir_name(&primary_artist(artist)))
}

pub fn artist_photo_dirs(artist_raw: &str, roots: &[PathBuf]) -> Vec<PathBuf> {
    let artist = primary_artist(artist_raw);
    if !is_usable_name(&artist) {
        return Vec::new();
    }
    let sanitized = sanitize_dir_name(&artist);
    let mut dirs = Vec::new();
    for root in roots {
        dirs.push(
            root.join(".neotv-meta")
                .join("music")
                .join("artists")
                .join(&sanitized),
        );
    }
    dirs.push(artist_cache_dir(&artist));
    dirs
}

pub fn album_cache_dir(artist: &str, album: &str) -> PathBuf {
    let key = format!(
        "{} - {}",
        sanitize_dir_name(&primary_artist(artist)),
        sanitize_dir_name(album)
    );
    cache_base().join("albums").join(key)
}

fn mirror_to_writable_root(roots: &[PathBuf], rel: &Path, src_file: &Path) {
    let Some(file_name) = src_file.file_name() else {
        return;
    };
    for root in roots {
        let dir = root.join(".neotv-meta").join("music").join(rel);
        if fs::create_dir_all(&dir).is_ok() {
            let dst = dir.join(file_name);
            if !dst.is_file() {
                let _ = fs::copy(src_file, dst);
            }
        }
    }
}

fn find_first_cached_artist_photo(artist: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    let name = sanitize_dir_name(&primary_artist(artist));
    for root in roots {
        let dir = root.join(".neotv-meta").join("music").join("artists").join(&name);
        for i in 0..MAX_GALLERY_PHOTOS {
            let p = dir.join(format!("{i:02}.img"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let dir = artist_cache_dir(artist);
    for i in 0..MAX_GALLERY_PHOTOS {
        let p = dir.join(format!("{i:02}.img"));
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn cached_artist_photo(artist: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    if !is_usable_name(artist) {
        return None;
    }
    find_first_cached_artist_photo(artist, roots)
}

pub fn cached_album_meta(artist: &str, album: &str, roots: &[PathBuf]) -> CachedAlbumMeta {
    let mut out = CachedAlbumMeta::default();
    if !is_usable_name(artist) || !is_usable_name(album) {
        return out;
    }
    let folder = format!(
        "{} - {}",
        sanitize_dir_name(&primary_artist(artist)),
        sanitize_dir_name(album)
    );
    let mut dirs = Vec::new();
    for root in roots {
        dirs.push(root.join(".neotv-meta").join("music").join("albums").join(&folder));
    }
    dirs.push(album_cache_dir(artist, album));

    for dir in dirs {
        if out.cover_path.is_none() {
            let cover = dir.join("cover.jpg");
            if cover.is_file() {
                out.cover_path = Some(cover);
            }
        }
        let meta = dir.join("meta.json");
        if (out.genre.is_none() || out.year.is_none())
            && let Ok(text) = fs::read_to_string(&meta)
            && let Ok(v) = serde_json::from_str::<Value>(&text)
        {
            if out.genre.is_none() {
                out.genre = v
                    .get("genre")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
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
        ".svg",
        ".gif",
        ".ogg",
        ".ogv",
        ".webm",
        ".pdf",
        "disambig",
        "flag_of_",
        "commons-logo",
        "wiki-logo",
        "ambox",
        "question_book",
        "symbol_",
        "map_of_",
        "signature",
        "autograph",
        "logo",
        "wordmark",
        "football",
        "soccer",
        "fifa",
        "uefa",
        "stadium",
        "jersey",
        "nwfb",
        "kmb_",
        "mtr_",
        "bus_",
        "tram_",
        "train_",
        "locomotive",
        "aircraft",
        "boeing",
        "airbus",
        "coat_of_arms",
        "diagram",
        "chart",
    ] {
        if lower.contains(bad) {
            return false;
        }
    }
    true
}

fn find_local_artist_photos(song_path: Option<&Path>) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Some(song_dir) = song_path.and_then(Path::parent) else {
        return found;
    };
    let prefixes = [
        "artist", "fanart", "backdrop", "band", "photo", "live", "concert",
    ];
    let exts = ["jpg", "jpeg", "png", "webp"];
    for dir in [Some(song_dir), song_dir.parent()] {
        let Some(d) = dir else { continue };
        let Ok(rd) = fs::read_dir(d) else { continue };
        let mut names: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        names.sort();
        for p in names {
            if !p.is_file() {
                continue;
            }
            let stem = p
                .file_stem()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let ext = p
                .extension()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if exts.contains(&ext.as_str()) && prefixes.iter().any(|pre| stem.starts_with(pre)) {
                found.push(p);
                if found.len() >= MAX_GALLERY_PHOTOS {
                    return found;
                }
            }
        }
    }
    found
}

fn fetch_from_theaudiodb(artist: &str, saw_online: &mut bool) -> Vec<String> {
    let mut urls = Vec::new();
    let q = percent_encode(artist);
    let url = format!("https://www.theaudiodb.com/api/v1/json/123/search.php?s={q}");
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
        if let Some(u) = first.get(field).and_then(Value::as_str) {
            let trimmed = u.trim();
            if !trimmed.is_empty() && is_good_photo_url(trimmed) {
                urls.push(trimmed.to_string());
            }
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
        "record producer", "synth", "pop star", "pop group",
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

fn fetch_wikipedia_for_title(lang: &str, raw_title: &str, saw_online: &mut bool) -> Option<Vec<String>> {
    let title = percent_encode(&raw_title.replace(' ', "_"));
    let summary_url = format!("https://{lang}.wikipedia.org/api/rest_v1/page/summary/{title}");
    let json = curl_json(&summary_url, saw_online)?;
    if json.get("type").and_then(Value::as_str) == Some("disambiguation") {
        return None;
    }
    if !is_music_wikipedia_summary(&json) {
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
            if urls.len() >= MAX_GALLERY_PHOTOS {
                break;
            }
        }
    }
    Some(urls)
}

fn fetch_from_wikipedia(artist: &str, saw_online: &mut bool) -> Vec<String> {
    let mut urls = Vec::new();
    let en_candidates = [
        format!("{artist} (band)"),
        format!("{artist} (musician)"),
        format!("{artist} (singer)"),
        format!("{artist} (rapper)"),
        format!("{artist} (composer)"),
        artist.to_string(),
    ];
    let uk_candidates = [
        format!("{artist} (гурт)"),
        format!("{artist} (співак)"),
        format!("{artist} (співачка)"),
        artist.to_string(),
    ];

    for (lang, cands) in [("en", en_candidates.as_slice()), ("uk", uk_candidates.as_slice())] {
        for cand in cands {
            if let Some(mut found) = fetch_wikipedia_for_title(lang, cand, saw_online) {
                found.retain(|u| !is_concert_url(u));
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
        let width = info.get("width").and_then(Value::as_u64).unwrap_or(0);
        let height = info.get("height").and_then(Value::as_u64).unwrap_or(0);
        if width < 550 || height < 350 {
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

fn fetch_from_wikimedia_category(artist: &str, saw_online: &mut bool) -> Vec<String> {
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
            extract_wikimedia_pages(&json, &mut urls);
        }
        if urls.len() >= 14 {
            break;
        }
    }
    urls.retain(|u| !is_concert_url(u));
    urls
}

fn fetch_from_wikimedia_commons_query(
    query: &str,
    limit: usize,
    saw_online: &mut bool,
    wikimedia_errored: &mut bool,
) -> Vec<String> {
    let mut urls = Vec::new();
    let q = percent_encode(query);
    let url = format!(
        "https://commons.wikimedia.org/w/api.php?action=query&generator=search&gsrnamespace=6&gsrsearch={q}&gsrlimit={limit}&prop=imageinfo&iiprop=url%7Cmime%7Csize&iiurlwidth=1280&format=json"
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

fn fetch_from_wikimedia_commons(
    artist: &str,
    saw_online: &mut bool,
    wikimedia_errored: &mut bool,
) -> Vec<String> {
    let mut urls = fetch_from_wikimedia_category(artist, saw_online);
    if urls.len() < 10 {
        let mut found = fetch_from_wikimedia_commons_query(
            &format!("\"{artist}\" (band OR musician OR singer) (portrait OR promo OR publicity OR photoshoot OR press OR studio OR poster)"),
            24,
            saw_online,
            wikimedia_errored,
        );
        found.retain(|u| !is_concert_url(u));
        urls.extend(found);
    }
    urls
}

fn fetch_from_deezer(artist: &str, saw_online: &mut bool) -> Option<String> {
    let q = percent_encode(artist);
    let url = format!("https://api.deezer.com/search/artist?q={q}&limit=1");
    let json = curl_json(&url, saw_online)?;
    let first = json.get("data")?.as_array()?.first()?;
    for field in ["picture_xl", "picture_big", "picture_medium"] {
        if let Some(pic) = first.get(field).and_then(Value::as_str)
            && !pic.is_empty()
            && !pic.contains("/images/artist//")
        {
            return Some(pic.to_string());
        }
    }
    None
}

fn fetch_from_musicbrainz_wikidata(artist: &str, saw_online: &mut bool) -> Option<String> {
    let q = percent_encode(&format!("artist:\"{artist}\""));
    let search_url = format!("https://musicbrainz.org/ws/2/artist/?query={q}&fmt=json&limit=2");
    let data = curl_json(&search_url, saw_online)?;
    let mbid = data.get("artists")?.as_array()?.first()?.get("id")?.as_str()?;

    let rel_url = format!("https://musicbrainz.org/ws/2/artist/{mbid}?inc=url-rels&fmt=json");
    let detail = curl_json(&rel_url, saw_online)?;
    let rels = detail.get("relations")?.as_array()?;

    let mut wikidata_id = None;
    for rel in rels {
        let rtype = rel.get("type").and_then(Value::as_str).unwrap_or("");
        let res = rel
            .get("url")
            .and_then(|u| u.get("resource"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if rtype == "image" && is_good_photo_url(res) {
            return Some(res.to_string());
        }
        if rtype == "wikidata"
            && let Some(qid) = res.rsplit('/').next()
            && qid.starts_with('Q')
        {
            wikidata_id = Some(qid.to_string());
        }
    }

    let qid = wikidata_id?;
    let wd_url = format!("https://www.wikidata.org/wiki/Special:EntityData/{qid}.json");
    let wd = curl_json(&wd_url, saw_online)?;
    let file_name = wd
        .get("entities")?
        .get(&qid)?
        .get("claims")?
        .get("P18")?
        .as_array()?
        .first()?
        .get("mainsnak")?
        .get("datavalue")?
        .get("value")?
        .as_str()?;
    let encoded = percent_encode(&file_name.replace(' ', "_"));
    Some(format!(
        "https://commons.wikimedia.org/wiki/Special:FilePath/{encoded}?width=1280"
    ))
}

fn fetch_lastfm_artist_image(artist: &str, api_key: &str, saw_online: &mut bool) -> Option<String> {
    if api_key.is_empty() {
        return None;
    }
    let url = format!(
        "https://ws.audioscrobbler.com/2.0/?method=artist.getinfo&artist={}&api_key={}&format=json",
        percent_encode(artist),
        percent_encode(api_key)
    );
    let json = curl_json(&url, saw_online)?;
    let images = json.get("artist")?.get("image")?.as_array()?;
    images.iter().rev().find_map(|img| {
        let u = img.get("#text")?.as_str()?.trim();
        if !u.is_empty() && !u.contains("2a96cbd8b46e442fc41c2b86b821562f") && is_good_photo_url(u)
        {
            Some(u.to_string())
        } else {
            None
        }
    })
}

/// Streams up to 20 high-resolution artist photos into a dedicated offline folder and emits them
/// to `on_photo(path, is_artist_photo)` as soon as each becomes available.
pub fn resolve_artist_gallery<F>(
    artist_raw: &str,
    song_path: Option<&Path>,
    cover_fallback: Option<&Path>,
    roots: &[PathBuf],
    mut on_photo: F,
) where
    F: FnMut(PathBuf, bool),
{
    let mut seen_hashes = HashSet::new();
    let local = find_local_artist_photos(song_path);
    let mut emitted_total = 0usize;
    for p in local {
        if let Some(h) = hash_file_bytes(&p) {
            seen_hashes.insert(h);
        }
        on_photo(p, true);
        emitted_total += 1;
    }
    if emitted_total >= 8 {
        return;
    }

    let artist = primary_artist(artist_raw);
    if is_usable_name(&artist) {
        let sanitized = sanitize_dir_name(&artist);
        let lock = artist_fetch_lock(&sanitized);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());

        let rel_dir = Path::new("artists").join(&sanitized);
        let gallery_dir = artist_cache_dir(&artist);
        let _ = fs::create_dir_all(&gallery_dir);

        let done_marker = gallery_dir.join(FETCH_MARKER);
        let marker_exists = done_marker.is_file();

        // First emit already-cached unique photos from writable HDD mirror or local cache.
        // Without `.fetched-v3`, skip legacy slots so non-music (e.g. footballer/bus) images get replaced.
        let mut emitted = HashSet::new();
        let mut used_slots = [false; MAX_GALLERY_PHOTOS];
        let mut cached_unique = 0usize;
        if marker_exists {
            for root in roots {
                let mirror = root.join(".neotv-meta").join("music").join(&rel_dir);
                for (i, slot_used) in used_slots.iter_mut().enumerate() {
                    let fname = format!("{i:02}.img");
                    let p = mirror.join(&fname);
                    if p.is_file() && emitted.insert(fname) {
                        *slot_used = true;
                        if hash_file_bytes(&p).is_some_and(|h| seen_hashes.insert(h)) {
                            on_photo(p, true);
                            cached_unique += 1;
                            emitted_total += 1;
                        }
                    }
                }
            }
            for (i, slot_used) in used_slots.iter_mut().enumerate() {
                let fname = format!("{i:02}.img");
                let p = gallery_dir.join(&fname);
                if p.is_file() && emitted.insert(fname) {
                    *slot_used = true;
                    if hash_file_bytes(&p).is_some_and(|h| seen_hashes.insert(h)) {
                        on_photo(p, true);
                        cached_unique += 1;
                        emitted_total += 1;
                    }
                }
            }
        }

        if cached_unique >= 14 {
            return;
        }

        let recently_fetched = fs::metadata(&done_marker)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age < Duration::from_secs(MISS_TTL_SECS));

        if !recently_fetched {
            let cfg = load_config();
            let mut saw_online = false;
            let mut wikimedia_errored = false;
            let mut seen_urls = HashSet::new();
            let mut candidates = Vec::new();
            let push_unique = |u: String, seen: &mut HashSet<String>, out: &mut Vec<String>| {
                if seen.insert(u.clone()) {
                    out.push(u);
                }
            };

            for u in fetch_from_theaudiodb(&artist, &mut saw_online) {
                push_unique(u, &mut seen_urls, &mut candidates);
            }
            if let Some(u) = fetch_lastfm_artist_image(&artist, &cfg.lastfm_api_key, &mut saw_online) {
                push_unique(u, &mut seen_urls, &mut candidates);
            }
            if let Some(u) = fetch_from_deezer(&artist, &mut saw_online) {
                push_unique(u, &mut seen_urls, &mut candidates);
            }
            for u in fetch_from_wikipedia(&artist, &mut saw_online) {
                push_unique(u, &mut seen_urls, &mut candidates);
            }
            for u in fetch_from_wikimedia_commons(&artist, &mut saw_online, &mut wikimedia_errored) {
                push_unique(u, &mut seen_urls, &mut candidates);
            }
            if candidates.len() < 14
                && let Some(u) = fetch_from_musicbrainz_wikidata(&artist, &mut saw_online)
            {
                push_unique(u, &mut seen_urls, &mut candidates);
            }

            if !marker_exists && !candidates.is_empty() {
                for i in 0..MAX_GALLERY_PHOTOS {
                    let old = gallery_dir.join(format!("{i:02}.img"));
                    if old.is_file() {
                        let _ = fs::remove_file(old);
                    }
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
                let dest = gallery_dir.join(format!("{next_slot:02}.img"));
                if curl_download_unique(&img_url, &dest, &mut seen_hashes) {
                    mirror_to_writable_root(roots, &rel_dir, &dest);
                    on_photo(dest, true);
                    used_slots[next_slot] = true;
                    next_slot += 1;
                    cached_unique += 1;
                    emitted_total += 1;
                }
            }

            if saw_online && (cached_unique >= 4 || !wikimedia_errored) {
                let _ = fs::write(&done_marker, b"ok");
            }
            if emitted_total > 0 {
                return;
            }
        } else if emitted_total > 0 {
            return;
        }
    }

    if emitted_total == 0
        && let Some(p) = cover_fallback.filter(|p| p.is_file())
    {
        on_photo(p.to_path_buf(), false);
    }
}

/// Fetches album genre, year, and cover art from MusicBrainz + Cover Art Archive and/or Last.fm,
/// persisting into a dedicated album folder for offline use. Returns `true` when new data was saved.
pub fn fetch_album_metadata(
    artist_raw: &str,
    album_raw: &str,
    need_cover: bool,
    roots: &[PathBuf],
    cfg: &MetadataConfig,
) -> bool {
    let artist = primary_artist(artist_raw);
    let album = album_raw.trim();
    if !is_usable_name(&artist) || !is_usable_name(album) {
        return false;
    }

    let folder = format!("{} - {}", sanitize_dir_name(&artist), sanitize_dir_name(album));
    let rel_dir = Path::new("albums").join(&folder);
    let dir = album_cache_dir(&artist, album);
    let _ = fs::create_dir_all(&dir);
    let marker = dir.join(".fetched-v1");
    let cover_dest = dir.join("cover.jpg");
    let meta_dest = dir.join("meta.json");

    let already_done = fs::metadata(&marker)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age < Duration::from_secs(MISS_TTL_SECS * 14));
    if already_done && (!need_cover || cover_dest.is_file()) {
        return false;
    }

    let mut saw_online = false;
    let mut genre: Option<String> = None;
    let mut year: Option<u32> = None;
    let mut cover_saved = cover_dest.is_file();
    let mut source = String::new();

    let use_lastfm = !cfg.lastfm_api_key.is_empty()
        && matches!(cfg.music_source.as_str(), "auto" | "lastfm");
    let use_mb = matches!(cfg.music_source.as_str(), "auto" | "musicbrainz");

    if use_lastfm {
        let url = format!(
            "https://ws.audioscrobbler.com/2.0/?method=album.getinfo&api_key={}&artist={}&album={}&format=json",
            percent_encode(&cfg.lastfm_api_key),
            percent_encode(&artist),
            percent_encode(album)
        );
        if let Some(json) = curl_json(&url, &mut saw_online)
            && let Some(alb) = json.get("album")
        {
            if let Some(tags) = alb
                .get("tags")
                .and_then(|t| t.get("tag"))
                .and_then(Value::as_array)
                && let Some(name) = tags.first().and_then(|t| t.get("name")).and_then(Value::as_str)
            {
                let g = name.trim();
                if !g.is_empty() {
                    genre = Some(g.to_string());
                    source = "lastfm".to_string();
                }
            }
            if need_cover
                && !cover_saved
                && let Some(imgs) = alb.get("image").and_then(Value::as_array)
                && let Some(img_url) = imgs.iter().rev().find_map(|img| {
                    let u = img.get("#text")?.as_str()?.trim();
                    if u.starts_with("http") {
                        Some(u.to_string())
                    } else {
                        None
                    }
                })
                && curl_download(&img_url, &cover_dest)
            {
                mirror_to_writable_root(roots, &rel_dir, &cover_dest);
                cover_saved = true;
            }
        }
    }

    if use_mb && (genre.is_none() || year.is_none() || (need_cover && !cover_saved)) {
        let query = percent_encode(&format!("releasegroup:\"{album}\" AND artist:\"{artist}\""));
        let url = format!(
            "https://musicbrainz.org/ws/2/release-group/?query={query}&fmt=json&limit=1"
        );
        if let Some(json) = curl_json(&url, &mut saw_online)
            && let Some(first) = json
                .get("release-groups")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
        {
            if year.is_none()
                && let Some(date) = first.get("first-release-date").and_then(Value::as_str)
                && date.len() >= 4
                && let Ok(y) = date[..4].parse::<u32>()
            {
                year = Some(y);
                if source.is_empty() {
                    source = "musicbrainz".to_string();
                }
            }
            if genre.is_none()
                && let Some(tags) = first.get("tags").and_then(Value::as_array)
                && let Some(name) = tags.first().and_then(|t| t.get("name")).and_then(Value::as_str)
            {
                let g = name.trim();
                if !g.is_empty() {
                    genre = Some(g.to_string());
                    if source.is_empty() {
                        source = "musicbrainz".to_string();
                    }
                }
            }
            if need_cover
                && !cover_saved
                && let Some(mbid) = first.get("id").and_then(Value::as_str)
            {
                let caa_url = format!("https://coverartarchive.org/release-group/{mbid}/front-500");
                if curl_download(&caa_url, &cover_dest) {
                    mirror_to_writable_root(roots, &rel_dir, &cover_dest);
                    cover_saved = true;
                }
            }
        }
    }

    let mut changed = cover_saved;
    if genre.is_some() || year.is_some() {
        let payload = json!({
            "artist": artist,
            "album": album,
            "genre": genre,
            "year": year,
            "source": source,
        });
        if fs::write(&meta_dest, payload.to_string()).is_ok() {
            mirror_to_writable_root(roots, &rel_dir, &meta_dest);
            changed = true;
        }
    }
    if saw_online {
        let _ = fs::write(&marker, b"ok");
    }
    changed
}
