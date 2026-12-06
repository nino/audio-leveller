//! Downloading a transcriber's files, for the preferences window and for
//! `cargo xtask fetch-model`.
//!
//! With curl, as the xtask always has: it is on every Mac, it follows the
//! system's proxy settings, and it resumes. An HTTP client crate would add a
//! TLS stack to a binary that otherwise never touches the network. Each file
//! is fetched to `<name>.part`, resumed from there if a download was stopped,
//! checked against its pinned hash, and only then renamed into place, so a
//! file under its real name is always a whole and verified one.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use leveller_model::transcriber::{self, Download, TranscriberSpec};

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("could not start curl: {0}")]
    Curl(std::io::Error),
    #[error("could not download {name}: {reason}")]
    Fetch { name: &'static str, reason: String },
    #[error("{0}")]
    Verify(String),
    #[error("could not write {path}: {source}")]
    Write { path: String, source: std::io::Error },
    #[error("stopped")]
    Cancelled,
}

/// How often the size of the file being written is read for the progress bar.
const POLL: Duration = Duration::from_millis(200);

/// Fetch every file of `spec` that is not already in place. `progress` is
/// called with the bytes present so far and the total, often; `cancel` stops
/// the download, keeping what has arrived for the next try.
pub fn download(
    spec: &TranscriberSpec,
    progress: &dyn Fn(u64, u64),
    cancel: &AtomicBool,
) -> Result<(), DownloadError> {
    let dir = spec.directory();
    std::fs::create_dir_all(&dir).map_err(|source| DownloadError::Write {
        path: dir.display().to_string(),
        source,
    })?;
    let total = spec.bytes();
    let mut done = 0;
    for file in spec.files {
        let target = spec.path(file.name);
        if std::fs::metadata(&target).is_ok_and(|m| m.len() == file.bytes) {
            done += file.bytes;
            progress(done, total);
            continue;
        }
        fetch(file, &target, &|bytes| progress(done + bytes, total), cancel)?;
        done += file.bytes;
        progress(done, total);
    }
    Ok(())
}

fn fetch(file: &Download, target: &Path, progress: &dyn Fn(u64), cancel: &AtomicBool) -> Result<(), DownloadError> {
    let partial = target.with_file_name(format!("{}.part", file.name));
    let mut child = Command::new("curl")
        .args(["--fail", "--location", "--silent", "--show-error", "--continue-at", "-", "--output"])
        .arg(&partial)
        .arg(file.url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(DownloadError::Curl)?;
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(DownloadError::Cancelled);
        }
        if let Some(status) = child.try_wait().map_err(DownloadError::Curl)? {
            break status;
        }
        progress(std::fs::metadata(&partial).map_or(0, |m| m.len()));
        std::thread::sleep(POLL);
    };
    if !status.success() {
        let mut reason = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut stderr, &mut reason);
        }
        // A finished file asked to resume past its end is refused with 416:
        // what is there may be whole, so it is checked rather than dropped.
        if !std::fs::metadata(&partial).is_ok_and(|m| m.len() == file.bytes) {
            return Err(DownloadError::Fetch {
                name: file.name,
                reason: reason.trim().to_string(),
            });
        }
    }
    if let Err(reason) = transcriber::verify_file(file, &partial) {
        // A wrong file is not resumed from: the next try starts again.
        let _ = std::fs::remove_file(&partial);
        return Err(DownloadError::Verify(reason));
    }
    std::fs::rename(&partial, target).map_err(|source| DownloadError::Write {
        path: target.display().to_string(),
        source,
    })
}

/// Remove a transcriber's files, and its folder if nothing else is in it.
pub fn remove(spec: &TranscriberSpec) -> Result<(), DownloadError> {
    for file in spec.files {
        for path in [spec.path(file.name), spec.path(&format!("{}.part", file.name))] {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(DownloadError::Write {
                        path: path.display().to_string(),
                        source,
                    });
                }
            }
        }
    }
    let _ = std::fs::remove_dir(spec.directory());
    Ok(())
}
