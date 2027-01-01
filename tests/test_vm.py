"""Exercise the real ISO staging step without Cargo, downloads or a VM."""
import itertools
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import vm


def message(name, path):
    return json.dumps({'reason': 'compiler-artifact',
                       'target': {'name': 'cli' if name == 'cli' else 'terra'},
                       'profile': {'test': name != 'terra'},
                       'executable': str(path) if path else None}).encode()


class BranchCompletion(unittest.TestCase):
    def test_skip_requires_fallthrough_not_just_a_successful_guest(self):
        def stage(root, suites, upstream):
            (root / 'tests').mkdir(parents=True)
            (root / 'tests/branches.sh').write_text("echo 'branches: benchmark skipped'\n" + tail)

        def boot(directory, kernel):
            tests = directory / 'iso/tests'
            self.assertTrue((tests / 'skip-branch-benchmark').is_file())
            output = subprocess.check_output(['sh', tests / 'branches.sh'], text=True)
            return output + 'VM-TEST-PASS\n'

        with patch.object(vm, 'stage', stage), patch.object(vm, 'boot', boot), \
             patch('sys.argv', ['vm.py', '--skip-branch-benchmark', 'branches']), patch('builtins.print'):
            tail = 'exit 0\n'
            with self.assertRaisesRegex(SystemExit, 'before the end'):
                vm.main()
            tail = ':'
            vm.main()


class CargoArtifacts(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name).absolute()

    def test_layouts_and_order(self):
        for layout in ('deps', 'build/terrarium/{}/out'):
            debug = self.base / layout.split('/')[0] / 'debug'
            files = {'terra': debug / 'terra',
                     'cli': debug / layout.format('a') / 'cli-a',
                     'unit': debug / layout.format('b') / 'tera-b'}
            for name, path in files.items():
                path.parent.mkdir(exist_ok=True, parents=True)
                path.write_text(name)
            for order in itertools.permutations(files):
                with self.subTest(layout=layout, order=order):
                    root = debug / '-'.join(order)
                    root.mkdir()
                    messages = [message(name, files[name]) for name in order]
                    messages.extend([message('terra', None), b'{"reason":"build-finished"}'])
                    vm.stage_executables(root, messages)
                    for name in files:
                        self.assertEqual((root / name).read_text(), name)
                    link = root / files['terra'].relative_to('/')
                    self.assertEqual(link.readlink(), Path('/terra'))

    def test_missing_artifact_or_missing_file(self):
        root = self.base / 'iso'
        root.mkdir()
        binary = self.base / 'present'
        binary.write_bytes(b'fixture')
        for name in ('terra', 'unit', 'cli'):
            for reported in (False, True):
                with self.subTest(missing=name, reported=reported):
                    messages = [message(k, binary) for k in ('terra', 'unit', 'cli') if k != name]
                    if reported:
                        messages.append(message(name, self.base / 'absent'))
                    with self.assertRaisesRegex(RuntimeError, f': {name}$'):
                        vm.stage_executables(root, messages)
                    self.assertEqual(list(root.iterdir()), [])
