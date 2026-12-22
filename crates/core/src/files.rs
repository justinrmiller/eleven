//! Safe replacement of files on disk.

use std::path::{Path, PathBuf};

/// Replaces the file at `path` atomically: the text is written to a temporary file beside it,
/// which is then renamed over it, so a crash or a full disk never leaves a truncated file.
///
/// A symlink is followed (the file it points to is replaced, the link stays) and an existing
/// file's permissions are kept.
///
/// # Errors
/// Returns an error if the file cannot be written; the old file is then untouched.
pub fn write_atomically(path: &Path, text: &str) -> std::io::Result<()> {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    // The process id keeps two running instances from writing the same temporary file.
    let mut tmp = target.clone().into_os_string();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let result = std::fs::write(&tmp, text).and_then(|()| {
        if let Ok(meta) = std::fs::metadata(&target) {
            std::fs::set_permissions(&tmp, meta.permissions())?;
        }
        std::fs::rename(&tmp, &target)
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}
