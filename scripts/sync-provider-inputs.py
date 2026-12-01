#!/usr/bin/env python3
"""Check provider inputs offline, or explicitly resolve both locks from production.

Review production/provider source changes before --write. Cargo chooses a graph
from the production lock seed; the strict verifier rejects any new identity.
This command never updates the production lock or bypasses native acceptance.
"""
import argparse
import fcntl
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True

from isolated_cargo import run_cargo
from provider_test_workspace import create_smithay_workspace

SPEC = importlib.util.spec_from_file_location(
    'provider_sources', Path(__file__).with_name('verify-provider-sources.py'))
verifier = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(verifier)


def check():
    errors = verifier.verify_locks()
    current = verifier.source_manifest()
    frozen = json.loads(verifier.MANIFEST.read_text())
    errors.extend(verifier.verify_hashes(current, frozen))
    if errors:
        raise ValueError('\n'.join(errors))
    return current


def metadata(manifest, host, offline, locked=False):
    arguments = ['metadata', '--format-version', '1', '--filter-platform', host]
    if offline:
        arguments.append('--offline')
    if locked:
        arguments.append('--locked')
    return json.loads(run_cargo(manifest, arguments, stdout=subprocess.PIPE,
                               text=True, check=True).stdout)


def verify_metadata_paths(data, expected):
    """Local name/version identity alone cannot prove which path Cargo selected."""
    for name, path in expected.items():
        packages = [p for p in data['packages'] if p['name'] == name and p['source'] is None]
        if len(packages) != 1 or Path(packages[0]['manifest_path']).resolve() != path.resolve():
            raise ValueError(f'{name}: Cargo did not select reviewed manifest {path}')


def resolve_locks(root, output, offline):
    """Resolve only scratch workspaces, retaining production pins where compatible."""
    host = next(line.split(': ', 1)[1]
                for line in subprocess.check_output(['rustc', '-vV'], text=True).splitlines()
                if line.startswith('host: '))
    fixture = output / 'scripts/provider-acceptance'
    fixture.mkdir(parents=True)
    (output / 'vendor').symlink_to(root / 'vendor', target_is_directory=True)
    shutil.copyfile(root / 'scripts/provider-acceptance/Cargo.toml', fixture / 'Cargo.toml')
    (fixture / 'src').symlink_to(root / 'scripts/provider-acceptance/src', target_is_directory=True)
    # A fresh generate-lockfile/update would choose newer registry releases.
    # Metadata instead starts with the entire reviewed production solution.
    shutil.copyfile(root / 'Cargo.lock', fixture / 'Cargo.lock')
    host_data = metadata(fixture / 'Cargo.toml', host, offline)
    verify_metadata_paths(host_data, {name: root / f'vendor/{name}/Cargo.toml'
                                     for name in verifier.VENDORS})
    metadata(fixture / 'Cargo.toml', host, offline, locked=True)

    smithay = output / 'smithay-tests'
    create_smithay_workspace(root, smithay, root / 'Cargo.lock')
    smithay_data = metadata(smithay / 'Cargo.toml', host, offline)
    verify_metadata_paths(smithay_data, {
        'smithay-clipboard': smithay / 'smithay-clipboard/Cargo.toml',
        'wayland-client': root / 'vendor/wayland-client/Cargo.toml',
    })
    metadata(smithay / 'Cargo.toml', host, offline, locked=True)
    candidates = output / 'locks'
    candidates.mkdir()
    shutil.copyfile(fixture / 'Cargo.lock', candidates / 'Cargo.lock')
    shutil.copyfile(smithay / 'Cargo.lock', candidates / 'smithay-tests.lock')
    return candidates


def atomic_write(path, content):
    """Replace one file; never expose a partially written lock or JSON document."""
    descriptor, temporary = tempfile.mkstemp(prefix=f'.{path.name}.', dir=path.parent)
    try:
        with os.fdopen(descriptor, 'wb') as stream:
            stream.write(content)
            stream.flush()
            os.fsync(stream.fileno())
        if path.exists():
            os.chmod(temporary, path.stat().st_mode & 0o777)
        os.replace(temporary, path)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def commit_inputs(updates, expected, validate):
    """Rollback all outputs on a caught write/validation failure, including Ctrl-C."""
    for path, original in expected.items():
        if path.read_bytes() != original:
            raise ValueError(f'{path}: changed during synchronization; retry after review')
    written = []
    try:
        for path, content in updates.items():
            if content != expected[path]:
                written.append(path)
                atomic_write(path, content)
        validate()
    except BaseException:
        for path in reversed(written):
            atomic_write(path, expected[path])
        raise


def synchronize(offline=False):
    root, fixture = verifier.ROOT, verifier.FIXTURE
    # Cooperating sync invocations serialize without touching tracked files.
    git_lock = Path(subprocess.check_output(
        ['git', 'rev-parse', '--git-path', 'frost-provider-sync.lock'], cwd=root, text=True).strip())
    if not git_lock.is_absolute():
        git_lock = root / git_lock
    with git_lock.open('a') as stream:
        try:
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise ValueError('another provider synchronization is running') from error
        production = verifier.load_lock(root / 'Cargo.lock')
        errors = verifier.dependency_errors(production)
        if errors:
            raise ValueError('\n'.join(errors))
        before = verifier.source_manifest()
        expected = {path: path.read_bytes() for path in
                    [*(fixture / name for name in verifier.LOCK_NAMES), verifier.MANIFEST]}
        with tempfile.TemporaryDirectory(prefix='frost-provider-sync-') as temporary:
            candidates = resolve_locks(root, Path(temporary), offline)
            errors = verifier.verify_locks(candidates)
            if errors:
                raise ValueError('\n'.join(errors))
            if verifier.source_manifest() != before:
                raise ValueError('reviewed inputs changed during synchronization; retry after review')
            updates = {fixture / name: (candidates / name).read_bytes()
                       for name in verifier.LOCK_NAMES}
            current = before
            for path, content in updates.items():
                current['lockfiles'][str(path.relative_to(root))] = hashlib.sha256(content).hexdigest()
            updates[verifier.MANIFEST] = (json.dumps(current, indent=2) + '\n').encode()
            commit_inputs(updates, expected, check)
        return check()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--check', action='store_true', help='read-only offline preflight (default)')
    mode.add_argument('--write', action='store_true',
                      help='resolve both locks and refresh hashes after reviewing source changes')
    parser.add_argument('--offline', action='store_true', help='also prohibit network for Cargo --write')
    arguments = parser.parse_args()
    try:
        current = synchronize(arguments.offline) if arguments.write else check()
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        parser.exit(1, f'{error}\n')
    print(json.dumps({'status': 'pass', 'mode': 'write' if arguments.write else 'check',
                      'source_files': len(current['files']), 'fixture_locks': 2,
                      'production_manifest_sha256': current['production_manifest_sha256'],
                      'lockfiles': current['lockfiles']}))


if __name__ == '__main__':
    main()
