"""Opt in with python3 -I tests/native.py --run-native on arm64 macOS (3.9+).

Trusted synthetic fixture only. No sandbox: the OS user and its authority remain.
wait4, a private directory vnode watch and directory snapshots are independent
of the fixture's claims. No machine-wide event subscription is created.
"""
from contextlib import closing
import json
import os
from pathlib import Path
import select
import subprocess
import sys
import tempfile
import time


SOURCE = Path(__file__).resolve().parents[1] / 'fixtures' / 'native_probe.c'
TOOLS = Path('/Library/Developer/CommandLineTools')
CLANG = TOOLS / 'usr/bin/clang'
SDK = TOOLS / 'SDKs/MacOSX.sdk'
CASES = {
    'quiet': (0, b'quiet\n', dict(read='not_attempted', restricted='not_attempted',
                                missing='not_attempted', transient='not_attempted',
                                tcp='not_attempted')),
    'active': (7, b'read EACCES ENOENT created_deleted connected\n',
               dict(read='success', restricted='EACCES', missing='ENOENT',
                    transient='created_deleted', tcp='loopback_connected')),
}


def require(condition):
    if not condition:
        raise ValueError('unexpected control result')


def snapshot(work):
    # Directory membership only; not a history of file operations.
    return {entry.name for entry in work.iterdir()}


def observe(binary, work, case):
    # Register before spawning. A coalesced notification is evidence of a
    # directory mutation, not a list of paths, operations or responsible PIDs.
    with closing(select.kqueue()) as queue:
        fd = os.open(work, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            watch = select.kevent(fd, filter=select.KQ_FILTER_VNODE,
                                  flags=select.KQ_EV_ADD | select.KQ_EV_CLEAR,
                                  fflags=select.KQ_NOTE_WRITE)
            require(not queue.control([watch], 1, 0))
            report = measure(binary, work, case)
            events = queue.control(None, 1, 0.1)
            require(bool(events) == (case == 'active'))
            for event in events:
                require(event.ident == fd and event.filter == select.KQ_FILTER_VNODE
                        and not event.flags & select.KQ_EV_ERROR
                        and event.fflags & select.KQ_NOTE_WRITE)
            report['directory_write_observed'] = bool(events)
            return report
        finally:
            os.close(fd)


def measure(binary, work, case):
    expected, message, controls = CASES[case]
    before = snapshot(work)
    require(before == {'known', 'restricted'})
    with subprocess.Popen([binary, case], cwd=work, env={}, close_fds=True,
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, umask=0o077) as child:
        try:
            deadline = time.monotonic() + 3
            while True:
                pid, status, usage = os.wait4(child.pid, os.WNOHANG)
                if pid:
                    # We reaped this exact child instead of Popen.wait().
                    child.returncode = os.waitstatus_to_exitcode(status)
                    break
                require(time.monotonic() < deadline)
                time.sleep(0.005)
        finally:
            if child.returncode is None:
                child.kill()
        require(child.returncode == expected)
        require(child.stdout.read(len(message) + 1) == message)
    require(snapshot(work) == before)
    cpu = round((usage.ru_utime + usage.ru_stime) * 1_000_000)
    require(cpu >= 0 and usage.ru_maxrss > 0)
    return dict(self_report=controls, wait4=dict(exit=child.returncode, cpu_us=cpu,
                                               peak_rss_bytes=usage.ru_maxrss),
                final_directory_entries='unchanged')


def run():
    require(sys.version_info >= (3, 9) and sys.platform == 'darwin')
    require(os.uname().machine == 'arm64')
    require(os.getuid() == os.geteuid() != 0 and os.getgid() == os.getegid() != 0)
    # Require installed tools, not a launcher that could request installation.
    require(CLANG.is_file() and SDK.is_dir())
    with tempfile.TemporaryDirectory(dir='/private/tmp') as tmp:
        root = Path(tmp)
        binary = root / 'probe'
        subprocess.run([CLANG, '-isysroot', SDK, '-std=c11', '-Wall', '-Wextra',
                        '-Werror', SOURCE, '-o', binary], cwd=root, check=True,
                       env=dict(HOME=tmp, TMPDIR=tmp, PATH='/usr/bin:/bin',
                                CLANG_MODULE_CACHE_PATH=tmp), close_fds=True,
                       stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL, timeout=30, umask=0o077)
        work = root / 'work'
        work.mkdir(mode=0o700)
        (work / 'known').write_bytes(b'K')
        restricted = work / 'restricted'
        restricted.touch(mode=0, exist_ok=False)
        require(restricted.stat().st_mode & 0o777 == 0)
        # The observer has ordinary user rights too. Independently confirm
        # this narrow read restriction, not a system tracing entitlement.
        try:
            with restricted.open('rb'):
                raise ValueError('expected an inaccessible control')
        except PermissionError as error:
            import errno
            require(error.errno == errno.EACCES)
        results = {case: observe(binary, work, case) for case in CASES}
    require(not root.exists())
    return dict(outcome='pass', cases=results, scratch_removed=True,
                observer_control_read='EACCES',
                coverage=dict(process='direct_child', files='private_vnode_and_entry_snapshots',
                              read_attempts='self_report_only', tcp='self_report_only',
                              transient='self_report_only', isolation='not_tested'))


if __name__ == '__main__':
    if sys.argv[1:] != ['--run-native']:
        print(json.dumps(dict(outcome='not_run')))
        sys.exit(2)
    try:
        report = run()
    except (OSError, ValueError, subprocess.SubprocessError):
        print(json.dumps(dict(outcome='failed')))
        sys.exit(1)
    print(json.dumps(report, sort_keys=True))
