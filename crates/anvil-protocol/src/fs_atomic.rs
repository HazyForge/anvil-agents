//! Canonical crash-safe atomic file writer shared across all Anvil file-backed stores (`H12`, `M6`).
//!
//! Guarantees:
//! - Creates a unique UUID-suffixed temporary file in the same parent directory using
//!   `OpenOptions::new().write(true).create_new(true)` (`O_CREAT | O_EXCL`, never clobbering or
//!   following pre-existing temp symlinks).
//! - For secret files (`atomic_write_secret_file`), sets `0o600` atomically at file creation time
//!   on Unix so credentials never exist with world/group-readable permissions even momentarily.
//! - Calls `File::sync_all()` before atomic `rename()`, then `fsync`s the parent directory so the
//!   directory entry survives power loss / hard crashes.
//! - Cleans up the temporary file on any write, flush, sync, or rename error.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use uuid::Uuid;

/// Flush directory metadata for the parent directory of `target` (best-effort on platforms where
/// opening a directory for sync is unsupported).
pub fn sync_parent_dir(target: &Path) -> io::Result<()> {
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    #[cfg(unix)]
    {
        let dir = File::open(parent)?;
        if let Err(err) = dir.sync_all() {
            // Some virtual/network filesystems (e.g. certain tmpfs/9p/WSL mounts) return EINVAL
            // for fsync on a directory FD; ignore only EINVAL/ENOSYS while propagating real I/O errors.
            if err.kind() != io::ErrorKind::InvalidInput
                && err.kind() != io::ErrorKind::Unsupported
            {
                return Err(err);
            }
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
        Ok(())
    }
}

fn create_unique_temp_file(target: &Path, secret: bool) -> io::Result<(PathBuf, File)> {
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)?;
    let base_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("anvil");

    for _ in 0..8 {
        let tmp_name = format!(".{base_name}.{}.tmp", Uuid::new_v4().simple());
        let tmp_path = parent.join(tmp_name);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if secret {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&tmp_path) {
            Ok(file) => return Ok((tmp_path, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "failed to allocate unique temp file for {}",
            target.display()
        ),
    ))
}

/// Stream arbitrary content into a uniquely named temp file, `sync_all()` it, atomically rename
/// over `target`, and `fsync` the parent directory. Removes the temp file on any error.
pub fn atomic_write_with<F, T>(target: &Path, secret: bool, write_fn: F) -> io::Result<T>
where
    F: FnOnce(File) -> io::Result<(File, T)>,
{
    let (tmp_path, file) = create_unique_temp_file(target, secret)?;
    let res = (|| -> io::Result<T> {
        let (file, out) = write_fn(file)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        if secret {
            use std::os::unix::fs::PermissionsExt;
            // Reinforce 0o600 explicitly in case an unusual umask/FS interfered.
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp_path, target)?;
        sync_parent_dir(target)?;
        Ok(out)
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

/// Atomically write `bytes` to `target` (UUID temp -> `write_all` -> `sync_all` -> `rename` ->
/// parent dir `sync_all`), cleaning up the temp file on error.
pub fn atomic_write_file(target: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_write_with(target, false, |mut file| {
        file.write_all(bytes)?;
        Ok((file, ()))
    })
}

/// Atomically write secret material `bytes` to `target` using a uniquely named temp file created
/// with `0o600` permissions from creation on Unix (`O_CREAT | O_EXCL | 0o600`), synced, renamed,
/// and parent-dir synced.
pub fn atomic_write_secret_file(target: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_write_with(target, true, |mut file| {
        file.write_all(bytes)?;
        Ok((file, ()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_file_writes_replaces_and_leaves_no_tmp_files() {
        let dir = std::env::temp_dir().join(format!("anvil-fs-atomic-{}", Uuid::new_v4().simple()));
        let target = dir.join("state.json");
        atomic_write_file(&target, br#"{"v":1}"#).expect("initial write");
        assert_eq!(fs::read_to_string(&target).unwrap(), r#"{"v":1}"#);

        atomic_write_file(&target, br#"{"v":2}"#).expect("overwrite");
        assert_eq!(fs::read_to_string(&target).unwrap(), r#"{"v":2}"#);

        let entries: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        assert_eq!(entries, vec!["state.json".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_with_cleans_up_temp_file_on_error() {
        let dir = std::env::temp_dir().join(format!("anvil-fs-atomic-err-{}", Uuid::new_v4().simple()));
        let target = dir.join("state.json");
        atomic_write_file(&target, b"original").expect("seed");

        let err = atomic_write_with::<_, ()>(&target, false, |_file| {
            Err(io::Error::other("simulated failure"))
        });
        assert!(err.is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "original");

        let entries: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        assert_eq!(entries, vec!["state.json".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_secret_file_enforces_0600_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("anvil-fs-secret-{}", Uuid::new_v4().simple()));
        let target = dir.join("secret.key");
        atomic_write_secret_file(&target, b"top-secret").expect("secret write");
        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "secret file must be created with 0o600 mode");
        let _ = fs::remove_dir_all(&dir);
    }
}
