//! Lightweight pure-Rust audio tag & embedded cover art reader (ID3v2 + FLAC).
//! Falls back gracefully to folder/filename conventions when tags are missing.

use std::collections::hash_map::DefaultHasher;
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone)]
pub struct AudioTags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub genre: Option<String>,
    pub year: Option<u32>,
    pub track_number: Option<u32>,
}

pub fn read_tags_and_cover(path: &Path, cache_dir: &Path, need_cover: bool) -> (AudioTags, Option<PathBuf>) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "mp3" => read_id3v2(path, cache_dir, need_cover),
        "flac" => read_flac(path, cache_dir, need_cover),
        _ => (AudioTags::default(), None),
    }
}

fn clean_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_year(raw: &str) -> Option<u32> {
    let digits: String = raw.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 4 {
        digits[..4].parse::<u32>().ok().filter(|&y| (1900..=2100).contains(&y))
    } else {
        None
    }
}

fn parse_track_no(raw: &str) -> Option<u32> {
    let part = raw.split('/').next().unwrap_or(raw).trim();
    part.parse::<u32>().ok().filter(|&n| n > 0 && n < 10_000)
}

fn cache_cover_bytes(path: &Path, cache_dir: &Path, mime: &str, data: &[u8]) -> Option<PathBuf> {
    if data.len() < 128 {
        return None;
    }
    let ext = if mime.contains("png") || data.starts_with(b"\x89PNG") {
        "png"
    } else if mime.contains("webp") {
        "webp"
    } else {
        "jpg"
    };
    let mut hasher = DefaultHasher::new();
    path.parent().unwrap_or(path).hash(&mut hasher);
    data.len().hash(&mut hasher);
    let out = cache_dir.join(format!("{:016x}.{ext}", hasher.finish()));
    if !out.is_file() {
        let _ = fs::create_dir_all(cache_dir);
        if fs::write(&out, data).is_err() {
            return None;
        }
    }
    Some(out)
}

fn decode_id3_text(data: &[u8]) -> Option<String> {
    if data.is_empty() {
        return None;
    }
    let enc = data[0];
    let payload = &data[1..];
    let s = match enc {
        0 => {
            // ISO-8859-1
            payload.iter().map(|&b| b as char).collect::<String>()
        }
        1 => {
            // UTF-16 with BOM
            if payload.len() < 2 {
                return None;
            }
            let (le, body) = if payload[0] == 0xFF && payload[1] == 0xFE {
                (true, &payload[2..])
            } else if payload[0] == 0xFE && payload[1] == 0xFF {
                (false, &payload[2..])
            } else {
                (true, payload)
            };
            let u16s: Vec<u16> = body
                .chunks_exact(2)
                .map(|c| {
                    if le {
                        u16::from_le_bytes([c[0], c[1]])
                    } else {
                        u16::from_be_bytes([c[0], c[1]])
                    }
                })
                .take_while(|&w| w != 0)
                .collect();
            String::from_utf16_lossy(&u16s)
        }
        2 => {
            // UTF-16BE without BOM
            let u16s: Vec<u16> = payload
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .take_while(|&w| w != 0)
                .collect();
            String::from_utf16_lossy(&u16s)
        }
        3 => String::from_utf8_lossy(payload).into_owned(),
        _ => String::from_utf8_lossy(payload).into_owned(),
    };
    clean_text(&s)
}

fn synchsafe_to_u32(b: [u8; 4]) -> u32 {
    ((b[0] as u32 & 0x7f) << 21)
        | ((b[1] as u32 & 0x7f) << 14)
        | ((b[2] as u32 & 0x7f) << 7)
        | (b[3] as u32 & 0x7f)
}

fn read_id3v2(path: &Path, cache_dir: &Path, need_cover: bool) -> (AudioTags, Option<PathBuf>) {
    let mut tags = AudioTags::default();
    let mut cover = None;
    let Ok(mut f) = File::open(path) else {
        return (tags, None);
    };

    let mut header = [0u8; 10];
    if f.read_exact(&mut header).is_err() || &header[0..3] != b"ID3" {
        return (tags, None);
    }
    let version = header[3];
    if version != 3 && version != 4 {
        return (tags, None);
    }
    let flags = header[5];
    let tag_size = synchsafe_to_u32([header[6], header[7], header[8], header[9]]) as usize;
    // Cap header read to avoid allocating huge buffers on malformed files.
    let read_cap = if need_cover { 8 * 1024 * 1024 } else { 256 * 1024 };
    let to_read = tag_size.min(read_cap);
    let mut buf = vec![0u8; to_read];
    let n = f.read(&mut buf).unwrap_or(0);
    buf.truncate(n);

    let mut pos = 0usize;
    if (flags & 0x40) != 0 && buf.len() >= 4 {
        let ext_len = if version == 4 {
            synchsafe_to_u32([buf[0], buf[1], buf[2], buf[3]]) as usize
        } else {
            u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize + 4
        };
        pos = pos.saturating_add(ext_len).min(buf.len());
    }

    while pos + 10 <= buf.len() {
        let frame_id = &buf[pos..pos + 4];
        if frame_id[0] == 0 {
            break;
        }
        let frame_size = if version == 4 {
            synchsafe_to_u32([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]]) as usize
        } else {
            u32::from_be_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]]) as usize
        };
        pos += 10;
        if frame_size == 0 || pos + frame_size > buf.len() {
            break;
        }
        let body = &buf[pos..pos + frame_size];
        pos += frame_size;

        match frame_id {
            b"TIT2" => tags.title = decode_id3_text(body),
            b"TPE1" => tags.artist = decode_id3_text(body),
            b"TPE2" => tags.album_artist = decode_id3_text(body),
            b"TALB" => tags.album = decode_id3_text(body),
            b"TCON" => {
                tags.genre = decode_id3_text(body).map(|g| {
                    // Strip leading numeric ID3v1 genre code like "(17)Rock".
                    if g.starts_with('(')
                        && let Some(end) = g.find(')')
                    {
                        let rest = g[end + 1..].trim();
                        if !rest.is_empty() {
                            return rest.to_string();
                        }
                    }
                    g
                });
            }
            b"TYER" | b"TDRC" => {
                if tags.year.is_none()
                    && let Some(text) = decode_id3_text(body)
                {
                    tags.year = parse_year(&text);
                }
            }
            b"TRCK" => {
                if let Some(text) = decode_id3_text(body) {
                    tags.track_number = parse_track_no(&text);
                }
            }
            b"APIC" if need_cover && cover.is_none() && body.len() > 16 => {
                let enc = body[0];
                let mut i = 1;
                while i < body.len() && body[i] != 0 {
                    i += 1;
                }
                let mime = String::from_utf8_lossy(&body[1..i]).to_ascii_lowercase();
                i += 2; // null terminator + picture type byte
                if enc == 1 || enc == 2 {
                    while i + 1 < body.len() && !(body[i] == 0 && body[i + 1] == 0) {
                        i += 2;
                    }
                    i += 2;
                } else {
                    while i < body.len() && body[i] != 0 {
                        i += 1;
                    }
                    i += 1;
                }
                if i < body.len() {
                    cover = cache_cover_bytes(path, cache_dir, &mime, &body[i..]);
                }
            }
            _ => {}
        }
    }

    (tags, cover)
}

fn read_flac(path: &Path, cache_dir: &Path, need_cover: bool) -> (AudioTags, Option<PathBuf>) {
    let mut tags = AudioTags::default();
    let mut cover = None;
    let Ok(mut f) = File::open(path) else {
        return (tags, None);
    };

    let mut magic = [0u8; 4];
    if f.read_exact(&mut magic).is_err() || &magic != b"fLaC" {
        return (tags, None);
    }

    loop {
        let mut hdr = [0u8; 4];
        if f.read_exact(&mut hdr).is_err() {
            break;
        }
        let is_last = (hdr[0] & 0x80) != 0;
        let block_type = hdr[0] & 0x7f;
        let len = ((hdr[1] as usize) << 16) | ((hdr[2] as usize) << 8) | (hdr[3] as usize);

        if block_type == 4 && len <= 512 * 1024 {
            let mut body = vec![0u8; len];
            if f.read_exact(&mut body).is_ok() {
                parse_vorbis_comment(&body, &mut tags);
            }
        } else if block_type == 6 && need_cover && cover.is_none() && len <= 8 * 1024 * 1024 {
            let mut body = vec![0u8; len];
            if f.read_exact(&mut body).is_ok() {
                cover = parse_flac_picture(path, cache_dir, &body);
            }
        } else if f.seek(SeekFrom::Current(len as i64)).is_err() {
            break;
        }

        if is_last {
            break;
        }
    }

    (tags, cover)
}

fn parse_vorbis_comment(body: &[u8], tags: &mut AudioTags) {
    let mut pos = 0usize;
    if body.len() < 8 {
        return;
    }
    let vendor_len = u32::from_le_bytes([body[0], body[1], body[2], body[3]]) as usize;
    pos = pos.saturating_add(4 + vendor_len);
    if pos + 4 > body.len() {
        return;
    }
    let count = u32::from_le_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]) as usize;
    pos += 4;
    for _ in 0..count {
        if pos + 4 > body.len() {
            break;
        }
        let entry_len =
            u32::from_le_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]) as usize;
        pos += 4;
        if pos + entry_len > body.len() {
            break;
        }
        let s = String::from_utf8_lossy(&body[pos..pos + entry_len]);
        pos += entry_len;
        let Some((k, v)) = s.split_once('=') else {
            continue;
        };
        let val = match clean_text(v) {
            Some(x) => x,
            None => continue,
        };
        match k.to_ascii_uppercase().as_str() {
            "TITLE" => tags.title = Some(val),
            "ARTIST" => tags.artist = Some(val),
            "ALBUMARTIST" => tags.album_artist = Some(val),
            "ALBUM" => tags.album = Some(val),
            "GENRE" => tags.genre = Some(val),
            "DATE" | "YEAR" if tags.year.is_none() => tags.year = parse_year(&val),
            "TRACKNUMBER" => tags.track_number = parse_track_no(&val),
            _ => {}
        }
    }
}

fn parse_flac_picture(path: &Path, cache_dir: &Path, body: &[u8]) -> Option<PathBuf> {
    let mut pos = 4usize; // skip picture type
    if pos + 4 > body.len() {
        return None;
    }
    let mime_len = u32::from_be_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]) as usize;
    pos += 4;
    if pos + mime_len + 4 > body.len() {
        return None;
    }
    let mime = String::from_utf8_lossy(&body[pos..pos + mime_len]).to_ascii_lowercase();
    pos += mime_len;
    let desc_len = u32::from_be_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]) as usize;
    pos += 4;
    pos = pos.saturating_add(desc_len + 16); // skip width, height, depth, colors
    if pos + 4 > body.len() {
        return None;
    }
    let data_len = u32::from_be_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]) as usize;
    pos += 4;
    if pos + data_len > body.len() {
        return None;
    }
    cache_cover_bytes(path, cache_dir, &mime, &body[pos..pos + data_len])
}
