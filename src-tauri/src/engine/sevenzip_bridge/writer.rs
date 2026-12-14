//! Creating and changing archives through the 7-Zip engine (IOutArchive of
//! 7z.dll): 7z, ZIP, TAR and WIM, with 7-Zip's methods and options, split
//! volumes, self-extracting 7z programs, update modes, and deleting,
//! renaming and adding files inside existing archives.
//!
//! RAR is never written: 7z.dll has no RAR writer, and 9-zip offers none.

use super::*;
use crate::engine::compress::InputFileItem;
use crate::models::{
    AdvancedOptions, ArchiveChange, CompressOptions, CompressionFormat, UpdateMode,
};
use std::os::windows::fs::MetadataExt;

const IID_OUT_STREAM: Guid = iid(3, 4);
const IID_SET_PROPERTIES: Guid = iid(6, 0x03);
const IID_UPDATE_CALLBACK: Guid = iid(6, 0x80);
const IID_OUT_ARCHIVE: Guid = iid(6, 0xA0);
const IID_CRYPTO_PASSWORD2: Guid = iid(5, 0x11);

const KPID_CTIME: u32 = 10;
const KPID_ATIME: u32 = 11;
const KPID_IS_ANTI: u32 = 21;

/// SHA-256 of the official 7z.sfx (GUI self-extractor) of 7-Zip 26.02.
const SFX_SHA256: &str = "b46b816df1f76de1c698fada3c3747f71c7c38eb6bb9ba714b0ab7fef1ca40de";

/// The formats 9-zip can create and change with 7z.dll (never RAR).
pub fn writable(format: &str) -> bool {
    ["7z", "zip", "tar", "wim"]
        .iter()
        .any(|f| f.eq_ignore_ascii_case(format))
}

fn format_name(format: CompressionFormat) -> Option<&'static str> {
    match format {
        CompressionFormat::SevenZ => Some("7z"),
        CompressionFormat::Zip => Some("zip"),
        CompressionFormat::Tar => Some("tar"),
        CompressionFormat::Wim => Some("wim"),
        _ => None,
    }
}

/// True when this format is written by 7z.dll (when it is present).
pub fn handles(format: CompressionFormat) -> bool {
    format_name(format).is_some()
}

const EPOCH_DIFF: u64 = 116_444_736_000_000_000;

fn filetime(t: std::io::Result<std::time::SystemTime>) -> Option<u64> {
    let d = t.ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(EPOCH_DIFF + (d.as_nanos() / 100) as u64)
}

// ------------------------------------------------------------ out stream

/// Where the archive's bytes go: one file (after an optional
/// self-extractor), or numbered volumes of a fixed size.
struct VolWriter {
    base: PathBuf,
    volume: Option<u64>,
    offset: u64,
    files: Vec<File>,
    created: Vec<PathBuf>,
    pos: u64,
    end: u64,
}

impl VolWriter {
    fn path(&self, n: usize) -> PathBuf {
        match self.volume {
            Some(_) => {
                let mut s = self.base.clone().into_os_string();
                s.push(format!(".{:03}", n + 1));
                PathBuf::from(s)
            }
            None => self.base.clone(),
        }
    }

    fn file(&mut self, n: usize) -> std::io::Result<&mut File> {
        while self.files.len() <= n {
            let p = self.path(self.files.len());
            let f = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&p)?;
            self.created.push(p);
            self.files.push(f);
        }
        Ok(&mut self.files[n])
    }

    fn write(&mut self, mut data: &[u8]) -> std::io::Result<()> {
        let size = self.volume.unwrap_or(u64::MAX);
        while !data.is_empty() {
            let n = (self.pos / size) as usize;
            let within = self.pos % size;
            let room = (size - within).min(data.len() as u64) as usize;
            let at = within + if n == 0 { self.offset } else { 0 };
            let f = self.file(n)?;
            f.seek(SeekFrom::Start(at))?;
            f.write_all(&data[..room])?;
            self.pos += room as u64;
            data = &data[room..];
        }
        self.end = self.end.max(self.pos);
        Ok(())
    }

    fn set_size(&mut self, len: u64) -> std::io::Result<()> {
        let size = self.volume.unwrap_or(u64::MAX);
        let last = if len == 0 {
            0
        } else {
            ((len - 1) / size) as usize
        };
        let offset = self.offset;
        for n in 0..=last {
            let want = (len - n as u64 * size).min(size);
            let extra = if n == 0 { offset } else { 0 };
            self.file(n)?.set_len(want + extra)?;
        }
        self.end = len;
        Ok(())
    }
}

#[repr(C)]
struct OutStreamVtbl2 {
    base: UnknownVtbl,
    write: unsafe extern "system" fn(*mut c_void, *const u8, u32, *mut u32) -> i32,
    seek: unsafe extern "system" fn(*mut c_void, i64, u32, *mut u64) -> i32,
    set_size: unsafe extern "system" fn(*mut c_void, u64) -> i32,
}

#[repr(C)]
struct ArchiveOut {
    vtbl: *const OutStreamVtbl2,
    refs: AtomicU32,
    inner: Arc<Mutex<VolWriter>>,
    cancel: Arc<AtomicBool>,
}

unsafe extern "system" fn ao_query(
    this: *mut c_void,
    id: *const Guid,
    out: *mut *mut c_void,
) -> i32 {
    unsafe {
        let g = *id;
        if g == IID_UNKNOWN || g == IID_SEQ_OUT_STREAM || g == IID_OUT_STREAM {
            ao_add_ref(this);
            *out = this;
            S_OK
        } else {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }
}
unsafe extern "system" fn ao_add_ref(this: *mut c_void) -> u32 {
    unsafe {
        (*(this as *mut ArchiveOut))
            .refs
            .fetch_add(1, Ordering::SeqCst)
            + 1
    }
}
unsafe extern "system" fn ao_release(this: *mut c_void) -> u32 {
    unsafe {
        let n = (*(this as *mut ArchiveOut))
            .refs
            .fetch_sub(1, Ordering::SeqCst)
            - 1;
        if n == 0 {
            drop(Box::from_raw(this as *mut ArchiveOut));
        }
        n
    }
}
unsafe extern "system" fn ao_write(
    this: *mut c_void,
    data: *const u8,
    size: u32,
    done: *mut u32,
) -> i32 {
    unsafe {
        if !done.is_null() {
            *done = 0;
        }
        let me = &*(this as *mut ArchiveOut);
        if me.cancel.load(Ordering::Relaxed) {
            return E_ABORT;
        }
        if size == 0 {
            return S_OK;
        }
        let mut w = me.inner.lock().unwrap_or_else(|p| p.into_inner());
        match w.write(std::slice::from_raw_parts(data, size as usize)) {
            Ok(()) => {
                if !done.is_null() {
                    *done = size;
                }
                S_OK
            }
            Err(_) => E_FAIL,
        }
    }
}
unsafe extern "system" fn ao_seek(this: *mut c_void, off: i64, origin: u32, pos: *mut u64) -> i32 {
    unsafe {
        let me = &*(this as *mut ArchiveOut);
        let mut w = me.inner.lock().unwrap_or_else(|p| p.into_inner());
        let base = match origin {
            0 => 0i128,
            1 => w.pos as i128,
            2 => w.end as i128,
            _ => return E_INVALIDARG,
        };
        let new = base + off as i128;
        if new < 0 {
            return E_INVALIDARG;
        }
        w.pos = new as u64;
        if !pos.is_null() {
            *pos = w.pos;
        }
        S_OK
    }
}
unsafe extern "system" fn ao_set_size(this: *mut c_void, len: u64) -> i32 {
    unsafe {
        let me = &*(this as *mut ArchiveOut);
        let mut w = me.inner.lock().unwrap_or_else(|p| p.into_inner());
        if w.set_size(len).is_ok() {
            S_OK
        } else {
            E_FAIL
        }
    }
}

static ARCHIVE_OUT_VTBL: OutStreamVtbl2 = OutStreamVtbl2 {
    base: UnknownVtbl {
        query_interface: ao_query,
        add_ref: ao_add_ref,
        release: ao_release,
    },
    write: ao_write,
    seek: ao_seek,
    set_size: ao_set_size,
};

// --------------------------------------------------------- update callback

/// What happens to each item of the new archive.
enum Plan {
    /// Copied unchanged from the old archive.
    Keep(u32),
    /// Copied from the old archive under a new name.
    Rename {
        index: u32,
        path: String,
        is_dir: bool,
        attrib: Option<u64>,
        mtime: Option<u64>,
    },
    /// A file or folder from the disk.
    New {
        disk: PathBuf,
        path: String,
        is_dir: bool,
        size: u64,
        attrib: u32,
        mtime: Option<u64>,
        ctime: Option<u64>,
        atime: Option<u64>,
    },
}

#[repr(C)]
struct UpdateVtbl {
    base: UnknownVtbl,
    set_total: unsafe extern "system" fn(*mut c_void, u64) -> i32,
    set_completed: unsafe extern "system" fn(*mut c_void, *const u64) -> i32,
    get_update_item_info:
        unsafe extern "system" fn(*mut c_void, u32, *mut i32, *mut i32, *mut u32) -> i32,
    get_property: unsafe extern "system" fn(*mut c_void, u32, u32, *mut PropVariant) -> i32,
    get_stream: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32,
    set_operation_result: unsafe extern "system" fn(*mut c_void, i32) -> i32,
}

#[repr(C)]
struct Password2Vtbl {
    base: UnknownVtbl,
    get_password2: unsafe extern "system" fn(*mut c_void, *mut i32, *mut *mut u16) -> i32,
}

struct UpdateState {
    total: u64,
    completed: u64,
    files_done: usize,
    current: String,
    last_emit: Option<Instant>,
    start: Instant,
    error: Option<String>,
}

/// IArchiveUpdateCallback + ICryptoGetTextPassword + ICryptoGetTextPassword2.
#[repr(C)]
struct UpdateCallback {
    v_update: *const UpdateVtbl,
    v_password: *const PasswordVtbl,
    v_password2: *const Password2Vtbl,
    refs: AtomicU32,
    plans: Vec<Plan>,
    files_total: usize,
    password: PasswordState,
    cancel: Arc<AtomicBool>,
    progress: Channel<ProgressPayload>,
    task_id: String,
    phase: &'static str,
    state: Mutex<UpdateState>,
}

unsafe fn up_from(this: *mut c_void, offset: usize) -> *mut UpdateCallback {
    unsafe { (this as *mut u8).sub(offset) as *mut UpdateCallback }
}
unsafe fn up_query(me: *mut UpdateCallback, id: *const Guid, out: *mut *mut c_void) -> i32 {
    unsafe {
        let g = *id;
        let p: *mut c_void = if g == IID_UNKNOWN || g == IID_UPDATE_CALLBACK || g == IID_PROGRESS {
            &raw mut (*me).v_update as *mut c_void
        } else if g == IID_CRYPTO_PASSWORD {
            &raw mut (*me).v_password as *mut c_void
        } else if g == IID_CRYPTO_PASSWORD2 {
            &raw mut (*me).v_password2 as *mut c_void
        } else {
            *out = std::ptr::null_mut();
            return E_NOINTERFACE;
        };
        (*me).refs.fetch_add(1, Ordering::SeqCst);
        *out = p;
        S_OK
    }
}
unsafe fn up_add_ref(me: *mut UpdateCallback) -> u32 {
    unsafe { (*me).refs.fetch_add(1, Ordering::SeqCst) + 1 }
}
unsafe fn up_release(me: *mut UpdateCallback) -> u32 {
    unsafe {
        let n = (*me).refs.fetch_sub(1, Ordering::SeqCst) - 1;
        if n == 0 {
            drop(Box::from_raw(me));
        }
        n
    }
}

macro_rules! up_unknown {
    ($field:ident, $q:ident, $a:ident, $r:ident) => {
        unsafe extern "system" fn $q(
            this: *mut c_void,
            id: *const Guid,
            out: *mut *mut c_void,
        ) -> i32 {
            unsafe { up_query(up_from(this, offset_of!(UpdateCallback, $field)), id, out) }
        }
        unsafe extern "system" fn $a(this: *mut c_void) -> u32 {
            unsafe { up_add_ref(up_from(this, offset_of!(UpdateCallback, $field))) }
        }
        unsafe extern "system" fn $r(this: *mut c_void) -> u32 {
            unsafe { up_release(up_from(this, offset_of!(UpdateCallback, $field))) }
        }
    };
}
up_unknown!(v_update, uc_query, uc_add_ref, uc_release);
up_unknown!(v_password, ucp_query, ucp_add_ref, ucp_release);
up_unknown!(v_password2, ucp2_query, ucp2_add_ref, ucp2_release);

impl UpdateCallback {
    fn emit(&self, st: &mut UpdateState, force: bool) {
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
            current_file: st.current.clone(),
            files_processed: st.files_done,
            total_files: self.files_total,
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

unsafe fn put_bstr(pv: *mut PropVariant, s: &str) {
    unsafe {
        (*pv).vt = VT_BSTR;
        (*pv).data[0] = bstr(s) as u64;
    }
}
unsafe fn put_bool(pv: *mut PropVariant, b: bool) {
    unsafe {
        (*pv).vt = VT_BOOL;
        (*pv).data[0] = if b { 0xFFFF } else { 0 };
    }
}
unsafe fn put_u64(pv: *mut PropVariant, n: u64) {
    unsafe {
        (*pv).vt = VT_UI8;
        (*pv).data[0] = n;
    }
}
unsafe fn put_u32(pv: *mut PropVariant, n: u32) {
    unsafe {
        (*pv).vt = VT_UI4;
        (*pv).data[0] = u64::from(n);
    }
}
unsafe fn put_time(pv: *mut PropVariant, t: Option<u64>) {
    unsafe {
        if let Some(t) = t {
            (*pv).vt = VT_FILETIME;
            (*pv).data[0] = t;
        }
    }
}

unsafe extern "system" fn uc_set_total(this: *mut c_void, total: u64) -> i32 {
    unsafe {
        let me = &*up_from(this, offset_of!(UpdateCallback, v_update));
        me.state.lock().unwrap_or_else(|p| p.into_inner()).total = total;
        S_OK
    }
}
unsafe extern "system" fn uc_set_completed(this: *mut c_void, value: *const u64) -> i32 {
    unsafe {
        let me = &*up_from(this, offset_of!(UpdateCallback, v_update));
        if me.cancel.load(Ordering::Relaxed) {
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
unsafe extern "system" fn uc_item_info(
    this: *mut c_void,
    index: u32,
    new_data: *mut i32,
    new_props: *mut i32,
    index_in_archive: *mut u32,
) -> i32 {
    unsafe {
        let me = &*up_from(this, offset_of!(UpdateCallback, v_update));
        if me.cancel.load(Ordering::Relaxed) {
            return E_ABORT;
        }
        let Some(plan) = me.plans.get(index as usize) else {
            return E_INVALIDARG;
        };
        let (data, props, old) = match plan {
            Plan::Keep(i) => (0, 0, *i),
            Plan::Rename { index, .. } => (0, 1, *index),
            Plan::New { .. } => (1, 1, u32::MAX),
        };
        if !new_data.is_null() {
            *new_data = data;
        }
        if !new_props.is_null() {
            *new_props = props;
        }
        if !index_in_archive.is_null() {
            *index_in_archive = old;
        }
        S_OK
    }
}
unsafe extern "system" fn uc_get_property(
    this: *mut c_void,
    index: u32,
    id: u32,
    value: *mut PropVariant,
) -> i32 {
    unsafe {
        let me = &*up_from(this, offset_of!(UpdateCallback, v_update));
        *value = PropVariant::new();
        match me.plans.get(index as usize) {
            Some(Plan::New {
                path,
                is_dir,
                size,
                attrib,
                mtime,
                ctime,
                atime,
                ..
            }) => match id {
                KPID_PATH => put_bstr(value, &path.replace('/', "\\")),
                KPID_IS_DIR => put_bool(value, *is_dir),
                KPID_SIZE => put_u64(value, *size),
                KPID_ATTRIB => put_u32(value, *attrib),
                KPID_MTIME => put_time(value, *mtime),
                KPID_CTIME => put_time(value, *ctime),
                KPID_ATIME => put_time(value, *atime),
                KPID_IS_ANTI => put_bool(value, false),
                _ => {}
            },
            Some(Plan::Rename {
                path,
                is_dir,
                attrib,
                mtime,
                ..
            }) => match id {
                KPID_PATH => put_bstr(value, &path.replace('/', "\\")),
                KPID_IS_DIR => put_bool(value, *is_dir),
                KPID_ATTRIB => {
                    if let Some(a) = attrib {
                        put_u32(value, *a as u32);
                    }
                }
                KPID_MTIME => put_time(value, *mtime),
                KPID_IS_ANTI => put_bool(value, false),
                _ => {}
            },
            _ => {}
        }
        S_OK
    }
}
unsafe extern "system" fn uc_get_stream(
    this: *mut c_void,
    index: u32,
    out: *mut *mut c_void,
) -> i32 {
    unsafe {
        *out = std::ptr::null_mut();
        let me = &*up_from(this, offset_of!(UpdateCallback, v_update));
        if me.cancel.load(Ordering::Relaxed) {
            return E_ABORT;
        }
        let Some(Plan::New {
            disk, path, is_dir, ..
        }) = me.plans.get(index as usize)
        else {
            return S_OK;
        };
        let mut st = me.state.lock().unwrap_or_else(|p| p.into_inner());
        st.current = path.clone();
        if *is_dir {
            return S_OK;
        }
        match File::open(disk) {
            Ok(f) => {
                *out = InFile::create(f);
                S_OK
            }
            Err(e) => {
                st.error = Some(crate::engine::compress::source_error(disk, &e).message);
                E_FAIL
            }
        }
    }
}
unsafe extern "system" fn uc_set_result(this: *mut c_void, _result: i32) -> i32 {
    unsafe {
        let me = &*up_from(this, offset_of!(UpdateCallback, v_update));
        let mut st = me.state.lock().unwrap_or_else(|p| p.into_inner());
        st.files_done += 1;
        me.emit(&mut st, false);
        S_OK
    }
}
unsafe extern "system" fn ucp_get_password(this: *mut c_void, out: *mut *mut u16) -> i32 {
    unsafe {
        let me = &*up_from(this, offset_of!(UpdateCallback, v_password));
        me.password.answer(out)
    }
}
unsafe extern "system" fn ucp2_get_password(
    this: *mut c_void,
    defined: *mut i32,
    out: *mut *mut u16,
) -> i32 {
    unsafe {
        let me = &*up_from(this, offset_of!(UpdateCallback, v_password2));
        *out = std::ptr::null_mut();
        match &me.password.password {
            Some(p) => {
                *defined = 1;
                *out = bstr(p);
            }
            None => *defined = 0,
        }
        S_OK
    }
}

static UPDATE_VTBL: UpdateVtbl = UpdateVtbl {
    base: UnknownVtbl {
        query_interface: uc_query,
        add_ref: uc_add_ref,
        release: uc_release,
    },
    set_total: uc_set_total,
    set_completed: uc_set_completed,
    get_update_item_info: uc_item_info,
    get_property: uc_get_property,
    get_stream: uc_get_stream,
    set_operation_result: uc_set_result,
};
static UPDATE_PASSWORD_VTBL: PasswordVtbl = PasswordVtbl {
    base: UnknownVtbl {
        query_interface: ucp_query,
        add_ref: ucp_add_ref,
        release: ucp_release,
    },
    get_password: ucp_get_password,
};
static UPDATE_PASSWORD2_VTBL: Password2Vtbl = Password2Vtbl {
    base: UnknownVtbl {
        query_interface: ucp2_query,
        add_ref: ucp2_add_ref,
        release: ucp2_release,
    },
    get_password2: ucp2_get_password,
};

// ------------------------------------------------------------- properties

#[repr(C)]
struct SetPropertiesVtbl {
    base: UnknownVtbl,
    set_properties:
        unsafe extern "system" fn(*mut c_void, *const *const u16, *const PropVariant, u32) -> i32,
}

/// 7-Zip's switches (-mx, -m0, -md, ...) as handler properties.
fn handler_properties(
    format: &str,
    level: u32,
    password: bool,
    encrypt_names: bool,
    threads: usize,
    adv: &AdvancedOptions,
) -> Vec<(String, String)> {
    let mut p: Vec<(String, String)> = Vec::new();
    let format = format.to_ascii_lowercase();
    if format == "7z" || format == "zip" {
        p.push(("x".into(), level.to_string()));
        if let Some(m) = adv.method.as_deref().filter(|m| !m.is_empty()) {
            p.push((if format == "7z" { "0" } else { "m" }.into(), m.to_string()));
        }
        if let Some(d) = adv.dictionary.as_deref().filter(|d| !d.is_empty()) {
            // PPMd calls it memory size ("mem"); the others "d".
            let ppmd = adv
                .method
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("ppmd"));
            p.push((if ppmd { "mem" } else { "d" }.into(), d.to_string()));
        }
        if let Some(w) = adv.word_size.filter(|w| *w > 0) {
            let ppmd = adv
                .method
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("ppmd"));
            p.push((if ppmd { "o" } else { "fb" }.into(), w.to_string()));
        }
        if threads > 0 {
            p.push(("mt".into(), threads.to_string()));
        }
    }
    if format == "7z" {
        if let Some(s) = adv.solid.as_deref().filter(|s| !s.is_empty()) {
            p.push(("s".into(), s.to_string()));
        }
        if password && encrypt_names {
            p.push(("he".into(), "on".into()));
        }
    }
    if format == "zip" && password {
        p.push(("em".into(), "AES256".into()));
    }
    p
}

unsafe fn set_properties(obj: *mut c_void, props: &[(String, String)]) -> Result<(), AppError> {
    unsafe {
        if props.is_empty() {
            return Ok(());
        }
        let setter = com_query(obj, &IID_SET_PROPERTIES);
        if setter.is_null() {
            return Ok(());
        }
        let names: Vec<Vec<u16>> = props
            .iter()
            .map(|(n, _)| n.encode_utf16().chain(Some(0)).collect())
            .collect();
        let name_ptrs: Vec<*const u16> = names.iter().map(|n| n.as_ptr()).collect();
        let mut values: Vec<PropVariant> = props
            .iter()
            .map(|(_, v)| {
                let mut pv = PropVariant::new();
                match v.parse::<u32>() {
                    Ok(n) => put_u32(&mut pv, n),
                    Err(_) => put_bstr(&mut pv, v),
                }
                pv
            })
            .collect();
        let sv = *(setter as *const *const SetPropertiesVtbl);
        let hr = ((*sv).set_properties)(
            setter,
            name_ptrs.as_ptr(),
            values.as_ptr(),
            values.len() as u32,
        );
        for v in &mut values {
            PropVariantClear(v);
        }
        com_release(setter);
        if hr != S_OK {
            let list: Vec<String> = props.iter().map(|(n, v)| format!("{n}={v}")).collect();
            return Err(AppError::new(format!(
                "The 7-Zip engine does not accept these settings: {} ({hr:#010x}).",
                list.join(", ")
            )));
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ running

#[repr(C)]
struct OutArchiveVtbl {
    base: UnknownVtbl,
    update_items: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void) -> i32,
    get_file_time_type: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
}

struct Run<'a> {
    password: Option<String>,
    cancel: &'a Arc<AtomicBool>,
    progress: &'a Channel<ProgressPayload>,
    task_id: &'a str,
    phase: &'static str,
}

/// Runs IOutArchive::UpdateItems into `writer`.
unsafe fn update_items(
    out_archive: *mut c_void,
    plans: Vec<Plan>,
    writer: Arc<Mutex<VolWriter>>,
    run: &Run<'_>,
) -> Result<(), AppError> {
    unsafe {
        let files_total = plans
            .iter()
            .filter(|p| matches!(p, Plan::New { is_dir: false, .. }))
            .count();
        let count = plans.len() as u32;
        let callback = Box::into_raw(Box::new(UpdateCallback {
            v_update: &UPDATE_VTBL,
            v_password: &UPDATE_PASSWORD_VTBL,
            v_password2: &UPDATE_PASSWORD2_VTBL,
            refs: AtomicU32::new(1),
            plans,
            files_total,
            password: PasswordState {
                password: run.password.clone(),
                asked: AtomicBool::new(false),
            },
            cancel: Arc::clone(run.cancel),
            progress: run.progress.clone(),
            task_id: run.task_id.to_string(),
            phase: run.phase,
            state: Mutex::new(UpdateState {
                total: 0,
                completed: 0,
                files_done: 0,
                current: "Preparing...".into(),
                last_emit: None,
                start: Instant::now(),
                error: None,
            }),
        }));
        let stream = Box::into_raw(Box::new(ArchiveOut {
            vtbl: &ARCHIVE_OUT_VTBL,
            refs: AtomicU32::new(1),
            inner: writer,
            cancel: Arc::clone(run.cancel),
        })) as *mut c_void;
        let v = *(out_archive as *const *const OutArchiveVtbl);
        let hr = ((*v).update_items)(
            out_archive,
            stream,
            count,
            &raw mut (*callback).v_update as *mut c_void,
        );
        ao_release(stream);
        let me = &*callback;
        let error = {
            let mut st = me.state.lock().unwrap_or_else(|p| p.into_inner());
            me.emit(&mut st, true);
            st.error.take()
        };
        let asked = me.password.asked();
        up_release(callback);
        if run.cancel.load(Ordering::Relaxed) {
            return Err(AppError::new("Compression cancelled by user"));
        }
        if let Some(e) = error {
            return Err(AppError::new(e));
        }
        if hr == E_ABORT && asked && run.password.is_none() {
            return Err(AppError::password_required());
        }
        if hr != S_OK {
            return Err(AppError::new(format!(
                "The 7-Zip engine could not write the archive ({hr:#010x}).{}",
                if asked {
                    " The password may be wrong."
                } else {
                    ""
                }
            )));
        }
        Ok(())
    }
}

/// A new IOutArchive object for `format` ("7z", "zip", "tar", "wim").
unsafe fn new_out_archive(format: &str) -> Result<*mut c_void, AppError> {
    unsafe {
        let lib = library()?;
        let f = lib
            .formats
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(format))
            .ok_or_else(|| AppError::new(format!("The 7-Zip engine has no {format} format.")))?;
        let mut obj: *mut c_void = std::ptr::null_mut();
        if (lib.create_object)(&f.class_id, &IID_OUT_ARCHIVE, &mut obj) != S_OK || obj.is_null() {
            return Err(AppError::new(format!(
                "The 7-Zip engine cannot create {format} archives."
            )));
        }
        Ok(obj)
    }
}

fn new_plans(items: &[InputFileItem], folder: &str) -> Vec<Plan> {
    let folder = folder.trim_matches('/');
    items
        .iter()
        .map(|it| {
            let meta = fs::metadata(&it.disk_path).ok();
            let path = if folder.is_empty() {
                it.archive_path.clone()
            } else {
                format!("{folder}/{}", it.archive_path)
            };
            Plan::New {
                disk: it.disk_path.clone(),
                path,
                is_dir: it.is_dir,
                size: if it.is_dir { 0 } else { it.size },
                attrib: meta
                    .as_ref()
                    .map(|m| m.file_attributes())
                    .unwrap_or(if it.is_dir { 0x10 } else { 0x20 }),
                mtime: meta.as_ref().and_then(|m| filetime(m.modified())),
                ctime: meta.as_ref().and_then(|m| filetime(m.created())),
                atime: meta.as_ref().and_then(|m| filetime(m.accessed())),
            }
        })
        .collect()
}

/// The 7-Zip self-extractor next to 9-zip.exe (checked, unmodified).
fn sfx_module() -> Result<Vec<u8>, AppError> {
    let lib = library()?;
    let path = lib.path.with_file_name("7z.sfx");
    let bytes = fs::read(&path).map_err(|_| {
        AppError::new("The self-extractor (7z.sfx) is missing next to 9-zip.exe. Reinstall 9-zip.")
    })?;
    use sha2::{Digest, Sha256};
    if format!("{:x}", Sha256::digest(&bytes)) != SFX_SHA256 {
        return Err(AppError::new(
            "7z.sfx next to 9-zip.exe is not the one that came with 9-zip.",
        ));
    }
    Ok(bytes)
}

fn temp_name(target: &Path) -> PathBuf {
    let mut s = target.as_os_str().to_os_string();
    s.push(".9z-tmp");
    PathBuf::from(s)
}

/// Puts the finished temporary archive in place; an older file with the
/// same name goes to the Recycle Bin, never silently overwritten.
fn replace_with(temp: &Path, target: &Path) -> Result<(), AppError> {
    if target.exists() {
        crate::engine::system_fs::move_to_recycle_bin(&[target.to_string_lossy().to_string()])
            .map_err(|e| {
                AppError::new(format!(
                    "The old {} could not be moved to the Recycle Bin ({}). The new archive is saved as {}.",
                    target.display(),
                    e.message,
                    temp.display()
                ))
            })?;
    }
    fs::rename(temp, target).map_err(|e| {
        AppError::new(format!(
            "The new archive is saved as {}, but could not be renamed to {}: {e}",
            temp.display(),
            target.display()
        ))
    })
}

/// Creates a new archive (7z, ZIP, TAR, WIM) with 7z.dll.
pub fn create(
    items: &[InputFileItem],
    options: &CompressOptions,
    cancel: &Arc<AtomicBool>,
    progress: &Channel<ProgressPayload>,
) -> Result<(), AppError> {
    let format = format_name(options.format)
        .ok_or_else(|| AppError::new("This format is not made by the 7-Zip engine."))?;
    let adv = &options.advanced;
    let target = PathBuf::from(&options.output_path);
    let password = options.password.clone().filter(|p| !p.is_empty());
    if password.is_some() && !(format == "7z" || format == "zip") {
        return Err(AppError::new(
            "Only 7z and ZIP archives can have a password.",
        ));
    }
    if adv.sfx && format != "7z" {
        return Err(AppError::new(
            "Self-extracting archives are made in the 7z format.",
        ));
    }
    let volume = adv.volume_size.filter(|v| *v > 0);
    if adv.sfx && volume.is_some() {
        return Err(AppError::new(
            "A self-extracting archive cannot be split into parts. Choose one of the two.",
        ));
    }
    if let Some(v) = volume
        && v < 1024
    {
        return Err(AppError::new("Each part must be at least 1 KB."));
    }
    let props = handler_properties(
        format,
        options.level.as_u32(),
        password.is_some(),
        options.encrypt_names,
        options.threads,
        adv,
    );
    let stub = if adv.sfx { sfx_module()? } else { Vec::new() };

    // Parts are written under their own names; a single archive goes to a
    // temporary file first and replaces any old file only when complete.
    let (base, temp) = match volume {
        Some(_) => {
            let mut first = target.clone().into_os_string();
            first.push(".001");
            if Path::new(&first).exists() {
                return Err(AppError::new(format!(
                    "{} already exists. Choose another name or folder for the parts.",
                    Path::new(&first).display()
                )));
            }
            (target.clone(), None)
        }
        None => {
            let t = temp_name(&target);
            (t.clone(), Some(t))
        }
    };
    let writer = Arc::new(Mutex::new(VolWriter {
        base,
        volume,
        offset: stub.len() as u64,
        files: Vec::new(),
        created: Vec::new(),
        pos: 0,
        end: 0,
    }));
    let result = (|| -> Result<(), AppError> {
        if !stub.is_empty() {
            let mut w = writer.lock().unwrap_or_else(|p| p.into_inner());
            let f = w.file(0)?;
            f.write_all(&stub)?;
        }
        unsafe {
            let obj = new_out_archive(format)?;
            let r = set_properties(obj, &props).and_then(|()| {
                update_items(
                    obj,
                    new_plans(items, ""),
                    Arc::clone(&writer),
                    &Run {
                        password: password.clone(),
                        cancel,
                        progress,
                        task_id: &options.task_id,
                        phase: "compressing",
                    },
                )
            });
            com_release(obj);
            r
        }
    })();
    let created = {
        let mut w = writer.lock().unwrap_or_else(|p| p.into_inner());
        w.files.clear(); // closes the files
        std::mem::take(&mut w.created)
    };
    if let Err(e) = result {
        for p in created {
            let _ = fs::remove_file(p);
        }
        return Err(e);
    }
    if let Some(temp) = temp {
        replace_with(&temp, &target)?;
    }
    Ok(())
}

/// Which archive item a path inside the archive points to (folder rules:
/// "docs" also matches "docs/a.txt").
fn under(path: &str, selected: &str) -> bool {
    let p = path.trim_end_matches('/');
    let s = selected.trim_matches('/');
    p.eq_ignore_ascii_case(s)
        || (p.len() > s.len()
            && p.as_bytes()[s.len()] == b'/'
            && p[..s.len()].eq_ignore_ascii_case(s))
}

/// Changes an existing 7z, ZIP, TAR or WIM archive: delete, rename or add
/// files. The new archive is written next to the old one; the old one then
/// goes to the Recycle Bin.
pub fn modify(
    archive: &Path,
    password: Option<&str>,
    change: &ArchiveChange,
    advanced: Option<(&CompressOptions, &[InputFileItem])>,
    task_id: &str,
    cancel: &Arc<AtomicBool>,
    progress: &Channel<ProgressPayload>,
) -> Result<(), AppError> {
    let opened = open(archive, password, Some(Arc::clone(cancel)))?;
    if opened._outer.is_some() {
        return Err(AppError::new(
            "Archives split into parts cannot be changed. Extract it and make a new archive.",
        ));
    }
    if !writable(&opened.format) {
        return Err(AppError::new(format!(
            "9-zip can change 7z, ZIP, TAR and WIM archives. This one is {} and can only be read{}.",
            opened.format,
            if opened.format.to_lowercase().starts_with("rar") {
                " (RAR archives are never written)"
            } else {
                ""
            }
        )));
    }
    let headers_encrypted = unsafe { (*opened.callback).password.asked() };
    let count = opened.count()?;
    let mut plans: Vec<Plan> = Vec::new();
    let old = |i: u32| opened.item(i);
    let mut changed = 0usize;
    match change {
        ArchiveChange::Delete { paths } => {
            for i in 0..count {
                let item = old(i);
                if paths.iter().any(|s| under(&item.path, s)) {
                    changed += 1;
                } else {
                    plans.push(Plan::Keep(i));
                }
            }
        }
        ArchiveChange::Rename { from, to } => {
            let from = from.trim_matches('/');
            let to = to.trim_matches('/');
            if to.is_empty() || to.split('/').any(|c| c.is_empty() || c == "." || c == "..") {
                return Err(AppError::new("The new name is not valid."));
            }
            for i in 0..count {
                let item = old(i);
                if under(&item.path, from) {
                    let rest = &item.path.trim_end_matches('/')[from.len()..];
                    changed += 1;
                    plans.push(Plan::Rename {
                        index: i,
                        path: format!("{to}{rest}"),
                        is_dir: item.is_dir,
                        attrib: opened.prop(i, KPID_ATTRIB).num(),
                        mtime: match opened.prop(i, KPID_MTIME) {
                            Prop::Time(t) => Some(t),
                            _ => None,
                        },
                    });
                } else if item.path.trim_end_matches('/').eq_ignore_ascii_case(to) {
                    return Err(AppError::new(format!(
                        "{to} already exists in the archive."
                    )));
                } else {
                    plans.push(Plan::Keep(i));
                }
            }
        }
        ArchiveChange::Add { folder, mode, .. } => {
            let items = advanced.map(|(_, i)| i).unwrap_or(&[]);
            let new = new_plans(items, folder);
            let key = |p: &str| p.trim_end_matches('/').to_lowercase();
            let new_keys: std::collections::HashMap<String, usize> = new
                .iter()
                .enumerate()
                .filter_map(|(n, p)| match p {
                    Plan::New { path, .. } => Some((key(path), n)),
                    _ => None,
                })
                .collect();
            let mut take_new = vec![!matches!(mode, UpdateMode::Freshen); new.len()];
            for i in 0..count {
                let item = old(i);
                let old_time = match opened.prop(i, KPID_MTIME) {
                    Prop::Time(t) => Some(t),
                    _ => None,
                };
                match new_keys.get(&key(&item.path)) {
                    Some(&n) => {
                        let Plan::New { is_dir, mtime, .. } = &new[n] else {
                            continue;
                        };
                        // 2 seconds: ZIP and FAT keep times in 2-second steps.
                        let newer = match (mtime, old_time) {
                            (Some(a), Some(b)) => *a > b + 20_000_000,
                            _ => true,
                        };
                        let replace = !*is_dir
                            && match mode {
                                UpdateMode::AddReplace => true,
                                _ => newer,
                            };
                        if replace {
                            take_new[n] = true;
                            changed += 1;
                        } else {
                            take_new[n] = false;
                            plans.push(Plan::Keep(i));
                        }
                    }
                    None => {
                        if matches!(mode, UpdateMode::Synchronize) {
                            changed += 1;
                        } else {
                            plans.push(Plan::Keep(i));
                        }
                    }
                }
            }
            for (n, p) in new.into_iter().enumerate() {
                if take_new[n] {
                    if matches!(p, Plan::New { is_dir: false, .. }) {
                        changed += 1;
                    }
                    plans.push(p);
                }
            }
        }
    }
    if changed == 0 {
        // Nothing to do: the archive stays as it is.
        return Ok(());
    }

    let props = match advanced {
        Some((o, _)) => handler_properties(
            &opened.format,
            o.level.as_u32(),
            password.is_some_and(|p| !p.is_empty()),
            o.encrypt_names || headers_encrypted,
            o.threads,
            &o.advanced,
        ),
        // Keep encrypted file names encrypted.
        None if headers_encrypted && opened.format.eq_ignore_ascii_case("7z") => {
            vec![("he".to_string(), "on".to_string())]
        }
        None => Vec::new(),
    };
    let temp = temp_name(archive);
    let writer = Arc::new(Mutex::new(VolWriter {
        base: temp.clone(),
        volume: None,
        offset: 0,
        files: Vec::new(),
        created: Vec::new(),
        pos: 0,
        end: 0,
    }));
    let result = unsafe {
        let out = com_query(opened.obj, &IID_OUT_ARCHIVE);
        if out.is_null() {
            Err(AppError::new(format!(
                "The 7-Zip engine cannot change {} archives.",
                opened.format
            )))
        } else {
            let r = set_properties(out, &props).and_then(|()| {
                update_items(
                    out,
                    plans,
                    Arc::clone(&writer),
                    &Run {
                        password: password.filter(|p| !p.is_empty()).map(str::to_string),
                        cancel,
                        progress,
                        task_id,
                        phase: "updating",
                    },
                )
            });
            com_release(out);
            r
        }
    };
    {
        let mut w = writer.lock().unwrap_or_else(|p| p.into_inner());
        w.files.clear();
    }
    // Close the old archive before it is moved away.
    drop(opened);
    if let Err(e) = result {
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
    replace_with(&temp, archive)
}
