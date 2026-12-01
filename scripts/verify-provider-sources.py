#!/usr/bin/env python3
"""Verify provider inputs offline. Refresh hashes only after reviewing the source diff."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / 'scripts/provider-acceptance'
MANIFEST = FIXTURE / 'source-manifest.json'
VENDORS = ('window_clipboard', 'clipboard_x11', 'clipboard_wayland', 'smithay-clipboard', 'wayland-client')
HELPERS = ('scripts/native-desktop-smoke.py', 'scripts/native-clipboard-owner.c',
           'scripts/protocols/wlr-data-control-unstable-v1.xml')
FIXTURE_ID = ('frost-provider-acceptance', '0.0.0', None, None)


def digest(path):
    return hashlib.sha256((ROOT / path).read_bytes()).hexdigest()


def source_manifest():
    files = []
    for name in VENDORS:
        paths = subprocess.check_output(
            ['git', 'ls-files', '-z', '--cached', '--others', '--exclude-standard', '--', f'vendor/{name}/'],
            cwd=ROOT,
        ).decode().split('\0')
        tracked = sorted(set(filter(None, paths)))
        if f'vendor/{name}/Cargo.toml' not in tracked:
            raise ValueError(f'missing reviewed provider: {name}')
        files.extend(tracked)
    return {
        'production_manifest_sha256': digest('Cargo.toml'),
        'files': [{'path': path, 'sha256': digest(path)} for path in [*files, *HELPERS]],
    }


def identities(path):
    with path.open('rb') as stream:
        packages = tomllib.load(stream)['package']
    return {(p['name'], p['version'], p.get('source'), p.get('checksum')) for p in packages}


def verify_locks():
    production = identities(ROOT / 'Cargo.lock')
    errors = []
    for name, allowed in [('Cargo.lock', {FIXTURE_ID}), ('smithay-tests.lock', set())]:
        extra = identities(FIXTURE / name) - production
        for pkg in sorted(extra - allowed, key=repr):
            candidates = sorted((p for p in production if p[0] == pkg[0]), key=repr)
            errors.append(f'{name}: unexpected {pkg}; production candidates: {candidates}')
        for pkg in allowed - extra:
            errors.append(f'{name}: missing fixture-only identity {pkg}')
    return errors


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--refresh-hashes', action='store_true',
                        help='write hashes for reviewed inputs after both lock checks pass')
    args = parser.parse_args()
    errors = verify_locks()
    current = source_manifest()
    if args.refresh_hashes and not errors:
        MANIFEST.write_text(json.dumps(current, indent=2) + '\n')
    frozen = json.loads(MANIFEST.read_text())
    if current['production_manifest_sha256'] != frozen['production_manifest_sha256']:
        errors.append('Cargo.toml: production manifest SHA-256 changed')
    records = {r['path']: r['sha256'] for r in frozen['files']}
    if len(records) != len(frozen['files']):
        errors.append('duplicate path in source-manifest.json')
    actual = {r['path']: r['sha256'] for r in current['files']}
    for path in sorted(records.keys() | actual.keys()):
        if records.get(path) != actual.get(path):
            errors.append(f'{path}: recorded={records.get(path)} actual={actual.get(path)}')
    if errors:
        sys.exit('\n'.join(errors))
    print(json.dumps({'status': 'pass', 'source_files': len(actual), 'fixture_locks': 2}))


if __name__ == '__main__':
    main()
