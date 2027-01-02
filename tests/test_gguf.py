"""Exercise offline GGUF staging with tiny stand-ins for models and engines."""
import hashlib
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from gguf import stage


class Staging(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.source = Path(tmp.name).resolve()
        self.root = self.source / 'iso'
        self.root.mkdir()
        self.model = self.source / 'a.gguf'
        pin = (4, hashlib.sha256(b'good').hexdigest())
        models = patch.object(stage, 'MODELS', {'a.gguf': pin, 'b.gguf': pin})
        models.start()
        self.addCleanup(models.stop)

    def test_missing_or_wrong_size_model(self):
        for data in (None, b'short'):
            with self.subTest(data=data):
                if data is not None:
                    self.model.write_bytes(data)
                with self.assertRaisesRegex(ValueError, 'missing or unexpected model'):
                    stage.models(self.root, self.source)
                self.assertEqual(list(self.root.iterdir()), [])

    def test_symlink_to_matching_model(self):
        target = self.source / 'b.gguf'
        target.write_bytes(b'good')
        self.model.symlink_to(target)
        with self.assertRaisesRegex(ValueError, 'missing or unexpected model'):
            stage.models(self.root, self.source)
        self.assertEqual(list(self.root.iterdir()), [])

    def test_wrong_model_digest(self):
        self.model.write_bytes(b'evil')
        with self.assertRaisesRegex(ValueError, 'model digest mismatch'):
            stage.models(self.root, self.source)

    def test_wrong_package_digest_before_unpacking(self):
        apk = self.source / 'engine.apk'
        apk.write_bytes(b'fake')
        pin = {'size': 4, 'sha256': '0' * 64, 'files': []}
        with self.assertRaisesRegex(ValueError, 'SHA256 mismatch'):
            list(stage._entries(apk, pin))

    def test_invalid_elf_before_readelf(self):
        with patch.object(stage.subprocess, 'check_output') as readelf:
            with self.assertRaisesRegex(ValueError, 'not a little-endian ELF64 AArch64'):
                stage._inspect(stage.LOADER, b'not ELF')
            readelf.assert_not_called()

    def test_unresolved_dependency_in_second_engine_stages_neither(self):
        common = [(stage.LOADER, 'libc.so', set(), b'loader')]
        first = [(stage.SERVER, None, {'libc.so'}, b'a')]
        second = [(stage.SERVER, None, {'libc.so', 'missing.so'}, b'b')]
        with patch.object(stage, '_collect', side_effect=[common, first, second]):
            with self.assertRaisesRegex(ValueError, r'engine-b: unresolved NEEDED: .*missing\.so'):
                stage.prepare(self.root, self.source)
        self.assertEqual(list(self.root.iterdir()), [])
