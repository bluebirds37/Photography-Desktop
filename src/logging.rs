use std::fs::{self, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::PathBuf;

use log::{Level, LevelFilter, Log, Metadata, Record};

const LIMIT: u64 = 50 * 1024 * 1024;
const MAX_MESSAGE: usize = 64 * 1024;

struct FileLogger(PathBuf);

impl FileLogger {
    fn write(&self, line: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.0)?;
        // Serialize the size check and write across threads and app instances.
        file.lock()?;
        let size = file.seek(SeekFrom::End(0))?;
        if size + line.len() as u64 > LIMIT {
            file.set_len(0)?;
            file.rewind()?;
        }
        file.write_all(line)
    }
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= Level::Warn
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let mut message = record.args().to_string().replace(['\r', '\n'], " ");
        if message.len() > MAX_MESSAGE {
            message.truncate(message.floor_char_boundary(MAX_MESSAGE));
            message.push_str("…");
        }
        let line = format!(
            "{} [{}] {} {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
            record.level(),
            record.target(),
            message
        );
        let _ = self.write(line.as_bytes());
    }

    fn flush(&self) {}
}

pub fn init() {
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("TimelapseAssistant/logs");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let logger = Box::leak(Box::new(FileLogger(dir.join("app.log"))));
    // Clean up an oversized file even if this session has no warnings.
    let _ = logger.write(&[]);
    if log::set_logger(logger).is_ok() {
        log::set_max_level(LevelFilter::Warn);
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("{info}");
        previous(info);
    }));
}
