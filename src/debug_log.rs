use std::fmt::{self, Write as _};
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::time::Instant;
use windows::Win32::System::SystemInformation::GetLocalTime;

const LOG_LIMIT: u64 = 256 * 1024;

fn path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
    base.join("G435Battery").join("debug.log")
}

fn append(entry: &str) -> io::Result<()> {
    let path = path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::metadata(&path).is_ok_and(|file| file.len() >= LOG_LIMIT) {
        let _ = fs::rename(&path, path.with_file_name("debug.previous.log"));
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(entry.as_bytes())
}

pub struct Trace {
    start: Instant,
    entry: String,
}

impl Trace {
    pub fn new(mode: &str) -> Self {
        let time = unsafe { GetLocalTime() };
        Self {
            start: Instant::now(),
            entry: format!(
                "\r\n{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} | G435 Battery {} | {mode}\r\n",
                time.wYear,
                time.wMonth,
                time.wDay,
                time.wHour,
                time.wMinute,
                time.wSecond,
                time.wMilliseconds,
                env!("CARGO_PKG_VERSION"),
            ),
        }
    }

    pub fn add(&mut self, line: fmt::Arguments<'_>) {
        let _ = write!(
            self.entry,
            "  +{:>4} ms  {line}\r\n",
            self.start.elapsed().as_millis()
        );
    }

    pub fn finish(self) {
        let _ = append(&self.entry);
    }
}
