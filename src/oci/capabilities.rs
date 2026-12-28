//! Capabilities for uid 0 executing ordinary, unprivileged files.
use serde::Deserialize;
use std::io;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Capabilities {
    bounding: Vec<String>,
    #[serde(default)]
    permitted: Vec<String>,
    #[serde(default)]
    effective: Vec<String>,
    #[serde(default)]
    inheritable: Vec<String>,
    #[serde(default)]
    ambient: Vec<String>,
}

// Linux capability numbers, not positions in the input arrays. Deliberately
// exclude powers such as SYS_ADMIN that this profile does not support.
fn mask(names: &[String]) -> io::Result<u64> {
    let mut bits = 0;
    for name in names {
        let n = match name.as_str() {
            "CAP_CHOWN" => 0,
            "CAP_DAC_OVERRIDE" => 1,
            "CAP_FOWNER" => 3,
            "CAP_FSETID" => 4,
            "CAP_KILL" => 5,
            "CAP_SETGID" => 6,
            "CAP_SETUID" => 7,
            "CAP_SETPCAP" => 8,
            "CAP_NET_BIND_SERVICE" => 10,
            "CAP_NET_RAW" => 13,
            "CAP_SYS_CHROOT" => 18,
            "CAP_MKNOD" => 27,
            "CAP_AUDIT_WRITE" => 29,
            "CAP_SETFCAP" => 31,
            _ => return Err(io::Error::other(format!("unsupported capability: {name}"))),
        };
        bits |= 1u64 << n;
    }
    Ok(bits)
}

impl Capabilities {
    pub fn apply(&self) -> io::Result<()> {
        let bounding = mask(&self.bounding)?;
        let inheritable = mask(&self.inheritable)?;
        let ambient = mask(&self.ambient)?;
        // On exec Linux treats root's file sets as all ones. Refuse requests
        // where this would silently restore dropped permitted/effective bits.
        if mask(&self.permitted)? != bounding
            || mask(&self.effective)? != bounding
            || inheritable & !bounding != 0
            || ambient & !inheritable != 0
        {
            return Err(io::Error::other("unsupported uid 0 capability sets"));
        }
        // SAFETY: prctl operates on this child only. v3 capset takes the
        // two-word header (self) and two effective/permitted/inheritable triples.
        unsafe {
            if libc::prctl(
                libc::PR_CAP_AMBIENT,
                libc::PR_CAP_AMBIENT_CLEAR_ALL,
                0,
                0,
                0,
            ) < 0
            {
                return Err(io::Error::last_os_error());
            }
            for n in 0..64 {
                let present = libc::prctl(libc::PR_CAPBSET_READ, n, 0, 0, 0);
                if present < 0 {
                    let e = io::Error::last_os_error();
                    if e.raw_os_error() == Some(libc::EINVAL) && bounding >> n == 0 {
                        break;
                    }
                    return Err(e);
                }
                if bounding & (1u64 << n) != 0 {
                    if present == 0 {
                        return Err(io::Error::other(
                            "requested capability outside bounding set",
                        ));
                    }
                } else if libc::prctl(libc::PR_CAPBSET_DROP, n, 0, 0, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            let header = [0x20080522u32, 0];
            let data = [
                bounding as u32,
                bounding as u32,
                inheritable as u32,
                0,
                0,
                0,
            ];
            if libc::syscall(libc::SYS_capset, header.as_ptr(), data.as_ptr()) < 0 {
                return Err(io::Error::last_os_error());
            }
            for n in 0..32 {
                if ambient & (1u64 << n) != 0
                    && libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_RAISE, n, 0, 0) < 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        Ok(())
    }
}
