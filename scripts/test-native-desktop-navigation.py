#!/usr/bin/env python3
"""Navigation observer regressions; real compositor/PTY execution is separate."""
import importlib.util
import tempfile
import json
import struct
from types import SimpleNamespace
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('smoke', Path(__file__).with_name('native-desktop-smoke.py'))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


def rows(text, line='1'):
    return [dict(level='5', text=word, left=str(index * 50), top='20',
                 width='45', height='15', page_num='1', block_num='1',
                 par_num='1', line_num=line) for index, word in enumerate(text.split())]


api = rows('New chat API conversation AI Chats not configured')
terminal = rows('Workspace / frost Block session Local API CONVERSATIONS New chat')
assert module.Smoke.surface_state(api) == 'api'
assert module.Smoke.surface_state(terminal) == 'terminal'
assert module.Smoke.surface_state(rows('Workspace / frost Chat session Local')) == 'terminal'
assert module.Smoke.surface_state(rows('API CONVERSATIONS')) is None
assert module.Smoke.surface_state(rows('Workspace / frost')) is None
assert module.Smoke.surface_state(api + terminal) is None

# Intentional API navigation releases the API once. An already visible
# terminal must send no Escape, preserving the first shell byte.
for states, expected in [([api, terminal], ['Escape']), ([terminal], [])]:
    with tempfile.TemporaryDirectory() as directory:
        smoke = module.Smoke(Path('/not-executed'), 'x11', Path(directory))
        keys = []
        iterator = iter(states)
        def observe(label):
            smoke._frame_number = getattr(smoke, '_frame_number', 0) + 1
            return str(smoke._frame_number), next(iterator)
        smoke.observe_frame = observe
        smoke.key = keys.append
        smoke.select_terminal()
        assert keys == expected, keys
        smoke.close()

# Fresh-launch smoke must reject the former background focus steal without
# silently repairing it with Escape. Preserve the observed frame as evidence.
for state, rejected in [(api, True), (terminal, False)]:
    with tempfile.TemporaryDirectory() as directory:
        smoke = module.Smoke(Path('/not-executed'), 'x11', Path(directory))
        keys = []
        def observe(label):
            smoke._frame_number = 1
            return 'startup', state
        smoke.observe_frame = observe
        smoke.key = keys.append
        try:
            smoke.select_terminal(require_terminal=True)
        except AssertionError as error:
            assert rejected and 'migration opened' in str(error)
        else:
            assert not rejected
        assert keys == []
        assert list(Path(directory).glob('terminal-owner-*.json'))
        smoke.close()

warning = rows('Closing Frost Eva disconnected shared body hidden Close anyway')
assert module.Smoke.close_button(warning) is not None
assert module.Smoke.close_button(rows('Closing Frost Work is still running Close anyway')) is None
assert module.Smoke.close_button(rows('Eva disconnected Close anyway')) is None
assert module.Smoke.close_button(warning + rows('Close anyway', line='2')) is None

# Repeated observations can request the same parking spot. Require the
# server's exact position every time, without waiting for a motion event.
with tempfile.TemporaryDirectory() as directory:
    smoke = module.Smoke(Path('/not-executed'), 'x11', Path(directory))
    with patch.object(smoke, 'run') as move:
        move.return_value = SimpleNamespace(stdout='X=1279\nY=450\nSCREEN=0\nWINDOW=543\n')
        for _ in range(2):
            smoke.park_x11_pointer(1279, 450)
        assert move.call_count == 2
        assert all(call.args[0] == ['xdotool', 'mousemove', '1279', '450',
                                    'getmouselocation', '--shell'] for call in move.call_args_list)
        for reply in ('X=1278\nY=450\n', 'X=1279\nY=449\n', 'X=1279\n'):
            move.return_value = SimpleNamespace(stdout=reply)
            try:
                smoke.park_x11_pointer(1279, 450)
            except RuntimeError as error:
                assert 'missed parking position' in str(error)
            else:
                raise AssertionError('Unverified parking position accepted')
    smoke.close()

# Crop coordinates are mapped back onto the original compositor frame. The
# observed dialog text is still mandatory; the crop is not click permission.
with tempfile.TemporaryDirectory() as directory:
    smoke = module.Smoke(Path('/not-executed'), 'wayland', Path(directory))
    header = b'\x89PNG\r\n\x1a\n' + b'\0' * 8 + struct.pack('>II', 1280, 900)
    smoke.screenshot = lambda name: (Path(directory) / (name + '.png')).write_bytes(header)
    columns = ['level', 'text', 'left', 'top', 'width', 'height']
    tsv = '\t'.join(columns) + '\n5\tObserved\t303\t606\t120\t30\n'
    commands = []
    def run(command, **kwargs):
        commands.append(command)
        return SimpleNamespace(stdout=tsv if command[0] == 'tesseract' else '')
    smoke.run = run
    name, observed = smoke.observe_frame('close-crop', enhanced=True)
    assert commands[0][2:5] == ['-crop', '768x270+256+315', '+repage']
    assert [observed[0][key] for key in ('left', 'top', 'width', 'height')] == ['357', '517', '40', '10']
    assert module.Smoke.close_button(observed) is None
    assert json.loads((Path(directory) / (name + '.ocr-transform.json')).read_text())['crop'] == [256, 315, 768, 270]
    smoke.close()

# A standard frame uses the recorded palette transform without changing
# click coordinates or relaxing the required visible owner labels.
with tempfile.TemporaryDirectory() as directory:
    smoke = module.Smoke(Path('/not-executed'), 'x11', Path(directory))
    smoke.screenshot = lambda name: (Path(directory) / (name + '.png')).write_bytes(b'raw-frame')
    tsv = 'level\ttext\tleft\ttop\twidth\theight\n5\tObserved\t101\t202\t40\t10\n'
    commands = []
    def run(command, **kwargs):
        commands.append(command)
        return SimpleNamespace(stdout=tsv if command[0] == 'tesseract' else '')
    smoke.run = run
    for backend, transform in [
        ('x11', ['-colorspace', 'Gray', '-level', '15%,85%', '-negate']),
        ('wayland', ['-colorspace', 'Gray', '-negate']),
    ]:
        commands.clear()
        smoke.backend = backend
        assert smoke.full_frame_ocr_transform(scale=3) == [
            '-colorspace', 'Gray', '-level', '20%,65%', '-negate']
        name, observed = smoke.observe_frame('standard')
        assert commands[0][2:-1] == transform
        assert commands[1][1] == str(Path(directory) / (name + '.ocr.png'))
        assert [observed[0][key] for key in ('left', 'top', 'width', 'height')] == ['101', '202', '40', '10']
        assert (Path(directory) / (name + '.png')).read_bytes() == b'raw-frame'
        assert json.loads((Path(directory) / (name + '.ocr-transform.json')).read_text()) == {
            'raw_frame': name + '.png', 'scale': 1, 'algorithm': 'ImageMagick ' + ' '.join(transform)}
        assert module.Smoke.surface_state(observed) is None
    smoke.close()

print('Native visible-owner navigation and exact disconnected-close observation passed')

# The recovery banner moves the column body. Absolute native overlays must
# reserve that same height, or the real recovery/preservation text is covered.
source = (Path(__file__).resolve().parents[1] / 'src/native_shell.rs').read_text()
workspace = ''.join(source.split('    pub(crate) fn reference_workspace', 1)[1].split())
for contract in ('y:layout.rail.y+recovery_height',
                 'height:(layout.rail.height-recovery_height).max(0.0)',
                 'top:layout.center.y+recovery_height'):
    assert contract in workspace, contract

# Readiness may retry observation, never paste. Wrong bytes or owner death
# cannot count as ready, even when the clipboard tool exits successfully.
with tempfile.TemporaryDirectory() as directory:
    smoke = module.Smoke(Path('/not-executed'), 'wayland', Path(directory))
    owner = SimpleNamespace(poll=lambda: None)
    observations = [SimpleNamespace(returncode=1, stdout=b''),
                    SimpleNamespace(returncode=0, stdout=b'old'),
                    SimpleNamespace(returncode=0, stdout=b'expected')]
    with patch.object(module.subprocess, 'run', side_effect=observations) as probe, \
            patch.object(module.time, 'sleep'):
        smoke.wait_clipboard_owner(owner, b'expected', 'test')
        assert probe.call_count == 3
        assert all(call.args[0] == ['wl-paste', '--no-newline'] for call in probe.call_args_list)
    with patch.object(module.subprocess, 'run') as probe:
        try:
            smoke.wait_clipboard_owner(SimpleNamespace(poll=lambda: 1), b'x', 'dead')
        except AssertionError as error:
            assert 'owner exited' in str(error)
        else:
            raise AssertionError('dead owner accepted')
        probe.assert_not_called()
    smoke.close()
