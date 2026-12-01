#!/usr/bin/env python3
"""Verify provider inputs offline. Refresh hashes only after reviewing the source diff."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / 'scripts/provider-acceptance'
MANIFEST = FIXTURE / 'source-manifest.json'
VENDORS = ('window_clipboard', 'clipboard_x11', 'clipboard_wayland',
           'smithay-clipboard', 'wayland-client', 'winit')
HELPERS = ('scripts/native-desktop-smoke.py', 'scripts/native-provider-acceptance.py',
           'scripts/native-clipboard-owner.c', 'scripts/protocols/wlr-data-control-unstable-v1.xml',
           'scripts/prepare-provider-tests.py', 'scripts/provider_test_workspace.py',
           'scripts/isolated_cargo.py', 'scripts/record-cargo-test-artifact.py',
           'scripts/verify-provider-sources.py', 'scripts/sync-provider-inputs.py',
           'scripts/provider-acceptance/Cargo.toml')
FIXTURE_ID = ('frost-provider-acceptance', '0.0.0', None, None)
LOCK_NAMES = ('Cargo.lock', 'smithay-tests.lock')
REQUIRED_PROVIDERS = {'Cargo.lock': VENDORS,
                      'smithay-tests.lock': ('smithay-clipboard', 'wayland-client')}


def digest(path):
    return hashlib.sha256((ROOT / path).read_bytes()).hexdigest()


def tracked_paths(directory):
    paths = subprocess.check_output(
        ['git', 'ls-files', '-z', '--cached', '--others', '--exclude-standard', '--', directory],
        cwd=ROOT,
    ).decode().split('\0')
    return sorted(set(filter(None, paths)))


def source_manifest():
    files = []
    for name in VENDORS:
        tracked = tracked_paths(f'vendor/{name}/')
        if f'vendor/{name}/Cargo.toml' not in tracked:
            raise ValueError(f'missing reviewed provider: {name}')
        files.extend(tracked)
    fixture_sources = tracked_paths('scripts/provider-acceptance/src/')
    if 'scripts/provider-acceptance/src/main.rs' not in fixture_sources:
        raise ValueError('missing provider fixture entry point')
    lockfiles = ['Cargo.lock', *(f'scripts/provider-acceptance/{name}' for name in LOCK_NAMES)]
    return {
        'production_manifest_sha256': digest('Cargo.toml'),
        'lockfiles': {path: digest(path) for path in lockfiles},
        'files': [{'path': path, 'sha256': digest(path)}
                  for path in sorted(set([*files, *HELPERS, *fixture_sources]))],
    }


def package_identity(package):
    return (package['name'], package['version'], package.get('source'), package.get('checksum'))


def load_lock(path):
    """Reject malformed or duplicate identities before doing subset comparisons."""
    with path.open('rb') as stream:
        data = tomllib.load(stream)
    packages = data.get('package')
    if data.get('version') not in (3, 4) or not isinstance(packages, list) or not packages:
        raise ValueError('expected a nonempty Cargo v3/v4 package graph')
    seen = set()
    for package in packages:
        if not isinstance(package, dict) or any(
                not isinstance(package.get(key), str) or not package[key]
                for key in ('name', 'version')):
            raise ValueError('package needs a name and version')
        source, checksum = package.get('source'), package.get('checksum')
        if source is not None and not isinstance(source, str):
            raise ValueError(f'{package["name"]}: invalid source')
        if checksum is not None and (
                not isinstance(checksum, str) or not re.fullmatch(r'[0-9a-f]{64}', checksum)):
            raise ValueError(f'{package["name"]}: invalid checksum')
        if source and source.startswith('registry+') and checksum is None:
            raise ValueError(f'{package["name"]}: missing registry checksum')
        identity = package_identity(package)[:3]
        if identity in seen:
            raise ValueError(f'duplicate package identity: {identity}')
        seen.add(identity)
        dependencies = package.get('dependencies', [])
        if not isinstance(dependencies, list) or any(not isinstance(d, str) for d in dependencies):
            raise ValueError(f'{package["name"]}: invalid dependencies')
    return packages


def identities(path):
    return {package_identity(package) for package in load_lock(path)}


def dependency_errors(packages):
    """Every Cargo lock reference must resolve exactly once, including qualified refs."""
    errors = []
    by_name = {}
    for package in packages:
        by_name.setdefault(package['name'], []).append(package)
    for package in packages:
        for reference in package.get('dependencies', []):
            match = re.fullmatch(r'([^\s]+)(?: ([^\s]+))?(?: \((.+)\))?', reference)
            candidates = []
            if match:
                name, version, source = match.groups()
                candidates = [p for p in by_name.get(name, [])
                              if (version is None or p['version'] == version)
                              and (source is None or p.get('source') == source)]
            if len(candidates) != 1:
                errors.append(f'{package["name"]}: dependency {reference!r} resolves to '
                              f'{len(candidates)} packages; expected exactly one')
    return errors


def verify_locks(fixture=None):
    fixture = FIXTURE if fixture is None else Path(fixture)
    errors = []
    try:
        production_packages = load_lock(ROOT / 'Cargo.lock')
    except (OSError, ValueError) as error:
        return [f'production Cargo.lock: {error}']
    production = {package_identity(p) for p in production_packages}
    errors.extend(f'production Cargo.lock: {e}' for e in dependency_errors(production_packages))
    for name in LOCK_NAMES:
        try:
            packages = load_lock(fixture / name)
        except (OSError, ValueError) as error:
            errors.append(f'{name}: {error}')
            continue
        actual = {package_identity(p) for p in packages}
        allowed = {FIXTURE_ID} if name == 'Cargo.lock' else set()
        extra = actual - production
        for package in sorted(extra - allowed, key=repr):
            candidates = sorted((p for p in production if p[0] == package[0]), key=repr)
            errors.append(f'{name}: unexpected {package}; production candidates: {candidates}')
        for package in allowed - extra:
            errors.append(f'{name}: missing fixture-only identity {package}')
        for provider in REQUIRED_PROVIDERS[name]:
            expected = {p for p in production if p[0] == provider and p[2] is None}
            if len(expected) != 1 or not expected <= actual:
                errors.append(f'{name}: missing reviewed provider {provider}: {sorted(expected, key=repr)}')
        errors.extend(f'{name}: {e}' for e in dependency_errors(packages))
    return errors


def verify_hashes(current, frozen):
    errors = []
    if current['production_manifest_sha256'] != frozen.get('production_manifest_sha256'):
        errors.append('Cargo.toml: production manifest SHA-256 changed')
    if current['lockfiles'] != frozen.get('lockfiles'):
        for path, sha in current['lockfiles'].items():
            if frozen.get('lockfiles', {}).get(path) != sha:
                errors.append(f'{path}: lockfile SHA-256 changed or not recorded')
        if set(frozen.get('lockfiles', {})) - set(current['lockfiles']):
            errors.append('source-manifest.json: unexpected lockfile records')
    records = {r['path']: r['sha256'] for r in frozen['files']}
    if len(records) != len(frozen['files']):
        errors.append('duplicate path in source-manifest.json')
    actual = {r['path']: r['sha256'] for r in current['files']}
    for path in sorted(records.keys() | actual.keys()):
        if records.get(path) != actual.get(path):
            errors.append(f'{path}: recorded={records.get(path)} actual={actual.get(path)}')
    return errors


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--refresh-hashes', action='store_true',
                        help='write hashes for reviewed inputs after both lock checks pass')
    args = parser.parse_args()
    errors = verify_locks()
    try:
        current = source_manifest()
        if args.refresh_hashes and not errors:
            MANIFEST.write_text(json.dumps(current, indent=2) + '\n')
        frozen = json.loads(MANIFEST.read_text())
        errors.extend(verify_hashes(current, frozen))
    except (OSError, ValueError, KeyError, TypeError) as error:
        errors.append(f'source manifest: {error}')
    if errors:
        sys.exit('\n'.join(errors))
    print(json.dumps({'status': 'pass', 'source_files': len(current['files']), 'fixture_locks': 2,
                      'production_manifest_sha256': current['production_manifest_sha256'],
                      'lockfiles': current['lockfiles']}))


if __name__ == '__main__':
    main()
