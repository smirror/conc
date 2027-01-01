"""Exercise terra vm-faults against synthetic offline BusyBox guests."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

from vm_branch import make_image


PROGRAM = r'''IFS= read -r request
[ "$request" = prepare ] || exec /bin/busybox poweroff -f
/bin/busybox mkdir /dev/work
/bin/busybox mount -t tmpfs -o size=256k tmpfs /dev/work
echo original >/dev/work/data
echo updated >/dev/tera-input
printf 'initial='
/bin/busybox cat /dev/work/data
echo SPLIT
IFS= read -r mode
case "$mode" in
    normal) : ;;
    full) /bin/busybox dd if=/dev/zero of=/dev/work/fill bs=4096 count=65 2>/dev/null || : ;;
    readonly) /bin/busybox mount -t tmpfs -o remount,ro tmpfs /dev/work ;;
    *) exec /bin/busybox poweroff -f ;;
esac
echo "case=$mode"
printf 'before='
/bin/busybox cat /dev/work/data
probe=0
/bin/busybox cp /dev/tera-input /dev/work/probe 2>/dev/check || probe=$?
printf 'probe=%s:%s\n' "$probe" "$(/bin/busybox cat /dev/check)"
status=0
/bin/busybox sh -ec '
    if /bin/busybox cp /dev/tera-input /dev/work/new; then
        /bin/busybox mv /dev/work/new /dev/work/data
        echo saved
    else
        /bin/busybox cat /dev/work/data
        exit 7
    fi
' >/dev/output 2>/dev/error || status=$?
printf 'stdout='
/bin/busybox cat /dev/output
echo "status=$status"
printf 'stderr=%s\n' "$(/bin/busybox cat /dev/error)"
printf 'after='
/bin/busybox cat /dev/work/data'''


def verify(kernel, terra):
    if not os.environ.get('TERA_BUSYBOX_APK'):
        raise SystemExit('set TERA_BUSYBOX_APK to the local pinned BusyBox package')

    def trial(program, code):
        with tempfile.TemporaryDirectory(prefix='tera-faults-') as tmp:
            root = Path(tmp)
            image = make_image(root, program)
            result = subprocess.run([terra, 'vm-faults', kernel, image], cwd=root,
                                    env=dict(os.environ, TMPDIR=tmp), capture_output=True, timeout=85)
            assert result.returncode == code, (result.returncode, result.stderr[-300:], result.stdout[-1500:])
            assert not list(root.glob('tera-branch-*'))
            return json.loads(result.stdout)

    report = trial(PROGRAM, 0)
    boot = report['boot_id']
    assert re.fullmatch('[0-9a-f-]{36}', boot)
    assert report['status'] == 'pass' and report['initial'] == 'original'
    expected = [('normal', None, 0, 'saved', 0, 'updated'),
                ('full', 'ENOSPC', 1, 'original', 7, 'original'),
                ('readonly', 'EROFS', 1, 'original', 7, 'original')]
    for row, (mode, error, probe, output, status, after) in zip(report['branches'], expected, strict=True):
        assert row == dict(case=mode, boot_id=boot, expected_errno=error, verdict='pass',
                           before='original', after=after, probe=dict(status=probe, errno=error),
                           app=dict(stdout=output, status=status, errno=error))

    # Keep the requested labels but apply a different real fault. Also change
    # only one piece of application evidence at a time in otherwise valid VMs.
    wrong = PROGRAM.replace('full)', 'unused)').replace('readonly)', 'full|readonly)')
    rows = trial(wrong, 1)['branches']
    assert [r['verdict'] for r in rows] == ['pass', 'fail', 'pass']
    assert rows[1]['probe']['errno'] == rows[1]['app']['errno'] == 'EROFS'
    for old, new in [('exit 7', 'exit 8'), ('echo saved', 'echo original'),
                     ('echo saved', 'echo original >/dev/work/data; echo saved')]:
        rows = trial(PROGRAM.replace(old, new), 1)['branches']
        assert [r['verdict'] for r in rows] == (['pass', 'fail', 'fail'] if old == 'exit 7'
                                                else ['fail', 'pass', 'pass'])

    for invalid in [PROGRAM.replace('$(/bin/busybox cat /dev/check)', 'unknown'),
                    PROGRAM.replace('echo "status=$status"', ''),
                    PROGRAM.replace('echo "status=$status"', 'echo status=256'),
                    PROGRAM.replace('full)', 'unused-full)'),
                    PROGRAM.replace('echo "case=$mode"', 'echo case=unknown'),
                    PROGRAM + '\necho 11111111-1111-4111-8111-111111111111; echo DONE; exec /bin/busybox poweroff -f',
                    PROGRAM + '\n[ "$mode" != readonly ] || exec /bin/busybox poweroff -f']:
        incomplete = trial(invalid, 125)
        assert incomplete == {'status': 'incomplete'}
    print('terra vm-faults: PASS; normal/ENOSPC/EROFS, wrong and incomplete evidence refused, cleanup OK')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('assertions required')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kernel', type=Path, default='/Applications/Docker.app/Contents/Resources/linuxkit/kernel')
    parser.add_argument('--terra', '--tera', type=Path, required=True)
    options = parser.parse_args()
    verify(options.kernel.resolve(strict=True), options.terra.resolve(strict=True))
