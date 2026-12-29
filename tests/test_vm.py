"""Exercise the real ISO staging step without Cargo, downloads or a VM."""
import itertools
import json
from pathlib import Path
import tempfile
import unittest

import vm


def message(name, path):
    return json.dumps({'reason': 'compiler-artifact',
                       'target': {'name': 'cli' if name == 'cli' else 'tera'},
                       'profile': {'test': name != 'tera'},
                       'executable': str(path) if path else None}).encode()


class CargoArtifacts(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name).absolute()

    def test_layouts_and_order(self):
        for layout in ('deps', 'build/terrarium/{}/out'):
            debug = self.base / layout.split('/')[0] / 'debug'
            files = {'tera': debug / 'tera',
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
                    messages.extend([message('tera', None), b'{"reason":"build-finished"}'])
                    vm.stage_executables(root, messages)
                    for name in files:
                        self.assertEqual((root / name).read_text(), name)
                    link = root / files['tera'].relative_to('/')
                    self.assertEqual(link.readlink(), Path('/tera'))

    def test_missing_artifact_or_missing_file(self):
        root = self.base / 'iso'
        root.mkdir()
        binary = self.base / 'present'
        binary.write_bytes(b'fixture')
        for name in ('tera', 'unit', 'cli'):
            for reported in (False, True):
                with self.subTest(missing=name, reported=reported):
                    messages = [message(k, binary) for k in ('tera', 'unit', 'cli') if k != name]
                    if reported:
                        messages.append(message(name, self.base / 'absent'))
                    with self.assertRaisesRegex(RuntimeError, f': {name}$'):
                        vm.stage_executables(root, messages)
                    self.assertEqual(list(root.iterdir()), [])
