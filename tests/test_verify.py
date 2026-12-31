"""Use tiny local commands instead of compiling or booting a VM."""
import fcntl
import json
import os
from pathlib import Path
import tempfile
import time
import unittest
from unittest.mock import patch

from tools import verify


class Summary(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        # The probe reports its physical cwd even when TMPDIR is a symlink.
        self.root = Path(tmp.name).resolve()
        (self.root / 'tools').mkdir()
        self.runner = self.root / 'tools/verify.py'
        self.runner.write_bytes(Path(verify.__file__).read_bytes())
        self.logs = self.root / 'private'
        self.logs.mkdir()
        (self.root / 'probe.py').write_text(
            'import sys\nprint("fixture-body", __file__)\n'
            'print("example-secret", file=sys.stderr)\nsys.exit(int(sys.argv[1]))\n')

    def run_checks(self, full, code=0, version='1.2.3'):
        host = {'probe': f'python3 -B probe.py {code}'}
        extra = {'extra': 'python3 -B probe.py 0'}
        with patch.object(verify, 'stages', return_value={'host': host, 'linux-vm': extra}), \
             patch('platform.system', return_value='Darwin'), patch('platform.machine', return_value='arm64'), \
             patch.object(verify, 'versions', return_value={'cargo': version}):
            report = verify.verify('a' * 40, self.root, self.logs, full)
        self.assertEqual(report['sha'], 'a' * 40)
        self.assertEqual(report['tools']['cargo'], version)
        public = json.dumps(report)
        private = (self.logs / 'probe.log').read_text()
        for marker in (str(self.root), 'fixture-body', 'example-secret'):
            self.assertIn(marker, private)
            self.assertNotIn(marker, public)
        return report

    def test_uncommitted_runner_cannot_drop_a_required_check(self):
        modified = self.root / 'modified.py'
        modified.write_bytes(self.runner.read_bytes() + b'\nFULL.clear()\n')
        with patch.object(verify, '__file__', str(modified)), patch.object(verify, 'check') as check:
            with self.assertRaisesRegex(SystemExit, 'differs from the commit'):
                verify.verify('a' * 40, self.root, self.logs, True)
            check.assert_not_called()

    def test_success(self):
        report = self.run_checks(True)
        self.assertEqual(report['status'], 'passed')
        self.assertEqual([(c['status'], c['exit']) for c in report['checks']],
                         [('passed', 0), ('passed', 0)])

    def test_full_scope_lists_separate_gates(self):
        with patch.object(verify, 'versions', return_value={'cargo': '1.89'}), \
             patch.object(verify, 'check', return_value={'status': 'passed', 'exit': 0}), \
             patch('platform.system', return_value='Darwin'), patch('platform.machine', return_value='arm64'), \
             patch('shutil.which', return_value=None):
            report = verify.verify('b' * 40, self.root, self.logs, True)
        self.assertEqual((report['executed'], report['complete'], report['status']), ('passed', False, 'incomplete'))
        checks = {row['name']: row for row in report['checks']}
        self.assertEqual(checks['isolate']['status'], 'passed')
        for name in ('branch', 'sqlite', 'faults', 'http'):
            self.assertEqual(checks[name]['status'], 'unsupported')
            self.assertIn('qemu-system', checks[name]['reason'])
        self.assertIn('--skip-branch-benchmark', checks['vm']['command'].split())
        self.assertIn('branches', checks['vm']['command'].split())
        self.assertNotIn('--skip-branch-benchmark', checks['branch-performance']['command'].split())
        for name in ('branch-performance', 'performance', 'agent-trials', 'git-trials'):
            self.assertEqual(checks[name]['status'], 'skipped')
            self.assertIsNone(checks[name]['exit'])
            self.assertIn('permission', checks[name]['reason'])

    def test_requested_checks_need_their_inputs(self):
        with patch.dict(os.environ, {}, clear=True), patch('shutil.which', return_value='qemu'), \
             patch('platform.system', return_value='Darwin'), patch('platform.machine', return_value='arm64'):
            for stage, name, required in [('model', 'agent-trials', 'TERA_MODEL'),
                                          ('performance', 'performance', 'TERA_BUSYBOX_APK')]:
                status, reason = verify.unavailable(stage, name, True, True, True)
                self.assertEqual(status, 'skipped')
                self.assertIn(required, reason)
            with patch.dict(os.environ, TERA_MODEL='local', TERA_BUSYBOX_APK='local'):
                for stage, commands in verify.stages().items():
                    for name in commands:
                        self.assertIsNone(verify.unavailable(stage, name, True, True, True))

    def test_unsupported_host_does_not_start_guests(self):
        with patch('platform.system', return_value='Linux'):
            self.assertEqual(verify.unavailable('linux-vm', 'vm', True, False, False)[0], 'unsupported')

    def test_cancelled_command_is_not_a_failure_or_a_pass(self):
        report = self.run_checks(True, 130)
        self.assertEqual((report['executed'], report['complete'], report['status']),
                         ('cancelled', False, 'incomplete'))
        self.assertEqual(report['checks'][0]['reason'], 'interrupted')
        self.assertEqual(report['checks'][1]['status'], 'passed')

    def test_interrupted_driver_without_descendants_records_its_exit(self):
        # On macOS the final group signal can return EPERM for a lone zombie.
        (self.root / 'driver.py').write_text(
            'from pathlib import Path\nimport time\nPath("ready").touch()\ntime.sleep(10)\n')
        result = verify.check('python3 -B driver.py', self.root, self.logs / 'driver.log',
                              (self.root / 'ready').exists)
        self.assertEqual(result['status'], 'cancelled')
        self.assertIsNotNone(result['exit'])
        self.assertNotEqual(result['exit'], 0)

    def test_interrupt_ends_a_running_command_and_skips_the_rest(self):
        marker = self.root / 'started'
        (self.root / 'wait.py').write_text('''
import fcntl, os, signal, time
from pathlib import Path
if os.fork() == 0:
    signal.signal(signal.SIGINT, signal.SIG_IGN)
    lock = open('writer', 'x')
    fcntl.flock(lock, fcntl.LOCK_EX)
    Path('started').touch()
time.sleep(10)
''')
        commands = {'host': {'wait': 'python3 -B wait.py', 'later': 'python3 -B probe.py 0'}}
        with patch.object(verify, 'versions', return_value={}), patch.object(verify, 'stages', return_value=commands):
            report = verify.verify('a' * 40, self.root, self.logs, True, cancelled=marker.exists)
        first, later = report['checks']
        self.assertEqual(first['status'], 'cancelled')
        self.assertNotEqual(first['exit'], 0)
        # The writer must release its lock even if init hasn't reaped it yet.
        deadline = time.monotonic() + 2
        with (self.root / 'writer').open() as lock:
            while True:
                try:
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    if time.monotonic() >= deadline:
                        self.fail('descendant survived cancellation')
                    time.sleep(0.02)
        self.assertEqual(later['status'], 'skipped')
        self.assertFalse((self.logs / 'later.log').exists())
        self.assertEqual(report['status'], 'incomplete')

    def test_runner_interruption_stops_later_checks(self):
        with patch.object(verify, 'versions', return_value={}), patch.object(verify, 'check') as check:
            report = verify.verify('a' * 40, self.root, self.logs, True, cancelled=lambda: True)
        check.assert_not_called()
        self.assertEqual((report['executed'], report['status']), ('none', 'incomplete'))
        self.assertTrue(all(row['reason'] == 'runner interrupted' for row in report['checks']))

    def test_failure_does_not_hide_later_results(self):
        report = self.run_checks(True, 17)
        self.assertEqual(report['status'], 'failed')
        self.assertEqual([(c['status'], c['exit']) for c in report['checks']],
                         [('failed', 17), ('passed', 0)])

    def test_skipped_is_not_success(self):
        report = self.run_checks(False)
        self.assertEqual(report['status'], 'incomplete')
        skipped = report['checks'][1]
        self.assertEqual(skipped['status'], 'skipped')
        self.assertIsNone(skipped['exit'])
        self.assertEqual(skipped['reason'], 'requires --full')
        self.assertFalse((self.logs / 'extra.log').exists())

    def test_failure_takes_priority_over_skipped(self):
        self.assertEqual(self.run_checks(False, 2)['status'], 'failed')

    def test_missing_version_is_incomplete(self):
        report = self.run_checks(True, version=None)
        self.assertEqual(report['status'], 'incomplete')
        self.assertEqual(report['missing_versions'], ['cargo'])

    def test_version_banner_does_not_leak_paths(self):
        with patch('subprocess.check_output', return_value=b'cargo 1.101.0 (local /home/private)'):
            self.assertEqual(verify.version('cargo --version', 'cargo ', self.root), '1.101.0')

    def test_start_error_is_not_a_successful_exit(self):
        with patch.object(verify, 'versions', return_value={}), \
             patch.object(verify, 'stages', return_value={'host': {'start': './missing'}}):
            report = verify.verify('a' * 40, self.root, self.logs, True)
        self.assertEqual((report['executed'], report['complete'], report['status']), ('none', False, 'failed'))
        result, = report['checks']
        self.assertEqual(result['status'], 'failed')
        self.assertIsNone(result['exit'])
        self.assertTrue(result['reason'])
        self.assertNotIn(str(self.root), json.dumps(result))
