//! Decides which engine opens an archive: 9-zip's own engine or, on Windows,
//! the 7-Zip engine (7z.dll).
//!
//! The decision looks at the file's contents, not only its name, so files
//! with a wrong or missing extension open too.
//!
//! - .9z archives and TAR archives (plain or compressed: .tar, .tar.gz,
//!   .tgz, .tar.zst, ...) always use 9-zip's own engine, which also repairs
//!   .9z archives.
//! - Everything else (ZIP, 7Z, RAR, ISO, installers and about 50 more
//!   formats) uses 7z.dll when it is next to 9-zip.exe: it reads every
//!   compression method and encryption these formats use.
//! - Without 7z.dll (and on Linux), ZIP and 7Z use 9-zip's own engine, and
//!   only the 10 built-in formats open.

use crate::engine::nine_z_format::{NINE_Z_MAGIC, NINE_Z_MAGIC_V1, NINE_Z_MAGIC_V2};
use crate::error::AppError;
use crate::models::CompressionFormat;
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Which engine opens an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// 9-zip's own engine for this format.
    Native(CompressionFormat),
    /// The 7-Zip engine (Windows only).
    #[cfg_attr(not(windows), allow(dead_code))]
    Bridge,
}

const SIG_7Z: &[u8] = &[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C];
const SIG_GZIP: &[u8] = &[0x1F, 0x8B];
const SIG_BZIP2: &[u8] = b"BZh";
const SIG_XZ: &[u8] = &[0xFD, b'7', b'z', b'X', b'Z', 0x00];
const SIG_ZSTD: &[u8] = &[0x28, 0xB5, 0x2F, 0xFD];
const SIG_LZ4: &[u8] = &[0x04, 0x22, 0x4D, 0x18];

fn head(path: &Path) -> Vec<u8> {
    let mut buf = vec![0u8; 512];
    let mut filled = 0;
    if let Ok(mut f) = File::open(path) {
        while filled < buf.len() {
            match f.read(&mut buf[filled..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => filled += n,
            }
        }
    }
    buf.truncate(filled);
    buf
}

/// The compression of a TAR file, from its name (".tar.gz", ".tgz", ...).
fn tar_by_name(lower: &str) -> Option<CompressionFormat> {
    use CompressionFormat::*;
    let table: [(&str, CompressionFormat); 15] = [
        (".tar", Tar),
        (".tar.gz", Gzip),
        (".tgz", Gzip),
        (".tar.bz2", Bzip2),
        (".tbz2", Bzip2),
        (".tbz", Bzip2),
        (".tar.xz", Xz),
        (".txz", Xz),
        (".tar.zst", Zstd),
        (".tzst", Zstd),
        (".tar.lz4", Lz4),
        (".tar.br", Brotli),
        (".tar.zstd", Zstd),
        (".tlz4", Lz4),
        (".tbr", Brotli),
    ];
    table
        .iter()
        .find(|(ext, _)| lower.ends_with(ext))
        .map(|(_, f)| *f)
}

/// True when the file's first bytes fit the compression its name says.
fn content_fits(format: CompressionFormat, head: &[u8]) -> bool {
    use CompressionFormat::*;
    match format {
        Gzip => head.starts_with(SIG_GZIP),
        Bzip2 => head.starts_with(SIG_BZIP2),
        Xz => head.starts_with(SIG_XZ),
        Zstd => head.starts_with(SIG_ZSTD),
        Lz4 => head.starts_with(SIG_LZ4),
        // Old TAR files have no marker, and Brotli has no signature at all.
        Tar | Brotli | NineZ | SevenZ | Zip | Wim => true,
    }
}

fn is_nine_z(head: &[u8]) -> bool {
    head.starts_with(NINE_Z_MAGIC)
        || head.starts_with(NINE_Z_MAGIC_V1)
        || head.starts_with(NINE_Z_MAGIC_V2)
}

fn bridge_available() -> bool {
    #[cfg(windows)]
    {
        crate::engine::sevenzip_bridge::available()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// The extensions 9-zip's own engine reads.
const BUILTIN_EXTENSIONS: [&str; 14] = [
    "9z", "zip", "7z", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst", "lz4", "br",
];

/// Types the 7-Zip engine can read but that open in their own program on a
/// double-click: programs, documents and help files (Ctrl+PgDn still opens
/// them inside 9-zip, as in 7-Zip).
const OPEN_ELSEWHERE: [&str; 42] = [
    "exe",
    "dll",
    "sys",
    "ocx",
    "cpl",
    "scr",
    "efi",
    "mui",
    "te",
    "elf",
    "macho",
    "obj",
    "o",
    "so",
    "dylib",
    "docx",
    "docm",
    "dotx",
    "dotm",
    "xlsx",
    "xlsm",
    "xltx",
    "pptx",
    "pptm",
    "ppsx",
    "odt",
    "ods",
    "odp",
    "odg",
    "ott",
    "epub",
    "jar",
    "apk",
    "xpi",
    "ipa",
    "appx",
    "appxbundle",
    "msix",
    "msixbundle",
    "chm",
    "swf",
    "flv",
];

/// Every extension 9-zip can read (lower case, without the dot).
pub fn readable_extensions() -> Vec<String> {
    let mut all: Vec<String> = BUILTIN_EXTENSIONS.iter().map(|s| s.to_string()).collect();
    #[cfg(windows)]
    all.extend(crate::engine::sevenzip_bridge::readable_extensions());
    all.sort();
    all.dedup();
    all
}

/// The extensions that open inside 9-zip on a double-click.
pub fn open_extensions() -> Vec<String> {
    readable_extensions()
        .into_iter()
        .filter(|e| !OPEN_ELSEWHERE.contains(&e.as_str()))
        .collect()
}

/// True when a file name looks like an archive 9-zip opens on a
/// double-click (the list view's archive icon). Files with other names can
/// still be archives; `choose` finds them by their contents.
pub fn is_archive_name(name: &str) -> bool {
    static OPEN: std::sync::OnceLock<std::collections::HashSet<String>> =
        std::sync::OnceLock::new();
    let set = OPEN.get_or_init(|| open_extensions().into_iter().collect());
    let lower = name.to_lowercase();
    lower
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && set.contains(ext))
}

/// Chooses the engine for an archive file.
pub fn choose(path: &Path) -> Result<Engine, AppError> {
    let lower = path.to_string_lossy().to_lowercase();
    let head = head(path);

    if is_nine_z(&head) || (lower.ends_with(".9z") && head.len() < 4) {
        return Ok(Engine::Native(CompressionFormat::NineZ));
    }
    if let Some(tar) = tar_by_name(&lower)
        && content_fits(tar, &head)
    {
        return Ok(Engine::Native(tar));
    }
    if bridge_available() {
        return Ok(Engine::Bridge);
    }

    // Without 7z.dll: the built-in formats, by content first, then by name.
    if head.starts_with(SIG_7Z) {
        return Ok(Engine::Native(CompressionFormat::SevenZ));
    }
    if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
        return Ok(Engine::Native(CompressionFormat::Zip));
    }
    if let Some(format) = CompressionFormat::from_path(&lower)
        && content_fits(format, &head)
    {
        return Ok(Engine::Native(format));
    }
    Err(AppError::new(unsupported_message(path)))
}

fn unsupported_message(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if cfg!(windows) {
        format!(
            "{name} cannot be opened: this file type needs the 7-Zip engine (7z.dll), which is \
             missing. Only the 10 built-in formats (9Z, ZIP, 7Z, TAR, GZ, BZ2, XZ, ZST, LZ4, BR) \
             are available. Reinstall 9-zip, or keep 7z.dll next to 9-zip.exe."
        )
    } else {
        format!(
            "{name} cannot be opened: 9-zip for Linux opens its 10 built-in formats (9Z, ZIP, 7Z, \
             TAR, GZ, BZ2, XZ, ZST, LZ4, BR)."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn tar_names_and_contents() {
        assert_eq!(tar_by_name("a.tar.gz"), Some(CompressionFormat::Gzip));
        assert_eq!(tar_by_name("a.tgz"), Some(CompressionFormat::Gzip));
        assert_eq!(tar_by_name("a.tar"), Some(CompressionFormat::Tar));
        assert_eq!(tar_by_name("a.gz"), None);
        assert!(content_fits(CompressionFormat::Gzip, &[0x1F, 0x8B, 8]));
        assert!(!content_fits(CompressionFormat::Gzip, b"PK\x03\x04"));
    }

    #[test]
    fn nine_z_is_found_by_content() {
        let dir = std::env::temp_dir().join(format!("nine_z_router_{}", std::process::id()));
        fs::create_dir_all(&dir).expect("mkdir");
        let p = dir.join("renamed.bin");
        let mut bytes = NINE_Z_MAGIC.to_vec();
        bytes.extend_from_slice(&[0u8; 60]);
        fs::write(&p, &bytes).expect("write");
        assert_eq!(
            choose(&p).expect("choose"),
            Engine::Native(CompressionFormat::NineZ)
        );
        // A .tar.gz whose content is not gzip does not go to the TAR engine.
        let q = dir.join("fake.tar.gz");
        fs::write(&q, b"PK\x03\x04 not really gzip").expect("write");
        assert_ne!(
            choose(&q).ok(),
            Some(Engine::Native(CompressionFormat::Gzip))
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
