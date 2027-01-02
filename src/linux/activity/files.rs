use crate::behavior::{Event, FileAction, Gap, Report, ResultKind};
use sha2::{Digest, Sha256};

pub(super) struct Pending(Op);

enum Op {
    One(FileAction, Option<String>),
    Rename(Option<String>, Option<String>),
    Unsupported,
}

// Stop at the first NUL, including when it is the last byte of a mapping.
// Both native ABIs have pages of at least 4 KiB.
fn pathname(pid: i32, ptr: u64, buf: &mut [u8]) -> Option<&[u8]> {
    if ptr == 0 {
        return None;
    }
    let mut start = 0;
    while start < buf.len() {
        let addr = ptr.checked_add(start as u64)?;
        let len = (4096 - (addr as usize % 4096))
            .min(64)
            .min(buf.len() - start);
        let chunk = &mut buf[start..start + len];
        super::read(pid, addr, chunk).ok()?;
        if let Some(n) = chunk.iter().position(|&b| b == 0) {
            return Some(&buf[..start + n]);
        }
        start += len;
    }
    None
}

// Identify only the supplied spelling, never a resolved object or host path.
fn path_id(path: &[u8]) -> Option<String> {
    if !path.starts_with(b"/") || path.split(|&b| b == b'/').any(|part| part == b"..") {
        return None;
    }
    Some(crate::artifact::hex(&Sha256::digest(path)))
}

fn rename(pid: i32, from: u64, to: u64) -> Op {
    let mut buf = [0; libc::PATH_MAX as usize];
    let mut id = |ptr| pathname(pid, ptr, &mut buf).and_then(path_id);
    Op::Rename(id(from), id(to))
}

fn open(flags: i32) -> Option<FileAction> {
    // Creation intent takes precedence; success does not establish creation.
    if flags & libc::O_CREAT != 0 || flags & libc::O_TMPFILE == libc::O_TMPFILE {
        return Some(FileAction::Create);
    }
    if flags & libc::O_PATH != 0 {
        return Some(FileAction::Inspect);
    }
    match flags & libc::O_ACCMODE {
        libc::O_RDONLY => Some(FileAction::Read),
        libc::O_WRONLY => Some(FileAction::Write),
        libc::O_RDWR => Some(FileAction::ReadWrite),
        _ => None,
    }
}

pub(super) fn enter(pid: i32, nr: i64, args: [u64; 6], listener: bool) -> Option<Pending> {
    decode(pid, nr, args, listener).map(Pending)
}

// A document root is often selected by chdir. For a private listener only,
// identify a relative read by the observed guest cwd AND raw spelling. Do
// not equate it with an absolute open (in particular a required model open).
fn relative_read(pid: i32, path: &[u8]) -> Option<String> {
    if path.is_empty()
        || path.starts_with(b"/")
        || path.split(|&b| b == b'/').any(|part| part == b"..")
    {
        return None;
    }
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    let root = std::fs::read_link(format!("/proc/{pid}/root")).ok()?;
    let dir = cwd.strip_prefix(root).ok()?.as_os_str().as_encoded_bytes();
    if dir.ends_with(b" (deleted)") {
        return None;
    }
    let mut hash = Sha256::new();
    hash.update(b"cwd\0");
    hash.update(dir);
    hash.update([0]);
    hash.update(path);
    Some(crate::artifact::hex(&hash.finalize()))
}

fn decode(pid: i32, nr: i64, args: [u64; 6], listener: bool) -> Option<Op> {
    use FileAction::*;
    let [a, b, c, d, e, _] = args;
    let mut rooted = false;
    let mut empty_path = false;
    let (action, ptr) = match nr {
        #[cfg(target_arch = "x86_64")]
        libc::SYS_open => (open(b as i32), a),
        #[cfg(target_arch = "x86_64")]
        libc::SYS_creat => (Some(Create), a),
        libc::SYS_openat => (open(c as i32), b),
        libc::SYS_openat2 => {
            let mut how = [0; 24];
            if d < 24 || super::read(pid, c, &mut how).is_err() {
                return Some(Op::Unsupported);
            }
            let flags = u64::from_ne_bytes(how[..8].try_into().ok()?);
            let resolve = u64::from_ne_bytes(how[16..].try_into().ok()?);
            // Even an absolute path can be rooted at a directory descriptor.
            rooted = resolve & libc::RESOLVE_IN_ROOT != 0;
            (open(flags as i32), b)
        }
        #[cfg(target_arch = "x86_64")]
        libc::SYS_stat | libc::SYS_lstat | libc::SYS_access | libc::SYS_readlink => {
            (Some(Inspect), a)
        }
        libc::SYS_getxattr | libc::SYS_lgetxattr | libc::SYS_listxattr | libc::SYS_llistxattr => {
            (Some(Inspect), a)
        }
        libc::SYS_faccessat => (Some(Inspect), b),
        libc::SYS_newfstatat | libc::SYS_faccessat2 | libc::SYS_statx | libc::SYS_readlinkat => {
            let flags = if nr == libc::SYS_statx { c } else { d };
            empty_path = nr == libc::SYS_readlinkat || flags as i32 & libc::AT_EMPTY_PATH != 0;
            (Some(Inspect), b)
        }
        #[cfg(target_arch = "x86_64")]
        libc::SYS_unlink | libc::SYS_rmdir => (Some(Remove), a),
        libc::SYS_unlinkat => (Some(Remove), b),
        #[cfg(target_arch = "x86_64")]
        libc::SYS_mkdir => (Some(MakeDirectory), a),
        libc::SYS_mkdirat => (Some(MakeDirectory), b),
        libc::SYS_truncate => (Some(Truncate), a),
        #[cfg(target_arch = "x86_64")]
        libc::SYS_rename => return Some(rename(pid, a, b)),
        libc::SYS_renameat | libc::SYS_renameat2 => return Some(rename(pid, b, d)),
        #[cfg(target_arch = "x86_64")]
        libc::SYS_link
        | libc::SYS_symlink
        | libc::SYS_mknod
        | libc::SYS_chmod
        | libc::SYS_chown
        | libc::SYS_lchown
        | libc::SYS_utime
        | libc::SYS_utimes => return Some(Op::Unsupported),
        #[cfg(target_arch = "x86_64")]
        libc::SYS_futimesat if b != 0 => return Some(Op::Unsupported),
        libc::SYS_utimensat if b == 0 => return None,
        libc::SYS_fchmodat2 | libc::SYS_fchownat | libc::SYS_utimensat => {
            let flags = if nr == libc::SYS_fchownat { e } else { d };
            empty_path = flags as i32 & libc::AT_EMPTY_PATH != 0;
            (None, b)
        }
        libc::SYS_linkat
        | libc::SYS_symlinkat
        | libc::SYS_mknodat
        | libc::SYS_fchmodat
        | libc::SYS_setxattr
        | libc::SYS_lsetxattr
        | libc::SYS_removexattr
        | libc::SYS_lremovexattr => return Some(Op::Unsupported),
        _ => return None,
    };
    let mut buf = [0; libc::PATH_MAX as usize];
    let path = pathname(pid, ptr, &mut buf);
    if empty_path && (ptr == 0 || path.is_some_and(<[u8]>::is_empty)) {
        return None;
    }
    Some(match action {
        Some(action) => {
            let id = path.filter(|_| !rooted).and_then(|p| {
                path_id(p).or_else(|| {
                    if listener
                        && matches!(action, Read | Inspect)
                        && a as i32 == libc::AT_FDCWD
                        && matches!(
                            nr,
                            libc::SYS_openat
                                | libc::SYS_openat2
                                | libc::SYS_newfstatat
                                | libc::SYS_faccessat
                                | libc::SYS_faccessat2
                                | libc::SYS_statx
                                | libc::SYS_readlinkat
                        )
                    {
                        relative_read(pid, p)
                    } else {
                        None
                    }
                })
            });
            Op::One(action, id)
        }
        None => Op::Unsupported,
    })
}

impl Pending {
    pub(super) fn leave(self, ret: i64, actor: u32, report: &mut Report) {
        let outcome = if ret >= 0 {
            ResultKind::Ok
        } else if ret == -i64::from(libc::EACCES) || ret == -i64::from(libc::EPERM) {
            ResultKind::Denied
        } else {
            ResultKind::Failed
        };
        let mut emit = |action, path_id: Option<String>| {
            if path_id.is_none() {
                report.gap(Gap::Path);
            }
            report.push(Event::File {
                actor,
                action,
                path_id,
                outcome,
            });
        };
        match self.0 {
            Op::One(action, path) => emit(action, path),
            Op::Rename(from, to) => {
                emit(FileAction::RenameFrom, from);
                emit(FileAction::RenameTo, to);
            }
            Op::Unsupported => report.gap(Gap::Unsupported),
        }
    }
}
