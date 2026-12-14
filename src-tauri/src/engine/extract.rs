use crate::error::AppError;
use crate::models::{CompressionFormat, ExtractOptions, ProgressPayload};
use crate::task_manager::TaskManager;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;
use tauri::ipc::Channel;
use zip::ZipArchive;

pub fn extract_archive(
    options: ExtractOptions,
    cancel_flag: Arc<AtomicBool>,
    progress: &Channel<ProgressPayload>,
) -> Result<(), AppError> {
    let dest_dir = PathBuf::from(&options.destination);
    fs::create_dir_all(&dest_dir)?;

    let archive_path = Path::new(&options.archive_path);
    if !archive_path.exists() {
        return Err(AppError::new(format!(
            "Archive does not exist: {}",
            options.archive_path
        )));
    }

    let engine = crate::engine::format_router::choose(archive_path)?;

    // Zip-bomb guard for the built-in formats whose list is quick to read
    // (the 7-Zip engine checks its own formats while it extracts).
    if let crate::engine::format_router::Engine::Native(
        CompressionFormat::NineZ | CompressionFormat::Zip | CompressionFormat::SevenZ,
    ) = engine
        && !options.allow_large
        && let Ok(entries) = crate::engine::list::list_archive_contents(
            &options.archive_path,
            options.password.clone(),
        )
    {
        let declared: u64 = entries
            .iter()
            .filter(|e| !e.is_dir && options.wants(&e.path))
            .map(|e| e.size)
            .sum();
        check_unpack_size(declared, volume_set_size(archive_path), false)?;
    }

    let task_id = &options.task_id;
    let _ = progress.send(ProgressPayload {
        task_id: task_id.clone(),
        phase: "extracting".to_string(),
        current_file: "Opening archive...".to_string(),
        files_processed: 0,
        total_files: 0,
        bytes_processed: 0,
        total_bytes: 0,
        percent: 0.0,
        speed_mb_per_sec: 0.0,
    });

    let detected_format = match engine {
        crate::engine::format_router::Engine::Native(format) => format,
        #[cfg(windows)]
        crate::engine::format_router::Engine::Bridge => {
            crate::engine::sevenzip_bridge::extract(&options, &dest_dir, &cancel_flag, progress)?;
            send_done(&options, progress);
            return Ok(());
        }
        #[cfg(not(windows))]
        crate::engine::format_router::Engine::Bridge => {
            return Err(AppError::new("Unsupported archive format"));
        }
    };

    match detected_format {
        CompressionFormat::NineZ => {
            crate::engine::nine_z_format::extract_nine_z(
                &options,
                &dest_dir,
                &cancel_flag,
                progress,
            )?;
        }
        CompressionFormat::Zip => {
            extract_zip(&options, &dest_dir, &cancel_flag, progress)?;
        }
        CompressionFormat::SevenZ => {
            extract_7z(&options, &dest_dir, &cancel_flag, progress)?;
        }
        tar_family => {
            let reader = open_tar_stream(tar_family, File::open(archive_path)?)?;
            extract_tar(reader, &options, &dest_dir, &cancel_flag, progress)?;
        }
    }

    send_done(&options, progress);
    Ok(())
}

fn send_done(options: &ExtractOptions, progress: &Channel<ProgressPayload>) {
    let _ = progress.send(ProgressPayload {
        task_id: options.task_id.clone(),
        phase: "done".to_string(),
        current_file: "Extraction completed successfully".to_string(),
        files_processed: 1,
        total_files: 1,
        bytes_processed: 0,
        total_bytes: 0,
        percent: 100.0,
        speed_mb_per_sec: 0.0,
    });
}

/// Opens the decompressed TAR stream of a TAR-based format.
pub(crate) fn open_tar_stream<'a>(
    format: CompressionFormat,
    source: impl Read + 'a,
) -> Result<Box<dyn Read + 'a>, AppError> {
    let source = BufReader::new(source);
    Ok(match format {
        CompressionFormat::Tar => Box::new(source),
        CompressionFormat::Gzip => Box::new(flate2::read::GzDecoder::new(source)),
        CompressionFormat::Bzip2 => Box::new(bzip2::read::BzDecoder::new(source)),
        CompressionFormat::Xz => Box::new(lzma_rust2::XzReader::new(source, true)),
        CompressionFormat::Zstd => Box::new(
            zstd::stream::Decoder::new(source)
                .map_err(|e| AppError::new(format!("Zstandard decoder error: {}", e)))?,
        ),
        CompressionFormat::Lz4 => Box::new(lz4_flex::frame::FrameDecoder::new(source)),
        CompressionFormat::Brotli => Box::new(brotli::Decompressor::new(source, 4096)),
        CompressionFormat::NineZ
        | CompressionFormat::Zip
        | CompressionFormat::SevenZ
        | CompressionFormat::Wim => {
            return Err(AppError::new("Not a TAR-based archive format"));
        }
    })
}

/// Joins an archive path onto the destination, refusing anything that could
/// escape it: "..", absolute paths and drive letters such as "C:".
pub(crate) fn safe_join(base: &Path, rel: &str) -> Result<PathBuf, AppError> {
    use std::path::Component;
    let clean_rel = rel.replace('\\', "/");
    if starts_with_drive_letter(&clean_rel) {
        return Err(AppError::new(format!(
            "Security warning: blocked unsafe path in archive: {}",
            rel
        )));
    }
    let mut target = base.to_path_buf();
    for part in Path::new(&clean_rel).components() {
        match part {
            Component::Normal(p) => target.push(safe_component(&p.to_string_lossy())),
            Component::CurDir => {}
            _ => {
                return Err(AppError::new(format!(
                    "Security warning: blocked unsafe path in archive: {}",
                    rel
                )));
            }
        }
    }
    Ok(target)
}

/// Makes one file or folder name safe to create on Windows: characters
/// Windows does not allow become "_", trailing dots and spaces are removed,
/// and device names (CON, NUL, COM1, ...) get a "_" in front, as 7-Zip does.
/// Other systems keep the name as it is.
pub(crate) fn safe_component(name: &str) -> String {
    if !cfg!(windows) {
        return name.to_string();
    }
    let mut out: String = name
        .chars()
        .map(|c| {
            if c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    while out.ends_with('.') || out.ends_with(' ') {
        out.pop();
    }
    if out.is_empty() {
        return "_".to_string();
    }
    let stem = out
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit()
        && stem.as_bytes()[3] != b'0');
    if reserved {
        out.insert(0, '_');
    }
    out
}

/// True for names such as "C:/Windows/file.txt". Windows sees these as
/// absolute paths; Linux would not, so they are checked by hand, and an
/// archive is treated the same on both systems.
pub(crate) fn starts_with_drive_letter(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Archives may unpack to this much without a question, whatever their size.
pub(crate) const BOMB_MIN_BYTES: u64 = 1 << 30;
/// Above `BOMB_MIN_BYTES`, an archive that grows more than this many times
/// its own size needs the user's OK ("zip bomb" guard).
pub(crate) const BOMB_RATIO: u64 = 100;

/// The most an archive may unpack to without asking: 1 GB, or 100 times
/// its own size, or what it declares, whichever is largest.
pub(crate) fn unpack_budget(declared: u64, packed: u64, min: u64) -> u64 {
    min.max(packed.saturating_mul(BOMB_RATIO)).max(declared)
}

/// Refuses (with the code "large_unpack", so the window can ask) an archive
/// whose files add up to more than 1 GB and more than 100 times its size.
pub(crate) fn check_unpack_size(declared: u64, packed: u64, allow: bool) -> Result<(), AppError> {
    if !allow && declared > unpack_budget(0, packed, BOMB_MIN_BYTES) {
        return Err(AppError::large_unpack(declared, packed));
    }
    Ok(())
}

/// The size of an archive on disk, with all its parts when it is split
/// ("name.7z.001", "name.part1.rar", "name.zip" + "name.z01").
pub(crate) fn volume_set_size(archive: &Path) -> u64 {
    let own = fs::metadata(archive).map(|m| m.len()).unwrap_or(0);
    let (Some(folder), Some(name)) = (archive.parent(), archive.file_name()) else {
        return own;
    };
    let name = name.to_string_lossy().to_lowercase();
    // The part of the name all parts share, and a test for the other parts.
    let same_set: Box<dyn Fn(&str) -> bool> = if let Some((base, num)) = name.rsplit_once('.')
        && num.len() >= 3
        && num.bytes().all(|b| b.is_ascii_digit())
    {
        let base = format!("{base}.");
        Box::new(move |n: &str| {
            n.strip_prefix(&base)
                .is_some_and(|rest| rest.len() >= 3 && rest.bytes().all(|b| b.is_ascii_digit()))
        })
    } else if let Some(pos) = name.rfind(".part")
        && name.ends_with(".rar")
    {
        let base = name[..pos + 5].to_string();
        Box::new(move |n: &str| {
            n.strip_prefix(&base)
                .and_then(|r| r.strip_suffix(".rar"))
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        })
    } else if let Some(base) = name.strip_suffix(".zip") {
        let base = format!("{base}.z");
        Box::new(move |n: &str| {
            n.strip_prefix(&base)
                .is_some_and(|d| d.len() >= 2 && d.bytes().all(|b| b.is_ascii_digit()))
        })
    } else {
        return own;
    };
    let others: u64 = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            n != name && same_set(&n)
        })
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum();
    own + others
}

/// Writes one extracted file to "<name>.9z-part" first and renames it into
/// place only when it is complete, so a damaged file never leaves a broken,
/// half-written file behind.
fn write_file(target: &Path, data: &mut dyn Read) -> Result<u64, AppError> {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(".9z-part");
    let temp = target.with_file_name(name);
    let result = (|| -> Result<u64, AppError> {
        let mut out = std::io::BufWriter::new(File::create(&temp)?);
        let written = std::io::copy(data, &mut out)?;
        std::io::Write::flush(&mut out)?;
        drop(out);
        fs::rename(&temp, target)?;
        Ok(written)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn extract_zip(
    options: &ExtractOptions,
    dest_dir: &Path,
    cancel_flag: &Arc<AtomicBool>,
    progress: &Channel<ProgressPayload>,
) -> Result<(), AppError> {
    let file = File::open(&options.archive_path)?;
    let mut archive = ZipArchive::new(BufReader::new(file))?;
    let total_files = archive.len();
    let start_time = Instant::now();
    let mut last_emit = Instant::now();
    let mut bytes_processed = 0u64;
    let mut damaged: Vec<String> = Vec::new();

    for i in 0..total_files {
        if TaskManager::is_cancelled(cancel_flag) {
            return Err(AppError::new("Extraction cancelled by user"));
        }

        let mut entry = match &options.password {
            Some(pass) if !pass.is_empty() => archive.by_index_decrypt(i, pass.as_bytes())?,
            _ => archive.by_index(i)?,
        };

        let raw_name = entry.name().to_string();
        if !options.wants(&raw_name) {
            continue;
        }
        let target_path = safe_join(dest_dir, &raw_name)?;

        if entry.is_dir() {
            fs::create_dir_all(&target_path)?;
        } else {
            if let Some(parent) = target_path.parent() {
                fs::create_dir_all(parent)?;
            }
            if target_path.exists() && !options.overwrite {
                continue;
            }
            // A damaged file is listed, and the others still come out.
            match write_file(&target_path, &mut entry) {
                Ok(copied) => bytes_processed += copied,
                Err(_) => damaged.push(raw_name.clone()),
            }
        }

        if last_emit.elapsed().as_millis() >= 100 || i == total_files - 1 {
            let elapsed = start_time.elapsed().as_secs_f32().max(0.001);
            let speed = (bytes_processed as f32 / (1024.0 * 1024.0)) / elapsed;
            let percent = ((i + 1) as f32 / total_files as f32) * 100.0;

            let _ = progress.send(ProgressPayload {
                task_id: options.task_id.clone(),
                phase: "extracting".to_string(),
                current_file: raw_name,
                files_processed: i + 1,
                total_files,
                bytes_processed,
                total_bytes: bytes_processed,
                percent,
                speed_mb_per_sec: speed,
            });
            last_emit = Instant::now();
        }
    }

    if damaged.is_empty() {
        Ok(())
    } else {
        Err(AppError::partly_damaged(&damaged))
    }
}

fn extract_7z(
    options: &ExtractOptions,
    dest_dir: &Path,
    cancel_flag: &Arc<AtomicBool>,
    progress: &Channel<ProgressPayload>,
) -> Result<(), AppError> {
    let mut reader = open_7z(&options.archive_path, options.password.as_deref())?;
    let total_files = reader.archive().files.len();
    let start_time = Instant::now();
    let mut last_emit = Instant::now();
    let mut bytes_processed = 0u64;
    let mut count = 0usize;
    // Errors from inside the callback, kept with their own message.
    let mut failure: Option<AppError> = None;
    let mut damaged: Vec<String> = Vec::new();
    let mut extracted = 0usize;

    let result = reader.for_each_entries(|entry, data| {
        if TaskManager::is_cancelled(cancel_flag) {
            failure = Some(AppError::new("Extraction cancelled by user"));
            return Ok(false);
        }
        let step = (|| -> Result<(), AppError> {
            if !options.wants(entry.name()) {
                // Solid 7z data is read in order, so pass over it.
                std::io::copy(data, &mut std::io::sink())?;
                return Ok(());
            }
            let target_path = safe_join(dest_dir, entry.name())?;
            if entry.is_directory() {
                fs::create_dir_all(&target_path)?;
                return Ok(());
            }
            if let Some(parent) = target_path.parent() {
                fs::create_dir_all(parent)?;
            }
            if target_path.exists() && !options.overwrite {
                std::io::copy(data, &mut std::io::sink())?;
                return Ok(());
            }
            match write_file(&target_path, data) {
                Ok(copied) => {
                    bytes_processed += copied;
                    extracted += 1;
                }
                // A damaged file is listed, and the others still come out.
                Err(_) => damaged.push(entry.name().to_string()),
            }
            Ok(())
        })();
        if let Err(e) = step {
            failure = Some(e);
            return Ok(false);
        }

        count += 1;
        if last_emit.elapsed().as_millis() >= 100 || count == total_files {
            let elapsed = start_time.elapsed().as_secs_f32().max(0.001);
            let _ = progress.send(ProgressPayload {
                task_id: options.task_id.clone(),
                phase: "extracting".to_string(),
                current_file: entry.name().to_string(),
                files_processed: count,
                total_files,
                bytes_processed,
                total_bytes: bytes_processed,
                percent: count as f32 / total_files.max(1) as f32 * 100.0,
                speed_mb_per_sec: (bytes_processed as f32 / (1024.0 * 1024.0)) / elapsed,
            });
            last_emit = Instant::now();
        }
        Ok(true)
    });

    // With a wrong password, AES gives garbage that the decoder rejects.
    let with_password = options.password.as_deref().is_some_and(|p| !p.is_empty());
    if let Some(e) = failure {
        return Err(if with_password && e.code.is_none() && !e.is_cancel() {
            AppError::wrong_password()
        } else {
            e
        });
    }
    if !damaged.is_empty() {
        return Err(if with_password && extracted == 0 {
            AppError::wrong_password()
        } else {
            AppError::partly_damaged(&damaged)
        });
    }
    result.map_err(AppError::from)
}

pub(crate) fn open_7z(
    archive_path: &str,
    password: Option<&str>,
) -> Result<sevenz_rust2::ArchiveReader<File>, AppError> {
    let password = match password {
        Some(p) if !p.is_empty() => p.into(),
        _ => sevenz_rust2::Password::empty(),
    };
    sevenz_rust2::ArchiveReader::open(archive_path, password).map_err(AppError::from)
}

fn extract_tar<R: Read>(
    reader: R,
    options: &ExtractOptions,
    dest_dir: &Path,
    cancel_flag: &Arc<AtomicBool>,
    progress: &Channel<ProgressPayload>,
) -> Result<(), AppError> {
    let mut archive = tar::Archive::new(reader);
    let start_time = Instant::now();
    let mut last_emit = Instant::now();
    let mut bytes_processed = 0u64;
    let mut count = 0;

    for entry_res in archive.entries()? {
        if TaskManager::is_cancelled(cancel_flag) {
            return Err(AppError::new("Extraction cancelled by user"));
        }

        let mut entry = entry_res?;
        let path = entry.path()?.to_string_lossy().to_string();
        if !options.wants(&path) {
            continue;
        }
        let target_path = safe_join(dest_dir, &path)?;

        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(&target_path)?;
        } else {
            if let Some(parent) = target_path.parent() {
                fs::create_dir_all(parent)?;
            }
            if target_path.exists() && !options.overwrite {
                continue;
            }
            // In a compressed TAR, nothing after damaged data can be trusted.
            match write_file(&target_path, &mut entry) {
                Ok(copied) => bytes_processed += copied,
                Err(_) => {
                    return Err(AppError::new(format!(
                        "{} is damaged, so it and the files after it could not be extracted. \
                         The files before it were extracted.",
                        path
                    )));
                }
            }
        }

        count += 1;
        if last_emit.elapsed().as_millis() >= 100 {
            let elapsed = start_time.elapsed().as_secs_f32().max(0.001);
            let speed = (bytes_processed as f32 / (1024.0 * 1024.0)) / elapsed;

            let _ = progress.send(ProgressPayload {
                task_id: options.task_id.clone(),
                phase: "extracting".to_string(),
                current_file: path,
                files_processed: count,
                total_files: count + 1,
                bytes_processed,
                total_bytes: bytes_processed,
                percent: 50.0,
                speed_mb_per_sec: speed,
            });
            last_emit = Instant::now();
        }
    }

    read_to_end_checked(archive.into_inner()).map_err(|_| {
        AppError::new(
            "The archive is damaged: its checksum does not match. Some extracted files may be \
             wrong. Extract again from an intact copy of the archive.",
        )
    })?;
    Ok(())
}

/// Reads what is left of a decompressed stream after the TAR end marker.
/// The compressed formats (xz, gzip, zstd, ...) check their checksum only at
/// the very end, so stopping early would let damaged data pass unnoticed.
pub(crate) fn read_to_end_checked(mut rest: impl Read) -> std::io::Result<u64> {
    std::io::copy(&mut rest, &mut std::io::sink())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_paths_are_refused() {
        let base = Path::new("dest");
        for bad in [
            "../x",
            "a/../../x",
            "/etc/passwd",
            "C:/Windows/x",
            "c:x",
            "\\\\server\\share\\x",
        ] {
            assert!(safe_join(base, bad).is_err(), "{bad} was allowed");
        }
        assert_eq!(
            safe_join(base, "a/./b.txt").expect("ok"),
            base.join("a").join("b.txt")
        );
    }

    #[test]
    #[cfg(windows)]
    fn reserved_names_and_bad_characters() {
        for (name, safe) in [
            ("CON", "_CON"),
            ("con.txt", "_con.txt"),
            ("NUL.tar.gz", "_NUL.tar.gz"),
            ("Aux", "_Aux"),
            ("COM9.log", "_COM9.log"),
            ("LPT1", "_LPT1"),
            ("CONOUT$", "_CONOUT$"),
            ("COM0", "COM0"),
            ("CONSOLE.txt", "CONSOLE.txt"),
            ("name. . ", "name"),
            ("...", "_"),
            ("a<b>c:d\"e|f?g*h", "a_b_c_d_e_f_g_h"),
            ("tab\there", "tab_here"),
        ] {
            assert_eq!(safe_component(name), safe, "{name:?}");
        }
    }

    #[test]
    fn zip_bomb_limits() {
        // Small archives may always unpack to 1 GB.
        assert!(check_unpack_size(BOMB_MIN_BYTES, 1, false).is_ok());
        // Above 1 GB, up to 100 times the archive's size is fine.
        assert!(check_unpack_size(2 * BOMB_MIN_BYTES, BOMB_MIN_BYTES / 10, false).is_ok());
        let err = check_unpack_size(BOMB_MIN_BYTES + 1, 1000, false).expect_err("bomb");
        assert_eq!(err.code, Some("large_unpack"));
        // The user's OK lets it through.
        assert!(check_unpack_size(u64::MAX, 1, true).is_ok());
        assert_eq!(unpack_budget(0, 10, 1 << 20), 1 << 20);
        assert_eq!(unpack_budget(5 << 30, 10, 1 << 20), 5 << 30);
        assert_eq!(unpack_budget(0, 1 << 30, 1 << 20), 100 << 30);
    }

    #[test]
    fn split_archives_count_all_their_parts() {
        let dir = std::env::temp_dir().join(format!("nine_z_volumes_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let write = |n: &str, len: usize| fs::write(dir.join(n), vec![0u8; len]).expect("write");
        write("a.7z.001", 100);
        write("a.7z.002", 100);
        write("a.7z.003", 50);
        write("b.part1.rar", 70);
        write("b.part2.rar", 30);
        write("c.zip", 40);
        write("c.z01", 60);
        write("other.7z.001", 999);
        write("plain.iso", 10);
        assert_eq!(volume_set_size(&dir.join("a.7z.001")), 250);
        assert_eq!(volume_set_size(&dir.join("b.part1.rar")), 100);
        assert_eq!(volume_set_size(&dir.join("c.zip")), 100);
        assert_eq!(volume_set_size(&dir.join("plain.iso")), 10);
        let _ = fs::remove_dir_all(&dir);
    }
}
