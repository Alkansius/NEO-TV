//! Shared 5-language localization helper (`en`, `uk`, `pl`, `de`, `fr`) for NeoTV apps.
//! Detects active language from `LC_ALL` / `LC_MESSAGES` / `LANGUAGE` / `LANG`, falling back
//! to `~/.config/neotv/locale.env` when session environment variables are unset or `C`/`POSIX`.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    En,
    Uk,
    Pl,
    De,
    Fr,
}

static ACTIVE_LANG: OnceLock<Lang> = OnceLock::new();

pub fn current_lang() -> Lang {
    *ACTIVE_LANG.get_or_init(detect_lang)
}

fn parse_lang_code(raw: &str) -> Option<Lang> {
    let clean = raw.trim().trim_matches('"').trim_matches('\'');
    if clean.is_empty() || clean == "C" || clean == "POSIX" {
        return None;
    }
    let first = clean.split(':').next().unwrap_or(clean);
    let code = first
        .split(['_', '-', '.', '@'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    Some(match code.as_str() {
        "uk" | "ua" => Lang::Uk,
        "pl" => Lang::Pl,
        "de" => Lang::De,
        "fr" => Lang::Fr,
        _ => Lang::En,
    })
}

pub fn locale_env_path() -> PathBuf {
    let cfg = env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = env::var("HOME")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "/tmp".to_string());
            PathBuf::from(home).join(".config")
        });
    cfg.join("neotv").join("locale.env")
}

fn read_locale_from_file() -> Option<Lang> {
    let raw = fs::read_to_string(locale_env_path()).ok()?;
    let mut fallback_lang = None;
    for line in raw.lines() {
        let trimmed = line.trim().strip_prefix("export ").unwrap_or(line.trim()).trim();
        if let Some(val) = trimmed.strip_prefix("LC_ALL=")
            && let Some(lang) = parse_lang_code(val)
        {
            return Some(lang);
        }
        if let Some(val) = trimmed.strip_prefix("LANG=")
            && let Some(lang) = parse_lang_code(val)
        {
            fallback_lang = Some(lang);
        }
    }
    fallback_lang
}

fn detect_lang() -> Lang {
    for var in ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"] {
        if let Ok(raw) = env::var(var)
            && let Some(lang) = parse_lang_code(&raw)
        {
            return lang;
        }
    }
    read_locale_from_file().unwrap_or(Lang::En)
}

/// Select the localized string for `lang`.
pub fn pick<'a>(
    lang: Lang,
    en: &'a str,
    uk: &'a str,
    pl: &'a str,
    de: &'a str,
    fr: &'a str,
) -> &'a str {
    match lang {
        Lang::En => en,
        Lang::Uk => uk,
        Lang::Pl => pl,
        Lang::De => de,
        Lang::Fr => fr,
    }
}
