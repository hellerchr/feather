//! Opportunistic cleanup of managed Bash logs. Never remove session history.
use super::Meta;
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

// Best effort, at most once a day across processes. Never walk arbitrary session paths.
pub(super) fn expire_outputs(root: &Path) -> std::io::Result<()> {
    const DAY: Duration = Duration::from_secs(86400);
    let marker = root.join("../.output-sweep");
    let mut stamp = crate::journal::private_append(&marker)?;
    if stamp.try_lock().is_err() {
        return Ok(());
    }
    let meta = stamp.metadata()?;
    if !meta.is_file() || (meta.len() > 0 && meta.modified()?.elapsed().is_ok_and(|age| age < DAY))
    {
        return Ok(());
    }
    let cutoff = SystemTime::now() - 30 * DAY;
    let cutoff_ms = cutoff
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    for entry in fs::read_dir(root)?.flatten() {
        expire_session(entry, cutoff, cutoff_ms);
    }
    if meta.len() == 0 {
        stamp.write_all(b"1")?;
    }
    stamp.set_modified(SystemTime::now())
}

// The directory lock must cover the age check as well as removal.
fn expire_session(entry: fs::DirEntry, cutoff: SystemTime, cutoff_ms: u64) {
    let dir = entry.path();
    let outputs = dir.join(crate::session::OUTPUTS);
    if !entry.file_type().is_ok_and(|t| t.is_dir())
        || Uuid::try_parse_ascii(entry.file_name().as_encoded_bytes()).is_err()
        || !outputs.symlink_metadata().is_ok_and(|m| m.is_dir())
        || !dir
            .join("meta.json")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
    {
        return;
    }
    let Ok(lock) = File::open(&dir) else { return };
    if lock.try_lock().is_err() {
        return;
    }
    let Ok(session) = Meta::read(&dir) else {
        return;
    };
    if session.updated_ms >= cutoff_ms || session.session_id.as_str() != entry.file_name() {
        return;
    }
    let Ok(files) = fs::read_dir(&outputs) else {
        return;
    };
    for file in files.flatten() {
        let name = file.file_name();
        if name
            .as_encoded_bytes()
            .strip_prefix(b"bash-")
            .is_some_and(|id| id.len() == 6 && id.iter().all(u8::is_ascii_alphanumeric))
            && file
                .metadata()
                .is_ok_and(|m| m.is_file() && m.modified().is_ok_and(|t| t < cutoff))
        {
            let _ = fs::remove_file(file.path());
        }
    }
    let _ = fs::remove_dir(outputs);
}
