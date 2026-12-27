//! Path input for the file tools, ported from Pi
//! `src/core/tools/path-utils.ts` and the parts of `src/utils/paths.ts` it
//! uses (v1.12.0 `145f6b3a1f9239e82e587ad60a17290227ae1b55`; see the crate's
//! `NOTICE`).
//!
//! A tool path has `~` expanded and, on Windows, Git Bash and WSL drive paths
//! converted ([`normalize_path`]); `file://` URLs become paths, while leading
//! `@` and Unicode spaces are kept as written (Pi 1.11.0 #12758). The result
//! is made absolute against the tool's working directory and normalized
//! lexically, as Node's `path.resolve` does. Tools that open an existing entry
//! (`read`, `edit`, `ls`, `grep`, `find`) try the path as written first, then
//! macOS variants (U+202F before AM/PM, NFD, curly apostrophe), then the
//! plain-space fallback and its variants ([`read_candidates`],
//! [`resolve_read_candidate`], [`resolve_read_path`]) — varying only the given
//! spelling, never `cwd`.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use crate::session::paths::{lexical_normalize, normalize_path};

const NARROW_NO_BREAK_SPACE: char = '\u{202F}';

fn is_unicode_space(c: char) -> bool {
    matches!(
        c,
        '\u{00A0}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

fn replace_unicode_spaces(path: &str) -> String {
    path.chars()
        .map(|c| if is_unicode_space(c) { ' ' } else { c })
        .collect()
}

/// Pi's `expandPath`: `~` and Windows shell paths expanded, and a `file://`
/// URL converted; otherwise as written (leading `@` and Unicode spaces are
/// preserved).
pub fn expand_path(file_path: &str) -> Result<PathBuf, String> {
    let normalized = normalize_path(file_path);
    match normalized.to_str() {
        Some(text) if text.starts_with("file://") => file_url_to_path(text),
        _ => Ok(normalized),
    }
}

/// Pi's `resolveToCwd`: [`expand_path`], then absolute against `cwd`.
/// Creates paths as written (used by `write`).
pub fn resolve_to_cwd(file_path: &str, cwd: &Path) -> Result<PathBuf, String> {
    let expanded = expand_path(file_path)?;
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        normalize_base(cwd).join(expanded)
    };
    Ok(lexical_normalize(&joined))
}

fn normalize_base(cwd: &Path) -> PathBuf {
    let base = match cwd.to_str() {
        Some(text) => normalize_path(text),
        None => cwd.to_path_buf(),
    };
    if base.is_absolute() {
        base
    } else {
        std::path::absolute(&base).unwrap_or(base)
    }
}

/// Node's `fileURLToPath` for the URLs a tool path can hold.
fn file_url_to_path(url: &str) -> Result<PathBuf, String> {
    let rest = &url["file://".len()..];
    let (host, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let path = path.split(['?', '#']).next().unwrap_or_default();
    if path.contains("%2F")
        || path.contains("%2f")
        || (cfg!(windows) && (path.contains("%5C") || path.contains("%5c")))
    {
        return Err(if cfg!(windows) {
            "File URL path must not include encoded \\ or / characters".into()
        } else {
            "File URL path must not include encoded / characters".into()
        });
    }
    let decoded = percent_decode(path);
    if cfg!(windows) {
        let windows = decoded.replace('/', "\\");
        if !host.is_empty() && host != "localhost" {
            return Ok(PathBuf::from(format!("\\\\{host}{windows}")));
        }
        let trimmed = windows.strip_prefix('\\').unwrap_or(&windows);
        let bytes = trimmed.as_bytes();
        if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
            return Err("File URL path must be absolute".into());
        }
        return Ok(PathBuf::from(trimmed));
    }
    if !host.is_empty() && host != "localhost" {
        return Err(format!(
            "File URL host must be \"localhost\" or empty on {}",
            std::env::consts::OS
        ));
    }
    Ok(PathBuf::from(decoded))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = |byte: u8| (byte as char).to_digit(16);
        if bytes[index] == b'%'
            && let (Some(high), Some(low)) = (
                bytes.get(index + 1).copied().and_then(hex),
                bytes.get(index + 2).copied().and_then(hex),
            )
        {
            out.push((high * 16 + low) as u8);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Node's `fs.access(path, F_OK)`: the path exists, following links.
pub fn path_exists(path: &Path) -> bool {
    std::fs::metadata(path).is_ok()
}

fn macos_screenshot_variant(path: &str) -> String {
    static AM_PM: LazyLock<Option<regex::Regex>> =
        LazyLock::new(|| regex::Regex::new(r"(?i) (AM|PM)\.").ok());
    match AM_PM.as_ref() {
        Some(pattern) => pattern
            .replace_all(path, format!("{NARROW_NO_BREAK_SPACE}${{1}}."))
            .into_owned(),
        None => path.to_owned(),
    }
}

fn nfd_variant(path: &str) -> String {
    icu_normalizer::DecomposingNormalizerBorrowed::new_nfd()
        .normalize(path)
        .into_owned()
}

fn curly_quote_variant(path: &str) -> String {
    path.replace('\'', "\u{2019}")
}

/// One spelling of a path a tool was given, and where it places (Pi's `PathCandidate`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathCandidate {
    /// The spelling, relative or absolute as given (the path as written, or one varied from it).
    pub spelling: String,
    pub absolute_path: PathBuf,
}

fn variants(path: &str) -> [String; 5] {
    let decomposed = nfd_variant(path);
    [
        path.to_owned(),
        macos_screenshot_variant(path),
        decomposed.clone(),
        curly_quote_variant(path),
        curly_quote_variant(&decomposed),
    ]
}

fn forms(path: &str) -> [String; 10] {
    let as_written = variants(path);
    let plain_spaces = variants(&replace_unicode_spaces(path));
    let [a0, a1, a2, a3, a4] = as_written;
    let [b0, b1, b2, b3, b4] = plain_spaces;
    [a0, a1, a2, a3, a4, b0, b1, b2, b3, b4]
}

fn percent_encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn url_forms(href: &str) -> Vec<String> {
    let Some(rest) = href.strip_prefix("file://") else {
        return Vec::new();
    };
    let Some(slash) = rest.find('/') else {
        return Vec::new();
    };
    let host = &rest[..slash];
    let after_host = &rest[slash..];
    let (pathname, suffix) = match after_host.find(['?', '#']) {
        Some(idx) => (&after_host[..idx], &after_host[idx..]),
        None => (after_host, ""),
    };
    let names: Vec<[String; 10]> = pathname
        .split('/')
        .map(|segment| forms(&percent_decode(segment)))
        .collect();
    let mut seen = HashSet::new();
    let mut changed = Vec::new();
    for form in 1..10 {
        if names.iter().all(|name| name[form] == name[0]) {
            continue;
        }
        let encoded_path: Vec<String> = names
            .iter()
            .map(|name| percent_encode_segment(&name[form]))
            .collect();
        let varied = format!("file://{host}{}{suffix}", encoded_path.join("/"));
        if seen.insert(varied.clone()) {
            changed.push(varied);
        }
    }
    changed
}

fn spellings(file_path: &str) -> Vec<String> {
    if file_path.starts_with("file://") {
        let mut out = vec![file_path.to_owned()];
        out.extend(url_forms(file_path));
        out
    } else {
        forms(file_path).into_iter().collect()
    }
}

/// Pi's `readCandidates`: candidate spellings for an existing entry in the
/// order tried — the path as written, then its macOS variants, then the path
/// with Unicode spaces turned into ASCII spaces and its variants. Only the
/// given spelling is varied, never `cwd`. Deduplicated by `absolute_path`;
/// the first is always the path as written.
pub fn read_candidates(file_path: &str, cwd: &Path) -> Result<Vec<PathCandidate>, String> {
    let written_abs = resolve_to_cwd(file_path, cwd)?;
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    seen.insert(written_abs.clone());
    candidates.push(PathCandidate {
        spelling: file_path.to_owned(),
        absolute_path: written_abs,
    });
    for spelling in spellings(file_path).into_iter().skip(1) {
        if let Ok(absolute_path) = resolve_to_cwd(&spelling, cwd)
            && seen.insert(absolute_path.clone())
        {
            candidates.push(PathCandidate {
                spelling,
                absolute_path,
            });
        }
    }
    Ok(candidates)
}

/// True when `error` says the path names nothing (`ENOENT`). `ENOTDIR`,
/// `EACCES`, `ELOOP`, etc. are not absence: the lookup stops so the caller
/// reports the real error on that spelling.
pub fn is_absence(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
}

/// Pi's `resolveReadPath` with both the matched spelling and its absolute
/// path: the first candidate in [`read_candidates`] that names a local entry
/// by `lstat` (or fails with a non-`ENOENT` error), else the path as written.
/// An entry at the exact spelling given — even a directory, unreadable file,
/// or dangling symlink — always wins over fallback spellings.
pub fn resolve_read_candidate(file_path: &str, cwd: &Path) -> Result<PathCandidate, String> {
    let candidates = read_candidates(file_path, cwd)?;
    if candidates.len() == 1 {
        return Ok(candidates.into_iter().next().expect("non-empty"));
    }
    for candidate in &candidates {
        match std::fs::symlink_metadata(&candidate.absolute_path) {
            Ok(_) => return Ok(candidate.clone()),
            Err(error) if !is_absence(&error) => return Ok(candidate.clone()),
            Err(_) => continue,
        }
    }
    Ok(candidates.into_iter().next().expect("non-empty"))
}

/// Pi's `resolveReadPath`: the first place of `file_path` in `cwd` that names
/// a local entry (see [`read_candidates`]), else the path as written.
pub fn resolve_read_path(file_path: &str, cwd: &Path) -> Result<PathBuf, String> {
    Ok(resolve_read_candidate(file_path, cwd)?.absolute_path)
}

#[cfg(test)]
mod tests {
    //! Pi `test/path-utils.test.ts`.

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let mut random = [0u8; 8];
            let _ = getrandom::fill(&mut random);
            let id: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
            let path = std::env::temp_dir().join(format!("bake-path-utils-{name}-{id}"));
            std::fs::create_dir_all(&path).expect("temp dir");
            Self(path)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn expands_home_and_keeps_tilde_at_and_unicode_spaces_literal() {
        if let Some(home) = std::env::home_dir() {
            assert_eq!(expand_path("~"), Ok(home.clone()));
            assert_eq!(
                expand_path("~/Documents/file.txt"),
                Ok(home.join("Documents/file.txt"))
            );
        }
        assert_eq!(expand_path("~draft.md"), Ok(PathBuf::from("~draft.md")));
        // Pi 1.11.0 #12758: leading `@` and Unicode spaces are kept as written.
        assert_eq!(
            expand_path("@types/global.d.ts"),
            Ok(PathBuf::from("@types/global.d.ts"))
        );
        assert_eq!(expand_path("@~draft.md"), Ok(PathBuf::from("@~draft.md")));
        assert_eq!(
            expand_path("file\u{00A0}name.txt"),
            Ok(PathBuf::from("file\u{00A0}name.txt"))
        );
        assert_eq!(
            expand_path("会議\u{3000}メモ.md"),
            Ok(PathBuf::from("会議\u{3000}メモ.md"))
        );
    }

    #[test]
    fn resolves_against_cwd() {
        let cwd = std::env::temp_dir().join("some").join("cwd");
        let absolute = std::env::temp_dir()
            .join("absolute")
            .join("path")
            .join("file.txt");
        assert_eq!(
            resolve_to_cwd(&absolute.to_string_lossy(), &cwd),
            Ok(absolute.clone())
        );
        assert_eq!(
            resolve_to_cwd("relative/file.txt", &cwd),
            Ok(cwd.join("relative").join("file.txt"))
        );
        assert_eq!(resolve_to_cwd("~draft.md", &cwd), Ok(cwd.join("~draft.md")));
        assert_eq!(
            resolve_to_cwd("@types/global.d.ts", &cwd),
            Ok(cwd.join("@types").join("global.d.ts"))
        );
        assert_eq!(
            resolve_to_cwd("a/../../b", &cwd),
            Ok(cwd.parent().map(|p| p.join("b")).unwrap_or_default())
        );
    }

    #[cfg(unix)]
    #[test]
    fn converts_file_urls() {
        assert_eq!(
            expand_path("file:///tmp/a%20b"),
            Ok(PathBuf::from("/tmp/a b"))
        );
        assert_eq!(expand_path("file://localhost/x"), Ok(PathBuf::from("/x")));
        assert!(expand_path("file://host/x").is_err());
        assert!(expand_path("file:///a%2Fb").is_err());
    }

    #[test]
    fn read_path_variants() {
        let dir = Dir::new("variants");
        std::fs::write(dir.0.join("test-file.txt"), "content").expect("write");
        assert_eq!(
            resolve_read_path("test-file.txt", &dir.0),
            Ok(dir.0.join("test-file.txt"))
        );

        let curly = "Capture d\u{2019}cran.txt";
        std::fs::write(dir.0.join(curly), "content").expect("write");
        assert_eq!(
            resolve_read_path("Capture d'cran.txt", &dir.0),
            Ok(dir.0.join(curly))
        );

        let nfc_curly = "Capture d\u{2019}\u{00e9}cran.txt";
        std::fs::write(dir.0.join(nfc_curly), "content").expect("write");
        assert_eq!(
            resolve_read_path("Capture d'\u{00e9}cran.txt", &dir.0),
            Ok(dir.0.join(nfc_curly))
        );

        for (disk, typed) in [
            (
                "Screenshot 10.00.00\u{202F}AM.png",
                "Screenshot 10.00.00 AM.png",
            ),
            (
                "Screenshot 10.00.00\u{202F}am.png",
                "Screenshot 10.00.00 am.png",
            ),
        ] {
            std::fs::write(dir.0.join(disk), "content").expect("write");
            let found = resolve_read_path(typed, &dir.0).expect("resolves");
            // Case-insensitive file systems may match either name.
            assert!(path_exists(&found));
            assert_eq!(found.parent(), Some(dir.0.as_path()));
        }

        let nfd = "file\u{0065}\u{0301}.txt";
        std::fs::write(dir.0.join(nfd), "content").expect("write");
        let found = resolve_read_path("file\u{00e9}.txt", &dir.0).expect("resolves");
        assert!(path_exists(&found));

        // Exact Unicode space spelling wins over plain-space fallback.
        let unicode_space = "会議\u{3000}メモ.md";
        std::fs::write(dir.0.join(unicode_space), "unicode").expect("write");
        std::fs::write(dir.0.join("会議 メモ.md"), "plain").expect("write");
        assert_eq!(
            resolve_read_path(unicode_space, &dir.0),
            Ok(dir.0.join(unicode_space))
        );

        // Plain-space fallback finds an ASCII-space file when typed with Unicode space.
        std::fs::write(dir.0.join("plain space.txt"), "plain").expect("write");
        assert_eq!(
            resolve_read_path("plain\u{00A0}space.txt", &dir.0),
            Ok(dir.0.join("plain space.txt"))
        );

        // Exact spelling only varies the given path, never cwd.
        let cwd_with_quote = dir.0.join("O'Brien");
        std::fs::create_dir_all(&cwd_with_quote).expect("mkdir");
        let candidates = read_candidates("note.txt", &cwd_with_quote).expect("candidates");
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].absolute_path, cwd_with_quote.join("note.txt"));
    }

    #[cfg(unix)]
    #[test]
    fn exact_dangling_symlink_wins_over_fallback_variant() {
        let dir = Dir::new("dangling");
        let fallback = "plain space.txt";
        let exact = "plain\u{00A0}space.txt";
        std::fs::write(dir.0.join(fallback), "fallback").expect("write");
        std::os::unix::fs::symlink(dir.0.join("nowhere"), dir.0.join(exact)).expect("symlink");
        assert_eq!(resolve_read_path(exact, &dir.0), Ok(dir.0.join(exact)));
    }
}
