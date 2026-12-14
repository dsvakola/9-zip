//! One 9-zip for a whole Explorer selection.
//!
//! For a menu command on several selected items, Explorer starts one
//! `9-zip.exe <action> <path>` per item, at almost the same moment. Without
//! help that gives one archive (or one Add dialog) per item. Here the first
//! process becomes the collector: the others hand their paths to it through a
//! named pipe and exit, so one archive or one dialog covers the selection,
//! as in 7-Zip.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_PIPE_CONNECTED, GetLastError, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    FlushFileBuffers, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::HSTRING;

/// Commands that act on the whole selection at once.
const GROUPED: [&str; 10] = [
    "add",
    "add_9z",
    "add_zip",
    "add_7z",
    "quick_9z",
    "quick_zip",
    "quick_7z",
    "extract_here",
    "extract_to",
    "test",
];
/// The collector waits this long after the last item arrived.
const QUIET: Duration = Duration::from_millis(700);
/// ...but never longer than this in total.
const LONGEST: Duration = Duration::from_secs(8);
/// How long a helper keeps trying to reach the collector.
const REACH: Duration = Duration::from_secs(3);

/// What this process should do after `gather`.
pub enum Launch {
    /// Run with these arguments (`<action> <path>...`, or the original ones).
    Run(Vec<String>),
    /// The paths went to another 9-zip process: exit at once.
    HandedOver,
}

/// FNV-1a, enough to give each folder its own channel name.
fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The channel name for one command on items of one folder, for this user.
fn channel(action: &str, first_path: &str) -> String {
    let folder = std::path::Path::new(first_path)
        .parent()
        .map(|p| p.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let user = std::env::var("USERNAME").unwrap_or_default().to_lowercase();
    format!("9-zip-{action}-{:016x}", hash(&format!("{user}|{folder}")))
}

/// Joins the selection of one Explorer command into one process.
pub fn gather(args: Vec<String>) -> Launch {
    let [action, paths @ ..] = args.as_slice() else {
        return Launch::Run(args);
    };
    if paths.is_empty() || !GROUPED.contains(&action.as_str()) {
        return Launch::Run(args);
    }
    let name = channel(action, &paths[0]);
    // SAFETY: plain Win32 call with a valid, owned name string.
    let mutex = unsafe { CreateMutexW(None, false, &HSTRING::from(format!("Local\\{name}"))) };
    let Ok(mutex) = mutex else {
        return Launch::Run(args);
    };
    // SAFETY: read right after the call that set it.
    let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already {
        // SAFETY: the handle came from CreateMutexW above.
        unsafe {
            let _ = CloseHandle(mutex);
        }
        if hand_over(&name, paths) {
            return Launch::HandedOver;
        }
        // The collector has finished: this item is done on its own.
        return Launch::Run(args);
    }
    let all = collect(&name, paths.to_vec());
    // From here on, new commands start their own collector.
    // SAFETY: the handle came from CreateMutexW above.
    unsafe {
        let _ = CloseHandle(mutex);
    }
    let mut result = vec![action.clone()];
    result.extend(all);
    Launch::Run(result)
}

struct Shared {
    paths: Vec<String>,
    last: Instant,
    closed: bool,
}

/// Collector: accepts paths from the other processes until they stop coming.
fn collect(name: &str, own: Vec<String>) -> Vec<String> {
    let shared = Arc::new(Mutex::new(Shared {
        paths: own,
        last: Instant::now(),
        closed: false,
    }));
    let pipe_name = format!(r"\\.\pipe\{name}");
    let for_thread = Arc::clone(&shared);
    std::thread::spawn(move || serve(&pipe_name, &for_thread));
    let start = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let Ok(mut s) = shared.lock() else { break };
        if s.last.elapsed() >= QUIET || start.elapsed() >= LONGEST {
            s.closed = true;
            break;
        }
    }
    let Ok(s) = shared.lock() else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    s.paths
        .iter()
        .filter(|p| seen.insert(p.to_lowercase()))
        .cloned()
        .collect()
}

/// Answers each helper: "Y" when its paths were taken, "N" when it came too
/// late (it then does its item itself).
fn serve(pipe_name: &str, shared: &Arc<Mutex<Shared>>) {
    let wide = HSTRING::from(pipe_name);
    loop {
        // SAFETY: plain Win32 calls on a pipe handle this loop owns.
        unsafe {
            let pipe = CreateNamedPipeW(
                &wide,
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                0,
                None,
            );
            if pipe.is_invalid() {
                return;
            }
            let connected =
                ConnectNamedPipe(pipe, None).is_ok() || GetLastError() == ERROR_PIPE_CONNECTED;
            if connected {
                let text = read_message(pipe);
                let answer = match shared.lock() {
                    Ok(mut s) if !s.closed => {
                        s.paths.extend(
                            text.split('\n')
                                .filter(|l| !l.is_empty())
                                .map(str::to_string),
                        );
                        s.last = Instant::now();
                        b"Y"
                    }
                    _ => b"N",
                };
                let _ = WriteFile(pipe, Some(answer), None, None);
                let _ = FlushFileBuffers(pipe);
                let _ = DisconnectNamedPipe(pipe);
            }
            let _ = CloseHandle(pipe);
        }
    }
}

/// Reads one helper's paths: UTF-8 lines ended by an empty line.
///
/// # Safety
/// `pipe` must be a connected pipe handle.
unsafe fn read_message(pipe: HANDLE) -> String {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    while !data.ends_with(b"\n\n") && data.len() < 1 << 20 {
        let mut got = 0u32;
        // SAFETY: the buffer outlives the call; the caller passes a valid pipe.
        let ok = unsafe { ReadFile(pipe, Some(&mut buf), Some(&mut got), None) };
        if ok.is_err() || got == 0 {
            break;
        }
        data.extend_from_slice(&buf[..got as usize]);
    }
    String::from_utf8_lossy(&data).into_owned()
}

/// Helper: sends the paths to the collector. True when it took them.
fn hand_over(name: &str, paths: &[String]) -> bool {
    let pipe_name = format!(r"\\.\pipe\{name}");
    let start = Instant::now();
    while start.elapsed() < REACH {
        if let Ok(mut pipe) = OpenOptions::new().read(true).write(true).open(&pipe_name) {
            let message = format!("{}\n\n", paths.join("\n"));
            if pipe.write_all(message.as_bytes()).is_err() {
                return false;
            }
            let mut answer = [0u8; 1];
            return pipe.read_exact(&mut answer).is_ok() && answer[0] == b'Y';
        }
        // Not created yet, or busy with another helper.
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_commands_pass_through() {
        let open = vec!["open".to_string(), r"C:\a.zip".to_string()];
        assert!(matches!(gather(open.clone()), Launch::Run(a) if a == open));
        let bare = vec![r"C:\a.zip".to_string()];
        assert!(matches!(gather(bare.clone()), Launch::Run(a) if a == bare));
        assert!(matches!(gather(Vec::new()), Launch::Run(a) if a.is_empty()));
    }

    /// Three processes started together end up as one with all three paths.
    #[test]
    fn a_selection_becomes_one_command() {
        let dir = std::env::temp_dir().join(format!("9-zip-handoff-{}", std::process::id()));
        let item = |n: &str| dir.join(n).to_string_lossy().into_owned();
        let (a, b, c) = (item("a"), item("b c"), item("d"));
        let leader = {
            let a = a.clone();
            std::thread::spawn(move || gather(vec!["quick_zip".into(), a]))
        };
        std::thread::sleep(Duration::from_millis(150));
        let helpers: Vec<_> = [b.clone(), c.clone()]
            .into_iter()
            .map(|p| std::thread::spawn(move || hand_over(&channel("quick_zip", &p), &[p])))
            .collect();
        for h in helpers {
            assert!(h.join().expect("helper"), "the collector refused a path");
        }
        let Launch::Run(all) = leader.join().expect("leader") else {
            panic!("the collector handed over");
        };
        assert_eq!(all[0], "quick_zip");
        let mut got = all[1..].to_vec();
        got.sort();
        let mut want = vec![a, b, c];
        want.sort();
        assert_eq!(got, want);
    }
}
