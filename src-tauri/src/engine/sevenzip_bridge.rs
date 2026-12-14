//! Bridge to the official 7-Zip engine (7z.dll, GNU LGPL), loaded as a
//! separate, unmodified file from 9-zip's own folder. Windows only.
//!
//! 9-zip uses it to open, list, test and extract every format 7z.dll knows
//! (installers, RAR, ISO, CAB, MSI, WIM, VHD, DMG and many more). It is never
//! used to create RAR archives.
//!
//! The 7-Zip plugin interface is COM-like: 9-zip calls `IInArchive` objects
//! made by 7z.dll and hands it small objects of its own (input and output
//! streams and callbacks for progress, passwords and multi-part archives).
#![allow(clippy::missing_safety_doc)]

use crate::engine::extract::safe_join;
use crate::engine::test::TestReport;
use crate::error::AppError;
use crate::models::{ArchiveEntry, ExtractOptions, ProgressPayload};
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::mem::offset_of;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tauri::ipc::Channel;

pub mod writer;

// ------------------------------------------------------------------ basics

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}

const S_OK: i32 = 0;
const S_FALSE: i32 = 1;
const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;
const E_ABORT: i32 = 0x8000_4004_u32 as i32;
const E_FAIL: i32 = 0x8000_4005_u32 as i32;
const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;

const IID_UNKNOWN: Guid = Guid {
    d1: 0,
    d2: 0,
    d3: 0,
    d4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46],
};

/// 7-Zip interface ids: {23170F69-40C1-278A-0000-00gg00ii0000}.
const fn iid(group: u8, id: u8) -> Guid {
    Guid {
        d1: 0x23170F69,
        d2: 0x40C1,
        d3: 0x278A,
        d4: [0, 0, 0, group, 0, id, 0, 0],
    }
}

const IID_PROGRESS: Guid = iid(0, 5);
const IID_SEQ_IN_STREAM: Guid = iid(3, 1);
const IID_SEQ_OUT_STREAM: Guid = iid(3, 2);
const IID_IN_STREAM: Guid = iid(3, 3);
const IID_CRYPTO_PASSWORD: Guid = iid(5, 0x10);
const IID_OPEN_CALLBACK: Guid = iid(6, 0x10);
const IID_EXTRACT_CALLBACK: Guid = iid(6, 0x20);
const IID_OPEN_VOLUME_CALLBACK: Guid = iid(6, 0x30);
const IID_IN_ARCHIVE_GET_STREAM: Guid = iid(6, 0x40);
const IID_IN_ARCHIVE: Guid = iid(6, 0x60);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}
#[link(name = "ole32")]
unsafe extern "system" {
    fn PropVariantClear(pv: *mut PropVariant) -> i32;
}
#[link(name = "oleaut32")]
unsafe extern "system" {
    fn SysAllocStringLen(s: *const u16, len: u32) -> *mut u16;
}

const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x0000_0100;
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

/// PROPVARIANT: 24 bytes on x64, 8-byte aligned.
#[repr(C, align(8))]
struct PropVariant {
    vt: u16,
    r1: u16,
    r2: u16,
    r3: u16,
    data: [u64; 2],
}

impl PropVariant {
    fn new() -> Self {
        PropVariant {
            vt: 0,
            r1: 0,
            r2: 0,
            r3: 0,
            data: [0; 2],
        }
    }
}

const VT_EMPTY: u16 = 0;
const VT_I2: u16 = 2;
const VT_I4: u16 = 3;
const VT_BSTR: u16 = 8;
const VT_BOOL: u16 = 11;
const VT_UI1: u16 = 17;
const VT_UI2: u16 = 18;
const VT_UI4: u16 = 19;
const VT_I8: u16 = 20;
const VT_UI8: u16 = 21;
const VT_INT: u16 = 22;
const VT_UINT: u16 = 23;
const VT_FILETIME: u16 = 64;

/// A property value read from 7z.dll.
#[derive(Debug, Clone)]
enum Prop {
    Empty,
    Str(String),
    Bytes(Vec<u8>),
    Bool(bool),
    Num(u64),
    Time(u64),
}

impl Prop {
    fn num(&self) -> Option<u64> {
        match self {
            Prop::Num(n) => Some(*n),
            _ => None,
        }
    }
    fn text(&self) -> Option<String> {
        match self {
            Prop::Str(s) => Some(s.clone()),
            _ => None,
        }
    }
    fn flag(&self) -> bool {
        matches!(self, Prop::Bool(true))
    }
}

/// Reads and frees a PROPVARIANT.
unsafe fn take_prop(pv: &mut PropVariant, binary: bool) -> Prop {
    unsafe {
        let out = match pv.vt {
            VT_EMPTY => Prop::Empty,
            VT_BSTR => {
                let p = pv.data[0] as *const u16;
                if p.is_null() {
                    Prop::Empty
                } else {
                    // A BSTR's byte length sits in the 4 bytes before it.
                    let bytes = *(p as *const u32).offset(-1) as usize;
                    if binary {
                        Prop::Bytes(std::slice::from_raw_parts(p as *const u8, bytes).to_vec())
                    } else {
                        Prop::Str(String::from_utf16_lossy(std::slice::from_raw_parts(
                            p,
                            bytes / 2,
                        )))
                    }
                }
            }
            VT_BOOL => Prop::Bool((pv.data[0] & 0xFFFF) != 0),
            VT_UI1 => Prop::Num(pv.data[0] & 0xFF),
            VT_UI2 | VT_I2 => Prop::Num(pv.data[0] & 0xFFFF),
            VT_UI4 | VT_I4 | VT_INT | VT_UINT => Prop::Num(pv.data[0] & 0xFFFF_FFFF),
            VT_UI8 | VT_I8 => Prop::Num(pv.data[0]),
            VT_FILETIME => Prop::Time(pv.data[0]),
            _ => Prop::Empty,
        };
        PropVariantClear(pv);
        out
    }
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

unsafe fn bstr(s: &str) -> *mut u16 {
    let w: Vec<u16> = s.encode_utf16().collect();
    unsafe { SysAllocStringLen(w.as_ptr(), w.len() as u32) }
}

/// Every COM object starts with a pointer to its vtable, which starts with
/// these three methods.
#[repr(C)]
struct UnknownVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

unsafe fn com_release(obj: *mut c_void) {
    unsafe {
        if !obj.is_null() {
            let v = *(obj as *const *const UnknownVtbl);
            ((*v).release)(obj);
        }
    }
}

unsafe fn com_query(obj: *mut c_void, id: &Guid) -> *mut c_void {
    unsafe {
        let mut out: *mut c_void = std::ptr::null_mut();
        let v = *(obj as *const *const UnknownVtbl);
        if ((*v).query_interface)(obj, id, &mut out) == S_OK {
            out
        } else {
            std::ptr::null_mut()
        }
    }
}

// ------------------------------------------------------------- property ids

const KPID_PATH: u32 = 3;
const KPID_NAME: u32 = 4;
const KPID_IS_DIR: u32 = 6;
const KPID_SIZE: u32 = 7;
const KPID_PACK_SIZE: u32 = 8;
const KPID_ATTRIB: u32 = 9;
const KPID_MTIME: u32 = 12;
const KPID_ENCRYPTED: u32 = 15;
const KPID_CRC: u32 = 19;
const KPID_METHOD: u32 = 22;
const KPID_SYMLINK: u32 = 54;

// Handler (format) properties.
const HP_NAME: u32 = 0;
const HP_CLASS_ID: u32 = 1;
const HP_EXTENSION: u32 = 2;
const HP_SIGNATURE: u32 = 6;
const HP_MULTI_SIGNATURE: u32 = 7;
const HP_SIGNATURE_OFFSET: u32 = 8;
const HP_FLAGS: u32 = 11;

const FLAG_BY_EXT_ONLY_OPEN: u64 = 1 << 12;

// Extract operation results.
const OP_OK: i32 = 0;
const OP_WRONG_PASSWORD: i32 = 9;

// ------------------------------------------------------------------ library

/// One archive format of 7z.dll.
#[derive(Debug, Clone)]
pub struct Format {
    pub name: String,
    class_id: Guid,
    pub extensions: Vec<String>,
    signatures: Vec<Vec<u8>>,
    signature_offset: u64,
    flags: u64,
}

type CreateObjectFn = unsafe extern "system" fn(*const Guid, *const Guid, *mut *mut c_void) -> i32;

struct Library {
    create_object: CreateObjectFn,
    formats: Vec<Format>,
    path: PathBuf,
}

// 7z.dll's objects are free-threaded; the library is loaded once and never
// unloaded.
unsafe impl Send for Library {}
unsafe impl Sync for Library {}

static LIBRARY: OnceLock<Result<Library, String>> = OnceLock::new();

/// SHA-256 of the official, unmodified 7z.dll of 7-Zip 26.02 (x64) that
/// 9-zip ships (see vendor\7-zip\README.txt). Any other file is not loaded.
const DLL_SHA256: &str = "69fd4df057985c40e510e2fac182881c7f85e90aa13ec703f763a8fdb2ce61f8";

/// Where 9-zip looks for 7z.dll: in 9-zip.exe's own folder only, by full
/// path (never the PATH, the current folder or an environment variable).
fn dll_candidates() -> Vec<PathBuf> {
    let mut list = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        list.push(dir.join("7z.dll"));
        // Test programs run from target\<profile>\deps.
        #[cfg(test)]
        if let Some(up) = dir.parent() {
            list.push(up.join("7z.dll"));
        }
    }
    list
}

fn sha256_of(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    std::io::copy(&mut File::open(path).ok()?, &mut hasher).ok()?;
    Some(format!("{:x}", hasher.finalize()))
}

fn load_library() -> Result<Library, String> {
    let path = dll_candidates()
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| "7z.dll was not found next to 9-zip.exe".to_string())?;
    let path = path.canonicalize().unwrap_or(path);
    if sha256_of(&path).as_deref() != Some(DLL_SHA256) {
        return Err(format!(
            "{} is not the 7-Zip 26.02 engine that came with 9-zip",
            path.display()
        ));
    }
    let name = wide(path.as_os_str());
    unsafe {
        let module = LoadLibraryExW(
            name.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if module.is_null() {
            return Err(format!("{} could not be loaded", path.display()));
        }
        let create = GetProcAddress(module, c"CreateObject".as_ptr().cast());
        let count = GetProcAddress(module, c"GetNumberOfFormats".as_ptr().cast());
        let prop = GetProcAddress(module, c"GetHandlerProperty2".as_ptr().cast());
        if create.is_null() || count.is_null() || prop.is_null() {
            return Err(format!("{} is not a 7-Zip engine", path.display()));
        }
        let create: CreateObjectFn = std::mem::transmute::<*mut c_void, CreateObjectFn>(create);
        let count: unsafe extern "system" fn(*mut u32) -> i32 =
            std::mem::transmute::<*mut c_void, unsafe extern "system" fn(*mut u32) -> i32>(count);
        type PropFn = unsafe extern "system" fn(u32, u32, *mut PropVariant) -> i32;
        let prop: PropFn = std::mem::transmute::<*mut c_void, PropFn>(prop);

        let mut n = 0u32;
        if count(&mut n) != S_OK {
            return Err("7z.dll did not report its formats".into());
        }
        let get = |i: u32, id: u32, binary: bool| -> Prop {
            let mut pv = PropVariant::new();
            if prop(i, id, &mut pv) == S_OK {
                take_prop(&mut pv, binary)
            } else {
                PropVariantClear(&mut pv);
                Prop::Empty
            }
        };
        let mut formats = Vec::new();
        for i in 0..n {
            let Prop::Bytes(id) = get(i, HP_CLASS_ID, true) else {
                continue;
            };
            if id.len() != 16 {
                continue;
            }
            let mut class_id = IID_UNKNOWN;
            std::ptr::copy_nonoverlapping(id.as_ptr(), &mut class_id as *mut Guid as *mut u8, 16);
            let mut signatures = Vec::new();
            if let Prop::Bytes(s) = get(i, HP_SIGNATURE, true)
                && !s.is_empty()
            {
                signatures.push(s);
            }
            if let Prop::Bytes(m) = get(i, HP_MULTI_SIGNATURE, true) {
                // A list of (length byte, signature bytes).
                let mut at = 0;
                while at < m.len() {
                    let len = m[at] as usize;
                    at += 1;
                    if len == 0 || at + len > m.len() {
                        break;
                    }
                    signatures.push(m[at..at + len].to_vec());
                    at += len;
                }
            }
            formats.push(Format {
                name: get(i, HP_NAME, false).text().unwrap_or_default(),
                class_id,
                extensions: get(i, HP_EXTENSION, false)
                    .text()
                    .unwrap_or_default()
                    .split_whitespace()
                    .map(|e| e.to_lowercase())
                    .collect(),
                signatures,
                signature_offset: get(i, HP_SIGNATURE_OFFSET, false).num().unwrap_or(0),
                flags: get(i, HP_FLAGS, false).num().unwrap_or(0),
            });
        }
        Ok(Library {
            create_object: create,
            formats,
            path,
        })
    }
}

fn library() -> Result<&'static Library, AppError> {
    LIBRARY
        .get_or_init(load_library)
        .as_ref()
        .map_err(|e| AppError::new(missing_message(e)))
}

fn missing_message(reason: &str) -> String {
    format!(
        "This file type needs the 7-Zip engine (7z.dll), which is not available ({reason}). \
         9-zip can still open its 10 built-in formats: 9Z, ZIP, 7Z, TAR, GZ, BZ2, XZ, ZST, LZ4 \
         and BR. Reinstall 9-zip, or keep 7z.dll next to 9-zip.exe."
    )
}

/// True when 7z.dll is next to 9-zip.exe and works.
pub fn available() -> bool {
    library().is_ok()
}

/// The 7z.dll that is in use (for the About box and tests).
pub fn dll_path() -> Option<PathBuf> {
    library().ok().map(|l| l.path.clone())
}

/// All formats 7z.dll can read.
pub fn formats() -> Vec<Format> {
    library().map(|l| l.formats.clone()).unwrap_or_default()
}

/// Every file extension 7z.dll can read (lower case, without the dot).
pub fn readable_extensions() -> Vec<String> {
    let mut all: Vec<String> = formats().into_iter().flat_map(|f| f.extensions).collect();
    all.sort();
    all.dedup();
    all
}

// --------------------------------------------------------------- in stream

#[repr(C)]
struct InStreamVtbl {
    base: UnknownVtbl,
    read: unsafe extern "system" fn(*mut c_void, *mut u8, u32, *mut u32) -> i32,
    seek: unsafe extern "system" fn(*mut c_void, i64, u32, *mut u64) -> i32,
}

/// ISequentialInStream + IInStream over a file.
#[repr(C)]
struct InFile {
    vtbl: *const InStreamVtbl,
    refs: AtomicU32,
    file: Mutex<File>,
}

impl InFile {
    fn create(file: File) -> *mut c_void {
        Box::into_raw(Box::new(InFile {
            vtbl: &IN_FILE_VTBL,
            refs: AtomicU32::new(1),
            file: Mutex::new(file),
        })) as *mut c_void
    }
}

unsafe extern "system" fn in_query(
    this: *mut c_void,
    id: *const Guid,
    out: *mut *mut c_void,
) -> i32 {
    unsafe {
        let g = *id;
        if g == IID_UNKNOWN || g == IID_SEQ_IN_STREAM || g == IID_IN_STREAM {
            in_add_ref(this);
            *out = this;
            S_OK
        } else {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }
}
unsafe extern "system" fn in_add_ref(this: *mut c_void) -> u32 {
    unsafe { (*(this as *mut InFile)).refs.fetch_add(1, Ordering::SeqCst) + 1 }
}
unsafe extern "system" fn in_release(this: *mut c_void) -> u32 {
    unsafe {
        let n = (*(this as *mut InFile)).refs.fetch_sub(1, Ordering::SeqCst) - 1;
        if n == 0 {
            drop(Box::from_raw(this as *mut InFile));
        }
        n
    }
}
unsafe extern "system" fn in_read(
    this: *mut c_void,
    buf: *mut u8,
    size: u32,
    done: *mut u32,
) -> i32 {
    unsafe {
        if !done.is_null() {
            *done = 0;
        }
        if size == 0 || buf.is_null() {
            return S_OK;
        }
        let me = &*(this as *mut InFile);
        let mut file = me.file.lock().unwrap_or_else(|p| p.into_inner());
        let slice = std::slice::from_raw_parts_mut(buf, size as usize);
        loop {
            match file.read(slice) {
                Ok(n) => {
                    if !done.is_null() {
                        *done = n as u32;
                    }
                    return S_OK;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return E_FAIL,
            }
        }
    }
}
unsafe extern "system" fn in_seek(this: *mut c_void, off: i64, origin: u32, pos: *mut u64) -> i32 {
    let from = match origin {
        0 if off >= 0 => SeekFrom::Start(off as u64),
        1 => SeekFrom::Current(off),
        2 => SeekFrom::End(off),
        _ => return E_INVALIDARG,
    };
    unsafe {
        let me = &*(this as *mut InFile);
        let mut file = me.file.lock().unwrap_or_else(|p| p.into_inner());
        match file.seek(from) {
            Ok(p) => {
                if !pos.is_null() {
                    *pos = p;
                }
                S_OK
            }
            Err(_) => E_FAIL,
        }
    }
}

static IN_FILE_VTBL: InStreamVtbl = InStreamVtbl {
    base: UnknownVtbl {
        query_interface: in_query,
        add_ref: in_add_ref,
        release: in_release,
    },
    read: in_read,
    seek: in_seek,
};

// -------------------------------------------------------------- out stream

/// The file being written for one archive item.
struct OutState {
    writer: Option<BufWriter<File>>,
    written: u64,
    /// The size the archive declares; more data than this is refused, so a
    /// lying archive cannot fill the disk.
    limit: Option<u64>,
    failed: bool,
}

/// How much one extraction may write in all (zip-bomb guard for streams
/// that do not declare their size, such as .bz2).
struct Budget {
    written: AtomicU64,
    cap: u64,
    exceeded: AtomicBool,
}

impl Budget {
    fn new(cap: u64) -> Arc<Self> {
        Arc::new(Budget {
            written: AtomicU64::new(0),
            cap,
            exceeded: AtomicBool::new(false),
        })
    }
    /// False (and remembered) when `size` more bytes would go over the cap.
    fn take(&self, size: u64) -> bool {
        let total = self.written.fetch_add(size, Ordering::SeqCst) + size;
        if total > self.cap {
            self.exceeded.store(true, Ordering::SeqCst);
            return false;
        }
        true
    }
}

#[cfg(test)]
pub(crate) static BOMB_RUNTIME_MIN_FOR_TESTS: AtomicU64 = AtomicU64::new(0);

/// The size below which extraction is never stopped by the zip-bomb guard.
fn bomb_runtime_min() -> u64 {
    #[cfg(test)]
    {
        let o = BOMB_RUNTIME_MIN_FOR_TESTS.load(Ordering::SeqCst);
        if o > 0 {
            return o;
        }
    }
    crate::engine::extract::BOMB_MIN_BYTES
}

#[repr(C)]
struct OutStreamVtbl {
    base: UnknownVtbl,
    write: unsafe extern "system" fn(*mut c_void, *const u8, u32, *mut u32) -> i32,
}

#[repr(C)]
struct OutFile {
    vtbl: *const OutStreamVtbl,
    refs: AtomicU32,
    state: Arc<Mutex<OutState>>,
    cancel: Arc<AtomicBool>,
    budget: Arc<Budget>,
}

unsafe extern "system" fn out_query(
    this: *mut c_void,
    id: *const Guid,
    out: *mut *mut c_void,
) -> i32 {
    unsafe {
        let g = *id;
        if g == IID_UNKNOWN || g == IID_SEQ_OUT_STREAM {
            out_add_ref(this);
            *out = this;
            S_OK
        } else {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }
}
unsafe extern "system" fn out_add_ref(this: *mut c_void) -> u32 {
    unsafe {
        (*(this as *mut OutFile))
            .refs
            .fetch_add(1, Ordering::SeqCst)
            + 1
    }
}
unsafe extern "system" fn out_release(this: *mut c_void) -> u32 {
    unsafe {
        let n = (*(this as *mut OutFile))
            .refs
            .fetch_sub(1, Ordering::SeqCst)
            - 1;
        if n == 0 {
            drop(Box::from_raw(this as *mut OutFile));
        }
        n
    }
}
unsafe extern "system" fn out_write(
    this: *mut c_void,
    data: *const u8,
    size: u32,
    done: *mut u32,
) -> i32 {
    unsafe {
        if !done.is_null() {
            *done = 0;
        }
        let me = &*(this as *mut OutFile);
        if me.cancel.load(Ordering::Relaxed) {
            return E_ABORT;
        }
        let mut st = me.state.lock().unwrap_or_else(|p| p.into_inner());
        if st.failed {
            return E_FAIL;
        }
        if let Some(limit) = st.limit
            && st.written + u64::from(size) > limit
        {
            st.failed = true;
            return E_FAIL;
        }
        if !me.budget.take(u64::from(size)) {
            st.failed = true;
            return E_ABORT;
        }
        let bytes = std::slice::from_raw_parts(data, size as usize);
        let ok = match st.writer.as_mut() {
            Some(w) => w.write_all(bytes).is_ok(),
            None => true,
        };
        if !ok {
            st.failed = true;
            return E_FAIL;
        }
        st.written += u64::from(size);
        if !done.is_null() {
            *done = size;
        }
        S_OK
    }
}

static OUT_FILE_VTBL: OutStreamVtbl = OutStreamVtbl {
    base: UnknownVtbl {
        query_interface: out_query,
        add_ref: out_add_ref,
        release: out_release,
    },
    write: out_write,
};

// ------------------------------------------------------------ password vtbl

#[repr(C)]
struct PasswordVtbl {
    base: UnknownVtbl,
    get_password: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32,
}

/// What the archive asked about its password.
#[derive(Default)]
struct PasswordState {
    password: Option<String>,
    asked: AtomicBool,
}

impl PasswordState {
    unsafe fn answer(&self, out: *mut *mut u16) -> i32 {
        unsafe {
            self.asked.store(true, Ordering::SeqCst);
            *out = std::ptr::null_mut();
            match &self.password {
                Some(p) => {
                    *out = bstr(p);
                    S_OK
                }
                // No password yet: stop, so the window can ask for one.
                None => E_ABORT,
            }
        }
    }
    fn asked(&self) -> bool {
        self.asked.load(Ordering::SeqCst)
    }
}

// ----------------------------------------------------------- open callback

#[repr(C)]
struct OpenCallbackVtbl {
    base: UnknownVtbl,
    set_total: unsafe extern "system" fn(*mut c_void, *const u64, *const u64) -> i32,
    set_completed: unsafe extern "system" fn(*mut c_void, *const u64, *const u64) -> i32,
}

#[repr(C)]
struct VolumeVtbl {
    base: UnknownVtbl,
    get_property: unsafe extern "system" fn(*mut c_void, u32, *mut PropVariant) -> i32,
    get_stream: unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> i32,
}

/// IArchiveOpenCallback + ICryptoGetTextPassword + IArchiveOpenVolumeCallback.
#[repr(C)]
struct OpenCallback {
    v_open: *const OpenCallbackVtbl,
    v_password: *const PasswordVtbl,
    v_volume: *const VolumeVtbl,
    refs: AtomicU32,
    folder: PathBuf,
    name: String,
    password: PasswordState,
    cancel: Option<Arc<AtomicBool>>,
}

impl OpenCallback {
    fn create(
        file: &Path,
        password: Option<String>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> *mut OpenCallback {
        Box::into_raw(Box::new(OpenCallback {
            v_open: &OPEN_CALLBACK_VTBL,
            v_password: &OPEN_PASSWORD_VTBL,
            v_volume: &OPEN_VOLUME_VTBL,
            refs: AtomicU32::new(1),
            folder: file.parent().map(Path::to_path_buf).unwrap_or_default(),
            name: file
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            password: PasswordState {
                password,
                asked: AtomicBool::new(false),
            },
            cancel,
        }))
    }
}

unsafe fn open_cb_from(this: *mut c_void, offset: usize) -> *mut OpenCallback {
    unsafe { (this as *mut u8).sub(offset) as *mut OpenCallback }
}

unsafe fn open_cb_query(me: *mut OpenCallback, id: *const Guid, out: *mut *mut c_void) -> i32 {
    unsafe {
        let g = *id;
        let p: *mut c_void = if g == IID_UNKNOWN || g == IID_OPEN_CALLBACK || g == IID_PROGRESS {
            &raw mut (*me).v_open as *mut c_void
        } else if g == IID_CRYPTO_PASSWORD {
            &raw mut (*me).v_password as *mut c_void
        } else if g == IID_OPEN_VOLUME_CALLBACK {
            &raw mut (*me).v_volume as *mut c_void
        } else {
            *out = std::ptr::null_mut();
            return E_NOINTERFACE;
        };
        (*me).refs.fetch_add(1, Ordering::SeqCst);
        *out = p;
        S_OK
    }
}
unsafe fn open_cb_add_ref(me: *mut OpenCallback) -> u32 {
    unsafe { (*me).refs.fetch_add(1, Ordering::SeqCst) + 1 }
}
unsafe fn open_cb_release(me: *mut OpenCallback) -> u32 {
    unsafe {
        let n = (*me).refs.fetch_sub(1, Ordering::SeqCst) - 1;
        if n == 0 {
            drop(Box::from_raw(me));
        }
        n
    }
}

macro_rules! open_cb_unknown {
    ($field:ident, $q:ident, $a:ident, $r:ident) => {
        unsafe extern "system" fn $q(
            this: *mut c_void,
            id: *const Guid,
            out: *mut *mut c_void,
        ) -> i32 {
            unsafe {
                open_cb_query(
                    open_cb_from(this, offset_of!(OpenCallback, $field)),
                    id,
                    out,
                )
            }
        }
        unsafe extern "system" fn $a(this: *mut c_void) -> u32 {
            unsafe { open_cb_add_ref(open_cb_from(this, offset_of!(OpenCallback, $field))) }
        }
        unsafe extern "system" fn $r(this: *mut c_void) -> u32 {
            unsafe { open_cb_release(open_cb_from(this, offset_of!(OpenCallback, $field))) }
        }
    };
}
open_cb_unknown!(v_open, oc_query, oc_add_ref, oc_release);
open_cb_unknown!(v_password, ocp_query, ocp_add_ref, ocp_release);
open_cb_unknown!(v_volume, ocv_query, ocv_add_ref, ocv_release);

unsafe extern "system" fn oc_set_total(
    _this: *mut c_void,
    _files: *const u64,
    _bytes: *const u64,
) -> i32 {
    S_OK
}
unsafe extern "system" fn oc_set_completed(
    this: *mut c_void,
    _files: *const u64,
    _bytes: *const u64,
) -> i32 {
    unsafe {
        let me = &*open_cb_from(this, offset_of!(OpenCallback, v_open));
        if me
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            E_ABORT
        } else {
            S_OK
        }
    }
}
unsafe extern "system" fn ocp_get_password(this: *mut c_void, out: *mut *mut u16) -> i32 {
    unsafe {
        let me = &*open_cb_from(this, offset_of!(OpenCallback, v_password));
        me.password.answer(out)
    }
}
unsafe extern "system" fn ocv_get_property(
    this: *mut c_void,
    id: u32,
    value: *mut PropVariant,
) -> i32 {
    unsafe {
        let me = &*open_cb_from(this, offset_of!(OpenCallback, v_volume));
        *value = PropVariant::new();
        if id == KPID_NAME {
            (*value).vt = VT_BSTR;
            (*value).data[0] = bstr(&me.name) as u64;
        }
        S_OK
    }
}
unsafe extern "system" fn ocv_get_stream(
    this: *mut c_void,
    name: *const u16,
    out: *mut *mut c_void,
) -> i32 {
    unsafe {
        let me = &*open_cb_from(this, offset_of!(OpenCallback, v_volume));
        *out = std::ptr::null_mut();
        if name.is_null() {
            return S_FALSE;
        }
        let mut len = 0;
        while *name.add(len) != 0 {
            len += 1;
        }
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        // Only plain file names in the same folder as the first part.
        if name.contains(['\\', '/', ':']) || name == ".." {
            return S_FALSE;
        }
        match File::open(me.folder.join(&name)) {
            Ok(f) => {
                *out = InFile::create(f);
                S_OK
            }
            Err(_) => S_FALSE,
        }
    }
}

static OPEN_CALLBACK_VTBL: OpenCallbackVtbl = OpenCallbackVtbl {
    base: UnknownVtbl {
        query_interface: oc_query,
        add_ref: oc_add_ref,
        release: oc_release,
    },
    set_total: oc_set_total,
    set_completed: oc_set_completed,
};
static OPEN_PASSWORD_VTBL: PasswordVtbl = PasswordVtbl {
    base: UnknownVtbl {
        query_interface: ocp_query,
        add_ref: ocp_add_ref,
        release: ocp_release,
    },
    get_password: ocp_get_password,
};
static OPEN_VOLUME_VTBL: VolumeVtbl = VolumeVtbl {
    base: UnknownVtbl {
        query_interface: ocv_query,
        add_ref: ocv_add_ref,
        release: ocv_release,
    },
    get_property: ocv_get_property,
    get_stream: ocv_get_stream,
};

// ---------------------------------------------------------------- archive

#[repr(C)]
struct InArchiveVtbl {
    base: UnknownVtbl,
    open: unsafe extern "system" fn(*mut c_void, *mut c_void, *const u64, *mut c_void) -> i32,
    close: unsafe extern "system" fn(*mut c_void) -> i32,
    get_number_of_items: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    get_property: unsafe extern "system" fn(*mut c_void, u32, u32, *mut PropVariant) -> i32,
    extract: unsafe extern "system" fn(*mut c_void, *const u32, u32, i32, *mut c_void) -> i32,
}

#[repr(C)]
struct GetStreamVtbl {
    base: UnknownVtbl,
    get_stream: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32,
}

/// An archive opened by 7z.dll.
pub struct Opened {
    obj: *mut c_void,
    callback: *mut OpenCallback,
    /// The outer archive when this one was found inside it (split parts).
    _outer: Option<Box<Opened>>,
    /// The 7-Zip name of the format, e.g. "Nsis", "Rar5", "Iso".
    pub format: String,
    /// The archive's own file name, for items that have no name.
    file_name: String,
}

impl Drop for Opened {
    fn drop(&mut self) {
        unsafe {
            let v = *(self.obj as *const *const InArchiveVtbl);
            ((*v).close)(self.obj);
            com_release(self.obj);
            open_cb_release(self.callback);
        }
    }
}

/// Item details read from an opened archive.
#[derive(Debug, Clone)]
struct Item {
    path: String,
    is_dir: bool,
    size: Option<u64>,
    packed: Option<u64>,
    mtime: Option<u64>,
    crc: Option<u64>,
    method: Option<String>,
    encrypted: bool,
    link: bool,
}

/// Seconds since 1970 from a Windows FILETIME.
fn filetime_to_unix(ft: u64) -> Option<u64> {
    const EPOCH_DIFF: u64 = 116_444_736_000_000_000;
    (ft > EPOCH_DIFF).then(|| (ft - EPOCH_DIFF) / 10_000_000)
}

impl Opened {
    fn vtbl(&self) -> &InArchiveVtbl {
        unsafe { &**(self.obj as *const *const InArchiveVtbl) }
    }

    fn prop(&self, index: u32, id: u32) -> Prop {
        unsafe {
            let mut pv = PropVariant::new();
            if (self.vtbl().get_property)(self.obj, index, id, &mut pv) == S_OK {
                take_prop(&mut pv, false)
            } else {
                PropVariantClear(&mut pv);
                Prop::Empty
            }
        }
    }

    fn count(&self) -> Result<u32, AppError> {
        let mut n = 0u32;
        let hr = unsafe { (self.vtbl().get_number_of_items)(self.obj, &mut n) };
        if hr != S_OK {
            return Err(AppError::new(format!(
                "The archive could not be read ({hr:#010x})."
            )));
        }
        Ok(n)
    }

    fn item(&self, index: u32) -> Item {
        let mut path = self
            .prop(index, KPID_PATH)
            .text()
            .unwrap_or_default()
            .replace('\\', "/");
        if path.is_empty() {
            path = default_item_name(&self.file_name);
        }
        let attrib = self.prop(index, KPID_ATTRIB).num().unwrap_or(0);
        let is_dir = self.prop(index, KPID_IS_DIR).flag();
        // A link: a symbolic-link target, a Windows reparse point, or a Unix
        // link kept in the high 16 bits of the attributes.
        let unix_link = attrib & 0x8000 != 0 && ((attrib >> 16) & 0xF000) == 0xA000;
        let link = !is_dir
            && (self
                .prop(index, KPID_SYMLINK)
                .text()
                .is_some_and(|s| !s.is_empty())
                || attrib & 0x400 != 0
                || unix_link);
        Item {
            path,
            is_dir,
            size: self.prop(index, KPID_SIZE).num(),
            packed: self.prop(index, KPID_PACK_SIZE).num(),
            mtime: match self.prop(index, KPID_MTIME) {
                Prop::Time(t) => filetime_to_unix(t),
                _ => None,
            },
            crc: self.prop(index, KPID_CRC).num(),
            method: self.prop(index, KPID_METHOD).text(),
            encrypted: self.prop(index, KPID_ENCRYPTED).flag(),
            link,
        }
    }

    fn items(&self) -> Result<Vec<Item>, AppError> {
        Ok((0..self.count()?).map(|i| self.item(i)).collect())
    }
}

/// The name 7-Zip gives a stream without a name inside it, such as the
/// file inside "notes.txt.gz" or "backup.tgz".
fn default_item_name(archive: &str) -> String {
    let lower = archive.to_lowercase();
    for (ext, replace) in [
        (".tgz", ".tar"),
        (".tbz2", ".tar"),
        (".tbz", ".tar"),
        (".txz", ".tar"),
        (".tzst", ".tar"),
        (".taz", ".tar"),
    ] {
        if lower.ends_with(ext) {
            return format!("{}{}", &archive[..archive.len() - ext.len()], replace);
        }
    }
    match archive.rfind('.') {
        Some(dot) if dot > 0 => archive[..dot].to_string(),
        _ => format!("{archive}~"),
    }
}

fn is_executable_view(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "pe" | "te" | "elf" | "macho" | "coff" | "mub"
    )
}

/// The formats to try for a file, in order: by extension, then by the
/// signature at the start of the file, then the rest. Program-file views
/// (PE, ELF, Mach-O) come last, so an installer opens as the archive inside
/// it, as in 7-Zip.
fn candidates<'a>(lib: &'a Library, file: &Path, head: &[u8]) -> Vec<&'a Format> {
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_string())
        .unwrap_or_default();
    let by_ext = |f: &Format| !ext.is_empty() && f.extensions.contains(&ext);
    let by_signature = |f: &Format| {
        f.signatures.iter().any(|s| {
            let at = f.signature_offset as usize;
            head.len() >= at + s.len() && &head[at..at + s.len()] == s.as_slice()
        })
    };
    let mut order: Vec<&Format> = Vec::new();
    let push = |f: &'a Format, order: &mut Vec<&'a Format>| {
        if !order.iter().any(|g| std::ptr::eq(*g, f)) {
            order.push(f);
        }
    };
    // "name.zip.001" next to "name.zip.002": join the parts first. Part 1
    // alone also starts like a ZIP (or 7z), and reading it alone would lose
    // every file that continues in the next part.
    if ext == "001"
        && file
            .with_file_name(format!("{}.002", &name[..name.len() - 4]))
            .exists()
    {
        for f in &lib.formats {
            if f.name.eq_ignore_ascii_case("split") {
                push(f, &mut order);
            }
        }
    }
    for f in &lib.formats {
        if by_signature(f) && !is_executable_view(&f.name) {
            push(f, &mut order);
        }
    }
    for f in &lib.formats {
        if by_ext(f) && !is_executable_view(&f.name) {
            push(f, &mut order);
        }
    }
    for f in &lib.formats {
        if !is_executable_view(&f.name) && f.flags & FLAG_BY_EXT_ONLY_OPEN == 0 {
            push(f, &mut order);
        }
    }
    for f in &lib.formats {
        if is_executable_view(&f.name) && (by_ext(f) || by_signature(f)) {
            push(f, &mut order);
        }
    }
    order
}

/// 7z.dll may search this far into a file for an archive start (self-
/// extracting programs keep the archive after the program).
const MAX_CHECK_START: u64 = 1 << 23;

unsafe fn try_open(
    lib: &Library,
    format: &Format,
    stream: *mut c_void,
    callback: *mut OpenCallback,
) -> Option<*mut c_void> {
    unsafe {
        let mut obj: *mut c_void = std::ptr::null_mut();
        if (lib.create_object)(&format.class_id, &IID_IN_ARCHIVE, &mut obj) != S_OK || obj.is_null()
        {
            return None;
        }
        // Every attempt starts at the beginning of the file.
        let sv = *(stream as *const *const InStreamVtbl);
        ((*sv).seek)(stream, 0, 0, std::ptr::null_mut());
        let v = *(obj as *const *const InArchiveVtbl);
        let hr = ((*v).open)(
            obj,
            stream,
            &MAX_CHECK_START,
            &raw mut (*callback).v_open as *mut c_void,
        );
        if hr == S_OK {
            Some(obj)
        } else {
            ((*v).close)(obj);
            com_release(obj);
            None
        }
    }
}

/// Opens an archive of any type 7z.dll knows, finding the type from the
/// file's contents. Archives split into parts (.001) are joined.
pub fn open(
    file: &Path,
    password: Option<&str>,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<Opened, AppError> {
    let lib = library()?;
    let mut head = vec![0u8; 1 << 16];
    let n = {
        let mut f = File::open(file)?;
        let mut filled = 0;
        while filled < head.len() {
            match f.read(&mut head[filled..])? {
                0 => break,
                k => filled += k,
            }
        }
        filled
    };
    head.truncate(n);
    let file_name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();

    let password = password.filter(|p| !p.is_empty()).map(str::to_string);
    let callback = OpenCallback::create(file, password.clone(), cancel.clone());
    let stream = InFile::create(File::open(file)?);
    let mut opened = None;
    for format in candidates(lib, file, &head) {
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
            break;
        }
        if let Some(obj) = unsafe { try_open(lib, format, stream, callback) } {
            opened = Some((obj, format.name.clone()));
            break;
        }
        // An encrypted archive that asked for a password stops the search.
        if unsafe { (*callback).password.asked() } {
            break;
        }
    }
    let asked = unsafe { (*callback).password.asked() };
    unsafe { in_release(stream) };
    let Some((obj, format)) = opened else {
        unsafe { open_cb_release(callback) };
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(AppError::new("Opening cancelled by user"));
        }
        if asked {
            return Err(if password.is_some() {
                AppError::wrong_password()
            } else {
                AppError::password_required()
            });
        }
        return Err(AppError::new(format!(
            "{file_name} is not an archive that 9-zip can open, or it is damaged."
        )));
    };
    let opened = Opened {
        obj,
        callback,
        _outer: None,
        format,
        file_name,
    };
    if opened.format.eq_ignore_ascii_case("split") {
        if let Some(missing) = missing_part(file) {
            return Err(AppError::new(format!(
                "{} is one part of an archive split into parts, and part {missing} is \
                 missing. Put every part in the same folder and open the first part again.",
                opened.file_name
            )));
        }
        return open_inner(opened, password, cancel);
    }
    Ok(opened)
}

/// For "name.001": the first missing part number when a later part exists
/// (for example .002 missing while .003 is there).
fn missing_part(first: &Path) -> Option<String> {
    let name = first.file_name()?.to_string_lossy().to_string();
    let base = name.strip_suffix(".001")?;
    let part = |n: u32| first.with_file_name(format!("{base}.{n:03}"));
    let mut n = 2;
    while part(n).exists() {
        n += 1;
    }
    (n + 1..n + 64)
        .any(|later| part(later).exists())
        .then(|| format!("{base}.{n:03}"))
}

/// Opens the archive held as item 0 of `outer` (the joined parts of a split
/// archive).
fn open_inner(
    outer: Opened,
    password: Option<String>,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<Opened, AppError> {
    let lib = library()?;
    let inner_name = outer.item(0).path;
    unsafe {
        let getter = com_query(outer.obj, &IID_IN_ARCHIVE_GET_STREAM);
        if getter.is_null() {
            return Ok(outer);
        }
        let gv = *(getter as *const *const GetStreamVtbl);
        let mut seq: *mut c_void = std::ptr::null_mut();
        let hr = ((*gv).get_stream)(getter, 0, &mut seq);
        com_release(getter);
        if hr != S_OK || seq.is_null() {
            return Ok(outer);
        }
        let stream = com_query(seq, &IID_IN_STREAM);
        com_release(seq);
        if stream.is_null() {
            return Ok(outer);
        }
        let mut head = vec![0u8; 1 << 16];
        let sv = *(stream as *const *const InStreamVtbl);
        let mut got = 0u32;
        ((*sv).read)(stream, head.as_mut_ptr(), head.len() as u32, &mut got);
        head.truncate(got as usize);
        let inner_path = PathBuf::from(&inner_name);
        let callback = OpenCallback::create(&inner_path, password, cancel);
        let mut found = None;
        for format in candidates(lib, &inner_path, &head) {
            if let Some(obj) = try_open(lib, format, stream, callback) {
                found = Some((obj, format.name.clone()));
                break;
            }
            if (*callback).password.asked() {
                break;
            }
        }
        let asked = (*callback).password.asked();
        let had_password = (*callback).password.password.is_some();
        com_release(stream);
        match found {
            Some((obj, format)) => Ok(Opened {
                obj,
                callback,
                format,
                file_name: inner_name,
                _outer: Some(Box::new(outer)),
            }),
            None => {
                open_cb_release(callback);
                if asked {
                    Err(if had_password {
                        AppError::wrong_password()
                    } else {
                        AppError::password_required()
                    })
                } else if crate::engine::format_router::is_archive_name(&inner_name)
                    || lib.formats.iter().any(|f| {
                        let at = f.signature_offset as usize;
                        !is_executable_view(&f.name)
                            && f.signatures.iter().any(|s| {
                                !s.is_empty()
                                    && head.len() >= at + s.len()
                                    && &head[at..at + s.len()] == s.as_slice()
                            })
                    })
                {
                    // The joined parts start like an archive but do not open:
                    // the last part(s) are missing or a part is damaged.
                    Err(AppError::new(format!(
                        "{inner_name} could not be opened from its parts: the last part is \
                         missing, or a part is damaged. Put every part in the same folder and \
                         open the first part again."
                    )))
                } else {
                    // The parts joined are not an archive (for example a
                    // video split into parts): show the joined file.
                    Ok(outer)
                }
            }
        }
    }
}

// ----------------------------------------------------------------- listing

fn to_entry(item: &Item) -> ArchiveEntry {
    let path = item.path.trim_end_matches('/').to_string();
    ArchiveEntry {
        name: path.rsplit('/').next().unwrap_or(&path).to_string(),
        path,
        size: item.size.unwrap_or(0),
        compressed_size: item.packed.unwrap_or(0),
        is_dir: item.is_dir,
        modified: item.mtime,
        crc32: item.crc.map(|c| format!("{:08X}", c)),
        method: item.method.clone(),
        encrypted: item.encrypted,
        packed_known: item.packed.is_some(),
        sha256: None,
    }
}

/// Lists an archive through 7z.dll.
pub fn list(file: &Path, password: Option<&str>) -> Result<Vec<ArchiveEntry>, AppError> {
    let opened = open(file, password, None)?;
    Ok(opened.items()?.iter().map(to_entry).collect())
}

/// The 7-Zip name of the archive's format, or None when 7z.dll cannot open it.
pub fn format_name(file: &Path) -> Option<String> {
    open(file, None, None).ok().map(|o| o.format.clone())
}

// -------------------------------------------------------- extract callback

#[repr(C)]
struct ExtractCallbackVtbl {
    base: UnknownVtbl,
    set_total: unsafe extern "system" fn(*mut c_void, u64) -> i32,
    set_completed: unsafe extern "system" fn(*mut c_void, *const u64) -> i32,
    get_stream: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void, i32) -> i32,
    prepare_operation: unsafe extern "system" fn(*mut c_void, i32) -> i32,
    set_operation_result: unsafe extern "system" fn(*mut c_void, i32) -> i32,
}

/// Where each archive item goes.
struct Plan {
    item: Item,
    /// None: not extracted (not selected, unsafe name, link, or exists).
    target: Option<PathBuf>,
}

struct Current {
    index: u32,
    out: Option<Arc<Mutex<OutState>>>,
    temp: Option<PathBuf>,
}

#[derive(Default)]
struct Outcome {
    files: usize,
    folders: usize,
    bytes: u64,
    written_files: usize,
    damaged: Vec<String>,
    wrong_password: bool,
    io_error: Option<String>,
}

struct ExtractState {
    plans: Vec<Plan>,
    current: Option<Current>,
    outcome: Outcome,
    total: u64,
    completed: u64,
    last_emit: Option<Instant>,
    start: Instant,
    current_name: String,
}

/// IArchiveExtractCallback + ICryptoGetTextPassword.
#[repr(C)]
struct ExtractCallback {
    v_extract: *const ExtractCallbackVtbl,
    v_password: *const PasswordVtbl,
    refs: AtomicU32,
    test_mode: bool,
    cancel: Arc<AtomicBool>,
    budget: Arc<Budget>,
    password: PasswordState,
    progress: Channel<ProgressPayload>,
    task_id: String,
    phase: &'static str,
    state: Mutex<ExtractState>,
}

unsafe fn ex_from(this: *mut c_void, offset: usize) -> *mut ExtractCallback {
    unsafe { (this as *mut u8).sub(offset) as *mut ExtractCallback }
}
unsafe fn ex_query(me: *mut ExtractCallback, id: *const Guid, out: *mut *mut c_void) -> i32 {
    unsafe {
        let g = *id;
        let p: *mut c_void = if g == IID_UNKNOWN || g == IID_EXTRACT_CALLBACK || g == IID_PROGRESS {
            &raw mut (*me).v_extract as *mut c_void
        } else if g == IID_CRYPTO_PASSWORD {
            &raw mut (*me).v_password as *mut c_void
        } else {
            *out = std::ptr::null_mut();
            return E_NOINTERFACE;
        };
        (*me).refs.fetch_add(1, Ordering::SeqCst);
        *out = p;
        S_OK
    }
}
unsafe fn ex_add_ref(me: *mut ExtractCallback) -> u32 {
    unsafe { (*me).refs.fetch_add(1, Ordering::SeqCst) + 1 }
}
unsafe fn ex_release(me: *mut ExtractCallback) -> u32 {
    unsafe {
        let n = (*me).refs.fetch_sub(1, Ordering::SeqCst) - 1;
        if n == 0 {
            drop(Box::from_raw(me));
        }
        n
    }
}

macro_rules! ex_unknown {
    ($field:ident, $q:ident, $a:ident, $r:ident) => {
        unsafe extern "system" fn $q(
            this: *mut c_void,
            id: *const Guid,
            out: *mut *mut c_void,
        ) -> i32 {
            unsafe { ex_query(ex_from(this, offset_of!(ExtractCallback, $field)), id, out) }
        }
        unsafe extern "system" fn $a(this: *mut c_void) -> u32 {
            unsafe { ex_add_ref(ex_from(this, offset_of!(ExtractCallback, $field))) }
        }
        unsafe extern "system" fn $r(this: *mut c_void) -> u32 {
            unsafe { ex_release(ex_from(this, offset_of!(ExtractCallback, $field))) }
        }
    };
}
ex_unknown!(v_extract, ec_query, ec_add_ref, ec_release);
ex_unknown!(v_password, ecp_query, ecp_add_ref, ecp_release);

impl ExtractCallback {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn emit(&self, st: &mut ExtractState, force: bool) {
        if !force
            && st
                .last_emit
                .is_some_and(|t| t.elapsed() < Duration::from_millis(100))
        {
            return;
        }
        st.last_emit = Some(Instant::now());
        let elapsed = st.start.elapsed().as_secs_f32().max(0.001);
        let _ = self.progress.send(ProgressPayload {
            task_id: self.task_id.clone(),
            phase: self.phase.to_string(),
            current_file: st.current_name.clone(),
            files_processed: st.outcome.files,
            total_files: st.plans.iter().filter(|p| !p.item.is_dir).count(),
            bytes_processed: st.completed,
            total_bytes: st.total,
            percent: if st.total > 0 {
                (st.completed as f32 / st.total as f32 * 100.0).min(100.0)
            } else {
                0.0
            },
            speed_mb_per_sec: (st.completed as f32 / (1024.0 * 1024.0)) / elapsed,
        });
    }
}

unsafe extern "system" fn ec_set_total(this: *mut c_void, total: u64) -> i32 {
    unsafe {
        let me = &*ex_from(this, offset_of!(ExtractCallback, v_extract));
        let mut st = me.state.lock().unwrap_or_else(|p| p.into_inner());
        st.total = total;
        S_OK
    }
}
unsafe extern "system" fn ec_set_completed(this: *mut c_void, value: *const u64) -> i32 {
    unsafe {
        let me = &*ex_from(this, offset_of!(ExtractCallback, v_extract));
        if me.cancelled() {
            return E_ABORT;
        }
        let mut st = me.state.lock().unwrap_or_else(|p| p.into_inner());
        if !value.is_null() {
            st.completed = *value;
        }
        me.emit(&mut st, false);
        S_OK
    }
}
unsafe extern "system" fn ec_get_stream(
    this: *mut c_void,
    index: u32,
    out: *mut *mut c_void,
    mode: i32,
) -> i32 {
    unsafe {
        *out = std::ptr::null_mut();
        let me = &*ex_from(this, offset_of!(ExtractCallback, v_extract));
        if me.cancelled() {
            return E_ABORT;
        }
        let mut st = me.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut current = Current {
            index,
            out: None,
            temp: None,
        };
        let Some(plan) = st.plans.get(index as usize) else {
            st.current = Some(current);
            return S_OK;
        };
        let name = plan.item.path.clone();
        let target = plan.target.clone();
        let is_dir = plan.item.is_dir;
        let limit = plan.item.size;
        st.current_name = name;
        // Test, skip, folders and items not written: no stream.
        if me.test_mode || mode != 0 || is_dir {
            if let (Some(t), true) = (&target, is_dir) {
                let _ = fs::create_dir_all(t);
            }
            st.current = Some(current);
            return S_OK;
        }
        let Some(target) = target else {
            st.current = Some(current);
            return S_OK;
        };
        if let Some(parent) = target.parent()
            && let Err(e) = fs::create_dir_all(parent)
        {
            st.outcome.io_error = Some(format!("{}: {}", parent.display(), e));
            return E_FAIL;
        }
        let mut temp_name = target.file_name().unwrap_or_default().to_os_string();
        temp_name.push(".9z-part");
        let temp = target.with_file_name(temp_name);
        let file = match File::create(&temp) {
            Ok(f) => f,
            Err(e) => {
                st.outcome.io_error = Some(format!("{}: {}", target.display(), e));
                return E_FAIL;
            }
        };
        let state = Arc::new(Mutex::new(OutState {
            writer: Some(BufWriter::with_capacity(1 << 20, file)),
            written: 0,
            limit,
            failed: false,
        }));
        let stream = Box::into_raw(Box::new(OutFile {
            vtbl: &OUT_FILE_VTBL,
            refs: AtomicU32::new(1),
            state: Arc::clone(&state),
            cancel: Arc::clone(&me.cancel),
            budget: Arc::clone(&me.budget),
        }));
        current.out = Some(state);
        current.temp = Some(temp);
        st.current = Some(current);
        *out = stream as *mut c_void;
        S_OK
    }
}
unsafe extern "system" fn ec_prepare(_this: *mut c_void, _mode: i32) -> i32 {
    S_OK
}
unsafe extern "system" fn ec_set_result(this: *mut c_void, result: i32) -> i32 {
    unsafe {
        let me = &*ex_from(this, offset_of!(ExtractCallback, v_extract));
        let mut st = me.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(current) = st.current.take() else {
            return S_OK;
        };
        let Some(plan) = st.plans.get(current.index as usize) else {
            return S_OK;
        };
        let item = plan.item.clone();
        let target = plan.target.clone();
        // Close the file before renaming it.
        let mut write_ok = true;
        let mut written = 0u64;
        if let Some(out) = &current.out {
            let mut o = out.lock().unwrap_or_else(|p| p.into_inner());
            written = o.written;
            if let Some(mut w) = o.writer.take() {
                write_ok = w.flush().is_ok();
            }
            write_ok = write_ok && !o.failed;
        }
        let ok = result == OP_OK && write_ok;
        if result == OP_WRONG_PASSWORD {
            st.outcome.wrong_password = true;
        }
        if ok {
            if item.is_dir {
                st.outcome.folders += 1;
            } else {
                st.outcome.files += 1;
                st.outcome.bytes += item.size.unwrap_or(written);
            }
            if let (Some(temp), Some(target)) = (&current.temp, &target) {
                let _ = fs::remove_file(target);
                match fs::rename(temp, target) {
                    Ok(()) => {
                        st.outcome.written_files += 1;
                        if let Some(secs) = item.mtime
                            && let Ok(f) = File::options().write(true).open(target)
                        {
                            let _ = f.set_modified(UNIX_EPOCH + Duration::from_secs(secs));
                        }
                    }
                    Err(e) => {
                        let _ = fs::remove_file(temp);
                        st.outcome.io_error = Some(format!("{}: {}", target.display(), e));
                    }
                }
            }
        } else {
            if let Some(temp) = &current.temp {
                let _ = fs::remove_file(temp);
            }
            st.outcome.damaged.push(item.path.clone());
        }
        me.emit(&mut st, false);
        S_OK
    }
}
unsafe extern "system" fn ecp_get_password(this: *mut c_void, out: *mut *mut u16) -> i32 {
    unsafe {
        let me = &*ex_from(this, offset_of!(ExtractCallback, v_password));
        me.password.answer(out)
    }
}

static EXTRACT_CALLBACK_VTBL: ExtractCallbackVtbl = ExtractCallbackVtbl {
    base: UnknownVtbl {
        query_interface: ec_query,
        add_ref: ec_add_ref,
        release: ec_release,
    },
    set_total: ec_set_total,
    set_completed: ec_set_completed,
    get_stream: ec_get_stream,
    prepare_operation: ec_prepare,
    set_operation_result: ec_set_result,
};
static EXTRACT_PASSWORD_VTBL: PasswordVtbl = PasswordVtbl {
    base: UnknownVtbl {
        query_interface: ecp_query,
        add_ref: ecp_add_ref,
        release: ecp_release,
    },
    get_password: ecp_get_password,
};

struct RunResult {
    outcome: Outcome,
    hr: i32,
    asked: bool,
}

/// What a run of IInArchive::Extract needs besides the items.
struct RunArgs<'a> {
    test_mode: bool,
    password: Option<&'a str>,
    cancel: &'a Arc<AtomicBool>,
    progress: &'a Channel<ProgressPayload>,
    task_id: &'a str,
    budget: Arc<Budget>,
}

/// Runs IInArchive::Extract for `indices`.
fn run_extract(opened: &Opened, plans: Vec<Plan>, indices: &[u32], args: RunArgs<'_>) -> RunResult {
    let RunArgs {
        test_mode,
        password,
        cancel,
        progress,
        task_id,
        budget,
    } = args;
    let callback = Box::into_raw(Box::new(ExtractCallback {
        v_extract: &EXTRACT_CALLBACK_VTBL,
        v_password: &EXTRACT_PASSWORD_VTBL,
        refs: AtomicU32::new(1),
        test_mode,
        cancel: Arc::clone(cancel),
        budget,
        password: PasswordState {
            password: password.filter(|p| !p.is_empty()).map(str::to_string),
            asked: AtomicBool::new(false),
        },
        progress: progress.clone(),
        task_id: task_id.to_string(),
        phase: if test_mode { "testing" } else { "extracting" },
        state: Mutex::new(ExtractState {
            plans,
            current: None,
            outcome: Outcome::default(),
            total: 0,
            completed: 0,
            last_emit: None,
            start: Instant::now(),
            current_name: "Opening archive...".to_string(),
        }),
    }));
    unsafe {
        let hr = (opened.vtbl().extract)(
            opened.obj,
            indices.as_ptr(),
            indices.len() as u32,
            i32::from(test_mode),
            &raw mut (*callback).v_extract as *mut c_void,
        );
        let me = &*callback;
        let asked = me.password.asked();
        let mut st = me.state.lock().unwrap_or_else(|p| p.into_inner());
        // A stopped run leaves at most one unfinished file: remove it.
        if let Some(current) = st.current.take() {
            if let Some(out) = &current.out {
                let mut o = out.lock().unwrap_or_else(|p| p.into_inner());
                drop(o.writer.take());
            }
            if let Some(temp) = &current.temp {
                let _ = fs::remove_file(temp);
            }
        }
        me.emit(&mut st, true);
        let outcome = std::mem::take(&mut st.outcome);
        drop(st);
        ex_release(callback);
        RunResult { outcome, hr, asked }
    }
}

// ----------------------------------------------------------------- extract

/// Extracts an archive through 7z.dll.
pub fn extract(
    options: &ExtractOptions,
    dest_dir: &Path,
    cancel: &Arc<AtomicBool>,
    progress: &Channel<ProgressPayload>,
) -> Result<(), AppError> {
    let file = Path::new(&options.archive_path);
    let opened = open(file, options.password.as_deref(), Some(Arc::clone(cancel)))?;
    let items = opened.items()?;
    let mut blocked = Vec::new();
    let mut indices = Vec::new();
    let plans: Vec<Plan> = items
        .into_iter()
        .enumerate()
        .map(|(i, item)| {
            let mut target = None;
            if options.wants(&item.path) {
                match safe_join(dest_dir, &item.path) {
                    Ok(t) if item.link => {
                        // Links are never created: they could point outside
                        // the destination folder.
                        let _ = t;
                        blocked.push(format!("{} (link, skipped)", item.path));
                    }
                    Ok(t) if !item.is_dir && t.exists() && !options.overwrite => {}
                    Ok(t) => {
                        indices.push(i as u32);
                        target = Some(t);
                    }
                    Err(_) => blocked.push(format!("{} (unsafe name, skipped)", item.path)),
                }
            }
            Plan { item, target }
        })
        .collect();
    if indices.is_empty() {
        return finish_extract(Outcome::default(), &blocked, false, options);
    }
    // Zip-bomb guard: the declared sizes are checked first; while writing,
    // the total may not pass 1 GB / 100 times the archive / the declared
    // total (whichever is largest) unless the user agreed.
    let declared: u64 = indices
        .iter()
        .filter_map(|&i| plans[i as usize].item.size)
        .sum();
    let packed = crate::engine::extract::volume_set_size(file);
    crate::engine::extract::check_unpack_size(declared, packed, options.allow_large)?;
    let budget = Budget::new(if options.allow_large {
        u64::MAX
    } else {
        crate::engine::extract::unpack_budget(declared, packed, bomb_runtime_min())
    });
    let run = run_extract(
        &opened,
        plans,
        &indices,
        RunArgs {
            test_mode: false,
            password: options.password.as_deref(),
            cancel,
            progress,
            task_id: &options.task_id,
            budget: Arc::clone(&budget),
        },
    );
    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new("Extraction cancelled by user"));
    }
    if budget.exceeded.load(Ordering::SeqCst) {
        return Err(AppError::large_unpack(budget.cap, packed));
    }
    if run.hr == E_ABORT && run.asked && options.password.as_deref().is_none_or(str::is_empty) {
        return Err(AppError::password_required());
    }
    if let Some(e) = &run.outcome.io_error {
        return Err(AppError::new(format!("The file could not be written: {e}")));
    }
    if run.hr != S_OK && run.outcome.damaged.is_empty() && run.outcome.written_files == 0 {
        return Err(AppError::new(format!(
            "The archive could not be extracted ({:#010x}). It may be damaged.",
            run.hr
        )));
    }
    let split = opened._outer.is_some();
    finish_extract(run.outcome, &blocked, run.asked, options).map_err(|mut e| {
        if split && e.code == Some("partly_damaged") {
            e.message.push_str(
                "\n\nThis archive is split into parts. If a part is missing (often the last \
                 one), put every part in the same folder and extract again.",
            );
        }
        e
    })
}

fn finish_extract(
    outcome: Outcome,
    blocked: &[String],
    asked: bool,
    options: &ExtractOptions,
) -> Result<(), AppError> {
    let with_password = options.password.as_deref().is_some_and(|p| !p.is_empty());
    if !outcome.damaged.is_empty() {
        return Err(
            if outcome.wrong_password || (asked && with_password && outcome.written_files == 0) {
                AppError::wrong_password()
            } else {
                AppError::partly_damaged(&outcome.damaged)
            },
        );
    }
    if !blocked.is_empty() {
        let shown: Vec<String> = blocked
            .iter()
            .take(10)
            .map(|b| format!("  - {b}"))
            .collect();
        return Err(AppError::new(format!(
            "Security warning: {} item(s) were not extracted, to keep your PC safe:\n{}\n\nAll other files were extracted.",
            blocked.len(),
            shown.join("\n")
        )));
    }
    Ok(())
}

// -------------------------------------------------------------------- test

/// Tests an archive through 7z.dll: every file is decoded and checked
/// against the archive's own checksums, nothing is written.
pub fn test(
    file: &Path,
    password: Option<&str>,
    task_id: &str,
    cancel: &Arc<AtomicBool>,
    progress: &Channel<ProgressPayload>,
) -> Result<TestReport, AppError> {
    let opened = open(file, password, Some(Arc::clone(cancel)))?;
    let items = opened.items()?;
    let folders = items.iter().filter(|i| i.is_dir).count();
    let indices: Vec<u32> = (0..items.len() as u32).collect();
    let plans = items
        .into_iter()
        .map(|item| Plan { item, target: None })
        .collect();
    let run = run_extract(
        &opened,
        plans,
        &indices,
        RunArgs {
            test_mode: true,
            password,
            cancel,
            progress,
            task_id,
            // Test writes nothing to disk.
            budget: Budget::new(u64::MAX),
        },
    );
    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new("Test cancelled by user"));
    }
    if run.hr == E_ABORT && run.asked && password.is_none_or(str::is_empty) {
        return Err(AppError::password_required());
    }
    let with_password = password.is_some_and(|p| !p.is_empty());
    if !run.outcome.damaged.is_empty() {
        if run.outcome.wrong_password || (with_password && run.outcome.files == 0) {
            return Err(AppError::wrong_password());
        }
        let shown: Vec<String> = run
            .outcome
            .damaged
            .iter()
            .take(10)
            .map(|n| format!("  - {n}"))
            .collect();
        return Err(AppError::new(format!(
            "Data error: {} file(s) are damaged:\n{}",
            run.outcome.damaged.len(),
            shown.join("\n")
        )));
    }
    if run.hr != S_OK {
        return Err(AppError::new(format!(
            "The archive is damaged or incomplete ({:#010x}).",
            run.hr
        )));
    }
    Ok(TestReport {
        folders,
        files: run.outcome.files,
        size: run.outcome.bytes,
        packed_size: fs::metadata(file).map(|m| m.len()).unwrap_or(0),
        nine_z: None,
    })
}
