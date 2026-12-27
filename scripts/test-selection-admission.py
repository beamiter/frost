#!/usr/bin/env python3
"""Run production selection admission and a failing pre-fix control.

Uses the exact locked release dependency identities in Frost's Cargo fingerprint.
Compiles the actual terminal modules without cfg(test), avoiding unrelated legacy
GUI fixtures. No parser, planner, selection or storage implementation is mocked.
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--deps', type=Path, default=ROOT / 'target/release/deps')
args = parser.parse_args()
deps = args.deps.resolve()
# Cargo supports both a flat deps directory and per-unit build outputs.
build = deps.parent / 'build'
per_unit = deps == build or (not deps.exists() and build.is_dir())
if per_unit:
    candidates = (fp for fp in build.glob('frost/*/fingerprint/bin-frost.json')
                  if (fp.parents[1] / 'out/frost').is_file())
    search_paths = sorted(build.glob('*/*/out'))
else:
    candidates = (deps.parent / '.fingerprint').glob('frost-*/bin-frost.json')
    search_paths = [deps]
fingerprints = sorted(candidates, key=lambda path: path.stat().st_mtime, reverse=True)
assert fingerprints, 'Build Frost release with --locked first'
app = json.loads(fingerprints[0].read_text())
artifacts = {name: [] for _, name, _, _ in app['deps']}
for path in search_paths:
    for library in path.glob('lib*-*.rlib'):
        name, suffix = library.stem[3:].rsplit('-', 1)
        if name not in artifacts:
            continue
        if per_unit:
            records = [path.parent / 'fingerprint' / ('lib-' + name + '.json')]
        else:
            records = (deps.parent / '.fingerprint').glob('*-' + suffix + '/lib-' + name + '.json')
        for fp in records:
            artifacts[name].append((library, fp))

libraries = []
for _, name, _, identity in app['deps']:
    matches = []
    for library, fp in artifacts[name]:
        checksum = fp.with_suffix('')
        if (checksum.exists() and json.loads(fp.read_text()).get('rustc') == app['rustc']
                and int.from_bytes(bytes.fromhex(checksum.read_text()), 'little') == identity):
            matches.append(library)
    assert len(matches) == 1, f'Missing or ambiguous production dependency: {name}; rebuild release'
    libraries += ['--extern', name + '=' + str(matches[0])]

with tempfile.TemporaryDirectory(prefix='frost-selection-admission-') as tmp:
    # Mirror the production module layout for explicit and implicit submodules.
    out = Path(tmp) / 'scripts'
    out.mkdir()
    for directory in ['src', 'vendor']:
        (Path(tmp) / directory).symlink_to(ROOT / directory, target_is_directory=True)
    shutil.copyfile(ROOT / 'src/terminal.rs', out / 'terminal.rs')
    shutil.copytree(ROOT / 'src/terminal', out / 'terminal')
    shutil.copyfile(ROOT / 'scripts/selection-admission-harness.rs', out / 'harness.rs')
    command = [os.environ.get('RUSTC', 'rustc'), '--edition=2021', '-C', 'opt-level=0',
               '-C', 'debug-assertions=off', *libraries]
    for path in search_paths:
        command.extend(['-L', 'dependency=' + str(path)])
    subprocess.run([*command, str(out / 'harness.rs'), '-o', str(out / 'selection')], check=True)
    subprocess.run([str(out / 'selection')], check=True)

    # Roll back only the bug fix in a temporary source copy. The same parser,
    # assertions and dependency graph must now reject the legitimate Block drag.
    chat = (out / 'terminal/chat_projection.rs').read_text()
    fix = '        policy.command_bubbles = key.command_bubbles;\n'
    assert chat.count(fix) == 1
    (out / 'terminal/chat_projection.rs').write_text(chat.replace(fix, ''))
    subprocess.run([*command, str(out / 'harness.rs'), '-o', str(out / 'control')], check=True)
    failed = subprocess.run([str(out / 'control')], capture_output=True, text=True)
    assert failed.returncode != 0 and 'drag, bubbles=false' in failed.stderr, failed.stderr
    print('PASS: removing the fix reproduces the Block drag failure')
