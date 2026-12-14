//! Tests of the 7-Zip engine bridge with real archives made by the official
//! 7z.exe, and with the sample files in "Samples for 9-zip". Every list and
//! every extracted file is compared with what 7z.exe itself gives.
//!
//! The tests are skipped (with a message) when the samples are missing.

use crate::engine::extract::extract_archive;
use crate::engine::list::list_archive_contents;
use crate::engine::test::test_archive;
use crate::models::{ExtractOptions, ProgressPayload};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tauri::ipc::Channel;

fn samples() -> PathBuf {
    PathBuf::from(std::env::var("NINEZIP_SAMPLES").unwrap_or_else(|_| r"tests\samples".into()))
}

fn seven_zip_exe() -> Option<PathBuf> {
    let p = samples().join("7-Zip 26.02 reference").join("7z.exe");
    p.is_file().then_some(p)
}

/// Tests that time something (Cancel) or use every CPU core run one at a
/// time, so a busy machine cannot make a timing check fail.
static HEAVY: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn heavy() -> std::sync::MutexGuard<'static, ()> {
    HEAVY.lock().unwrap_or_else(|p| p.into_inner())
}

fn channel() -> Channel<ProgressPayload> {
    Channel::new(|_| Ok(()))
}

struct Temp(PathBuf);
impl Temp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "nine_z_bridge_{}_{}_{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&p).expect("temp dir");
        Temp(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha(p: &Path) -> String {
    let mut h = Sha256::new();
    let mut f = fs::File::open(p).expect("open");
    std::io::copy(&mut f, &mut h).expect("hash");
    format!("{:x}", h.finalize())
}

/// Relative path (with "/") -> SHA-256 of every file under `root`.
fn tree(root: &Path) -> BTreeMap<String, String> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            let rel = e
                .path()
                .strip_prefix(root)
                .expect("rel")
                .to_string_lossy()
                .replace('\\', "/");
            (rel, sha(e.path()))
        })
        .collect()
}

fn seven(args: &[&str], cwd: &Path) {
    let exe = seven_zip_exe().expect("7z.exe");
    let out = Command::new(exe)
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run 7z.exe");
    assert!(
        out.status.success(),
        "7z.exe {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stdout)
    );
}

fn extract_ours(
    archive: &Path,
    dest: &Path,
    password: Option<&str>,
) -> Result<(), crate::error::AppError> {
    extract_archive(
        ExtractOptions {
            archive_path: archive.to_string_lossy().to_string(),
            destination: dest.to_string_lossy().to_string(),
            password: password.map(str::to_string),
            overwrite: true,
            task_id: "t".into(),
            entries: None,
            allow_large: false,
        },
        Arc::new(AtomicBool::new(false)),
        &channel(),
    )
}

/// The files and sizes 9-zip lists (folders left out).
fn listed(archive: &Path, password: Option<&str>) -> BTreeMap<String, u64> {
    list_archive_contents(&archive.to_string_lossy(), password.map(str::to_string))
        .expect("list")
        .into_iter()
        .filter(|e| !e.is_dir)
        .map(|e| (e.path, e.size))
        .collect()
}

/// Compares 9-zip with 7z.exe on one archive: the list of files and sizes,
/// and every extracted byte (SHA-256).
fn same_as_7zip(archive: &Path, password: Option<&str>) -> (usize, u64) {
    let theirs = Temp::new("theirs");
    let ours = Temp::new("ours");
    let mut args = vec![
        "x".to_string(),
        "-y".into(),
        format!("-o{}", theirs.0.display()),
    ];
    if let Some(p) = password {
        args.push(format!("-p{p}"));
    }
    args.push(archive.to_string_lossy().to_string());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    seven(&args, &theirs.0);
    extract_ours(archive, &ours.0, password).expect("9-zip extract");
    let a = tree(&theirs.0);
    let b = tree(&ours.0);
    assert_eq!(
        a.keys().collect::<Vec<_>>(),
        b.keys().collect::<Vec<_>>(),
        "file names differ for {}",
        archive.display()
    );
    let different: Vec<&String> = a
        .iter()
        .filter(|(k, v)| b.get(*k) != Some(v))
        .map(|(k, _)| k)
        .collect();
    assert!(
        different.is_empty(),
        "different bytes in {}: {:?}",
        archive.display(),
        different
    );

    // The list: the same files with the same sizes as "7z l". A size the
    // archive does not store (7-Zip shows it blank) is not compared.
    let list = listed(archive, password);
    let mut theirs_list = list_by_7zip(archive, password);
    if theirs_list.is_empty() {
        // A single compressed stream (.bz2, ...): 7-Zip lists no name and
        // names the file after the archive when it extracts it.
        theirs_list = a.keys().map(|k| (k.clone(), None)).collect();
    }
    let names: Vec<&String> = theirs_list.keys().collect();
    assert_eq!(
        list.keys().collect::<Vec<_>>(),
        names,
        "listed names differ for {}",
        archive.display()
    );
    for (path, size) in &theirs_list {
        if let Some(size) = size {
            assert_eq!(
                list.get(path),
                Some(size),
                "listed size of {path} in {}",
                archive.display()
            );
        }
    }
    (a.len(), list.values().sum())
}

/// Files and sizes from "7z l -slt" (None: no size stored).
fn list_by_7zip(archive: &Path, password: Option<&str>) -> BTreeMap<String, Option<u64>> {
    let exe = seven_zip_exe().expect("7z.exe");
    let mut cmd = Command::new(exe);
    cmd.args(["l", "-slt", "-sccUTF-8"]);
    if let Some(p) = password {
        cmd.arg(format!("-p{p}"));
    }
    let out = cmd.arg(archive).output().expect("7z l");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    // Items follow the "----------" line; each starts with "Path = ".
    let body = text.split("\n----------").nth(1).unwrap_or("");
    let mut map = BTreeMap::new();
    for block in body.split("\nPath = ").skip(1) {
        let mut lines = block.lines();
        let path = lines.next().unwrap_or("").trim().replace('\\', "/");
        let mut size = None;
        let mut folder = false;
        for line in lines {
            if let Some(v) = line.strip_prefix("Size = ") {
                size = v.trim().parse::<u64>().ok();
            }
            let line = line.trim();
            if line == "Folder = +" || line.starts_with("Attributes = D") {
                folder = true;
            }
        }
        if !folder {
            map.insert(path, size);
        }
    }
    map
}

/// A small folder with the kinds of files archives meet: text, random
/// bytes, an empty file, an empty folder, nested folders, non-English names.
fn make_source(root: &Path) -> PathBuf {
    let src = root.join("source");
    fs::create_dir_all(src.join("docs/deep/deeper")).expect("mkdir");
    fs::create_dir_all(src.join("empty folder")).expect("mkdir");
    fs::write(src.join("readme.txt"), "Hello from 9-zip.\r\n".repeat(500)).expect("w");
    fs::write(src.join("docs/notes.md"), "# Notes\n".repeat(2000)).expect("w");
    fs::write(src.join("docs/deep/deeper/empty.bin"), b"").expect("w");
    fs::write(src.join("docs/विद्यासागर.txt"), "Unicode name").expect("w");
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let random: Vec<u8> = (0..300_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    fs::write(src.join("docs/random.bin"), &random).expect("w");
    src
}

#[test]
fn engine_loads_and_knows_the_formats() {
    if seven_zip_exe().is_none() {
        eprintln!("samples not found, skipping");
        return;
    }
    let names: Vec<String> = crate::engine::sevenzip_bridge::formats()
        .into_iter()
        .map(|f| f.name)
        .collect();
    println!("7z.dll formats ({}): {}", names.len(), names.join(", "));
    for needed in [
        "7z", "zip", "Rar", "Rar5", "Nsis", "Iso", "Udf", "Cab", "wim", "Compound", "Split",
    ] {
        assert!(
            names.iter().any(|n| n.eq_ignore_ascii_case(needed)),
            "7z.dll has no {needed} format"
        );
    }
}

#[test]
fn sample_installers_and_zip_match_7zip() {
    if seven_zip_exe().is_none() {
        eprintln!("samples not found, skipping");
        return;
    }
    let _one_at_a_time = heavy();
    let tess = samples().join("tesseract-ocr-w64-setup-5.4.0.20240606.exe");
    assert_eq!(
        crate::engine::sevenzip_bridge::format_name(&tess).as_deref(),
        Some("Nsis")
    );
    let (files, bytes) = same_as_7zip(&tess, None);
    println!("Tesseract: {files} files, {bytes} bytes");
    assert_eq!((files, bytes), (139, 249_419_678));

    let sz = samples().join("7z2602-x64.exe");
    assert_eq!(
        crate::engine::sevenzip_bridge::format_name(&sz).as_deref(),
        Some("7z")
    );
    assert_eq!(same_as_7zip(&sz, None), (107, 5_906_271));

    let zip = samples().join("Eazy PDF Creator OCR Pack.zip");
    assert_eq!(same_as_7zip(&zip, None), (85, 174_805_061));
}

#[test]
fn archives_made_by_7zip_match_in_every_format() {
    if seven_zip_exe().is_none() {
        eprintln!("samples not found, skipping");
        return;
    }
    let t = Temp::new("formats");
    let src = make_source(&t.0);
    let a = t.0.join("a");
    fs::create_dir_all(&a).expect("mkdir");
    let s = src.to_string_lossy().to_string();
    // (archive name, 7z.exe switches)
    let cases: &[(&str, &[&str])] = &[
        ("lzma2.7z", &["-t7z"]),
        ("ppmd.7z", &["-t7z", "-m0=PPMd"]),
        ("bzip2.7z", &["-t7z", "-m0=BZip2"]),
        ("deflate.zip", &["-tzip"]),
        ("deflate64.zip", &["-tzip", "-mm=Deflate64"]),
        ("bzip2.zip", &["-tzip", "-mm=BZip2"]),
        ("lzma.zip", &["-tzip", "-mm=LZMA"]),
        ("store.zip", &["-tzip", "-mx=0"]),
        ("plain.tar", &["-ttar"]),
        ("image.wim", &["-twim"]),
    ];
    for (name, switches) in cases {
        let archive = a.join(name);
        let mut args = vec!["a"];
        args.extend_from_slice(switches);
        let archive_s = archive.to_string_lossy().to_string();
        args.push(&archive_s);
        args.push(&s);
        seven(&args, &t.0);
        let (files, _) = same_as_7zip(&archive, None);
        assert_eq!(files, 5, "{name}");
        // Test reads every file and checks it.
        let report = test_archive(
            &archive.to_string_lossy(),
            None,
            "t",
            &Arc::new(AtomicBool::new(false)),
            &channel(),
        )
        .unwrap_or_else(|e| panic!("Test {name}: {}", e.message));
        assert_eq!(report.files, 5, "Test {name}");
        println!("{name}: list, bytes and Test match 7z.exe");
    }

    // Single-file compressors: the item is named after the archive.
    let one = src.join("readme.txt").to_string_lossy().to_string();
    for (name, kind) in [
        ("readme.txt.gz", "gzip"),
        ("readme.txt.bz2", "bzip2"),
        ("readme.txt.xz", "xz"),
    ] {
        let archive = a.join(name);
        seven(
            &["a", &format!("-t{kind}"), &archive.to_string_lossy(), &one],
            &t.0,
        );
        // bzip2 stores no size, so only the bytes are compared.
        let (files, _) = same_as_7zip(&archive, None);
        assert_eq!(files, 1, "{name}");
        println!("{name}: matches 7z.exe");
    }
}

#[test]
fn passwords_split_archives_and_nested_archives() {
    if seven_zip_exe().is_none() {
        eprintln!("samples not found, skipping");
        return;
    }
    let t = Temp::new("pw");
    let src = make_source(&t.0);
    let s = src.to_string_lossy().to_string();
    let code = |r: Result<(), crate::error::AppError>| r.err().and_then(|e| e.code);

    // ZIP with AES-256: listing works, extracting asks for the password.
    let zip = t.0.join("aes.zip");
    seven(
        &[
            "a",
            "-tzip",
            "-mem=AES256",
            "-psecret",
            &zip.to_string_lossy(),
            &s,
        ],
        &t.0,
    );
    assert_eq!(listed(&zip, None).len(), 5);
    let out = Temp::new("pw_out");
    assert_eq!(
        code(extract_ours(&zip, &out.0, None)),
        Some("password_required")
    );
    assert_eq!(
        code(extract_ours(&zip, &out.0, Some("wrong"))),
        Some("wrong_password")
    );
    same_as_7zip(&zip, Some("secret"));

    // ZIP with the old ZipCrypto.
    let zc = t.0.join("zipcrypto.zip");
    seven(
        &[
            "a",
            "-tzip",
            "-mem=ZipCrypto",
            "-psecret",
            &zc.to_string_lossy(),
            &s,
        ],
        &t.0,
    );
    assert_eq!(
        code(extract_ours(&zc, &out.0, Some("wrong"))),
        Some("wrong_password")
    );
    same_as_7zip(&zc, Some("secret"));

    // 7z with encrypted file names: even the list needs the password.
    let enc = t.0.join("names.7z");
    seven(
        &[
            "a",
            "-t7z",
            "-mhe=on",
            "-psecret",
            &enc.to_string_lossy(),
            &s,
        ],
        &t.0,
    );
    let err = list_archive_contents(&enc.to_string_lossy(), None).expect_err("needs password");
    assert_eq!(err.code, Some("password_required"));
    let err =
        list_archive_contents(&enc.to_string_lossy(), Some("wrong".into())).expect_err("wrong");
    assert_eq!(err.code, Some("wrong_password"));
    same_as_7zip(&enc, Some("secret"));

    // A 7z archive in parts of 100 KB opens from its first part.
    let parts = t.0.join("parts");
    fs::create_dir_all(&parts).expect("mkdir");
    let vol = parts.join("split.7z");
    seven(
        &["a", "-t7z", "-mx=0", "-v100k", &vol.to_string_lossy(), &s],
        &t.0,
    );
    let first = parts.join("split.7z.001");
    assert!(
        parts.join("split.7z.003").exists(),
        "7z.exe made fewer parts than expected"
    );
    assert_eq!(same_as_7zip(&first, None).0, 5);

    // A ZIP split by 7-Zip (name.zip.001, ...) opens from its first part too.
    let zvol = parts.join("split.zip");
    seven(
        &["a", "-tzip", "-mx=0", "-v100k", &zvol.to_string_lossy(), &s],
        &t.0,
    );
    assert_eq!(same_as_7zip(&parts.join("split.zip.001"), None).0, 5);

    // The last part missing: a clear error, not a half archive.
    let mut zparts: Vec<PathBuf> = fs::read_dir(&parts)
        .expect("dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().contains("split.zip."))
        .collect();
    zparts.sort();
    assert!(
        zparts.len() >= 3,
        "7z.exe made fewer ZIP parts than expected"
    );
    let last = zparts.pop().expect("last part");
    let kept = parts.join("kept-last-part");
    fs::rename(&last, &kept).expect("move last part");
    let lost = Temp::new("lost_last");
    let r = extract_ours(&parts.join("split.zip.001"), &lost.0, None);
    println!(
        "last part missing: {:?}",
        r.as_ref().err().map(|e| e.message.clone())
    );
    assert!(r.is_err(), "a missing last part was not reported");
    fs::rename(&kept, &last).expect("restore last part");

    // A missing middle part: a clear error, never wrong files.
    fs::remove_file(parts.join("split.7z.002")).expect("remove part");
    let gone = Temp::new("missing_part");
    let r = extract_ours(&first, &gone.0, None);
    assert!(r.is_err(), "a missing part was not reported");
    println!(
        "missing part: {}",
        r.err().map(|e| e.message).unwrap_or_default()
    );
    assert!(
        !tree(&gone.0).keys().any(|k| k.ends_with(".9z-part")),
        "a partial file was left"
    );

    // A ZIP inside a 7z: extract the inner file, then open it.
    let nested = t.0.join("outer.7z");
    seven(
        &[
            "a",
            "-t7z",
            &nested.to_string_lossy(),
            &zip.to_string_lossy(),
        ],
        &t.0,
    );
    let n_out = Temp::new("nested");
    extract_ours(&nested, &n_out.0, None).expect("outer");
    assert_eq!(listed(&n_out.0.join("aes.zip"), None).len(), 5);

    // A file with a wrong extension opens by its contents.
    let renamed = t.0.join("really-a-7z.dat");
    fs::copy(t.0.join("names.7z"), &renamed).expect("copy");
    assert_eq!(listed(&renamed, Some("secret")).len(), 5);
}

#[test]
fn damaged_and_truncated_archives_are_reported() {
    if seven_zip_exe().is_none() {
        eprintln!("samples not found, skipping");
        return;
    }
    let t = Temp::new("damage");
    let src = make_source(&t.0);
    let s = src.to_string_lossy().to_string();
    for kind in ["7z", "zip"] {
        let archive = t.0.join(format!("good.{kind}"));
        seven(
            &[
                "a",
                &format!("-t{kind}"),
                "-mx=1",
                &archive.to_string_lossy(),
                &s,
            ],
            &t.0,
        );
        let mut bytes = fs::read(&archive).expect("read");

        // Damaged in the middle: Test and Extract report it.
        let mut bad = bytes.clone();
        let mid = bad.len() / 3;
        for b in &mut bad[mid..mid + 64] {
            *b ^= 0x5A;
        }
        let damaged = t.0.join(format!("damaged.{kind}"));
        fs::write(&damaged, &bad).expect("write");
        let r = test_archive(
            &damaged.to_string_lossy(),
            None,
            "t",
            &Arc::new(AtomicBool::new(false)),
            &channel(),
        );
        assert!(r.is_err(), "Test did not see the damage in {kind}");
        let out = Temp::new("damage_out");
        assert!(
            extract_ours(&damaged, &out.0, None).is_err(),
            "Extract did not see the damage in {kind}"
        );
        // No half-written files are left.
        assert!(
            !tree(&out.0).keys().any(|k| k.ends_with(".9z-part")),
            "a .9z-part file was left"
        );

        // Cut off at 60%: a clear error, never a crash.
        bytes.truncate(bytes.len() * 6 / 10);
        let cut = t.0.join(format!("cut.{kind}"));
        fs::write(&cut, &bytes).expect("write");
        let out = Temp::new("cut_out");
        assert!(
            extract_ours(&cut, &out.0, None).is_err(),
            "truncated {kind} was not reported"
        );
    }

    // Compressed TARs (made by 7z.exe as .tar, then gzip/xz): damage and a
    // cut-off end are reported.
    let tar = t.0.join("plain.tar");
    seven(&["a", "-ttar", &tar.to_string_lossy(), &s], &t.0);
    for kind in ["gzip", "xz"] {
        let packed = t.0.join(format!(
            "plain.tar.{}",
            if kind == "gzip" { "gz" } else { "xz" }
        ));
        seven(
            &[
                "a",
                &format!("-t{kind}"),
                &packed.to_string_lossy(),
                &tar.to_string_lossy(),
            ],
            &t.0,
        );
        // 9-zip opens .tar.gz as one archive (7-Zip shows the .tar inside).
        assert_eq!(listed(&packed, None).len(), 5, "tar.{kind}");
        let mut bytes = fs::read(&packed).expect("read");
        let mid = bytes.len() / 2;
        for b in &mut bytes[mid..mid + 32] {
            *b ^= 0xA5;
        }
        let bad = t.0.join(format!("bad.tar.{kind}"));
        fs::write(&bad, &bytes).expect("write");
        let out = Temp::new("tar_damage");
        assert!(
            extract_ours(&bad, &out.0, None).is_err(),
            "damaged tar.{kind} was not reported"
        );
        bytes.truncate(bytes.len() / 2);
        fs::write(&bad, &bytes).expect("write");
        let out = Temp::new("tar_cut");
        assert!(
            extract_ours(&bad, &out.0, None).is_err(),
            "truncated tar.{kind} was not reported"
        );
    }
}

/// Builds a ZIP by hand with the given (name, data) items, so names that a
/// normal tool would refuse can be tested. Store method, no compression.
fn raw_zip(path: &Path, items: &[(&str, &[u8])], claim_size: Option<u32>) {
    let with: Vec<(&str, &[u8], u32)> = items.iter().map(|(n, d)| (*n, *d, 0)).collect();
    raw_zip_attrs(path, &with, claim_size, false);
}

/// Like `raw_zip`, with external attributes for each item; `unix` marks the
/// archive as made on Unix (so attributes hold Unix file modes, links too).
fn raw_zip_attrs(path: &Path, items: &[(&str, &[u8], u32)], claim_size: Option<u32>, unix: bool) {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data, attrs) in items {
        let crc = crc32fast::hash(data);
        let offset = out.len() as u32;
        let size = data.len() as u32;
        let said = claim_size.unwrap_or(size);
        let mut local = Vec::new();
        local.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        local.extend_from_slice(&20u16.to_le_bytes()); // version
        local.extend_from_slice(&0u16.to_le_bytes()); // flags
        local.extend_from_slice(&0u16.to_le_bytes()); // stored
        local.extend_from_slice(&0u32.to_le_bytes()); // time+date
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&said.to_le_bytes());
        local.extend_from_slice(&(name.len() as u16).to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&local);
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        // Version made by: high byte 3 = Unix, 0 = MS-DOS/Windows.
        central.extend_from_slice(&(if unix { 0x0314u16 } else { 20u16 }).to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&said.to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0u8; 8]); // extra, comment, disk, internal attributes
        central.extend_from_slice(&attrs.to_le_bytes()); // external attributes
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(&(items.len() as u16).to_le_bytes());
    out.extend_from_slice(&(items.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    let mut f = fs::File::create(path).expect("create");
    f.write_all(&out).expect("write");
}

#[test]
fn unsafe_names_never_leave_the_destination() {
    if !crate::engine::sevenzip_bridge::available() {
        eprintln!("7z.dll not found, skipping");
        return;
    }
    let t = Temp::new("unsafe");
    let zip = t.0.join("evil.zip");
    raw_zip(
        &zip,
        &[
            ("../escape.txt", b"bad"),
            ("..\\escape2.txt", b"bad"),
            ("C:/Windows/escape3.txt", b"bad"),
            ("/abs/escape4.txt", b"bad"),
            ("CON.txt", b"device name"),
            ("trailing. ", b"trailing dot and space"),
            ("ok/fine.txt", b"fine"),
        ],
        None,
    );
    let dest = t.0.join("dest");
    fs::create_dir_all(&dest).expect("mkdir");
    let _ = extract_ours(&zip, &dest, None);
    // Nothing was written outside the destination.
    for name in ["escape.txt", "escape2.txt"] {
        assert!(!t.0.join(name).exists(), "{name} escaped");
    }
    assert!(!Path::new(r"C:\Windows\escape3.txt").exists());
    let inside = tree(&dest);
    println!("written: {:?}", inside.keys().collect::<Vec<_>>());
    assert!(inside.contains_key("ok/fine.txt"));
    assert!(
        inside.contains_key("_CON.txt"),
        "device name was not made safe"
    );
    assert!(
        inside.contains_key("trailing"),
        "trailing dot/space was not removed"
    );
    assert!(
        !inside.keys().any(|k| k.contains("escape")),
        "an unsafe path was written: {inside:?}"
    );
}

#[test]
fn a_lying_size_cannot_fill_the_disk() {
    if !crate::engine::sevenzip_bridge::available() {
        eprintln!("7z.dll not found, skipping");
        return;
    }
    let t = Temp::new("bomb");
    let zip = t.0.join("lying.zip");
    let data = vec![b'A'; 200_000];
    // The archive says the file is 10 bytes, but it holds 200,000.
    raw_zip(&zip, &[("big.txt", &data)], Some(10));
    let dest = t.0.join("dest");
    fs::create_dir_all(&dest).expect("mkdir");
    let r = extract_ours(&zip, &dest, None);
    let written = fs::metadata(dest.join("big.txt"))
        .map(|m| m.len())
        .unwrap_or(0);
    println!(
        "result {:?}, written {written}",
        r.as_ref().err().map(|e| &e.message)
    );
    assert!(
        written <= 10,
        "more than the declared size was written: {written}"
    );
}

#[test]
fn cancel_stops_quickly_and_leaves_no_partial_file() {
    let Some(_) = seven_zip_exe() else {
        eprintln!("samples not found, skipping");
        return;
    };
    let _one_at_a_time = heavy();
    let t = Temp::new("cancel");
    let flag = Arc::new(AtomicBool::new(false));
    let f2 = Arc::clone(&flag);
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        f2.store(true, std::sync::atomic::Ordering::SeqCst);
        std::time::Instant::now()
    });
    let r = extract_archive(
        ExtractOptions {
            archive_path: samples()
                .join("tesseract-ocr-w64-setup-5.4.0.20240606.exe")
                .to_string_lossy()
                .to_string(),
            destination: t.0.to_string_lossy().to_string(),
            password: None,
            overwrite: true,
            task_id: "t".into(),
            entries: None,
            allow_large: false,
        },
        flag,
        &channel(),
    );
    let pressed = stopper.join().expect("join");
    let took = pressed.elapsed();
    println!("stopped {} ms after Cancel", took.as_millis());
    assert!(r.is_err_and(|e| e.is_cancel()), "not reported as cancelled");
    assert!(
        took.as_millis() < 1500,
        "Cancel took {} ms",
        took.as_millis()
    );
    assert!(
        !tree(&t.0).keys().any(|k| k.ends_with(".9z-part")),
        "a partial file was left"
    );
}

#[test]
fn installers_open_as_the_archive_inside_not_as_a_program() {
    if seven_zip_exe().is_none() {
        eprintln!("samples not found, skipping");
        return;
    }
    let t = Temp::new("router");
    // The NSIS view wins over the PE (program) view, even with no extension.
    let renamed = t.0.join("tesseract-setup");
    fs::copy(
        samples().join("tesseract-ocr-w64-setup-5.4.0.20240606.exe"),
        &renamed,
    )
    .expect("copy");
    assert_eq!(
        crate::engine::sevenzip_bridge::format_name(&renamed).as_deref(),
        Some("Nsis")
    );
    assert_eq!(
        crate::engine::format_router::choose(&renamed).expect("choose"),
        crate::engine::format_router::Engine::Bridge
    );
    // A program with no archive inside opens only as a program file (PE).
    let dll = samples().join("7-Zip 26.02 reference").join("7z.exe");
    assert_eq!(
        crate::engine::sevenzip_bridge::format_name(&dll).as_deref(),
        Some("PE")
    );
    // The list view marks the new types as archives; programs and documents stay files.
    use crate::engine::format_router::is_archive_name;
    for name in [
        "a.rar", "b.iso", "c.cab", "d.msi", "e.wim", "f.vhd", "g.7z.001", "h.9z",
    ] {
        assert!(is_archive_name(name), "{name}");
    }
    for name in ["setup.exe", "report.docx", "help.chm", "noext", ".rar"] {
        assert!(!is_archive_name(name), "{name}");
    }
}

#[test]
fn links_pointing_outside_are_never_created() {
    if !crate::engine::sevenzip_bridge::available() {
        eprintln!("7z.dll not found, skipping");
        return;
    }
    let t = Temp::new("links");
    let zip = t.0.join("links.zip");
    // Unix symbolic links (mode 0o120777) to a path outside the destination
    // and to an absolute path, and one normal file.
    let link_mode = 0o120777u32 << 16;
    raw_zip_attrs(
        &zip,
        &[
            ("evil-link", b"../../outside.txt", link_mode),
            ("abs-link", b"/etc/passwd", link_mode),
            ("normal.txt", b"normal", 0o100644 << 16),
        ],
        None,
        true,
    );
    let dest = t.0.join("dest");
    fs::create_dir_all(&dest).expect("mkdir");
    let err = extract_ours(&zip, &dest, None).expect_err("links must be reported");
    assert!(err.message.contains("link"), "{}", err.message);
    let inside = tree(&dest);
    assert!(inside.contains_key("normal.txt"), "{inside:?}");
    assert!(
        !inside.contains_key("evil-link") && !inside.contains_key("abs-link"),
        "{inside:?}"
    );
    assert!(!t.0.join("outside.txt").exists());
}

#[test]
fn reserved_windows_names_are_made_safe() {
    if !crate::engine::sevenzip_bridge::available() {
        eprintln!("7z.dll not found, skipping");
        return;
    }
    let t = Temp::new("reserved");
    let zip = t.0.join("names.zip");
    raw_zip(
        &zip,
        &[
            ("nul", b"1"),
            ("sub/AUX.h", b"2"),
            ("COM1.log", b"3"),
            ("lpt9.txt", b"4"),
            ("CONIN$", b"5"),
            ("com0.txt", b"6"),
            ("what?.txt", b"7"),
        ],
        None,
    );
    let dest = t.0.join("dest");
    fs::create_dir_all(&dest).expect("mkdir");
    extract_ours(&zip, &dest, None).expect("extract");
    let inside = tree(&dest);
    for name in [
        "_nul",
        "sub/_AUX.h",
        "_COM1.log",
        "_lpt9.txt",
        "_CONIN$",
        "com0.txt",
        "what_.txt",
    ] {
        assert!(inside.contains_key(name), "{name} missing in {inside:?}");
    }
}

#[test]
fn zip_bombs_need_the_users_ok() {
    if !crate::engine::sevenzip_bridge::available() {
        eprintln!("7z.dll not found, skipping");
        return;
    }
    let t = Temp::new("zipbomb");
    // 1. Declared sizes: a tiny archive that says it unpacks to 3 GB.
    let zip = t.0.join("declared.zip");
    raw_zip(&zip, &[("huge.bin", b"tiny")], Some(3_000_000_000));
    let dest = t.0.join("dest");
    fs::create_dir_all(&dest).expect("mkdir");
    let err = extract_ours(&zip, &dest, None).expect_err("must ask first");
    assert_eq!(err.code, Some("large_unpack"), "{}", err.message);
    assert!(
        tree(&dest).is_empty(),
        "files were written before the question"
    );
    // With the user's OK it goes on (and then fails on the lying size).
    let r = extract_archive(
        ExtractOptions {
            archive_path: zip.to_string_lossy().to_string(),
            destination: dest.to_string_lossy().to_string(),
            password: None,
            overwrite: true,
            task_id: "t".into(),
            entries: None,
            allow_large: true,
        },
        Arc::new(AtomicBool::new(false)),
        &channel(),
    );
    assert_ne!(r.err().and_then(|e| e.code), Some("large_unpack"));

    // 2. No declared size (.bz2): writing stops at the limit. The limit is
    // lowered to 1 MB for this test; the stream holds 20 MB of zeros.
    let Some(_) = seven_zip_exe() else { return };
    crate::engine::sevenzip_bridge::BOMB_RUNTIME_MIN_FOR_TESTS
        .store(1 << 20, std::sync::atomic::Ordering::SeqCst);
    let zeros = t.0.join("zeros.bin");
    fs::write(&zeros, vec![0u8; 20 << 20]).expect("write");
    let bz = t.0.join("zeros.bin.bz2");
    seven(
        &[
            "a",
            "-tbzip2",
            &bz.to_string_lossy(),
            &zeros.to_string_lossy(),
        ],
        &t.0,
    );
    fs::remove_file(&zeros).expect("rm");
    let out = t.0.join("bz_out");
    fs::create_dir_all(&out).expect("mkdir");
    let err = extract_ours(&bz, &out, None).expect_err("must stop");
    assert_eq!(err.code, Some("large_unpack"), "{}", err.message);
    let written: u64 = walkdir::WalkDir::new(&out)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum();
    assert!(written <= 2 << 20, "{written} bytes written");
}

// ------------------------------------------------------------ writing

fn compress_with(
    src: &Path,
    out: &Path,
    format: crate::models::CompressionFormat,
    password: Option<&str>,
    adv: crate::models::AdvancedOptions,
) -> Result<(), crate::error::AppError> {
    crate::engine::compress::compress_archive(
        crate::models::CompressOptions {
            input_paths: vec![src.to_string_lossy().to_string()],
            output_path: out.to_string_lossy().to_string(),
            format,
            level: crate::models::CompressionLevel::Normal,
            password: password.map(str::to_string),
            threads: 2,
            task_id: "w".into(),
            recovery: Default::default(),
            encrypt_names: true,
            advanced: adv,
        },
        Arc::new(AtomicBool::new(false)),
        &channel(),
    )
}

/// 7z.exe tests the archive and extracts it; the files must equal `src`.
fn check_with_7zip(archive: &Path, src: &Path, password: Option<&str>) {
    let mut args = vec!["t".to_string(), "-y".into()];
    if let Some(p) = password {
        args.push(format!("-p{p}"));
    }
    args.push(archive.to_string_lossy().to_string());
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    seven(&a, archive.parent().expect("parent"));
    let out = Temp::new("check");
    let mut args = vec![
        "x".to_string(),
        "-y".into(),
        format!("-o{}", out.0.display()),
    ];
    if let Some(p) = password {
        args.push(format!("-p{p}"));
    }
    args.push(archive.to_string_lossy().to_string());
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    seven(&a, &out.0);
    let name = src.file_name().expect("name");
    assert_eq!(tree(&out.0.join(name)), tree(src), "{}", archive.display());
}

fn slt(archive: &Path, password: Option<&str>) -> String {
    let mut cmd = Command::new(seven_zip_exe().expect("7z.exe"));
    cmd.args(["l", "-slt", "-sccUTF-8"]);
    if let Some(p) = password {
        cmd.arg(format!("-p{p}"));
    } else {
        cmd.arg("-p");
    }
    let out = cmd.arg(archive).output().expect("7z l");
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn creates_every_7zip_format_and_method() {
    use crate::models::{AdvancedOptions, CompressionFormat as F};
    if seven_zip_exe().is_none() {
        eprintln!("samples not found, skipping");
        return;
    }
    let t = Temp::new("create");
    let src = make_source(&t.0);
    let opt = |m: &str, d: Option<&str>, w: Option<u32>, s: Option<&str>| AdvancedOptions {
        method: Some(m.into()),
        dictionary: d.map(str::to_string),
        word_size: w,
        solid: s.map(str::to_string),
        ..Default::default()
    };
    let cases: Vec<(&str, F, AdvancedOptions, &str)> = vec![
        (
            "lzma2.7z",
            F::SevenZ,
            opt("LZMA2", Some("16m"), Some(64), Some("on")),
            "LZMA2",
        ),
        (
            "dict64k.7z",
            F::SevenZ,
            opt("LZMA2", Some("64k"), None, None),
            "LZMA2:16",
        ),
        (
            "lzma.7z",
            F::SevenZ,
            opt("LZMA", Some("1m"), Some(32), Some("off")),
            "LZMA:",
        ),
        (
            "ppmd.7z",
            F::SevenZ,
            opt("PPMd", Some("16m"), Some(8), None),
            "PPMD:o8",
        ),
        (
            "bzip2.7z",
            F::SevenZ,
            opt("BZip2", None, None, None),
            "BZip2",
        ),
        ("copy.7z", F::SevenZ, opt("Copy", None, None, None), "Copy"),
        (
            "deflate.zip",
            F::Zip,
            opt("Deflate", None, Some(64), None),
            "Deflate",
        ),
        (
            "deflate64.zip",
            F::Zip,
            opt("Deflate64", None, None, None),
            "Deflate64",
        ),
        ("bzip2.zip", F::Zip, opt("BZip2", None, None, None), "BZip2"),
        ("lzma.zip", F::Zip, opt("LZMA", None, None, None), "LZMA"),
        ("ppmd.zip", F::Zip, opt("PPMd", None, None, None), "PPMd"),
        ("store.zip", F::Zip, opt("Copy", None, None, None), "Store"),
        ("plain.tar", F::Tar, AdvancedOptions::default(), ""),
        ("image.wim", F::Wim, AdvancedOptions::default(), ""),
    ];
    for (name, format, adv, method) in cases {
        let out = t.0.join(name);
        compress_with(&src, &out, format, None, adv)
            .unwrap_or_else(|e| panic!("{name}: {}", e.message));
        check_with_7zip(&out, &src, None);
        if !method.is_empty() {
            let list = slt(&out, None);
            assert!(
                list.lines()
                    .any(|l| l.starts_with("Method = ") && l.contains(method)),
                "{name}: method {method} not found in:\n{list}"
            );
        }
        // 9-zip reads it back the same.
        same_as_7zip(&out, None);
        println!("{name}: made by 9-zip, checked by 7z.exe");
    }
}

#[test]
fn passwords_parts_and_self_extractor() {
    use crate::models::{AdvancedOptions, CompressionFormat as F};
    if seven_zip_exe().is_none() {
        eprintln!("samples not found, skipping");
        return;
    }
    let t = Temp::new("special");
    let src = make_source(&t.0);

    // 7z, AES-256 with encrypted file names: no list without the password.
    let enc = t.0.join("enc.7z");
    compress_with(
        &src,
        &enc,
        F::SevenZ,
        Some("Sesame-9"),
        AdvancedOptions::default(),
    )
    .expect("7z");
    assert!(
        !slt(&enc, None).contains("readme.txt"),
        "names are not hidden"
    );
    assert!(slt(&enc, Some("Sesame-9")).contains("7zAES"));
    check_with_7zip(&enc, &src, Some("Sesame-9"));

    // ZIP with AES-256.
    let zip = t.0.join("aes.zip");
    compress_with(
        &src,
        &zip,
        F::Zip,
        Some("Sesame-9"),
        AdvancedOptions::default(),
    )
    .expect("zip");
    assert!(slt(&zip, Some("Sesame-9")).contains("AES-256"));
    check_with_7zip(&zip, &src, Some("Sesame-9"));

    // Parts of 100 KB: name.7z.001, .002, ...; 7z.exe opens the first part.
    let parts = t.0.join("parts");
    fs::create_dir_all(&parts).expect("mkdir");
    let vol = parts.join("split.7z");
    let adv = AdvancedOptions {
        method: Some("Copy".into()),
        volume_size: Some(100 * 1024),
        ..Default::default()
    };
    compress_with(&src, &vol, F::SevenZ, None, adv).expect("parts");
    assert!(parts.join("split.7z.003").exists(), "too few parts");
    assert!(!vol.exists());
    let first = fs::metadata(parts.join("split.7z.001")).expect("001").len();
    assert_eq!(first, 100 * 1024);
    check_with_7zip(&parts.join("split.7z.001"), &src, None);

    // Self-extracting program: the 7-Zip self-extractor plus the 7z archive.
    let exe = t.0.join("setup.exe");
    let adv = AdvancedOptions {
        sfx: true,
        ..Default::default()
    };
    compress_with(&src, &exe, F::SevenZ, None, adv).expect("sfx");
    let bytes = fs::read(&exe).expect("read");
    assert_eq!(&bytes[..2], b"MZ");
    assert!(bytes.len() > 215_040);
    check_with_7zip(&exe, &src, None);

    // Not allowed: parts together with a self-extractor; RAR is never written.
    let adv = AdvancedOptions {
        sfx: true,
        volume_size: Some(1 << 20),
        ..Default::default()
    };
    assert!(compress_with(&src, &t.0.join("x.exe"), F::SevenZ, None, adv).is_err());
    assert!(!crate::engine::sevenzip_bridge::writer::writable("Rar5"));
    assert!(!crate::engine::sevenzip_bridge::writer::writable("Rar"));

    // Replacing an archive sends the old one to the Recycle Bin, never
    // overwriting it in place: the new file has the new contents.
    compress_with(&src, &zip, F::Zip, None, AdvancedOptions::default()).expect("again");
    check_with_7zip(&zip, &src, None);
}

fn change(archive: &Path, c: crate::models::ArchiveChange, password: Option<&str>) {
    let items = match &c {
        crate::models::ArchiveChange::Add { paths, .. } => {
            crate::engine::compress::scan_inputs(paths).expect("scan").0
        }
        _ => Vec::new(),
    };
    let settings = crate::models::CompressOptions {
        input_paths: Vec::new(),
        output_path: archive.to_string_lossy().to_string(),
        format: crate::models::CompressionFormat::SevenZ,
        level: crate::models::CompressionLevel::Normal,
        password: password.map(str::to_string),
        threads: 2,
        task_id: "m".into(),
        recovery: Default::default(),
        encrypt_names: false,
        advanced: Default::default(),
    };
    crate::engine::sevenzip_bridge::writer::modify(
        archive,
        password,
        &c,
        Some((&settings, items.as_slice())),
        "m",
        &Arc::new(AtomicBool::new(false)),
        &channel(),
    )
    .unwrap_or_else(|e| panic!("{}: {}", archive.display(), e.message));
}

#[test]
fn delete_rename_and_add_inside_archives() {
    use crate::models::{AdvancedOptions, ArchiveChange, CompressionFormat as F, UpdateMode};
    if seven_zip_exe().is_none() {
        eprintln!("samples not found, skipping");
        return;
    }
    let t = Temp::new("modify");
    let src = make_source(&t.0);
    let extra = t.0.join("extra.txt");
    fs::write(&extra, "added later").expect("w");
    for (name, format, pw) in [
        ("m.7z", F::SevenZ, None),
        ("m.zip", F::Zip, None),
        ("m.tar", F::Tar, None),
        ("pw.7z", F::SevenZ, Some("Sesame-9")),
    ] {
        let a = t.0.join(name);
        compress_with(&src, &a, format, pw, AdvancedOptions::default()).expect("make");
        change(
            &a,
            ArchiveChange::Delete {
                paths: vec!["source/docs/deep".into()],
            },
            pw,
        );
        change(
            &a,
            ArchiveChange::Rename {
                from: "source/readme.txt".into(),
                to: "source/README-renamed.txt".into(),
            },
            pw,
        );
        change(
            &a,
            ArchiveChange::Add {
                paths: vec![extra.to_string_lossy().to_string()],
                folder: "source/docs".into(),
                mode: UpdateMode::AddReplace,
            },
            pw,
        );
        let files = listed(&a, pw);
        let names: Vec<&str> = files.keys().map(String::as_str).collect();
        assert!(
            !names.iter().any(|n| n.contains("deep")),
            "{name}: {names:?}"
        );
        assert!(
            names.contains(&"source/README-renamed.txt"),
            "{name}: {names:?}"
        );
        assert!(!names.contains(&"source/readme.txt"), "{name}: {names:?}");
        assert!(
            names.contains(&"source/docs/extra.txt"),
            "{name}: {names:?}"
        );
        // 7z.exe agrees and every file is intact.
        let mut args = vec!["t".to_string(), "-y".into()];
        if let Some(p) = pw {
            args.push(format!("-p{p}"));
        }
        args.push(a.to_string_lossy().to_string());
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        seven(&args, &t.0);
        same_as_7zip(&a, pw);
        if pw.is_some() {
            assert!(
                !slt(&a, None).contains("extra.txt"),
                "names became visible after changes"
            );
        }
        println!("{name}: delete, rename and add checked by 7z.exe");
    }
}

#[test]
fn update_modes_work_like_7zip() {
    use crate::models::{AdvancedOptions, ArchiveChange, CompressionFormat as F, UpdateMode};
    if seven_zip_exe().is_none() {
        eprintln!("samples not found, skipping");
        return;
    }
    let t = Temp::new("modes");
    let dir = t.0.join("d");
    fs::create_dir_all(&dir).expect("mkdir");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let write = |n: &str, s: &str, newer: bool| {
        let p = dir.join(n);
        fs::write(&p, s).expect("w");
        if !newer {
            fs::File::options()
                .write(true)
                .open(&p)
                .expect("o")
                .set_modified(old)
                .expect("t");
        }
    };
    let run = |mode: UpdateMode| -> BTreeMap<String, String> {
        // Archive: a (old), b (old), gone (old).
        let src = t.0.join("start");
        let _ = fs::remove_dir_all(&src);
        fs::create_dir_all(&src).expect("mkdir");
        for n in ["a.txt", "b.txt", "gone.txt"] {
            let p = src.join(n);
            fs::write(&p, format!("old {n}")).expect("w");
            fs::File::options()
                .write(true)
                .open(&p)
                .expect("o")
                .set_modified(old)
                .expect("t");
        }
        let archive = t.0.join(format!("{mode:?}.7z"));
        let _ = fs::remove_file(&archive);
        let files: Vec<String> = ["a.txt", "b.txt", "gone.txt"]
            .iter()
            .map(|n| src.join(n).to_string_lossy().to_string())
            .collect();
        crate::engine::compress::compress_archive(
            crate::models::CompressOptions {
                input_paths: files,
                output_path: archive.to_string_lossy().to_string(),
                format: F::SevenZ,
                level: crate::models::CompressionLevel::Normal,
                password: None,
                threads: 1,
                task_id: "u".into(),
                recovery: Default::default(),
                encrypt_names: true,
                advanced: AdvancedOptions::default(),
            },
            Arc::new(AtomicBool::new(false)),
            &channel(),
        )
        .expect("start");
        // Disk: a newer, b older (same as archive), new.txt.
        let paths: Vec<String> = ["a.txt", "b.txt", "new.txt"]
            .iter()
            .map(|n| dir.join(n).to_string_lossy().to_string())
            .collect();
        change(
            &archive,
            ArchiveChange::Add {
                paths,
                folder: String::new(),
                mode,
            },
            None,
        );
        let out = Temp::new("modes_out");
        seven(
            &[
                "x",
                "-y",
                &format!("-o{}", out.0.display()),
                &archive.to_string_lossy(),
            ],
            &out.0,
        );
        walkdir::WalkDir::new(&out.0)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .map(|e| {
                (
                    e.file_name().to_string_lossy().to_string(),
                    fs::read_to_string(e.path()).expect("r"),
                )
            })
            .collect()
    };
    write("a.txt", "new a", true);
    write("b.txt", "disk b (older)", false);
    write("new.txt", "brand new", true);
    let m = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    };
    assert_eq!(
        run(UpdateMode::AddReplace),
        m(&[
            ("a.txt", "new a"),
            ("b.txt", "disk b (older)"),
            ("gone.txt", "old gone.txt"),
            ("new.txt", "brand new")
        ])
    );
    assert_eq!(
        run(UpdateMode::Update),
        m(&[
            ("a.txt", "new a"),
            ("b.txt", "old b.txt"),
            ("gone.txt", "old gone.txt"),
            ("new.txt", "brand new")
        ])
    );
    assert_eq!(
        run(UpdateMode::Freshen),
        m(&[
            ("a.txt", "new a"),
            ("b.txt", "old b.txt"),
            ("gone.txt", "old gone.txt")
        ])
    );
    assert_eq!(
        run(UpdateMode::Synchronize),
        m(&[
            ("a.txt", "new a"),
            ("b.txt", "old b.txt"),
            ("new.txt", "brand new")
        ])
    );
}
