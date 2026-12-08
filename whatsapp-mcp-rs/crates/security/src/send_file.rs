//! Which files may be sent, and keeping the store private.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};

use crate::names::clean;
use crate::sys::{self, FileId};
use crate::{Paths, Policy};

/// Caps what is read into memory for one send.
pub const MAX_SEND_BYTES: u64 = 256 << 20;

/// Makes the store folder and everything in it readable only by this user:
/// it holds the login keys and every message. Folders get 0700, files 0600;
/// symbolic links are left alone and not followed. Does nothing on systems
/// without Unix permissions.
pub fn make_private(dir: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let dir = dir.as_ref();
        let kind = fs::symlink_metadata(dir)?.file_type();
        if kind.is_symlink() {
            return Ok(());
        }
        let mode = if kind.is_dir() { 0o700 } else { 0o600 };
        fs::set_permissions(dir, fs::Permissions::from_mode(mode))?;
        if kind.is_dir() {
            for entry in fs::read_dir(dir)? {
                make_private(entry?.path())?;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// The folders files may be sent from: the outbox, or the list in
/// `WHATSAPP_MEDIA_ROOTS` (`policy.media_roots`), trimmed and made absolute.
pub fn media_roots(paths: &Paths, policy: &Policy) -> Vec<PathBuf> {
    let roots = match &policy.media_roots {
        Some(roots) => roots.clone(),
        None => vec![paths.outbox_dir.clone()],
    };
    roots
        .into_iter()
        .map(|r| match r.to_str() {
            Some(s) => PathBuf::from(s.trim()),
            None => r,
        })
        .filter(|r| !r.as_os_str().is_empty())
        .filter_map(|r| std::path::absolute(&r).ok())
        .map(|r| clean(&r).iter().collect())
        .collect()
}

/// Opens a file the agent asked to send and checks the file that was actually
/// opened, so swapping a link between the check and the read does not help.
/// It refuses files outside the media roots, anything inside the store (the
/// login and every message), files with more than one hard link, folders and
/// devices, network paths on Windows, and files over [`MAX_SEND_BYTES`].
pub fn open_send_file(paths: &Paths, policy: &Policy, path: impl AsRef<Path>) -> Result<Vec<u8>> {
    let path = path.as_ref();
    let shown = path.display();
    if cfg!(windows) {
        let s = path.as_os_str().to_string_lossy();
        if s.starts_with(r"\\") || s.starts_with("//") {
            bail!("refusing to send from a network path: {shown}");
        }
    }
    let mut f = sys::open_read(path).map_err(|_| anyhow!("file not found: {shown}"))?;

    let info = f.metadata().ok().filter(|m| m.is_file());
    let Some(info) = info else {
        bail!("not a regular file: {shown}");
    };
    let id = sys::file_id(&f).map_err(|_| anyhow!("not a regular file: {shown}"))?;
    if sys::hard_links(&f).unwrap_or(1) > 1 {
        bail!("refusing to send a file with more than one hard link: {shown}");
    }
    if info.len() > MAX_SEND_BYTES {
        bail!("file is larger than {} MB: {shown}", MAX_SEND_BYTES >> 20);
    }

    // Where the opened file really is, not where the path said it was
    let real = sys::opened_path(&f)
        .or_else(|_| fs::canonicalize(path))
        .map_err(|_| anyhow!("file not found: {shown}"))?;
    let real = std::path::absolute(&real).unwrap_or(real);
    if sys::path_id(&real).ok() != Some(id) {
        bail!("file changed while it was being sent: {shown}");
    }

    if let Some(store) = dir_id(&paths.store_dir)
        && under_dir(store, &real)
    {
        bail!("refusing to send a file from the bridge's store folder");
    }
    let roots = media_roots(paths, policy);
    let allowed = roots
        .iter()
        .any(|root| dir_id(root).is_some_and(|root| under_dir(root, &real)));
    if !allowed {
        let list: Vec<String> = roots.iter().map(|r| r.display().to_string()).collect();
        bail!(
            "refusing to send {shown}: copy it into {} first (WHATSAPP_MEDIA_ROOTS changes which folders are allowed)",
            list.join(", ")
        );
    }

    let mut data = Vec::new();
    (&mut f)
        .take(MAX_SEND_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|e| anyhow!("error reading {shown}: {e}"))?;
    if data.len() as u64 > MAX_SEND_BYTES {
        bail!("file is larger than {} MB: {shown}", MAX_SEND_BYTES >> 20);
    }
    Ok(data)
}

/// The identity of an existing folder.
fn dir_id(path: &Path) -> Option<FileId> {
    fs::metadata(path).ok().filter(|m| m.is_dir())?;
    sys::path_id(path).ok()
}

/// Reports whether `path` is the folder `dir` or inside it, comparing folders
/// by identity instead of by name, so letter case (macOS, Windows), other
/// spellings and links to the folder cannot get around it.
fn under_dir(dir: FileId, path: &Path) -> bool {
    path.ancestors()
        .any(|p| !p.as_os_str().is_empty() && sys::path_id(p).ok() == Some(dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn write(path: &Path) {
        fs::write(path, b"x").unwrap();
    }

    struct Setup {
        _tmp: tempfile::TempDir,
        dir: PathBuf,
        allowed: PathBuf,
        other: PathBuf,
        paths: Paths,
    }

    fn setup() -> Setup {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let allowed = dir.join("allowed");
        let other = dir.join("other");
        let store = dir.join("store");
        for d in [&allowed, &other, &store] {
            fs::create_dir_all(d).unwrap();
        }
        let paths = Paths {
            store_dir: store,
            outbox_dir: dir.join("outbox"),
        };
        Setup {
            _tmp: tmp,
            dir,
            allowed,
            other,
            paths,
        }
    }

    fn roots(list: &[&Path]) -> Policy {
        Policy {
            media_roots: Some(list.iter().map(|p| p.to_path_buf()).collect()),
            ..Policy::default()
        }
    }

    #[test]
    fn open_send_file_rules() {
        let s = setup();
        let good = s.allowed.join("pic.jpg");
        let bad = s.other.join("secret.txt");
        // A separate file gets the hard link, so `bad` (one name) is refused
        // for being outside, not for its link count
        let linked = s.other.join("linked.txt");
        let login = s.paths.store_dir.join("whatsapp.db");
        for f in [&good, &bad, &linked, &login] {
            write(f);
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&bad, s.allowed.join("link.txt")).unwrap();
            std::os::unix::fs::symlink(&s.paths.store_dir, s.allowed.join("store-link")).unwrap();
        }
        fs::hard_link(&linked, s.allowed.join("hardlink.txt")).unwrap();

        let both = roots(&[&s.allowed, &s.dir]);
        let data =
            open_send_file(&s.paths, &both, &good).expect("file in an allowed folder refused");
        assert_eq!(data, b"x");

        let only_allowed = roots(&[&s.allowed]);
        for (name, path, why) in [
            ("outside the allowed folders", bad.clone(), "copy it into"),
            (
                "symlink pointing outside",
                s.allowed.join("link.txt"),
                "copy it into",
            ),
            (
                "hard link to an outside file",
                s.allowed.join("hardlink.txt"),
                "hard link",
            ),
            (
                "../ escape",
                s.allowed.join("..").join("other").join("secret.txt"),
                "copy it into",
            ),
            (
                "a folder",
                s.allowed.clone(),
                if cfg!(windows) {
                    "not found"
                } else {
                    "not a regular file"
                },
            ),
            ("missing", s.allowed.join("nope.txt"), "not found"),
        ] {
            if name.starts_with("symlink") && !path.exists() {
                continue; // no symlinks on this system
            }
            match open_send_file(&s.paths, &only_allowed, &path) {
                Ok(_) => panic!("{name} was accepted: {}", path.display()),
                Err(e) => assert!(e.to_string().contains(why), "{name}: {e}"),
            }
        }

        // The store is refused even when it sits inside an allowed folder, by
        // any spelling: a link to it, or other letter case on
        // case-insensitive disks
        let whole = roots(&[&s.dir]);
        for path in [
            login.clone(),
            s.allowed.join("store-link").join("whatsapp.db"),
            s.dir.join("STORE").join("whatsapp.db"),
        ] {
            if fs::metadata(&path).is_err() {
                continue; // case-sensitive disk or no symlinks: that spelling does not exist
            }
            assert!(
                open_send_file(&s.paths, &whole, &path).is_err(),
                "file in the store was accepted: {}",
                path.display()
            );
        }
    }

    #[test]
    fn default_root_is_the_outbox() {
        let s = setup();
        fs::create_dir_all(&s.paths.outbox_dir).unwrap();
        let a = s.paths.outbox_dir.join("a.pdf");
        let b = s.dir.join("b.pdf");
        write(&a);
        write(&b);
        let policy = Policy::default();
        open_send_file(&s.paths, &policy, &a).expect("outbox file refused");
        assert!(
            open_send_file(&s.paths, &policy, &b).is_err(),
            "file outside the outbox accepted by default"
        );
    }

    #[test]
    fn roots_that_are_blank_allow_nothing() {
        let s = setup();
        let a = s.allowed.join("a.pdf");
        write(&a);
        let blank = Policy {
            media_roots: Some(vec![PathBuf::from("  ")]),
            ..Policy::default()
        };
        assert!(media_roots(&s.paths, &blank).is_empty());
        assert!(open_send_file(&s.paths, &blank, &a).is_err());
    }

    #[test]
    fn media_roots_are_absolute_and_clean() {
        let s = setup();
        let p = roots(&[Path::new(" rel/../x ")]);
        let got = media_roots(&s.paths, &p);
        assert_eq!(got.len(), 1);
        assert!(got[0].is_absolute() && got[0].ends_with("x"), "{got:?}");
        assert!(
            !got[0]
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_fifos_and_big_files() {
        let s = setup();
        let fifo = s.allowed.join("pipe");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let policy = roots(&[&s.allowed]);
        // Must return at once, not wait for a writer
        assert!(open_send_file(&s.paths, &policy, &fifo).is_err());

        let big = s.allowed.join("big.bin");
        let f = fs::File::create(&big).unwrap();
        f.set_len(MAX_SEND_BYTES + 1).unwrap(); // sparse: takes no disk space
        let err = open_send_file(&s.paths, &policy, &big).unwrap_err();
        assert!(err.to_string().contains("larger than 256 MB"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn make_private_sets_modes_and_skips_links() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("store");
        let sub = store.join("chat");
        fs::create_dir_all(&sub).unwrap();
        let outside = tmp.path().join("outside.txt");
        write(&outside);
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o644)).unwrap();
        write(&store.join("whatsapp.db"));
        write(&sub.join("pic.jpg"));
        std::os::unix::fs::symlink(&outside, store.join("link")).unwrap();
        for p in [&store, &sub] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        }

        make_private(&store).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&store), 0o700);
        assert_eq!(mode(&sub), 0o700);
        assert_eq!(mode(&store.join("whatsapp.db")), 0o600);
        assert_eq!(mode(&sub.join("pic.jpg")), 0o600);
        assert_eq!(mode(&outside), 0o644, "followed a link out of the store");
    }
}
