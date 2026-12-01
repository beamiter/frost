#!/usr/bin/env python3
"""Offline regressions for provider lock publication and workspace isolation."""
import fcntl
import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    'provider_sync_under_test', ROOT / 'scripts/sync-provider-inputs.py')
SYNC = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = SYNC
with mock.patch.object(sys, 'dont_write_bytecode', True):
    SPEC.loader.exec_module(SYNC)


class MetadataPathTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='frost-provider-metadata-')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.reviewed = self.root / 'reviewed/Cargo.toml'
        self.reviewed.parent.mkdir()
        self.reviewed.write_text('[package]\nname = "smithay-clipboard"\nversion = "0.7.3"\n')
        self.package = {
            'name': 'smithay-clipboard', 'version': '0.7.3', 'source': None,
            'manifest_path': str(self.reviewed),
        }
        self.expected = {'smithay-clipboard': self.reviewed}

    def test_reviewed_path_and_scratch_symlink_are_accepted(self):
        SYNC.verify_metadata_paths({'packages': [self.package]}, self.expected)
        link = self.root / 'scratch-link'
        link.symlink_to(self.reviewed.parent, target_is_directory=True)
        aliased = dict(self.package, manifest_path=str(link / 'Cargo.toml'))
        SYNC.verify_metadata_paths({'packages': [aliased]}, self.expected)

    def test_same_identity_from_another_local_path_is_rejected(self):
        substitute = self.root / 'substituted/Cargo.toml'
        substitute.parent.mkdir()
        substitute.write_bytes(self.reviewed.read_bytes())
        substituted = dict(self.package, manifest_path=str(substitute))
        with self.assertRaisesRegex(ValueError, 'smithay-clipboard'):
            SYNC.verify_metadata_paths({'packages': [substituted]}, self.expected)

    def test_missing_registry_or_ambiguous_local_provider_is_rejected(self):
        cases = [[], [dict(self.package, source='registry+https://example.invalid')],
                 [self.package, dict(self.package)]]
        for packages in cases:
            with self.subTest(packages=packages), self.assertRaises(ValueError):
                SYNC.verify_metadata_paths({'packages': packages}, self.expected)


class CommitInputTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='frost-provider-publish-')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.paths = [self.root / name for name in
                      ['host.lock', 'smithay.lock', 'source-manifest.json']]
        self.expected = {path: f'original {path.name}\n'.encode() for path in self.paths}
        self.updates = {path: f'reviewed {path.name}\n'.encode() for path in self.paths}
        for path, content in self.expected.items():
            path.write_bytes(content)

    def contents(self):
        return {path: path.read_bytes() for path in self.paths}

    def test_success_is_validated_after_all_outputs_are_published(self):
        validate = mock.Mock(side_effect=lambda: self.assertEqual(self.contents(), self.updates))
        SYNC.commit_inputs(self.updates, self.expected, validate)
        validate.assert_called_once_with()
        self.assertEqual(self.contents(), self.updates)

    def test_validation_failure_and_interrupt_restore_every_output(self):
        for failure in [ValueError('post-write verification failed'), KeyboardInterrupt()]:
            with self.subTest(failure=type(failure).__name__):
                with self.assertRaises(type(failure)):
                    SYNC.commit_inputs(self.updates, self.expected, mock.Mock(side_effect=failure))
                self.assertEqual(self.contents(), self.expected)

    def test_second_write_failure_restores_preceding_output(self):
        actual_write = SYNC.atomic_write

        def fail_second(path, content):
            if path == self.paths[1] and content == self.updates[path]:
                raise OSError('injected second write failure')
            actual_write(path, content)

        validate = mock.Mock()
        with mock.patch.object(SYNC, 'atomic_write', side_effect=fail_second):
            with self.assertRaisesRegex(OSError, 'second write'):
                SYNC.commit_inputs(self.updates, self.expected, validate)
        validate.assert_not_called()
        self.assertEqual(self.contents(), self.expected)

    def test_failure_after_replacement_also_restores_the_attempted_output(self):
        actual_write = SYNC.atomic_write

        def fail_after_replace(path, content):
            actual_write(path, content)
            if path == self.paths[1] and content == self.updates[path]:
                raise KeyboardInterrupt()

        with mock.patch.object(SYNC, 'atomic_write', side_effect=fail_after_replace):
            with self.assertRaises(KeyboardInterrupt):
                SYNC.commit_inputs(self.updates, self.expected, mock.Mock())
        self.assertEqual(self.contents(), self.expected)

    def test_concurrent_edit_before_publication_is_preserved(self):
        self.paths[1].write_bytes(b'concurrent editor contents\n')
        before = self.contents()
        validate = mock.Mock()
        with mock.patch.object(SYNC, 'atomic_write') as write:
            with self.assertRaisesRegex(ValueError, 'changed during synchronization'):
                SYNC.commit_inputs(self.updates, self.expected, validate)
        write.assert_not_called()
        validate.assert_not_called()
        self.assertEqual(self.contents(), before)


class SynchronizationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.template_temp = tempfile.TemporaryDirectory(prefix='frost-sync-template-')
        cls.addClassCleanup(cls.template_temp.cleanup)
        cls.template = Path(cls.template_temp.name)
        paths = {record['path'] for record in SYNC.verifier.source_manifest()['files']}
        paths.update({'Cargo.toml', 'Cargo.lock',
                      'scripts/provider-acceptance/Cargo.lock',
                      'scripts/provider-acceptance/smithay-tests.lock'})
        for relative in sorted(paths):
            destination = cls.template / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / relative, destination)
        subprocess.run(['git', 'init', '--quiet', str(cls.template)], check=True)
        subprocess.run(['git', 'add', '--all', '--force'], cwd=cls.template, check=True)

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='frost-sync-regression-')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name) / 'checkout'
        shutil.copytree(self.template, self.root)
        self.fixture = self.root / 'scripts/provider-acceptance'
        self.manifest = self.fixture / 'source-manifest.json'
        overrides = mock.patch.multiple(
            SYNC.verifier, ROOT=self.root, FIXTURE=self.fixture, MANIFEST=self.manifest)
        overrides.start()
        self.addCleanup(overrides.stop)
        self.manifest.write_text(json.dumps(SYNC.verifier.source_manifest(), indent=2) + '\n')
        SYNC.check()
        self.outputs = [*(self.fixture / name for name in SYNC.verifier.LOCK_NAMES), self.manifest]
        self.original = self.contents()
        self.production = (self.root / 'Cargo.lock').read_bytes()

    def contents(self):
        return {path: path.read_bytes() for path in self.outputs}

    def candidates(self, root, output, offline):
        """Stand in for Cargo: return valid graphs with visibly changed lock bytes."""
        self.assertEqual(root, self.root)
        self.assertTrue(offline)
        candidates = output / 'locks'
        candidates.mkdir()
        for name in SYNC.verifier.LOCK_NAMES:
            (candidates / name).write_bytes(
                (self.fixture / name).read_bytes() + b'\n# Candidate produced in a scratch workspace.\n')
        return candidates

    def assert_production_unchanged(self):
        self.assertEqual((self.root / 'Cargo.lock').read_bytes(), self.production)

    def test_valid_candidates_update_only_fixture_locks_and_hashes(self):
        with mock.patch.object(SYNC, 'resolve_locks', side_effect=self.candidates) as resolve:
            result = SYNC.synchronize(offline=True)
        resolve.assert_called_once()
        self.assertEqual(SYNC.check(), result)
        self.assert_production_unchanged()
        self.assertNotEqual(self.contents(), self.original)
        for name in SYNC.verifier.LOCK_NAMES:
            self.assertTrue((self.fixture / name).read_bytes().endswith(
                b'# Candidate produced in a scratch workspace.\n'))

    def test_stale_locks_are_repaired_from_reviewed_candidates(self):
        old = {
            'log': ('0.4.34', 'f9f8bd3e56ce4dfc153cf470fffbfa98c7620958b312ca5c3a4b8d5181fd13c6'),
            'smallvec': ('1.16.3', '5b3dc8af474f516a851ff4bd12db780f948b9250ad37211e4eec0bccea54e01b'),
        }
        for name in SYNC.verifier.LOCK_NAMES:
            path = self.fixture / name
            text = path.read_text()
            packages = tomllib.loads(text)['package']
            for package in packages:
                if package['name'] not in old:
                    continue
                version, checksum = old[package['name']]
                current = (f'name = "{package["name"]}"\nversion = "{package["version"]}"\n'
                           f'source = "{package["source"]}"\nchecksum = "{package["checksum"]}"')
                stale = (f'name = "{package["name"]}"\nversion = "{version}"\n'
                         f'source = "{package["source"]}"\nchecksum = "{checksum}"')
                self.assertEqual(text.count(current), 1)
                text = text.replace(current, stale)
            path.write_text(text)
        with self.assertRaisesRegex(ValueError, 'log'):
            SYNC.check()

        def reviewed_candidates(root, output, offline):
            candidates = self.candidates(root, output, offline)
            for name in SYNC.verifier.LOCK_NAMES:
                (candidates / name).write_bytes(self.original[self.fixture / name])
            return candidates

        with mock.patch.object(SYNC, 'resolve_locks', side_effect=reviewed_candidates):
            SYNC.synchronize(offline=True)
        SYNC.check()
        self.assertEqual(self.contents(), self.original)
        self.assert_production_unchanged()

    def test_unreviewed_candidate_identity_never_reaches_publication(self):
        def wrong_graph(root, output, offline):
            candidates = self.candidates(root, output, offline)
            path = candidates / 'smithay-tests.lock'
            with path.open('a') as stream:
                stream.write(
                    '\n[[package]]\nname = "unreviewed-provider-test"\nversion = "9.9.9"\n'
                    'source = "registry+https://example.invalid"\nchecksum = "' + 'a' * 64 + '"\n')
            return candidates

        with mock.patch.object(SYNC, 'resolve_locks', side_effect=wrong_graph), \
                mock.patch.object(SYNC, 'atomic_write') as write:
            with self.assertRaisesRegex(ValueError, 'unreviewed-provider-test'):
                SYNC.synchronize(offline=True)
        write.assert_not_called()
        self.assertEqual(self.contents(), self.original)
        self.assert_production_unchanged()

    def test_cargo_failure_never_changes_reviewed_inputs(self):
        failure = subprocess.CalledProcessError(101, ['cargo', 'metadata', '--offline'])
        with mock.patch.object(SYNC, 'resolve_locks', side_effect=failure), \
                mock.patch.object(SYNC, 'atomic_write') as write:
            with self.assertRaises(subprocess.CalledProcessError):
                SYNC.synchronize(offline=True)
        write.assert_not_called()
        self.assertEqual(self.contents(), self.original)
        self.assert_production_unchanged()

    def test_source_edit_during_resolution_aborts_without_overwriting_it(self):
        path = self.root / 'vendor/clipboard_x11/src/lib.rs'
        edited = path.read_bytes() + b'\n// Concurrent source review.\n'

        def editing_resolver(root, output, offline):
            candidates = self.candidates(root, output, offline)
            path.write_bytes(edited)
            return candidates

        with mock.patch.object(SYNC, 'resolve_locks', side_effect=editing_resolver):
            with self.assertRaisesRegex(ValueError, 'inputs changed'):
                SYNC.synchronize(offline=True)
        self.assertEqual(path.read_bytes(), edited)
        self.assertEqual(self.contents(), self.original)
        self.assert_production_unchanged()

    def test_production_lock_edit_during_resolution_is_preserved_and_rejected(self):
        path = self.root / 'Cargo.lock'
        edited = self.production + b'\n# Concurrent production update.\n'

        def editing_resolver(root, output, offline):
            candidates = self.candidates(root, output, offline)
            path.write_bytes(edited)
            return candidates

        with mock.patch.object(SYNC, 'resolve_locks', side_effect=editing_resolver):
            with self.assertRaisesRegex(ValueError, 'inputs changed'):
                SYNC.synchronize(offline=True)
        self.assertEqual(path.read_bytes(), edited)
        self.assertEqual(self.contents(), self.original)

    def test_manifest_edit_during_resolution_is_detected_before_any_write(self):
        edited = self.manifest.read_bytes() + b'\n'

        def editing_resolver(root, output, offline):
            candidates = self.candidates(root, output, offline)
            self.manifest.write_bytes(edited)
            return candidates

        with mock.patch.object(SYNC, 'resolve_locks', side_effect=editing_resolver), \
                mock.patch.object(SYNC, 'atomic_write') as write:
            with self.assertRaisesRegex(ValueError, 'changed during synchronization'):
                SYNC.synchronize(offline=True)
        write.assert_not_called()
        expected = {**self.original, self.manifest: edited}
        self.assertEqual(self.contents(), expected)
        self.assert_production_unchanged()

    def test_another_sync_holding_the_repository_lock_prevents_resolution(self):
        with (self.root / '.git/frost-provider-sync.lock').open('a') as held:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with mock.patch.object(SYNC, 'resolve_locks') as resolve:
                with self.assertRaisesRegex(ValueError, 'another provider synchronization'):
                    SYNC.synchronize(offline=True)
        resolve.assert_not_called()
        self.assertEqual(self.contents(), self.original)
        self.assert_production_unchanged()


class SmithayWorkspaceTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='frost-smithay-copy-')
        self.addCleanup(temporary.cleanup)
        self.base = Path(temporary.name)
        self.root = self.base / 'checkout'
        self.source = self.root / 'vendor/smithay-clipboard'
        shutil.copytree(ROOT / 'vendor/smithay-clipboard', self.source)
        # A nested manifest is ordinary reviewed source; only the root crate
        # manifest is eligible for the precisely defined example-only omission.
        nested = self.source / 'tests/nested/Cargo.toml'
        nested.parent.mkdir(parents=True, exist_ok=True)
        nested.write_text('[package]\nname = "nested-review-fixture"\nversion = "0.0.0"\n')
        self.lock = self.root / 'Cargo.lock'
        self.lock.write_bytes((ROOT / 'scripts/provider-acceptance/smithay-tests.lock').read_bytes())
        self.output = self.base / 'prepared'

    def test_copies_all_sources_and_supplied_lock_with_only_reviewed_manifest_omission(self):
        before = {path.relative_to(self.source): path.read_bytes()
                  for path in self.source.rglob('*') if path.is_file()}
        report = SYNC.create_smithay_workspace(self.root, self.output, self.lock)
        expected_manifest = tomllib.loads(before[Path('Cargo.toml')].decode())
        omitted = expected_manifest.pop('dev-dependencies')
        actual_manifest = tomllib.loads((self.output / 'smithay-clipboard/Cargo.toml').read_text())
        self.assertEqual(actual_manifest, expected_manifest)
        self.assertEqual(report['omitted_example_only_dev_dependencies'], omitted)
        self.assertEqual(report['normal_manifest_semantics'], 'unchanged')
        self.assertEqual((self.output / 'Cargo.lock').read_bytes(), self.lock.read_bytes())
        self.assertEqual(report['lock_sha256'], hashlib.sha256(self.lock.read_bytes()).hexdigest())
        records = {record['path']: record['sha256'] for record in report['files']}
        for relative, original in before.items():
            self.assertEqual((self.source / relative).read_bytes(), original)
            if relative == Path('Cargo.toml'):
                continue
            self.assertEqual((self.output / 'smithay-clipboard' / relative).read_bytes(), original)
            self.assertEqual(records[str(relative)], hashlib.sha256(original).hexdigest())
        workspace = tomllib.loads((self.output / 'Cargo.toml').read_text())
        self.assertEqual(workspace['patch']['crates-io']['wayland-client']['path'],
                         str(self.root / 'vendor/wayland-client'))

    def test_changed_upstream_dev_contract_fails_before_creating_output(self):
        path = self.source / 'Cargo.toml'
        path.write_text(path.read_text() + '\n[dev-dependencies.extra]\nversion = "1"\n')
        with self.assertRaisesRegex(ValueError, 'dev-dependency contract changed'):
            SYNC.create_smithay_workspace(self.root, self.output, self.lock)
        self.assertFalse(self.output.exists())

    def test_checkout_existing_and_dangling_symlink_outputs_are_refused(self):
        existing = self.base / 'existing'
        existing.mkdir()
        marker = existing / 'user-file'
        marker.write_bytes(b'preserve existing workspace')
        dangling = self.base / 'dangling'
        dangling.symlink_to(self.base / 'missing-destination', target_is_directory=True)
        checkout_alias = self.base / 'checkout-alias'
        checkout_alias.symlink_to(self.root, target_is_directory=True)
        for output in [self.root / 'inside', existing, dangling, checkout_alias / 'inside']:
            with self.subTest(output=output), self.assertRaises(ValueError):
                SYNC.create_smithay_workspace(self.root, output, self.lock)
        self.assertEqual(marker.read_bytes(), b'preserve existing workspace')
        self.assertTrue(dangling.is_symlink())
        self.assertFalse((self.root / 'inside').exists())


if __name__ == '__main__':
    unittest.main()
