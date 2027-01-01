//! Shared OS/environment locale detection helpers used across `ziplark-core`
//! (shell integration) and `ziplyn-desktop` (UI i18n).

/// Coarse UI/menu language supported by Ziplyn (Simplified Chinese or English).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SystemLocale {
    #[default]
    En,
    Zh,
}

fn primary_subtag(tag: &str) -> &str {
    tag.trim().split(['-', '_', '.', '@']).next().unwrap_or("")
}

fn is_posix_c_locale(tag: &str) -> bool {
    let primary = primary_subtag(tag);
    primary.eq_ignore_ascii_case("c") || primary.eq_ignore_ascii_case("posix")
}

/// Parse a single BCP-47 (`zh-Hans-CN`, `en-US`) or POSIX (`zh_CN.UTF-8`)
/// locale identifier into a supported [`SystemLocale`].
///
/// Unrecognized or unsupported languages (such as `ja-JP`, `fr_FR.UTF-8`, or
/// `C`/`POSIX`) return `None`.
pub fn parse_locale_tag(tag: &str) -> Option<SystemLocale> {
    let primary = primary_subtag(tag);
    if primary.eq_ignore_ascii_case("zh") {
        Some(SystemLocale::Zh)
    } else if primary.eq_ignore_ascii_case("en") {
        Some(SystemLocale::En)
    } else {
        None
    }
}

/// Pick the highest-priority supported locale from an ordered preference list
/// such as Windows `GetUserPreferredUILanguages` or macOS `NSLocale.preferredLanguages`.
///
/// Returns `None` when none of the entries match a supported locale (callers
/// default to English).
pub fn match_preferred_languages<I, S>(langs: I) -> Option<SystemLocale>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    langs
        .into_iter()
        .find_map(|tag| parse_locale_tag(tag.as_ref()))
}

/// Resolve a locale from POSIX / GNU gettext environment variables.
///
/// Precedence rules:
/// 1. Effective POSIX locale is the first non-empty value among `LC_ALL`,
///    `LC_MESSAGES`, and `LANG`.
/// 2. If the effective POSIX locale is `C` or `POSIX` (including `C.UTF-8`),
///    returns `Some(SystemLocale::En)` immediately and ignores `LANGUAGE`.
/// 3. Otherwise, if `LANGUAGE` contains at least one non-empty colon-separated
///    entry, scans it in order (`C`/`POSIX` -> `Some(En)`, first supported tag
///    wins, unmatched non-empty list -> `None`).
///    - **Unset `LC_ALL`/`LC_MESSAGES`/`LANG` semantics**: when all three POSIX
///      variables are unset or empty, an explicit non-empty `LANGUAGE` value is
///      still honored (rather than treating unset as `C`) so minimal desktop or
///      container sessions that export only `LANGUAGE` still match as expected.
///      Explicit `LC_ALL=C` / `LC_MESSAGES=POSIX` / `LANG=C` continues to force
///      English and suppress `LANGUAGE`.
/// 4. Otherwise parses the effective POSIX locale tag (returning `None` when
///    unset or unsupported so callers fall back to English).
pub fn from_posix_env<F>(get_var: F) -> Option<SystemLocale>
where
    F: Fn(&str) -> Option<String>,
{
    let non_empty = |key: &str| {
        get_var(key)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };

    let effective = non_empty("LC_ALL")
        .or_else(|| non_empty("LC_MESSAGES"))
        .or_else(|| non_empty("LANG"));

    if let Some(locale) = effective.as_deref() {
        if is_posix_c_locale(locale) {
            return Some(SystemLocale::En);
        }
    }

    if let Some(language_list) = non_empty("LANGUAGE") {
        let mut saw_entry = false;
        for entry in language_list
            .split(':')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            saw_entry = true;
            if is_posix_c_locale(entry) {
                return Some(SystemLocale::En);
            }
            if let Some(lang) = parse_locale_tag(entry) {
                return Some(lang);
            }
        }
        if saw_entry {
            return None;
        }
    }

    effective.as_deref().and_then(parse_locale_tag)
}

/// Parse a Windows double-NUL-terminated UTF-16 multi-string (`REG_MULTI_SZ` /
/// `GetUserPreferredUILanguages` buffer) into individual BCP-47 language tags.
pub fn parse_utf16_multi_sz(buf: &[u16]) -> Vec<String> {
    let mut out = Vec::new();
    for slice in buf.split(|&unit| unit == 0) {
        if slice.is_empty() {
            break;
        }
        out.push(String::from_utf16_lossy(slice));
    }
    out
}

/// Parse the text output of macOS `defaults read -g AppleLanguages` into an
/// ordered list of BCP-47 language tags.
pub fn parse_apple_languages_output(raw: &str) -> Vec<String> {
    raw.lines()
        .map(|line| {
            line.trim()
                .trim_matches(|c: char| matches!(c, '(' | ')' | ',' | '"' | '\''))
                .trim()
        })
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// Query Windows preferred UI languages via `GetUserPreferredUILanguages(MUI_LANGUAGE_NAME)`.
#[cfg(windows)]
pub fn detect_windows_preferred_languages() -> Vec<String> {
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};

    let mut num_langs = 0u32;
    let mut buf_len = 0u32;
    let ok = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut num_langs,
            std::ptr::null_mut(),
            &mut buf_len,
        )
    };
    if ok == 0 || buf_len == 0 {
        return Vec::new();
    }

    let mut buf = vec![0u16; buf_len as usize];
    let ok = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut num_langs,
            buf.as_mut_ptr(),
            &mut buf_len,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    let used = (buf_len as usize).min(buf.len());
    parse_utf16_multi_sz(&buf[..used])
}

/// Detect the active Windows UI locale by checking `GetUserPreferredUILanguages`
/// first and falling back to `GetUserDefaultUILanguage()`. Unmatched languages
/// default to [`SystemLocale::En`].
#[cfg(windows)]
pub fn detect_windows_locale() -> SystemLocale {
    let preferred = detect_windows_preferred_languages();
    if !preferred.is_empty() {
        return match_preferred_languages(&preferred).unwrap_or(SystemLocale::En);
    }
    // PRIMARYLANGID == LANG_CHINESE (0x04); all other unmatched languages default to English.
    let lang_id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    if (lang_id & 0x3ff) == 4 {
        SystemLocale::Zh
    } else {
        SystemLocale::En
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bcp47_and_posix_locale_tags() {
        for zh in [
            "zh",
            "zh-Hans",
            "zh-Hans-CN",
            "zh-Hant-TW",
            "zh-Hant-HK",
            "zh_CN.UTF-8",
            "zh_TW.UTF-8",
            "ZH_SG@euro",
        ] {
            assert_eq!(parse_locale_tag(zh), Some(SystemLocale::Zh), "tag: {zh}");
        }
        for en in ["en", "en-US", "en-CN", "en_GB.UTF-8", "EN_US"] {
            assert_eq!(parse_locale_tag(en), Some(SystemLocale::En), "tag: {en}");
        }
        for other in [
            "",
            "   ",
            "C",
            "POSIX",
            "C.UTF-8",
            "ja-JP",
            "fr_FR.UTF-8",
            "de",
        ] {
            assert_eq!(parse_locale_tag(other), None, "tag: {other}");
        }
    }

    #[test]
    fn preferred_languages_respects_user_order() {
        assert_eq!(
            match_preferred_languages(["zh-Hans-CN", "en-CN"]),
            Some(SystemLocale::Zh)
        );
        assert_eq!(
            match_preferred_languages(["zh-Hant-TW", "en-US"]),
            Some(SystemLocale::Zh)
        );
        assert_eq!(
            match_preferred_languages(["en-US", "zh-Hans-CN"]),
            Some(SystemLocale::En)
        );
        assert_eq!(
            match_preferred_languages(["ja-JP", "zh-Hans-JP", "en-JP"]),
            Some(SystemLocale::Zh)
        );
        assert_eq!(
            match_preferred_languages(["ja-JP", "en-JP", "zh-Hans-JP"]),
            Some(SystemLocale::En)
        );
        assert_eq!(match_preferred_languages(["ja-JP", "fr-FR"]), None);
        assert_eq!(match_preferred_languages(Vec::<&str>::new()), None);
    }

    #[test]
    fn posix_env_precedence_and_unset_posix_language_semantics() {
        let lookup = |pairs: &[(&str, &str)]| {
            let map: Vec<(String, String)> = pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect();
            move |key: &str| map.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
        };

        // LC_ALL overrides LANG even when LC_ALL is English or unsupported.
        assert_eq!(
            from_posix_env(lookup(&[
                ("LC_ALL", "en_US.UTF-8"),
                ("LANG", "zh_CN.UTF-8")
            ])),
            Some(SystemLocale::En)
        );
        assert_eq!(
            from_posix_env(lookup(&[
                ("LC_ALL", "ja_JP.UTF-8"),
                ("LANG", "zh_CN.UTF-8")
            ])),
            None
        );

        // Empty LC_ALL is ignored; LC_MESSAGES overrides LANG.
        assert_eq!(
            from_posix_env(lookup(&[
                ("LC_ALL", ""),
                ("LC_MESSAGES", "zh_CN.UTF-8"),
                ("LANG", "en_US.UTF-8"),
            ])),
            Some(SystemLocale::Zh)
        );

        // Explicit C / POSIX locale forces English and ignores LANGUAGE.
        assert_eq!(
            from_posix_env(lookup(&[
                ("LC_ALL", "C.UTF-8"),
                ("LANGUAGE", "zh_CN:zh"),
                ("LANG", "zh_CN.UTF-8"),
            ])),
            Some(SystemLocale::En)
        );
        assert_eq!(
            from_posix_env(lookup(&[("LANG", "POSIX"), ("LANGUAGE", "zh_CN")])),
            Some(SystemLocale::En)
        );

        // Explicit LANGUAGE is honored even when LC_ALL, LC_MESSAGES, and LANG are all unset.
        assert_eq!(
            from_posix_env(lookup(&[("LANGUAGE", "zh_CN:en_US")])),
            Some(SystemLocale::Zh)
        );
        assert_eq!(
            from_posix_env(lookup(&[("LANGUAGE", "en_US:zh_CN")])),
            Some(SystemLocale::En)
        );
        assert_eq!(
            from_posix_env(lookup(&[("LANGUAGE", "C:zh_CN")])),
            Some(SystemLocale::En)
        );
        assert_eq!(from_posix_env(lookup(&[("LANGUAGE", "ja_JP:fr_FR")])), None);

        // LANGUAGE priority list overrides non-C LANG.
        assert_eq!(
            from_posix_env(lookup(&[
                ("LANG", "en_US.UTF-8"),
                ("LANGUAGE", "ja_JP:zh_CN:en_US"),
            ])),
            Some(SystemLocale::Zh)
        );
        assert_eq!(
            from_posix_env(lookup(&[
                ("LANG", "zh_CN.UTF-8"),
                ("LANGUAGE", "en_US:zh_CN"),
            ])),
            Some(SystemLocale::En)
        );
        assert_eq!(
            from_posix_env(lookup(&[
                ("LANG", "zh_CN.UTF-8"),
                ("LANGUAGE", "ja_JP:fr_FR"),
            ])),
            None
        );

        // Empty / colon-only LANGUAGE falls back to effective POSIX locale.
        assert_eq!(
            from_posix_env(lookup(&[("LANG", "zh_CN.UTF-8"), ("LANGUAGE", "::")])),
            Some(SystemLocale::Zh)
        );
        assert_eq!(from_posix_env(lookup(&[])), None);
    }

    #[test]
    fn parses_utf16_multi_sz_and_apple_languages() {
        let mut buf: Vec<u16> = "zh-Hans-CN\0en-US\0\0ignored\0\0".encode_utf16().collect();
        let langs = parse_utf16_multi_sz(&buf);
        assert_eq!(langs, vec!["zh-Hans-CN", "en-US"]);
        assert_eq!(match_preferred_languages(&langs), Some(SystemLocale::Zh));

        buf = "ja-JP\0de-DE\0\0".encode_utf16().collect();
        assert_eq!(match_preferred_languages(&parse_utf16_multi_sz(&buf)), None);
        assert!(parse_utf16_multi_sz(&[]).is_empty());
        assert!(parse_utf16_multi_sz(&[0, 0]).is_empty());

        let apple = parse_apple_languages_output("(\n    \"zh-Hans-CN\",\n    \"en-CN\"\n)\n");
        assert_eq!(apple, vec!["zh-Hans-CN", "en-CN"]);
        assert_eq!(match_preferred_languages(&apple), Some(SystemLocale::Zh));
    }
}
