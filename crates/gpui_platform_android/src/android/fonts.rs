//! The system's fonts, mapped rather than read: a phone has some 200 MB of them, of which an app
//! draws with a few.

use std::borrow::Cow;
use std::fs::File;
use std::os::fd::AsRawFd as _;
use std::path::Path;

const SYSTEM_FONTS: &str = "/system/fonts";

/// Every font file of the system's, mapped for the life of the process.
pub(crate) fn system_fonts() -> Vec<Cow<'static, [u8]>> {
    let entries = match std::fs::read_dir(SYSTEM_FONTS) {
        Ok(entries) => entries,
        Err(error) => {
            log::error!("Could not list {SYSTEM_FONTS}: {error}");
            return Vec::new();
        }
    };
    let mut paths: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_font(path))
        .collect();
    // Which of two equal faces is found first must not hang on the folder's order.
    paths.sort_unstable();
    paths
        .iter()
        .filter_map(|path| match map(path) {
            Ok(bytes) => Some(Cow::Borrowed(bytes)),
            Err(error) => {
                log::warn!("Could not map the font {}: {error}", path.display());
                None
            }
        })
        .collect()
}

fn is_font(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["ttf", "ttc", "otf", "otc"]
                .iter()
                .any(|font| extension.eq_ignore_ascii_case(font))
        })
}

fn map(path: &Path) -> std::io::Result<&'static [u8]> {
    let file = File::open(path)?;
    let len = usize::try_from(file.metadata()?.len()).map_err(std::io::Error::other)?;
    // SAFETY: a new private, read-only mapping of an open file, at an address the system picks.
    let start = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    if start == libc::MAP_FAILED {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the mapping is `len` readable bytes and is never unmapped. The file is on the system
    // partition, mounted read-only, so nothing writes to it or cuts it short.
    Ok(unsafe { std::slice::from_raw_parts(start.cast::<u8>(), len) })
}
