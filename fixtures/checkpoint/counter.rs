//! A single native invocation with a non-replayable private heap value.
#[path = "../../src/checkpoint/point.rs"]
mod point;

use std::{fs, io, process};

unsafe extern "C" {
    fn getrandom(buf: *mut u8, len: usize, flags: u32) -> isize;
    fn raise(signal: i32) -> i32;
}

fn main() -> io::Result<()> {
    let mode = std::env::args().nth(1).unwrap_or_default();
    let mut nonce = Box::new([0u8; 16]);
    // SAFETY: the entire allocation is writable, no flags, no retained pointer.
    assert_eq!(unsafe { getrandom(nonce.as_mut_ptr(), nonce.len(), 0) }, 16);
    let mut count = fs::read_to_string("data/count")?
        .trim()
        .parse::<u32>()
        .unwrap();
    count += 1;
    fs::write("data/count", count.to_string())?;
    eprintln!(
        "start pid={} nonce={:032x}",
        process::id(),
        u128::from_ne_bytes(*nonce)
    );
    if mode == "link" {
        std::os::unix::fs::symlink("count", "data/link")?;
    }
    let _open = if mode == "open" {
        Some(fs::File::open("data/count")?)
    } else {
        None
    };
    // SAFETY: single-threaded, no shared mappings or children, stdin reserved.
    // The negative `open` test must be rejected by terra before fork.
    let branch = unsafe { point::checkpoint()? };
    assert_eq!(fs::read_to_string("/data/count")?, count.to_string());
    fs::write("/nonce", format!("{:032x}", u128::from_ne_bytes(*nonce)))?;
    nonce.fill(0);
    std::hint::black_box(&nonce);
    count += match branch {
        "original" => 100,
        "a" => 10,
        "b" => 20,
        _ => unreachable!(),
    };
    fs::write("/data/count", count.to_string())?;
    fs::write("/pid", process::id().to_string())?;
    if mode == "inspect" {
        // SAFETY: SIGSTOP on Linux arm64; the guest test resumes us.
        unsafe { raise(19) };
    }
    if mode == "fail" && branch == "b" {
        process::exit(42);
    }
    Ok(())
}
