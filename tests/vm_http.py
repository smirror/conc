"""Compare a pending loopback HTTP request in trusted offline VM restores."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from vm import REPO

sys.path.insert(0, str(REPO))
from tools.console_image import image


PROGRAM = r'''/bin/busybox ip link set lo up
code=0
/bin/terra wire pending || code=$?
echo "status=$code"'''

# Forward prepare immediately: the host waits for SPLIT before sending the case.
UNTRIGGERED = PROGRAM.replace('/bin/terra wire pending', r'''{
    IFS= read -r prefix
    printf '%s\n' "$prefix"
    IFS= read -r mode
    if [ "$mode" = unavailable ]; then mode=ok; fi
    printf '%s\n' "$mode"
} | /bin/terra wire pending''')

EXPECTED = [dict(case='ok', observed='200', result='updated', status=0, verdict='pass'),
            dict(case='unavailable', observed='503', result='retained', status=7, verdict='pass'),
            dict(case='disconnect', observed='eof', result='retained', status=8, verdict='pass')]


def change_line(pattern, replacement):
    # Stream the real guest output, including the exit code, without buffering SPLIT.
    return '{\n' + PROGRAM + r'''
} | while IFS= read -r line; do
    case "$line" in
        ''' + pattern + ') ' + replacement + r''' ;;
    esac
    printf '%s\n' "$line"
done'''


def verify(kernel, terra, guest):
    source = os.environ.get('TERA_BUSYBOX_APK')
    if not source:
        raise SystemExit('set TERA_BUSYBOX_APK to the local pinned BusyBox package')
    package = Path(source).read_bytes()

    def trial(program, code, branches=None):
        with tempfile.TemporaryDirectory(prefix='tera-http-') as tmp:
            root = Path(tmp)
            iso = image(root, program, package, terra=guest)
            result = subprocess.run([terra, 'vm-http', kernel, iso], cwd=root,
                                    env=dict(os.environ, TMPDIR=tmp), capture_output=True, timeout=85)
            assert not list(root.glob('tera-branch-*'))
            assert result.returncode == code, (result.returncode, result.stderr[-300:], result.stdout[-1500:])
            report = json.loads(result.stdout)
            if code == 125:
                assert report == {'status': 'incomplete'}, report
                return
            boot, token = report['boot_id'], report['connection']
            assert re.fullmatch('[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}', boot)
            assert re.fullmatch('[0-9a-f]{64}', token)
            assert report == dict(status='pass' if code == 0 else 'fail', boot_id=boot,
                                  connection=token, branches=branches), report

    trial(PROGRAM, 0, EXPECTED)

    def failed(**changes):
        return [EXPECTED[0], dict(EXPECTED[1], verdict='fail', **changes), EXPECTED[2]]

    # The requested fault never fires. Do not rewrite any guest evidence here.
    trial(UNTRIGGERED, 1, failed(observed='200', result='updated', status=0))
    trial(change_line('observed=503', 'line=observed=200'), 1, failed(observed='200'))
    trial(change_line('result=retained', 'line=result=updated'), 1,
          [EXPECTED[0], *(dict(row, result='updated', verdict='fail') for row in EXPECTED[1:])])
    trial(change_line('status=7', 'line=status=9'), 1, failed(status=9))

    for invalid in [change_line('pending=*', 'line=pending=bad'),
                    change_line('connection=*', 'line=connection=' + '0' * 64),
                    change_line('observed=503', 'line=observed=bad'),
                    change_line('result=retained', 'continue'),
                    change_line('status=8', 'line=status=bad'),
                    change_line('status=8', 'line=status=256'),
                    PROGRAM + '\necho 11111111-1111-4111-8111-111111111111; echo DONE; exec /bin/busybox poweroff -f',
                    PROGRAM + '\n[ "$code" != 8 ] || exec /bin/busybox poweroff -f']:
        trial(invalid, 125)
    print('terra vm-http: PASS; 200/503/EOF, untriggered fault and incomplete evidence refused, cleanup OK')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('assertions required')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kernel', type=Path, default='/Applications/Docker.app/Contents/Resources/linuxkit/kernel')
    parser.add_argument('--terra', '--tera', type=Path, required=True)
    parser.add_argument('--guest', type=Path, required=True)
    options = parser.parse_args()
    verify(options.kernel.resolve(strict=True), options.terra.resolve(strict=True), options.guest.resolve(strict=True))
