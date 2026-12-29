"""Use tiny local commands instead of compiling or booting a VM."""
import json
from pathlib import Path
import tempfile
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
        with patch.object(verify, 'HOST', host), patch.object(verify, 'FULL', extra), \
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
        self.assertEqual(self.run_checks(True, version=None)['status'], 'incomplete')

    def test_version_banner_does_not_leak_paths(self):
        with patch('subprocess.check_output', return_value=b'cargo 1.101.0 (local /home/private)'):
            self.assertEqual(verify.version('cargo --version', 'cargo ', self.root), '1.101.0')

    def test_start_error_is_not_a_successful_exit(self):
        result = verify.check('./missing', self.root, self.logs / 'start.log')
        self.assertEqual(result['status'], 'failed')
        self.assertIsNone(result['exit'])
        self.assertTrue(result['reason'])
        self.assertNotIn(str(self.root), json.dumps(result))
