//! The caller validates the journal directory and supplies the record names.
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

const MAX_BYTES: u64 = 1024 * 1024;

fn check_size(len: u64, limit: u64) -> io::Result<()> {
    if len > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "journal record exceeds size limit",
        ));
    }
    Ok(())
}

pub(super) fn load<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    Ok(serde_json::from_slice(&load_bytes(path, MAX_BYTES)?)?)
}

pub(super) fn load_bytes(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular journal file",
        )
    };
    if !path.symlink_metadata()?.is_file() {
        return Err(invalid());
    }
    let mut options = File::options();
    options.read(true);
    // Don't follow a replacement symlink or block on a substituted FIFO.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Darwin fcntl.h: O_NOFOLLOW | O_NONBLOCK (libc is Linux-only).
        options.custom_flags(0x100 | 0x4);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(invalid());
    }
    check_size(meta.len(), limit)?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    check_size(bytes.len() as u64, limit)?;
    if bytes.len() as u64 != meta.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "journal file changed while reading",
        ));
    }
    Ok(bytes)
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn new_id() -> io::Result<String> {
    let mut bytes = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(crate::artifact::hex(&bytes))
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn save(path: &Path, value: &impl serde::Serialize) -> io::Result<()> {
    use std::io::Write;
    let bytes = serde_json::to_vec(value)?;
    check_size(bytes.len() as u64, MAX_BYTES)?;
    publish(path, &bytes, File::write_all)
}

#[cfg(any(target_os = "linux", test))]
fn publish(
    path: &Path,
    bytes: &[u8],
    write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    use std::{fs, os::unix::fs::OpenOptionsExt};
    let staged = path.with_file_name(format!(".tera-journal-{}", new_id()?));
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)?;
    // Only clean up our exclusive creation. A crash can leave a staging name,
    // never a partial record at the destination. Linking is the commit point.
    let result = (|| {
        write(&mut file, bytes)?;
        if file.metadata()?.len() != bytes.len() as u64 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        file.sync_all()?;
        fs::hard_link(&staged, path)
    })();
    let cleanup = fs::remove_file(staged);
    result.and(cleanup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::Write,
        os::unix::fs::{symlink, DirBuilderExt, PermissionsExt},
        path::PathBuf,
    };

    fn directory() -> io::Result<PathBuf> {
        let dir = std::env::temp_dir().join(format!("tera-journal-{}", new_id()?));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(dir)
    }

    #[test]
    fn partial_writes_never_publish_and_can_be_retried() -> io::Result<()> {
        let dir = directory()?;
        let path = dir.join("event");
        // Even a prefix that is itself valid JSON must not become visible.
        let err = publish(&path, b"123", |file, bytes| file.write_all(&bytes[..1])).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WriteZero);
        for kind in [io::ErrorKind::StorageFull, io::ErrorKind::Interrupted] {
            let err = publish(&path, b"123", |file, bytes| {
                file.write_all(&bytes[..1])?;
                assert!(!path.try_exists()?);
                Err(kind.into())
            })
            .unwrap_err();
            assert_eq!(err.kind(), kind);
        }
        assert_eq!(fs::read_dir(&dir)?.count(), 0);
        save(&path, &123)?;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            save(&path, &456).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(load::<u32>(&path)?, 123);
        fs::remove_file(path)?;
        fs::remove_dir(dir)
    }

    #[test]
    fn rejects_links_non_files_truncation_trailing_data_and_oversize() -> io::Result<()> {
        let dir = directory()?;
        let path = dir.join("event");
        let link = dir.join("link");
        save(&path, &true)?;
        symlink(&path, &link)?;
        assert!(load::<bool>(&link).is_err());
        assert!(save(&link, &false).is_err());
        assert_eq!(fs::read_link(&link)?, path);
        assert!(load::<bool>(&path)?);
        assert!(load::<bool>(&dir).is_err());
        for data in ["tru", "true false"] {
            fs::write(&path, data)?;
            assert!(load::<bool>(&path).is_err());
        }
        let oversized = "x".repeat(MAX_BYTES as usize);
        fs::write(&path, serde_json::to_vec(&oversized)?)?;
        assert!(load::<String>(&path).is_err());
        fs::remove_file(&link)?;
        fs::remove_file(&path)?;
        assert!(save(&path, &oversized).is_err());
        fs::remove_dir(dir)
    }
}
