"""VM の保存・復元時間と、並行する 2 分岐の書き込み前後のメモリを測る。"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
from statistics import median
import subprocess
import tempfile
from time import monotonic_ns

from vm_branch import make_image
from tools.vm_branch import checkpoint, handle_cancellation


METHODS = ('tcg-full', 'tcg-cow', 'hvf-full', 'hvf-cow')
MIB = 1024 * 1024
PROGRAM = r'''b=/bin/busybox
file=/dev/data
read -r start
[ "$start" = fill ]
$b dd if=/dev/zero bs=1M count=12 2>/dev/null | $b tr '\000' A >"$file"
echo SPLIT
read -r probe
[ "$probe" = ping ]
$b cat /proc/sys/kernel/random/boot_id
$b sha256sum "$file"
read -r value
$b dd if=/dev/zero bs=1M count=6 2>/dev/null | $b tr '\000' "$value" | \
    $b dd of="$file" bs=64k conv=notrunc 2>/dev/null
echo WROTE
read -r check
$b sha256sum "$file"
read -r hold'''


def checksum(value):
    digest = hashlib.sha256(value * (6 * MIB))
    digest.update(b'A' * (6 * MIB))
    return digest.hexdigest().encode() + b'  /dev/data'


ORIGINAL = checksum(b'A')
WRITES = [(value, checksum(value)) for value in (b'B', b'C')]


def output(*args):
    return subprocess.run(args, capture_output=True, text=True, check=True, timeout=10).stdout


def sample(pid, ram):
    rss = int(output('ps', '-o', 'rss=', '-p', str(pid))) * 1024
    if rss <= 0:
        raise RuntimeError('RSS を取得できない')
    result = dict(rss_bytes=rss)
    if ram is None:
        return result
    report = output('vmmap', '-resident', '-pages', str(pid))
    suffix = ' ' + str(ram.resolve())
    rows = [line for line in report.splitlines() if line.rstrip().endswith(suffix)]
    if len(rows) != 1 or 'SM=COW ' not in rows[0]:
        raise RuntimeError('RAM の COW マッピングを特定できない')
    region = re.search(r'([0-9a-f]+)-([0-9a-f]+)\s+\[([^]]+)\]', rows[0], re.I)
    if not region or int(region[2], 16) - int(region[1], 16) != ram.stat().st_size:
        raise RuntimeError('RAM のマッピング範囲が一致しない')
    # -pages: 仮想・常駐・dirty・swap の順。単位不明の値は推測しない。
    virtual, resident, dirty, _ = map(int, region[3].split())
    page = os.sysconf('SC_PAGE_SIZE')
    if virtual * page != ram.stat().st_size or not 0 <= resident <= virtual or not 0 <= dirty <= virtual:
        raise RuntimeError('RAM のページ数が不正')
    result.update(ram_resident_bytes=resident * page, ram_dirty_bytes=dirty * page)
    return result


def expect(console, expected):
    if console.line() != expected:
        raise RuntimeError('復元したゲストの応答が一致しない')


def resume(machines, boot, start):
    for _, console in machines:
        console.send(b'ping\n')
    for _, console in machines:
        expect(console, boot)
    elapsed = monotonic_ns() - start
    for _, console in machines:
        expect(console, ORIGINAL)
    return elapsed


def ram_hash(ram):
    with ram.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').digest()


def trial(kernel, image, method):
    accel, mode = method.split('-')
    with checkpoint(kernel, image, b'fill\n', ready=b'READY', split=b'SPLIT',
                    accel=accel, cow=mode == 'cow', timeout=60) as snap:
        boot, = snap.before
        if not re.fullmatch(rb'[0-9a-f-]{36}', boot):
            raise RuntimeError('起動 ID が不正')
        fields = ('cold_ns', 'save_ns', 'state_bytes', 'ram_bytes', 'allocated_bytes', 'source_rss_bytes')
        metrics = {key: snap.metrics[key] for key in fields}
        if any(value <= 0 for key, value in metrics.items() if key != 'ram_bytes'):
            raise RuntimeError('保存時の計測値が不正')
        ram = snap.directory / 'ram' if mode == 'cow' else None
        if metrics['ram_bytes'] != (ram.stat().st_size if ram else 0):
            raise RuntimeError('RAM の保存サイズが一致しない')
        state = snap.directory / 'state'
        files = [state, ram] if ram else [state]
        original = [ram_hash(path) for path in files]
        start = monotonic_ns()
        with snap.restore(count=2, timeout=60) as machines:
            if len({qmp.pid for qmp, _ in machines}) != 2:
                raise RuntimeError('独立した 2 分岐が必要')
            metrics['pair_resume_ns'] = resume(machines, boot, start)
            metrics['pair_read_ns'] = monotonic_ns() - start
            before = [sample(qmp.pid, ram) for qmp, _ in machines]
            write = monotonic_ns()
            for (_, console), (value, _) in zip(machines, WRITES, strict=True):
                console.send(value + b'\n')
            for _, console in machines:
                expect(console, b'WROTE')
            # 両方の上書き完了後に読み直し、最後の書き手による混入も検出する。
            for _, console in machines:
                console.send(b'check\n')
            for (_, console), (_, expected) in zip(machines, WRITES, strict=True):
                expect(console, expected)
            metrics['pair_write_verify_ns'] = monotonic_ns() - write
            for i, (qmp, _) in enumerate(machines):
                after = sample(qmp.pid, ram)
                for key, value in before[i].items():
                    metrics[f'vm{i}_before_{key}'] = value
                    metrics[f'vm{i}_after_{key}'] = after[key]
                    metrics[f'vm{i}_delta_{key}'] = after[key] - value
            metrics['pair_elapsed_ns'] = monotonic_ns() - start
        if ram:
            for i in range(2):
                clean = metrics[f'vm{i}_before_ram_resident_bytes'] - metrics[f'vm{i}_before_ram_dirty_bytes']
                observed = clean >= 6 * MIB and metrics[f'vm{i}_delta_ram_dirty_bytes'] >= 6 * MIB
                metrics[f'vm{i}_cow_observed'] = int(observed)
                if not observed and accel == 'tcg':
                    raise RuntimeError('TCG の共有マッピングと書き込み時の複製を確認できない')
        if [ram_hash(path) for path in files] != original:
            raise RuntimeError('保存状態が変化した')
        start = monotonic_ns()
        with snap.restore(count=1, timeout=60) as machines:
            if len(machines) != 1:
                raise RuntimeError('単独復元が必要')
            metrics['resume_ns'] = resume(machines, boot, start)
        if [ram_hash(path) for path in files] != original:
            raise RuntimeError('再復元で保存状態が変化した')
        return metrics


def aggregate(rows):
    result = {}
    for key in rows[0]:
        values = [row[key] for row in rows]
        result[key] = dict(min=min(values), median=median(values), max=max(values))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kernel', default='/Applications/Docker.app/Contents/Resources/linuxkit/kernel')
    parser.add_argument('--rounds', type=int, default=3)
    parser.add_argument('--method', choices=METHODS)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error('--rounds は正の整数')
    if not os.environ.get('TERA_BUSYBOX_APK'):
        parser.error('TERA_BUSYBOX_APK に取得済みの APK を指定してください')
    version = re.search(r'QEMU emulator version ([\d.]+)', output('qemu-system-aarch64', '--version'))
    if not version:
        raise RuntimeError('QEMU の版を取得できない')
    environment = dict(macos=platform.mac_ver()[0], arch=platform.machine(),
                       page_bytes=os.sysconf('SC_PAGE_SIZE'), qemu=version[1])
    methods = (args.method,) if args.method else METHODS
    rows = {method: [] for method in methods}
    with tempfile.TemporaryDirectory(prefix='tera-bench-') as tmp:
        image = make_image(Path(tmp), PROGRAM)
        for i in range(args.rounds):
            for method in (reversed(methods) if i % 2 else methods):
                rows[method].append(trial(args.kernel, image, method))
    evidence = {method: ('observed' if all(row[f'vm{i}_cow_observed'] for row in trials for i in range(2))
                         else 'inconclusive') for method, trials in rows.items() if method.endswith('-cow')}
    print(json.dumps(dict(environment=environment, rounds=args.rounds, parallel=2, cow_evidence=evidence,
                          methods={key: aggregate(value) for key, value in rows.items()})))


if __name__ == '__main__':
    handle_cancellation()
    try:
        main()
    except (Exception, KeyboardInterrupt) as error:
        raise SystemExit(f'VM 計測未完了: {type(error).__name__}') from None
