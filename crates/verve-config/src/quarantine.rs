use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::recovery::with_suffix;

fn reserve(path: &Path, stamp: u64) -> io::Result<(PathBuf, File)> {
    let base = with_suffix(path, &format!(".broken-{stamp}"));
    for n in 0..=10_000 {
        let target = if n == 0 {
            base.clone()
        } else {
            with_suffix(&base, &format!("-{n}"))
        };
        match File::create_new(&target) {
            Ok(file) => return Ok((target, file)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        ErrorKind::AlreadyExists,
        "quarantine names exhausted",
    ))
}

fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) fn preserve_toml(path: &Path) -> io::Result<PathBuf> {
    let mut source = File::open(path)?;
    let (target, mut output) = reserve(path, timestamp())?;
    let result = io::copy(&mut source, &mut output).and_then(|_| output.sync_all());
    drop(output);
    if let Err(err) = result {
        let _ = fs::remove_file(&target);
        return Err(err);
    }
    Ok(target)
}

// Reserve each destination before rename, including during rollback. A failed move
// may only remove its own empty reservation.
fn move_sidecar(
    from: &Path,
    to: &Path,
    rename: &impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    drop(File::create_new(to)?);
    if let Err(err) = rename(from, to) {
        let _ = fs::remove_file(to);
        return Err(err);
    }
    Ok(())
}

pub(crate) fn move_database(
    path: &Path,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let (target, file) = reserve(path, timestamp())?;
    drop(file);
    let mut moved = Vec::new();
    let result = (|| {
        for suffix in ["-wal", "-shm"] {
            let source = with_suffix(path, suffix);
            match fs::symlink_metadata(&source) {
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
                Ok(meta) if !meta.is_file() => {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        format!("unexpected SQLite sidecar {}", source.display()),
                    ));
                }
                Ok(_) => {}
            }
            let destination = with_suffix(&target, suffix);
            move_sidecar(&source, &destination, &rename)?;
            moved.push((source, destination));
        }
        rename(path, &target)
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&target);
        let mut failure = err;
        for (source, destination) in moved.into_iter().rev() {
            if let Err(rollback) = move_sidecar(&destination, &source, &rename) {
                failure = io::Error::new(
                    failure.kind(),
                    format!(
                        "{failure}. Could not restore {} from {}: {rollback}",
                        source.display(),
                        destination.display()
                    ),
                );
            }
        }
        return Err(failure);
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservation_preserves_an_existing_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let first = with_suffix(&path, ".broken-42");
        fs::write(&first, b"original").unwrap();
        assert_eq!(reserve(&path, 42).unwrap().0, with_suffix(&first, "-1"));
        assert_eq!(fs::read(first).unwrap(), b"original");
    }

    #[test]
    fn database_move_restores_sidecars_at_each_failure_point() {
        for blocked in ["-wal", "-shm", ""] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("state.db");
            let files = ["", "-wal", "-shm"];
            for suffix in files {
                fs::write(with_suffix(&path, suffix), format!("data{suffix}")).unwrap();
            }
            let err = move_database(&path, |from, to| {
                if from == with_suffix(&path, blocked) {
                    return Err(ErrorKind::PermissionDenied.into());
                }
                fs::rename(from, to)
            })
            .unwrap_err();
            assert_eq!(err.kind(), ErrorKind::PermissionDenied);
            for suffix in files {
                assert_eq!(
                    fs::read_to_string(with_suffix(&path, suffix)).unwrap(),
                    format!("data{suffix}")
                );
            }
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
        }
    }
}
