"""Cross-build the cooperative native process, without fetching dependencies."""
from pathlib import Path
import subprocess
import sys

fixtures = Path(__file__).resolve().parents[1] / 'fixtures'
for source in (fixtures / 'checkpoint/counter.rs', fixtures / 'apps/invoice.rs'):
    subprocess.run(['rustc', '--edition=2021', '--target=aarch64-unknown-linux-musl',
                    '-Clinker=rust-lld', '-Dwarnings', source, '-o', Path(sys.argv[1]) / source.stem],
                   check=True)

# Trusted negative control: leave a worker in a different process group.
# Bound its lifetime independently of the supervisor under test.
worker = r'''
use std::{env, fs, os::unix::process::CommandExt, process, thread, time::Duration};

fn main() {
    let mode = env::args().last().unwrap();
    fs::write("state", "synthetic").unwrap();
    eprintln!("writer={}", process::id());
    if mode == "clean" {
        return;
    }
    if mode == "relocate" {
        let cwd = env::current_dir().unwrap();
        let out = cwd.parent().unwrap();
        fs::rename(out, out.with_extension("moved")).unwrap();
        fs::create_dir(out).unwrap();
        fs::write(out.join("unrelated"), "keep").unwrap();
        return;
    }
    let child = process::Command::new("/bin/busybox")
        .args(["sleep", "15"])
        .process_group(0)
        .spawn()
        .unwrap();
    eprintln!("worker={}", child.id());
    match mode.as_str() {
        "normal" => (),
        "abnormal" => process::exit(42),
        "stall" => thread::sleep(Duration::from_secs(15)),
        _ => panic!("unknown mode"),
    }
}
'''
subprocess.run(['rustc', '--edition=2021', '--target=aarch64-unknown-linux-musl',
                '-Clinker=rust-lld', '-Dwarnings', '-', '-o', Path(sys.argv[1]) / 'writer'],
               input=worker, text=True, check=True)
