//! Opens the next files of an archive on several threads while the current
//! one is being packed.
//!
//! On Windows the first time a file is opened can take many milliseconds
//! (the antivirus scans it), and a folder with thousands of small files
//! then spends nearly all its time waiting for opens, one after another.
//! Opening a window of upcoming files in parallel hides that wait. The
//! files are still handed out strictly in order, so the archive is
//! byte-for-byte the same as without read-ahead.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

/// Files up to this size are read completely by the helper threads.
const SMALL_FILE: u64 = 512 * 1024;
/// How many files may be opened ahead of the one being packed.
const WINDOW: usize = 128;
/// Helper threads (the work is waiting, not computing).
const WORKERS: usize = 8;

/// A file ready to be packed: its whole content, or an open handle.
pub enum Ready {
    Bytes(Vec<u8>),
    Open(File),
}

impl Ready {
    pub fn into_reader(self) -> Box<dyn Read + Send> {
        match self {
            Ready::Bytes(bytes) => Box::new(io::Cursor::new(bytes)),
            Ready::Open(file) => Box::new(file),
        }
    }
}

struct State {
    /// Index of the next job a helper may take.
    next_job: usize,
    /// Index of the next job the packer will ask for.
    consumed: usize,
    done: HashMap<usize, io::Result<Ready>>,
}

struct Shared {
    jobs: Vec<(PathBuf, u64)>,
    state: Mutex<State>,
    changed: Condvar,
    stop: AtomicBool,
}

pub struct ReadAhead {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

impl ReadAhead {
    /// Starts opening `jobs` (path, size) in the given order.
    pub fn new(jobs: Vec<(PathBuf, u64)>, cancel_flag: &Arc<AtomicBool>) -> Self {
        let shared = Arc::new(Shared {
            jobs,
            state: Mutex::new(State {
                next_job: 0,
                consumed: 0,
                done: HashMap::new(),
            }),
            changed: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let count = WORKERS.min(shared.jobs.len());
        let workers = (0..count)
            .map(|_| {
                let shared = Arc::clone(&shared);
                let cancel = Arc::clone(cancel_flag);
                std::thread::spawn(move || work(&shared, &cancel))
            })
            .collect();
        ReadAhead { shared, workers }
    }

    /// Waits for job `k` (which must be the next one in order) and returns it.
    pub fn take(&self, k: usize) -> io::Result<Ready> {
        if k >= self.shared.jobs.len() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such file"));
        }
        let mut state = lock(&self.shared.state);
        loop {
            if let Some(result) = state.done.remove(&k) {
                state.consumed = k + 1;
                self.shared.changed.notify_all();
                return result;
            }
            if self.shared.stop.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
            }
            state = self
                .shared
                .changed
                .wait(state)
                .unwrap_or_else(|p| p.into_inner());
        }
    }
}

impl Drop for ReadAhead {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.changed.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn lock(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|p| p.into_inner())
}

fn work(shared: &Shared, cancel: &AtomicBool) {
    loop {
        let k = {
            let mut state = lock(&shared.state);
            loop {
                if shared.stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
                    shared.stop.store(true, Ordering::Relaxed);
                    shared.changed.notify_all();
                    return;
                }
                if state.next_job >= shared.jobs.len() {
                    return;
                }
                if state.next_job < state.consumed + WINDOW {
                    break;
                }
                state = shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(|p| p.into_inner());
            }
            let k = state.next_job;
            state.next_job += 1;
            k
        };
        let (path, size) = &shared.jobs[k];
        let result = File::open(path).and_then(|mut file| {
            if *size <= SMALL_FILE {
                let mut bytes = Vec::with_capacity(*size as usize);
                file.read_to_end(&mut bytes)?;
                Ok(Ready::Bytes(bytes))
            } else {
                Ok(Ready::Open(file))
            }
        });
        let mut state = lock(&shared.state);
        state.done.insert(k, result);
        shared.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hands_out_files_in_order() {
        let dir = std::env::temp_dir().join(format!("nine_z_ra_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let mut jobs = Vec::new();
        for i in 0..300u32 {
            let p = dir.join(format!("f{i}.txt"));
            let body = if i == 7 {
                vec![b'x'; (SMALL_FILE + 10) as usize]
            } else {
                format!("file {i}").into_bytes()
            };
            std::fs::write(&p, &body).expect("write");
            jobs.push((p, body.len() as u64));
        }
        jobs.push((dir.join("missing.txt"), 1));
        let cancel = Arc::new(AtomicBool::new(false));
        let ra = ReadAhead::new(jobs, &cancel);
        assert!(ra.take(301).is_err());
        for i in 0..300u32 {
            let mut got = Vec::new();
            ra.take(i as usize)
                .expect("take")
                .into_reader()
                .read_to_end(&mut got)
                .expect("read");
            if i == 7 {
                assert_eq!(got.len() as u64, SMALL_FILE + 10);
            } else {
                assert_eq!(got, format!("file {i}").into_bytes());
            }
        }
        // A file that cannot be opened gives an error in its turn.
        assert!(ra.take(300).is_err());
        drop(ra);

        // Cancelling stops the helpers; the packer gets an error, not a hang.
        let jobs: Vec<_> = (0..300u32)
            .map(|i| (dir.join(format!("f{i}.txt")), 6))
            .collect();
        let cancel = Arc::new(AtomicBool::new(true));
        let ra = ReadAhead::new(jobs, &cancel);
        let _ = ra.take(0);
        drop(ra);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
