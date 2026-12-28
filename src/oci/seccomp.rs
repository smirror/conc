//! Compile an EPERM-by-default allowlist into classic BPF. No implicit
//! allowances: reject policies incompatible with the remaining init handshake.
use libc::sock_filter;
use serde::Deserialize;
use std::io;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Seccomp {
    default_action: String,
    architectures: Vec<String>,
    syscalls: Vec<Rule>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    names: Vec<String>,
    action: String,
    #[serde(default)]
    args: Vec<Argument>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Argument {
    index: u32,
    op: String,
    value: u64,
    #[serde(default)]
    value_two: u64,
}

fn insn(code: u32, jt: u8, jf: u8, k: u32) -> sock_filter {
    sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    }
}
fn load(offset: u32) -> sock_filter {
    insn(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, offset)
}
fn equal(value: u32, no: u8) -> sock_filter {
    insn(libc::BPF_JMP | libc::BPF_JEQ, 0, no, value)
}

impl Rule {
    fn condition(&self) -> io::Result<Vec<sock_filter>> {
        let mut code = Vec::new();
        if self.action != "SCMP_ACT_ALLOW" || self.names.is_empty() || self.args.len() > 1 {
            return Err(io::Error::other("unsupported seccomp rule"));
        }
        if let Some(arg) = self.args.first() {
            let (mask, value) = match arg.op.as_str() {
                "SCMP_CMP_EQ" if arg.value_two == 0 => (u64::MAX, arg.value),
                "SCMP_CMP_MASKED_EQ" => (arg.value, arg.value_two),
                _ => return Err(io::Error::other("unsupported seccomp comparison")),
            };
            if arg.index > 5 || value & !mask != 0 {
                return Err(io::Error::other("invalid seccomp comparison"));
            }
            // Little-endian seccomp_data.args starts at 16. On mismatch skip
            // the rest of this comparison and ALLOW; the next rule reloads nr.
            for (offset, shift, skip) in [(0, 0, 4), (4, 32, 1)] {
                code.extend([
                    load(16 + 8 * arg.index + offset),
                    insn(libc::BPF_ALU | libc::BPF_AND, 0, 0, (mask >> shift) as u32),
                    equal((value >> shift) as u32, skip),
                ]);
            }
        }
        code.push(insn(libc::BPF_RET, 0, 0, libc::SECCOMP_RET_ALLOW));
        Ok(code)
    }
}

impl Seccomp {
    pub fn install(&self) -> io::Result<()> {
        if !cfg!(all(target_arch = "aarch64", target_endian = "little"))
            || self.default_action != "SCMP_ACT_ERRNO"
            || !(self.architectures == ["SCMP_ARCH_AARCH64"]
                || self.architectures == ["SCMP_ARCH_ARM", "SCMP_ARCH_AARCH64"]
                || self.architectures == ["SCMP_ARCH_AARCH64", "SCMP_ARCH_ARM"])
        {
            return Err(io::Error::other(
                "unsupported seccomp ABI or default action",
            ));
        }
        for required in [
            "prctl",
            "capset",
            "accept4",
            "read",
            "write",
            "recvfrom",
            "sendto",
            "close",
            "execve",
            "exit_group",
        ] {
            if !self
                .syscalls
                .iter()
                .any(|r| r.args.is_empty() && r.names.iter().any(|s| s == required))
            {
                return Err(io::Error::other(format!("seccomp must allow {required}")));
            }
        }
        let mut program = vec![load(4)];
        for (abi, arch) in [0xc00000b7, 0x40000028]
            .into_iter()
            .take(self.architectures.len())
            .enumerate()
        {
            // Use a long unconditional jump over the whole block for a different ABI.
            program.push(insn(libc::BPF_JMP | libc::BPF_JEQ, 1, 0, arch));
            let jump = program.len();
            program.push(insn(libc::BPF_JMP | libc::BPF_JA, 0, 0, 0));
            for rule in &self.syscalls {
                let condition = rule.condition()?;
                for name in &rule.names {
                    let nr = super::syscalls::numbers(name)
                        .ok_or_else(|| io::Error::other(format!("unsupported syscall: {name}")))?
                        [abi];
                    if nr >= 0 {
                        program.extend([load(0), equal(nr as u32, condition.len() as u8)]);
                        program.extend_from_slice(&condition);
                        if program.len() > 4096 {
                            return Err(io::Error::other("seccomp program too large"));
                        }
                    }
                }
            }
            program.push(insn(
                libc::BPF_RET,
                0,
                0,
                libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
            ));
            program[jump].k = (program.len() - jump - 1) as u32;
        }
        program.push(insn(libc::BPF_RET, 0, 0, libc::SECCOMP_RET_KILL_PROCESS));
        let filter = libc::sock_fprog {
            len: program.len() as _,
            filter: program.as_mut_ptr(),
        };
        // SAFETY: kernel copies the live array before returning. Install while
        // still privileged, before applying the requested capability ceiling.
        if unsafe {
            libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER,
                &filter,
                0,
                0,
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
