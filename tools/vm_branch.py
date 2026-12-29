"""Branch trusted Linux console workloads at a line boundary (QEMU 11, arm64).

No writable disk, NIC, host share or external checkpoint input. The entire guest, not
one process, is restored. The caller owns the private console output.
"""
from contextlib import contextmanager
import json
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import time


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
def _machine(base, directory, deadline, restore):
    control, monitor = socket.socketpair()
    serial, uart = socket.socketpair()
    with control, monitor, serial, uart:
        args = [*base, '-qmp', 'stdio', '-chardev', f'socket,id=tty,fd={uart.fileno()}',
                '-serial', 'chardev:tty']
        if restore:
            args.extend(['-S', '-incoming', 'defer'])
        with subprocess.Popen(args, cwd=directory, stdin=monitor, stdout=monitor,
                              pass_fds=(uart.fileno(),)) as process:
            monitor.close()
            uart.close()
            try:
                qmp = Monitor(Channel(control, deadline))
                if restore:
                    qmp.command('migrate-incoming', uri='file:state')
                    qmp.command('cont')
                yield qmp, Channel(serial, deadline)
                quit_error = None
                try:
                    qmp.command('quit')
                except (BrokenPipeError, ConnectionResetError, ChannelClosed) as error:
                    # Poweroff after DONE can beat the reply. Keep the transport
                    # error for diagnosis if the exit status also indicates failure.
                    quit_error = error
                if process.wait(timeout=5):
                    raise RuntimeError('VM did not exit cleanly') from quit_error
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait()


def branch(kernel, image, prefix, tails, *, ready, split, done, timeout=60):
    """Send prefix once, then each tail to a new VM from one paused state.

    The guest must wait for input after the ready and split lines. Console
    markers are exact byte lines without terminators. Return (prefix output,
    list of continuation outputs), excluding marker lines. Only use trusted,
    immutable boot files, a trusted QEMU and a private temporary filesystem.
    """
    if not 0 < timeout <= 300:
        raise ValueError('timeout must be positive and at most 300 seconds')
    if not 2 <= len(tails) <= 8 or any(not isinstance(data, bytes) or len(data) > 4096
                                       for data in (prefix, *tails)):
        raise ValueError('expected 2–8 branches and at most 4096 bytes per input')
    markers = (ready, split, done)
    if any(not isinstance(line, bytes) or not line or b'\n' in line or b'\r' in line
           for line in markers) or len(set(markers)) != 3:
        raise ValueError('expected three distinct nonempty marker lines')
    base = _command(kernel, image)
    deadline = time.monotonic() + timeout
    with tempfile.TemporaryDirectory(prefix='tera-branch-') as directory:
        with _machine(base, directory, deadline, False) as (qmp, console):
            console.through(ready)
            console.send(prefix)
            before = console.through(split)
            qmp.command('stop')
            qmp.command('migrate', uri='file:state')
        # The source process is gone. No boot or prefix input is sent again.
        results = []
        for tail in tails:
            with _machine(base, directory, deadline, True) as (_, console):
                console.send(tail)
                results.append(console.through(done))
    return before, results


def _command(kernel, image):
    qemu = shutil.which('qemu-system-aarch64')
    if not qemu:
        raise FileNotFoundError('qemu-system-aarch64 is required')
    disk = {'driver': 'raw', 'node-name': 'root', 'read-only': True,
            'file': {'driver': 'file', 'filename': str(Path(image).resolve(strict=True))}}
    return [str(Path(qemu).resolve(strict=True)), '-no-user-config', '-nodefaults', '-display', 'none',
            '-nic', 'none', '-no-reboot', '-machine', 'virt', '-accel', 'tcg',
            '-cpu', 'cortex-a72', '-smp', '1', '-m', '256M',
            '-kernel', str(Path(kernel).resolve(strict=True)),
            '-blockdev', json.dumps(disk), '-device', 'virtio-blk-device,drive=root',
            '-append', 'console=ttyAMA0 root=/dev/vda rootfstype=iso9660 ro init=/init quiet panic=1']
