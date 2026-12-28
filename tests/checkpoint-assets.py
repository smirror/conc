"""Cross-build the cooperative native process, without fetching dependencies."""
from pathlib import Path
import subprocess
import sys

source = Path(__file__).resolve().parents[1] / 'fixtures/checkpoint/counter.rs'
subprocess.run(['rustc', '--edition=2021', '--target=aarch64-unknown-linux-musl',
                '-Clinker=rust-lld', '-Dwarnings', source, '-o', Path(sys.argv[1]) / 'counter'],
               check=True)
