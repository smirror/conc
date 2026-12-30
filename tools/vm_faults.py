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


def _exit_status(line):
    if not re.fullmatch('status=(0|[1-9][0-9]{0,2})', line):
        raise ValueError('invalid shell status')
    code = int(line.removeprefix('status='))
    if code > 255:
        raise ValueError('invalid shell status')
    return code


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
                not error.startswith('stderr=')):
            raise ValueError('invalid save record')
        check = re.fullmatch(r'probe=([01]):(.*)', probe)
        if not check:
            raise ValueError('invalid probe')
        probe_status = int(check[1])
        observed = _fault_errno(check[2])
        app_errno = _fault_errno(error.removeprefix('stderr='))
        stdout = output.removeprefix('stdout=')
        code = _exit_status(status)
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


_HTTP = {'ok': ('200', 'updated', 0), 'unavailable': ('503', 'retained', 7),
         'disconnect': ('eof', 'retained', 8)}


def _http_report(before, results):
    boot, pending = (line.decode('ascii') for line in before)
    if not re.fullmatch('[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}', boot):
        raise ValueError('missing boot identity')
    if not re.fullmatch('pending=[0-9a-f]{64}', pending):
        raise ValueError('missing pending connection')
    token = pending.removeprefix('pending=')
    rows = []
    for (case, expected), lines in zip(_HTTP.items(), results, strict=True):
        identity, response, outcome, status, end = (line.decode('ascii') for line in lines)
        if identity != 'connection=' + token or end != boot:
            raise ValueError('different boot or TCP connection')
        if (response not in ('observed=200', 'observed=503', 'observed=eof')
                or outcome not in ('result=updated', 'result=retained')):
            raise ValueError('invalid client evidence')
        actual = (response.removeprefix('observed='), outcome.removeprefix('result='), _exit_status(status))
        rows.append(dict(case=case, observed=actual[0], result=actual[1], status=actual[2],
                         verdict='pass' if actual == expected else 'fail'))
    return dict(status='pass' if all(row['verdict'] == 'pass' for row in rows) else 'fail',
                boot_id=boot, connection=token, branches=rows)


def dispatch(verb, kernel, image, *args):
    if verb == 'vm-branch':
        return main(kernel, image, *args)
    cases, report = (_HTTP, _http_report) if verb == 'vm-http' else (_FAULT_CASES, _fault_report)
    run = globals().get('branch')
    if run is None:
        from tools.vm_branch import branch as run

    def interrupt(*_):
        raise KeyboardInterrupt

    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, interrupt)
    try:
        tails = [(case + '\n').encode() for case in cases]
        result = report(*run(kernel, image, b'prepare\n', tails, ready=b'READY',
                             split=b'SPLIT', done=b'DONE', parallel=True))
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError, KeyboardInterrupt) as error:
        print(f'tera {verb}:', type(error).__name__, file=sys.stderr)
        print(json.dumps(dict(status='incomplete')))
        return 125
    print(json.dumps(result))
    return 0 if result['status'] == 'pass' else 1
