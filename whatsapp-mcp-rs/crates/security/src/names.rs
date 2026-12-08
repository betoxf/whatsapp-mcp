//! File names chosen by someone else, and name-based folder checks.

use std::path::{Component, Path};

/// Keeps a saved file name (with the message ID in front) well under the
/// 255-byte limit of most file systems.
pub const MAX_NAME_BYTES: usize = 150;

/// Turns a name chosen by someone else (a sender's file name, a chat JID) into
/// one plain file name: no folders, no leading dots, no control or invisible
/// formatting characters (such as right-to-left overrides), cut on a
/// character boundary. It never returns "", "." or "..": it returns
/// `fallback` instead.
pub fn safe_name(name: &str, fallback: &str) -> String {
    let name = name.replace('\\', "/");
    let name: String = base(&name)
        .chars()
        .filter_map(|c| match c {
            char::REPLACEMENT_CHARACTER | '/' | ':' => Some('_'),
            c if c.is_control() => Some('_'),
            c if is_format(c) => None, // bidi overrides, zero-width characters
            c => Some(c),
        })
        .collect();
    let mut name = name.trim().trim_start_matches('.').to_string();
    if name.len() > MAX_NAME_BYTES {
        let mut ext = extension(&name);
        if ext.len() > 20 {
            ext = "";
        }
        let stem = &name[..name.len() - ext.len()];
        name = format!("{}{ext}", truncate_utf8(stem, MAX_NAME_BYTES - ext.len()));
    }
    if name.is_empty() || name == "." || name == ".." {
        return fallback.to_string();
    }
    name
}

/// The last element of a `/`-separated path, like Go's `filepath.Base` on
/// Unix (std's `Path::file_name` treats "..", "" and "/" differently).
fn base(path: &str) -> &str {
    if path.is_empty() {
        return ".";
    }
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        return "/";
    }
    match path.rfind('/') {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

/// The name's extension with its dot, like Go's `filepath.Ext`.
fn extension(name: &str) -> &str {
    match name.rfind(['.', '/']) {
        Some(i) if name.as_bytes()[i] == b'.' => &name[i..],
        _ => "",
    }
}

fn truncate_utf8(s: &str, mut n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    while n > 0 && !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

/// Unicode general category Cf (format characters), copied from Go's
/// `unicode.Cf` table (Go 1.27, Unicode 17) so the Rust port drops exactly what the Go
/// bridge dropped. Each entry is (first, last, stride).
const FORMAT_RANGES: &[(u32, u32, u32)] = &[
    (0x00ad, 0x0600, 1363),
    (0x0601, 0x0605, 1),
    (0x061c, 0x06dd, 193),
    (0x070f, 0x0890, 385),
    (0x0891, 0x08e2, 81),
    (0x180e, 0x200b, 2045),
    (0x200c, 0x200f, 1),
    (0x202a, 0x202e, 1),
    (0x2060, 0x2064, 1),
    (0x2066, 0x206f, 1),
    (0xfeff, 0xfff9, 250),
    (0xfffa, 0xfffb, 1),
    (0x110bd, 0x110cd, 16),
    (0x13430, 0x1343f, 1),
    (0x1bca0, 0x1bca3, 1),
    (0x1d173, 0x1d17a, 1),
    (0xe0001, 0xe0020, 31),
    (0xe0021, 0xe007f, 1),
];

fn is_format(c: char) -> bool {
    let c = c as u32;
    FORMAT_RANGES
        .iter()
        .any(|&(lo, hi, stride)| (lo..=hi).contains(&c) && (c - lo).is_multiple_of(stride))
}

/// Reports whether `path` is `dir` itself or inside it, by name only (after
/// removing `.` and `..` lexically, like Go's `filepath.Rel`). Use it for
/// paths the program builds itself; files to send are checked by identity.
pub fn inside_dir(dir: impl AsRef<Path>, path: impl AsRef<Path>) -> bool {
    let (dir, path) = (dir.as_ref(), path.as_ref());
    if dir.is_absolute() != path.is_absolute() {
        return false;
    }
    let (dir, path) = (clean(dir), clean(path));
    if path.len() < dir.len() || !dir.iter().zip(&path).all(|(a, b)| same_part(a, b)) {
        return false;
    }
    !matches!(path.get(dir.len()), Some(Component::ParentDir))
}

fn same_part(a: &Component, b: &Component) -> bool {
    if cfg!(windows) {
        let (a, b) = (
            a.as_os_str().to_string_lossy(),
            b.as_os_str().to_string_lossy(),
        );
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// The path's parts with `.` dropped and `..` applied lexically; any `..`
/// left is at the start of a relative path.
pub(crate) fn clean(path: &Path) -> Vec<Component<'_>> {
    let mut out: Vec<Component> = Vec::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir) => {} // "/.." is "/"
                _ => out.push(c),
            },
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_name_cases() {
        let cases = [
            ("photo.jpg", "photo.jpg"),
            ("../../.zshrc", "zshrc"),
            ("..\\..\\evil.exe", "evil.exe"),
            ("/etc/passwd", "passwd"),
            ("..", "fallback"),
            ("", "fallback"),
            ("/", "_"),
            ("dir/", "dir"),
            (".hidden", "hidden"),
            ("a\x00b\nc.txt", "a_b_c.txt"),
            ("120363@g.us", "120363@g.us"),
            ("5218_1@s.whatsapp.net", "5218_1@s.whatsapp.net"),
            ("C:evil", "C_evil"),
            ("bad\u{FFFD}.txt", "bad_.txt"),
            // Right-to-left override, zero-width space, isolate, BOM
            ("invoice\u{202E}gpj.exe", "invoicegpj.exe"),
            ("a\u{200B}b\u{2066}c\u{FEFF}.pdf", "abc.pdf"),
            ("\u{00AD}soft", "soft"),
            ("\u{E0041}tag", "tag"),
            // Not format characters: kept
            ("año ñ.txt", "año ñ.txt"),
            ("  spaced  ", "spaced"),
        ];
        for (input, want) in cases {
            assert_eq!(safe_name(input, "fallback"), want, "safe_name({input:?})");
        }
    }

    #[test]
    fn safe_name_cuts_long_names() {
        let cut = safe_name(&format!("{}.pdf", "é".repeat(100)), "x");
        assert!(
            cut.len() <= MAX_NAME_BYTES,
            "multi-byte name cut badly: {}",
            cut.len()
        );
        assert!(cut.ends_with(".pdf"));

        let got = safe_name(&format!("{}.pdf", "a".repeat(300)), "x");
        assert!(
            got.len() <= MAX_NAME_BYTES && got.ends_with(".pdf"),
            "{}",
            got.len()
        );

        // An extension over 20 bytes is not kept apart
        let got = safe_name(&format!("{}.{}", "a".repeat(200), "b".repeat(30)), "x");
        assert_eq!(got, "a".repeat(MAX_NAME_BYTES));
    }

    #[test]
    fn inside_dir_cases() {
        assert!(inside_dir("/a/b", "/a/b/c.txt") && inside_dir("/a/b", "/a/b"));
        assert!(inside_dir("/a/b", "/a/b/./c/../d"));
        assert!(!inside_dir("/a/b", "/a/bc/d"));
        assert!(!inside_dir("/a/b", "/a/b/../c"));
        assert!(!inside_dir("/a/b", "/etc/passwd"));
        assert!(!inside_dir("/a/b", "a/b/c"));
        assert!(inside_dir(".", "a") && !inside_dir(".", "../a"));
        assert!(inside_dir("store", "store/x/../y") && !inside_dir("store", "store/../x"));
    }
}
