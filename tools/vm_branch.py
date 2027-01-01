"""Branch trusted Linux console workloads at a line boundary (QEMU 11, arm64).

No writable disk, NIC, host share or external checkpoint input. The entire guest, not
one process, is restored. The caller owns the private console output.
"""
from contextlib import contextmanager, ExitStack
import hashlib
import json
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time


class InvalidPlan(ValueError):
    """Caller error before launching QEMU."""


class ChannelClosed(RuntimeError):
    """EOF before a complete line."""


class Channel:
    """Bound both total wait and total bytes, even for an unterminated line."""
    def __init__(self, sock, deadline):
        self.sock = sock
        self.deadline = deadline
        self.remaining = 1024 * 1024
        self.buffer = bytearray()

    def arm(self):
        left = self.deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError('VM branch deadline exceeded')
        self.sock.settimeout(left)

    def send(self, data):
        self.arm()
        self.sock.sendall(data)

    def line(self):
        while b'\n' not in self.buffer:
            self.arm()
            if not self.remaining:
                raise RuntimeError('VM channel exceeded output limit')
            data = self.sock.recv(min(8192, self.remaining))
            if not data:
                raise ChannelClosed('VM channel closed before expected response')
            self.remaining -= len(data)
            self.buffer.extend(data)
        end = self.buffer.index(b'\n') + 1
        line = bytes(self.buffer[:end])
        del self.buffer[:end]
        return line[:-1].removesuffix(b'\r')

    def through(self, marker):
        lines = []
        while True:
            line = self.line()
            if line == marker:
                return lines
            lines.append(line)


class Monitor:
    def __init__(self, channel):
        self.channel = channel
        if 'QMP' not in json.loads(channel.line()):
            raise RuntimeError('missing QMP greeting')
        self.command('qmp_capabilities')
        self.command('migrate-set-capabilities', capabilities=[{'capability': 'events', 'state': True}])

    def command(self, name, **args):
        # A migration can complete before the corresponding QMP reply arrives.
        complete = name not in ('migrate', 'migrate-incoming')
        replied = False
        self.channel.send(json.dumps({'execute': name, 'arguments': args}).encode() + b'\n')
        while not (complete and replied):
            message = json.loads(self.channel.line())
            if 'error' in message:
                raise RuntimeError(f'QMP rejected {name}: {message["error"]["desc"]}')
            if 'return' in message:
                replied = True
            if message.get('event') == 'MIGRATION':
                status = message['data']['status']
                if status in ('failed', 'cancelled'):
                    raise RuntimeError(f'VM migration {status}')
                complete |= status == 'completed'


@contextmanager
def _launch(args, directory, monitor, uart):
    # A pending cancellation must not unwind Popen before we own a child
    # handle. Normal QEMU shutdown uses QMP; forced cleanup uses SIGKILL.
    previous = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGINT, signal.SIGHUP, signal.SIGTERM})
    try:
        process = subprocess.Popen(args, cwd=directory, stdin=monitor, stdout=monitor,
                                   pass_fds=(uart.fileno(),))
    except BaseException:
        signal.pthread_sigmask(signal.SIG_SETMASK, previous)
        raise
    try:
        signal.pthread_sigmask(signal.SIG_SETMASK, previous)
        yield process
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()


def _shutdown(qmp, process, deadline):
    """Verify normal exit within the trial budget. _launch reaps on failure."""
    quit_error = None
    try:
        qmp.command('quit')
    except (BrokenPipeError, ConnectionResetError, ChannelClosed) as error:
        # Poweroff after DONE can beat the reply.
        quit_error = error
    # A QMP acknowledgement does not imply that file-backed RAM has flushed.
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError('VM shutdown deadline exceeded')
    if process.wait(timeout=remaining):
        raise RuntimeError('VM did not exit cleanly') from quit_error


@contextmanager
def _machine(base, directory, deadline, restore, *, cow=False):
    control, monitor = socket.socketpair()
    serial, uart = socket.socketpair()
    with control, monitor, serial, uart:
        args = [*base, '-qmp', 'stdio', '-chardev', f'socket,id=tty,fd={uart.fileno()}',
                '-serial', 'chardev:tty']
        if restore:
            args.extend(['-S', '-incoming', 'defer'])
        if cow:
            # Only the source writes the backing file. Restores map the same
            # file MAP_PRIVATE; rom=off allows guest writes to private pages.
            options = 'share=off,readonly=on,rom=off' if restore else 'share=on'
            args[args.index('virt')] = 'virt,memory-backend=mem'
            args.extend(['-object', 'memory-backend-file,id=mem,size=256M,mem-path=ram,' + options])
        with _launch(args, directory, monitor, uart) as process:
            monitor.close()
            uart.close()
            qmp = Monitor(Channel(control, deadline))
            qmp.pid = process.pid
            if cow:
                qmp.command('migrate-set-capabilities', capabilities=[
                    {'capability': 'x-ignore-shared', 'state': True}])
            if restore:
                qmp.command('migrate-incoming', uri='file:state')
                qmp.command('cont')
            yield qmp, Channel(serial, deadline)
            _shutdown(qmp, process, deadline)


class _Snapshot:
    def __init__(self, base, directory, cow, before, metrics):
        self.base = base
        self.directory = directory
        self.cow = cow
        self.before = before
        self.metrics = metrics
        self.active = True

    @contextmanager
    def restore(self, count=1, timeout=60):
        if not self.active or not 1 <= count <= 3 or not 0 < timeout <= 300:
            raise InvalidPlan('inactive checkpoint or invalid restore limits')
        deadline = time.monotonic() + timeout
        with ExitStack() as stack:
            yield [stack.enter_context(_machine(self.base, self.directory, deadline, True, cow=self.cow))
                   for _ in range(count)]


@contextmanager
def checkpoint(kernel, image, prefix, *, ready, split, accel='tcg', cow=False,
               timeout=60, measure=True):
    """Own a private, in-process-only snapshot. The source exits before yield."""
    if not 0 < timeout <= 300 or accel not in ('tcg', 'hvf') or type(cow) is not bool:
        raise InvalidPlan('invalid VM options')
    base = _command(kernel, image, accel)
    deadline = time.monotonic() + timeout
    metrics = {}
    with tempfile.TemporaryDirectory(prefix='tera-branch-') as tmp:
        directory = Path(tmp)
        start = time.monotonic_ns()
        with _machine(base, directory, deadline, False, cow=cow) as (qmp, console):
            console.through(ready)
            metrics['cold_ns'] = time.monotonic_ns() - start
            console.send(prefix)
            before = console.through(split)
            if measure:
                rss = subprocess.check_output(['ps', '-o', 'rss=', '-p', str(qmp.pid)], timeout=5)
                metrics['source_rss_bytes'] = int(rss) * 1024
            start = time.monotonic_ns()
            qmp.command('stop')
            qmp.command('migrate', uri='file:state')
        metrics['save_ns'] = time.monotonic_ns() - start
        state = (directory / 'state').stat()
        ram = (directory / 'ram').stat() if cow else None
        if not state.st_size or (ram and ram.st_size != 256 * 1024 * 1024):
            raise RuntimeError('incomplete checkpoint')
        metrics.update(state_bytes=state.st_size, ram_bytes=ram.st_size if ram else 0,
                       allocated_bytes=(state.st_blocks + (ram.st_blocks if ram else 0)) * 512)
        snapshot = _Snapshot(base, directory, cow, before, metrics)
        try:
            yield snapshot
        finally:
            snapshot.active = False


def branch(kernel, image, prefix, tails, *, ready, split, done, timeout=60,
           parallel=False, accel='tcg'):
    """Send prefix once, then each tail to a new VM from one paused state.

    The guest must wait for input after the ready and split lines. Console
    markers are exact byte lines without terminators. Return (prefix output,
    list of continuation outputs), excluding marker lines. Only use trusted,
    immutable boot files, a trusted QEMU and a private temporary filesystem.
    """
    if not 0 < timeout <= 300:
        raise InvalidPlan('timeout must be positive and at most 300 seconds')
    if not 2 <= len(tails) <= 8 or any(not isinstance(data, bytes) or len(data) > 4096
                                       for data in (prefix, *tails)):
        raise InvalidPlan('expected 2–8 branches and at most 4096 bytes per input')
    markers = (ready, split, done)
    if any(not isinstance(line, bytes) or not line or b'\n' in line or b'\r' in line
           for line in markers) or len(set(markers)) != 3:
        raise InvalidPlan('expected three distinct nonempty marker lines')
    if type(parallel) is not bool or (parallel and len(tails) > 3):
        raise InvalidPlan('parallel mode supports two or three branches')
    deadline = time.monotonic() + timeout
    with checkpoint(kernel, image, prefix, ready=ready, split=split, accel=accel,
                    timeout=timeout, cow=parallel, measure=False) as snap:
        results = []
        width = len(tails) if parallel else 1
        for offset in range(0, len(tails), width):
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError('VM branch deadline exceeded')
            with snap.restore(width, remaining) as machines:
                for (_, console), tail in zip(machines, tails[offset:offset + width], strict=True):
                    console.send(tail)
                results.extend(console.through(done) for _, console in machines)
        return snap.before, results


def _command(kernel, image, accel='tcg'):
    qemu = shutil.which('qemu-system-aarch64')
    if not qemu:
        raise FileNotFoundError('qemu-system-aarch64 is required')
    disk = {'driver': 'raw', 'node-name': 'root', 'read-only': True,
            'file': {'driver': 'file', 'filename': str(Path(image).resolve(strict=True))}}
    return [str(Path(qemu).resolve(strict=True)), '-no-user-config', '-nodefaults', '-display', 'none',
            '-nic', 'none', '-no-reboot', '-machine', 'virt', '-accel', accel,
            '-cpu', 'host' if accel == 'hvf' else 'cortex-a72', '-smp', '1', '-m', '256M',
            '-kernel', str(Path(kernel).resolve(strict=True)),
            '-blockdev', json.dumps(disk), '-device', 'virtio-blk-device,drive=root',
            '-append', 'console=ttyAMA0 root=/dev/vda rootfstype=iso9660 ro init=/init quiet panic=1']


def _plan(path):
    def unique(pairs):
        if len(dict(pairs)) != len(pairs):
            raise ValueError('duplicate key')
        return dict(pairs)

    with open(path, 'rb') as f:
        data = f.read(262145)
    if len(data) > 262144:
        raise ValueError('plan too large')
    p = json.loads(data.decode('utf-8'), object_pairs_hook=unique)
    if not isinstance(p, dict):
        raise ValueError('expected object')
    parallel, accel = p.pop('parallel', False), p.pop('accel', 'tcg')
    if p.keys() != {'prefix', 'tails', 'ready', 'split', 'done'}:
        raise ValueError('invalid fields')
    if not isinstance(p['tails'], list) or not 2 <= len(p['tails']) <= 8:
        raise ValueError('expected 2–8 tails')

    def encode(text):
        if not isinstance(text, str) or len(text.encode()) > 4096:
            raise ValueError('expected a bounded string')
        return text.encode()

    tails = [encode(s) for s in p.pop('tails')]
    return dict(tails=tails, parallel=parallel, accel=accel, **{k: encode(v) for k, v in p.items()})


def _summary(lines):
    # Length-prefix every line so an empty line differs from no output.
    digest = hashlib.sha256()
    for line in lines:
        digest.update(len(line).to_bytes(8, 'big'))
        digest.update(line)
    return dict(lines=len(lines), sha256=digest.hexdigest())


def compare(before, results):
    if not 2 <= len(results) <= 8:
        raise ValueError('expected two to eight branch results')
    reference = results[0]
    rows = []
    for index, lines in enumerate(results):
        different = None
        if lines != reference:
            different = next((i for i, (a, b) in enumerate(zip(reference, lines), 1) if a != b),
                             min(len(reference), len(lines)) + 1)
        rows.append(dict(index=index, first_difference=different, **_summary(lines)))
    same = all(r['first_difference'] is None for r in rows)
    return dict(status='same' if same else 'different', common=_summary(before), branches=rows)


def handle_cancellation():
    """Unwind the owning context on TERM/HUP in the standalone runners."""
    def interrupt(*_):
        raise KeyboardInterrupt

    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, interrupt)


def _run_cli(verb, success, trial):
    """The host owns cancellation and publishes only a complete trial verdict."""
    handle_cancellation()
    try:
        result = trial()
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError, KeyboardInterrupt) as error:
        if verb == 'vm-branch' and isinstance(error, InvalidPlan):
            print('terra vm-branch: invalid plan', file=sys.stderr)
            return 2
        print(f'terra {verb}:', type(error).__name__, file=sys.stderr)
        print(json.dumps(dict(status='incomplete')))
        return 125
    print(json.dumps(result))
    return 0 if result['status'] == success else 1


def main(kernel, image, path):
    def trial():
        try:
            plan = _plan(path)
        except (ValueError, RecursionError) as error:
            raise InvalidPlan from error
        before, results = branch(kernel, image, **plan)
        if len(results) != len(plan['tails']):
            raise ValueError('incomplete branch results')
        return compare(before, results)

    return _run_cli('vm-branch', 'same', trial)


if __name__ == '__main__' and sys.argv[0] != '-c':
    sys.exit(main(*sys.argv[1:]))
