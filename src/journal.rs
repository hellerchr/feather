//! Shared JSONL file handling for session history and monitoring events.
use anyhow::{Result, ensure};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Private append-only state. Never follow symlinks or block opening a FIFO.
pub fn private_append(path: &Path) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    let flags = OFlags::RDWR
        | OFlags::APPEND
        | OFlags::CREATE
        | OFlags::CLOEXEC
        | OFlags::NOFOLLOW
        | OFlags::NONBLOCK;
    Ok(open(path, flags, Mode::RUSR | Mode::WUSR)?.into())
}

// A killed writer can leave one partial record. Only discard an unterminated
// suffix, never a completed line. Do this under the session lock.
pub fn open(path: &Path) -> Result<File> {
    let mut file = private_append(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "expected a regular journal file");
    let mut end = meta.len();
    let mut buf = [0; 4096];
    while end > 0 {
        let start = end.saturating_sub(buf.len() as u64);
        let chunk = &mut buf[..(end - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(chunk)?;
        if let Some(pos) = chunk.iter().rposition(|b| *b == b'\n') {
            end = start + pos as u64 + 1;
            break;
        }
        end = start;
    }
    if end != meta.len() {
        file.set_len(end)?;
    }
    file.rewind()?; // Replay starts at the first record; writes always append.
    Ok(file)
}
