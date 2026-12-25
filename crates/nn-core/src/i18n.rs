//! Unified cross-platform internationalization (i18n) core:
//! - Primary language: English (`en`), with full support for Simplified Chinese (`zh-CN`),
//!   Russian (`ru`), and French (`fr`);
//! - Defaults to `Auto` (follows the host OS locale, falling back cleanly to English);
//! - Persists user overrides in `<data_dir>/language.txt`.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// User-selected language preference (`Auto` follows system locale).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LanguagePref {
    #[default]
    Auto,
    En,
    ZhCn,
    Ru,
    Fr,
}

/// Concrete resolved UI language (English is the primary default fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ResolvedLanguage {
    #[default]
    En,
    ZhCn,
    Ru,
    Fr,
}

impl LanguagePref {
    pub fn code(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::En => "en",
            Self::ZhCn => "zh-CN",
            Self::Ru => "ru",
            Self::Fr => "fr",
        }
    }

    pub fn from_code(raw: &str) -> Self {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() || lower == "auto" || lower == "system" {
            Self::Auto
        } else if lower.starts_with("zh") {
            Self::ZhCn
        } else if lower.starts_with("ru") {
            Self::Ru
        } else if lower.starts_with("fr") {
            Self::Fr
        } else if lower.starts_with("en") {
            Self::En
        } else {
            Self::Auto
        }
    }

    pub fn resolve(self, system_locale_hint: Option<&str>) -> ResolvedLanguage {
        match self {
            Self::Auto => system_locale_hint
                .and_then(parse_locale_tag)
                .unwrap_or_else(detect_system_language),
            Self::En => ResolvedLanguage::En,
            Self::ZhCn => ResolvedLanguage::ZhCn,
            Self::Ru => ResolvedLanguage::Ru,
            Self::Fr => ResolvedLanguage::Fr,
        }
    }
}

impl ResolvedLanguage {
    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhCn => "zh-CN",
            Self::Ru => "ru",
            Self::Fr => "fr",
        }
    }

    pub fn native_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::ZhCn => "简体中文",
            Self::Ru => "Русский",
            Self::Fr => "Français",
        }
    }
}

/// Parses a BCP-47 / POSIX locale tag (e.g. `zh_CN.UTF-8`, `fr-CA`, `ru-RU`, `en-US`).
pub fn parse_locale_tag(tag: &str) -> Option<ResolvedLanguage> {
    let norm = tag.trim().to_ascii_lowercase();
    if norm.is_empty() || norm == "c" || norm == "posix" {
        return None;
    }
    let primary = norm
        .split(['-', '_', '.', '@'])
        .next()
        .unwrap_or("");
    match primary {
        "en" => Some(ResolvedLanguage::En),
        "zh" => Some(ResolvedLanguage::ZhCn),
        "ru" => Some(ResolvedLanguage::Ru),
        "fr" => Some(ResolvedLanguage::Fr),
        _ => None,
    }
}

/// Detects the current system language from standard locale environment variables,
/// falling back to English (`ResolvedLanguage::En`) when unsupported or unset.
pub fn detect_system_language() -> ResolvedLanguage {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
        if let Ok(val) = std::env::var(var) {
            for candidate in val.split(':') {
                if let Some(lang) = parse_locale_tag(candidate) {
                    return lang;
                }
            }
        }
    }
    ResolvedLanguage::En
}

pub fn load_language_pref(data_dir: &Path) -> LanguagePref {
    let path = data_dir.join("language.txt");
    match fs::read_to_string(path) {
        Ok(s) => LanguagePref::from_code(&s),
        Err(_) => LanguagePref::Auto,
    }
}

pub fn save_language_pref(data_dir: &Path, pref: LanguagePref) -> Result<()> {
    fs::create_dir_all(data_dir)?;
    fs::write(data_dir.join("language.txt"), pref.code())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_system_locales_and_falls_back_to_english() {
        assert_eq!(parse_locale_tag("en_US.UTF-8"), Some(ResolvedLanguage::En));
        assert_eq!(parse_locale_tag("zh-Hans-CN"), Some(ResolvedLanguage::ZhCn));
        assert_eq!(parse_locale_tag("ru_RU.UTF-8"), Some(ResolvedLanguage::Ru));
        assert_eq!(parse_locale_tag("fr-FR"), Some(ResolvedLanguage::Fr));
        assert_eq!(parse_locale_tag("ja-JP"), None);

        assert_eq!(LanguagePref::Auto.resolve(Some("ru-RU")), ResolvedLanguage::Ru);
        assert_eq!(LanguagePref::Auto.resolve(Some("fr-CA")), ResolvedLanguage::Fr);
        assert_eq!(LanguagePref::Auto.resolve(Some("zh-CN")), ResolvedLanguage::ZhCn);
        assert_eq!(LanguagePref::Fr.resolve(Some("zh-CN")), ResolvedLanguage::Fr);
        assert_eq!(LanguagePref::En.resolve(Some("ru-RU")), ResolvedLanguage::En);
    }

    #[test]
    fn persists_and_reloads_language_preference() {
        let dir = std::env::temp_dir().join(format!("nn-i18n-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(load_language_pref(&dir), LanguagePref::Auto);
        save_language_pref(&dir, LanguagePref::Ru).unwrap();
        assert_eq!(load_language_pref(&dir), LanguagePref::Ru);
        save_language_pref(&dir, LanguagePref::Fr).unwrap();
        assert_eq!(load_language_pref(&dir), LanguagePref::Fr);
        let _ = fs::remove_dir_all(&dir);
    }
}
