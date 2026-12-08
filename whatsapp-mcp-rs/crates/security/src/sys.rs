//! Platform calls: where an open file really is (openedpath_*.go), how many
//! names it has (hardlinks_unix.go), and file identity (Go's `os.SameFile`).

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// A file's identity: the same for every name and link that reaches it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileId {
    volume: u64,
    index: u64,
}

/// Opens a file to read without following it into a hang: a FIFO with no
/// writer would block a plain open forever, so Unix opens are non-blocking
/// (regular files ignore the flag).
pub(crate) fn open_read(path: &Path) -> io::Result<File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    opts.open(path)
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn id(m: &std::fs::Metadata) -> FileId {
        FileId {
            volume: m.dev(),
            index: m.ino(),
        }
    }

    pub(crate) fn file_id(f: &File) -> io::Result<FileId> {
        Ok(id(&f.metadata()?))
    }

    /// The identity of what `path` names, following links (like `os.Stat`).
    pub(crate) fn path_id(path: &Path) -> io::Result<FileId> {
        Ok(id(&std::fs::metadata(path)?))
    }

    /// How many names the file has; a second name could be a link to a file
    /// in a folder that may not be sent from.
    pub(crate) fn hard_links(f: &File) -> io::Result<u64> {
        Ok(f.metadata()?.nlink())
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
    };

    fn info(f: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
        // SAFETY: the handle is open for the life of `f`; `info` is plain data.
        unsafe {
            let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            if GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(info)
        }
    }

    pub(crate) fn file_id(f: &File) -> io::Result<FileId> {
        let i = info(f)?;
        Ok(FileId {
            volume: i.dwVolumeSerialNumber as u64,
            index: ((i.nFileIndexHigh as u64) << 32) | i.nFileIndexLow as u64,
        })
    }

    /// The identity of what `path` names, following links (like `os.Stat`).
    /// Backup semantics lets the call open folders too.
    pub(crate) fn path_id(path: &Path) -> io::Result<FileId> {
        let f = std::fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        file_id(&f)
    }

    /// How many names the file has. (The Go bridge always answered 1 on
    /// Windows; NTFS does report it, so the port checks it there too.)
    pub(crate) fn hard_links(f: &File) -> io::Result<u64> {
        Ok(info(f)?.nNumberOfLinks as u64)
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use super::*;

    pub(crate) fn file_id(_: &File) -> io::Result<FileId> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub(crate) fn path_id(_: &Path) -> io::Result<FileId> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub(crate) fn hard_links(_: &File) -> io::Result<u64> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

pub(crate) use imp::{file_id, hard_links, path_id};

/// Asks the kernel where an open file really is (F_GETPATH).
#[cfg(target_vendor = "apple")]
pub(crate) fn opened_path(f: &File) -> io::Result<PathBuf> {
    use std::ffi::OsStr;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes at most PATH_MAX bytes, NUL included, into buf.
    if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Ok(PathBuf::from(OsStr::from_bytes(&buf[..n])))
}

/// Asks the kernel where an open file really is (/proc/self/fd).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn opened_path(f: &File) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", f.as_raw_fd()))
}

/// Asks Windows where an open file really is.
#[cfg(windows)]
pub(crate) fn opened_path(f: &File) -> io::Result<PathBuf> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;

    let mut buf = vec![0u16; 32768];
    // SAFETY: the buffer length passed is the buffer's real length.
    let n = unsafe {
        GetFinalPathNameByHandleW(
            f.as_raw_handle() as _,
            buf.as_mut_ptr(),
            buf.len() as u32,
            0,
        )
    } as usize;
    if n == 0 || n >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    let p =
        String::from_utf16(&buf[..n]).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    Ok(PathBuf::from(match p.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => p.strip_prefix(r"\\?\").unwrap_or(&p).to_string(),
    }))
}

#[cfg(not(any(
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android",
    windows
)))]
pub(crate) fn opened_path(_: &File) -> io::Result<PathBuf> {
    Err(io::ErrorKind::Unsupported.into())
}
