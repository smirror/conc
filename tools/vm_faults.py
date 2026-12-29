"""Fixed offline Linux save trials, embedded after vm_branch.py."""
import json
import re
import signal
import subprocess
import sys


_FAULT_CASES = {'normal': None, 'full': 'ENOSPC', 'readonly': 'EROFS'}


def _fault_errno(line):
    # Interpret the pinned BusyBox/musl diagnostic, not the requested mode.
    if not line:
        return None
    for message, name in [('No space left on device', 'ENOSPC'),
                          ('Read-only file system', 'EROFS')]:
        if re.fullmatch(r'cp: [ -~]{1,128}: ' + message, line):
            return name
    raise ValueError('unknown write diagnostic')


def _fault_report(before, results):
    boot, initial = (line.decode('ascii') for line in before)
    if not re.fullmatch('[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}', boot):
        raise ValueError('invalid boot ID')
    if initial != 'initial=original':
        raise ValueError('missing initial state')
    rows = []
    for (case, expected), lines in zip(_FAULT_CASES.items(), results, strict=True):
        mode, prior, probe, output, status, error, final, end = (line.decode('ascii') for line in lines)
        if (mode != 'case=' + case or end != boot or
                not re.fullmatch('before=(original|updated)', prior) or
                not re.fullmatch('after=(original|updated)', final) or
                not re.fullmatch('stdout=(saved|original)', output) or
                not re.fullmatch('status=[0-9]{1,3}', status) or not error.startswith('stderr=')):
            raise ValueError('invalid save record')
        check = re.fullmatch(r'probe=([01]):(.*)', probe)
        if not check:
            raise ValueError('invalid probe')
        probe_status = int(check[1])
        observed = _fault_errno(check[2])
        app_errno = _fault_errno(error.removeprefix('stderr='))
        stdout = output.removeprefix('stdout=')
        code = int(status.removeprefix('status='))
        if code > 255 or status != f'status={code}':
            raise ValueError('invalid shell status')
        after = final.removeprefix('after=')
        passed = (prior == 'before=original' and observed == app_errno == expected and
                  probe_status == int(expected is not None) and
                  (stdout, code, after) == (('original', 7, 'original') if expected else ('saved', 0, 'updated')))
        rows.append(dict(case=case, boot_id=end, expected_errno=expected,
                         probe=dict(status=probe_status, errno=observed),
                         app=dict(stdout=stdout, status=code, errno=app_errno),
                         before=prior.removeprefix('before='), after=after,
                         verdict='pass' if passed else 'fail'))
    return dict(status='pass' if all(row['verdict'] == 'pass' for row in rows) else 'fail',
                boot_id=boot, initial='original', branches=rows)


def fault_main(kernel, image):
    run = globals().get('branch')
    if run is None:
        from tools.vm_branch import branch as run

    def interrupt(*_):
        raise KeyboardInterrupt

    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, interrupt)
    try:
        tails = [(case + '\n').encode() for case in _FAULT_CASES]
        result = _fault_report(*run(kernel, image, b'prepare\n', tails, ready=b'READY',
                                    split=b'SPLIT', done=b'DONE', parallel=True))
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError, KeyboardInterrupt) as error:
        print('tera vm-faults:', type(error).__name__, file=sys.stderr)
        print(json.dumps(dict(status='incomplete')))
        return 125
    print(json.dumps(result))
    return 0 if result['status'] == 'pass' else 1
