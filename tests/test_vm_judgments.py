"""Exercise VM command verdicts with synthetic console evidence only."""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
import unittest
from unittest.mock import mock_open, patch

from tools import vm_branch, vm_faults


BOOT = b'11111111-1111-4111-8111-111111111111'
TOKEN = b'a' * 64
FULL = b'cp: write error: No space left on device'
READONLY = b'cp: new: Read-only file system'


class VMJudgments(unittest.TestCase):
    def check_command(self, command, args, evidence, code, status):
        out = StringIO()
        with patch.object(vm_branch, 'branch') as run, patch('signal.signal'), \
                redirect_stdout(out), redirect_stderr(StringIO()):
            if isinstance(evidence, Exception):
                run.side_effect = evidence
            else:
                run.return_value = evidence
            self.assertEqual(command(*args), code)
        report = json.loads(out.getvalue())
        self.assertEqual(report['status'], status)
        if code == 125:
            self.assertEqual(report, {'status': 'incomplete'})
        return report.get('branches')

    def check_malformed_boot(self, results, check):
        # All IDs agree: only the UUID validation can reject this evidence.
        for row in results:
            row[-1] = b'invalid'
        check(125, 'incomplete', b'invalid')
        for row in results:
            row[-1] = BOOT

    def test_save(self):
        results = [
            [b'case=normal', b'before=original', b'probe=0:', b'stdout=saved',
             b'status=0', b'stderr=', b'after=updated', BOOT],
            [b'case=full', b'before=original', b'probe=1:' + FULL, b'stdout=original',
             b'status=7', b'stderr=' + FULL, b'after=original', BOOT],
            [b'case=readonly', b'before=original', b'probe=1:' + READONLY, b'stdout=original',
             b'status=7', b'stderr=' + READONLY, b'after=original', BOOT],
        ]

        def check(code, status, boot=BOOT):
            return self.check_command(vm_faults.dispatch, ('vm-faults', '', ''),
                                      ([boot, b'initial=original'], results), code, status)

        rows = check(0, 'pass')
        self.assertEqual([r['app']['errno'] for r in rows], [None, 'ENOSPC', 'EROFS'])
        self.check_malformed_boot(results, check)
        results[1][5] = b'stderr=' + READONLY
        rows = check(1, 'fail')
        self.assertEqual([r['verdict'] for r in rows], ['pass', 'fail', 'pass'])
        self.assertEqual(rows[1]['probe']['errno'], 'ENOSPC')
        self.assertEqual(rows[1]['app']['errno'], 'EROFS')
        results[1][5] = b'stderr=unknown'
        check(125, 'incomplete')
        results[1][5] = b'stderr=' + FULL
        results.pop()
        check(125, 'incomplete')

    def test_http(self):
        connection = b'connection=' + TOKEN
        results = [
            [connection, b'observed=200', b'result=updated', b'status=0', BOOT],
            [connection, b'observed=503', b'result=retained', b'status=7', BOOT],
            [connection, b'observed=eof', b'result=retained', b'status=8', BOOT],
        ]

        def check(code, status, boot=BOOT):
            return self.check_command(vm_faults.dispatch, ('vm-http', '', ''),
                                      ([boot, b'pending=' + TOKEN], results), code, status)

        rows = check(0, 'pass')
        self.assertEqual([r['observed'] for r in rows], ['200', '503', 'eof'])
        self.check_malformed_boot(results, check)
        results[2][3] = b'status=7'
        rows = check(1, 'fail')
        self.assertEqual([r['verdict'] for r in rows], ['pass', 'pass', 'fail'])
        self.assertEqual(rows[2]['status'], 7)
        results[2][3] = b'status=256'
        check(125, 'incomplete')
        results[2][3] = b'status=8'
        results[2][0] = b'connection=' + b'b' * 64
        check(125, 'incomplete')

    def test_compare_rejects_invalid_branch_count(self):
        for count in (0, 1, 9):
            with self.subTest(count=count), self.assertRaises(ValueError):
                vm_branch.compare([], [[] for _ in range(count)])

    def test_branch(self):
        plan = dict(prefix='prepare', tails=['a', 'b'], ready='READY', split='SPLIT', done='DONE')

        def check(evidence, code, status):
            with patch('builtins.open', mock_open(read_data=json.dumps(plan).encode())):
                return self.check_command(vm_branch.main, ('', '', 'plan'), evidence, code, status)

        rows = check(([], [[], []]), 0, 'same')
        self.assertEqual([r['first_difference'] for r in rows], [None, None])
        rows = check(([], [[], [b'']]), 1, 'different')
        self.assertEqual(rows[1]['first_difference'], 1)
        self.assertNotEqual(rows[0]['sha256'], rows[1]['sha256'])
        check(vm_branch.ChannelClosed(), 125, 'incomplete')
        plan['tails'].append('c')
        check(([], [[], []]), 125, 'incomplete')
