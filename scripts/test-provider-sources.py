#!/usr/bin/env python3
"""Offline regressions for reviewed provider sources and independent lockfiles.

Each case mutates a disposable Git checkout seeded with the real package graph.
The production checkout, dependency registry and native clipboard are untouched.
"""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    'provider_sources_under_test', ROOT / 'scripts/verify-provider-sources.py')
VERIFIER = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = VERIFIER
with mock.patch.object(sys, 'dont_write_bytecode', True):
    SPEC.loader.exec_module(VERIFIER)

LOCKS = ('Cargo.lock', 'smithay-tests.lock')
OLD_PACKAGES = {
    'smallvec': ('1.16.3', '5b3dc8af474f516a851ff4bd12db780f948b9250ad37211e4eec0bccea54e01b'),
    'log': ('0.4.34', 'f9f8bd3e56ce4dfc153cf470fffbfa98c7620958b312ca5c3a4b8d5181fd13c6'),
}


class ProviderSourceTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.template_temp = tempfile.TemporaryDirectory(prefix='frost-provider-template-')
        cls.addClassCleanup(cls.template_temp.cleanup)
        cls.template = Path(cls.template_temp.name)
        # Enumerate the verifier's current scope, so newly reviewed helpers get
        # the same coverage without duplicating its source inventory here.
        paths = {record['path'] for record in VERIFIER.source_manifest()['files']}
        paths.update({
            'Cargo.toml', 'Cargo.lock',
            'scripts/provider-acceptance/Cargo.toml',
            'scripts/provider-acceptance/Cargo.lock',
            'scripts/provider-acceptance/smithay-tests.lock',
            'scripts/provider-acceptance/src/main.rs',
            'scripts/verify-provider-sources.py',
        })
        for relative in sorted(paths):
            destination = cls.template / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / relative, destination)
        subprocess.run(['git', 'init', '--quiet', str(cls.template)], check=True)
        # Vendored Cargo.lock files may be ignored by upstream .gitignore.
        # Preserve their tracked status, just as in the real checkout.
        subprocess.run(['git', 'add', '--all', '--force'], cwd=cls.template, check=True)

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='frost-provider-regression-')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name) / 'checkout'
        shutil.copytree(self.template, self.root)
        self.fixture = self.root / 'scripts/provider-acceptance'
        self.manifest = self.fixture / 'source-manifest.json'
        overrides = mock.patch.multiple(
            VERIFIER, ROOT=self.root, FIXTURE=self.fixture, MANIFEST=self.manifest)
        overrides.start()
        self.addCleanup(overrides.stop)
        self.assertEqual(VERIFIER.verify_locks(), [], 'real starting locks must be valid')
        self.manifest.write_text(json.dumps(VERIFIER.source_manifest(), indent=2) + '\n')

    def package_block(self, lock, name):
        text = (self.fixture / lock).read_text()
        pattern = re.compile(
            r'(?ms)^\[\[package\]\]\nname = ' + re.escape(json.dumps(name))
            + r'\n.*?(?=^\[\[|\Z)')
        matches = list(pattern.finditer(text))
        self.assertEqual(len(matches), 1, (lock, name))
        return text, matches[0]

    def edit_package(self, lock, name, transform):
        text, match = self.package_block(lock, name)
        (self.fixture / lock).write_text(
            text[:match.start()] + transform(match.group()) + text[match.end():])

    def field(self, block, name, value):
        updated, count = re.subn(
            r'(?m)^' + re.escape(name) + r' = .+$',
            name + ' = ' + json.dumps(value), block)
        self.assertEqual(count, 1, name)
        return updated

    def make_stale(self, lock, name):
        version, checksum = OLD_PACKAGES[name]
        self.edit_package(
            lock, name,
            lambda block: self.field(self.field(block, 'version', version), 'checksum', checksum))

    def run_main(self, *arguments):
        stdout, stderr = io.StringIO(), io.StringIO()
        with mock.patch.object(sys, 'argv', ['verify-provider-sources.py', *arguments]), \
                contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            try:
                code = VERIFIER.main()
            except SystemExit as error:
                code = error.code
                if isinstance(code, str):
                    stderr.write(code)
        return 0 if code is None else code, stdout.getvalue() + stderr.getvalue()

    def assert_rejected(self, expected, *arguments):
        code, output = self.run_main(*arguments)
        self.assertNotEqual(code, 0, output)
        self.assertIn(expected, output)

    def test_current_inputs_pass_without_mutating_manifest(self):
        before = self.manifest.read_bytes()
        code, output = self.run_main()
        self.assertEqual(code, 0, output)
        self.assertEqual(json.loads(output)['status'], 'pass')
        self.assertEqual(self.manifest.read_bytes(), before)

    def test_stale_smallvec_and_log_are_rejected_in_each_lock(self):
        for lock in LOCKS:
            path = self.fixture / lock
            original = path.read_text()
            for name in OLD_PACKAGES:
                with self.subTest(lock=lock, package=name):
                    self.make_stale(lock, name)
                    errors = '\n'.join(VERIFIER.verify_locks())
                    self.assertIn(lock, errors)
                    self.assertIn(name, errors)
                    self.assertIn(OLD_PACKAGES[name][0], errors)
                path.write_text(original)

    def test_source_and_checksum_are_part_of_the_package_identity(self):
        for lock in LOCKS:
            path = self.fixture / lock
            original = path.read_text()
            for field, value in [('checksum', '0' * 64),
                                 ('source', 'registry+https://example.invalid/review-only')]:
                with self.subTest(lock=lock, field=field):
                    self.edit_package(lock, 'log', lambda block: self.field(block, field, value))
                    errors = '\n'.join(VERIFIER.verify_locks())
                    self.assertIn(lock, errors)
                    self.assertIn('log', errors)
                path.write_text(original)

    def test_fixture_root_alone_is_not_a_complete_host_lock(self):
        (self.fixture / 'Cargo.lock').write_text(
            'version = 4\n\n[[package]]\nname = "frost-provider-acceptance"\nversion = "0.0.0"\n')
        self.assertTrue(VERIFIER.verify_locks(), 'all provider packages were removed')

    def test_empty_smithay_lock_is_rejected(self):
        (self.fixture / 'smithay-tests.lock').write_text('version = 4\npackage = []\n')
        self.assertTrue(VERIFIER.verify_locks(), 'the Smithay test root must exist')

    def test_duplicate_package_identities_are_rejected(self):
        for lock in LOCKS:
            path = self.fixture / lock
            original, block = self.package_block(lock, 'log')
            with self.subTest(lock=lock):
                path.write_text(original + '\n' + block.group())
                errors = '\n'.join(VERIFIER.verify_locks())
                self.assertIn(lock, errors)
                self.assertIn('log', errors)
            path.write_text(original)

    def test_missing_transitive_dependency_is_rejected(self):
        for lock in LOCKS:
            path = self.fixture / lock
            original = path.read_text()
            with self.subTest(lock=lock):
                self.edit_package(lock, 'log', lambda block: '')
                errors = '\n'.join(VERIFIER.verify_locks())
                self.assertIn(lock, errors)
                self.assertIn('log', errors)
            path.write_text(original)

    def test_missing_reviewed_provider_identity_is_rejected(self):
        for lock in LOCKS:
            path = self.fixture / lock
            original = path.read_text()
            with self.subTest(lock=lock):
                self.edit_package(lock, 'wayland-client', lambda block: '')
                # Remove incoming references too. This leaves a closed graph,
                # so only the required reviewed-provider contract can reject it.
                text, count = re.subn(
                    r'(?m)^ +"wayland-client(?: [^"]+)?",\n', '', path.read_text())
                self.assertGreater(count, 0)
                path.write_text(text)
                errors = '\n'.join(VERIFIER.verify_locks())
                self.assertIn(lock, errors)
                self.assertIn('wayland-client', errors)
            path.write_text(original)

    def test_valid_lock_graphs_still_require_hash_synchronization(self):
        relatives = ['Cargo.lock', *(f'scripts/provider-acceptance/{name}' for name in LOCKS)]
        for relative in relatives:
            path = self.root / relative
            original = path.read_bytes()
            with self.subTest(lock=relative):
                path.write_bytes(original + b'\n# Reviewed lockfile change.\n')
                self.assertEqual(VERIFIER.verify_locks(), [])
                self.assert_rejected(relative)
            path.write_bytes(original)

    def test_provider_source_hash_drift_requires_explicit_refresh(self):
        relative = 'vendor/clipboard_x11/src/lib.rs'
        source = self.root / relative
        source.write_bytes(source.read_bytes() + b'\n// Reviewed test-only edit.\n')
        self.assert_rejected(relative)
        code, output = self.run_main('--refresh-hashes')
        self.assertEqual(code, 0, output)
        code, output = self.run_main()
        self.assertEqual(code, 0, output)

    def test_added_provider_file_cannot_escape_the_source_inventory(self):
        relative = 'vendor/clipboard_x11/src/preflight_regression.rs'
        (self.root / relative).write_text('// Newly added source requires review.\n')
        self.assert_rejected(relative)

    def test_fixture_manifest_is_hash_frozen(self):
        relative = 'scripts/provider-acceptance/Cargo.toml'
        records = {record['path']: record['sha256'] for record in VERIFIER.source_manifest()['files']}
        self.assertIn(relative, records, 'path patches select the code actually built')
        path = self.root / relative
        path.write_text(path.read_text() + '\n# Changed fixture dependency selection.\n')
        self.assert_rejected(relative)

    def test_fixture_host_source_is_hash_frozen(self):
        relative = 'scripts/provider-acceptance/src/main.rs'
        source = self.root / relative
        source.write_bytes(source.read_bytes() + b'\n// Changed acceptance host.\n')
        self.assert_rejected(relative)

    def test_duplicate_frozen_source_paths_are_rejected(self):
        frozen = json.loads(self.manifest.read_text())
        frozen['files'].append(dict(frozen['files'][0]))
        self.manifest.write_text(json.dumps(frozen))
        self.assert_rejected('duplicate')

    def test_hash_refresh_never_blesses_stale_locks(self):
        before = self.manifest.read_bytes()
        source = self.root / 'vendor/clipboard_x11/src/lib.rs'
        source.write_bytes(source.read_bytes() + b'\n// Source drift must remain unrefreshed.\n')
        for lock in LOCKS:
            path = self.fixture / lock
            original = path.read_text()
            with self.subTest(lock=lock):
                self.make_stale(lock, 'log')
                self.assert_rejected(lock, '--refresh-hashes')
                self.assertEqual(self.manifest.read_bytes(), before)
            path.write_text(original)


if __name__ == '__main__':
    unittest.main()
