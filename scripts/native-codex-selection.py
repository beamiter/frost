#!/usr/bin/env python3
"""Private X11 regression for Codex drag selection and application mouse input.

Requires Xvfb, xdotool, xclip, ImageMagick, Pillow and a Vulkan-capable Frost
binary. Uses isolated HOME/XDG directories and a copied Python executable named
codex, whose real foreground process is recognized by Frost's normal detection.
"""
import argparse
import importlib.util
import json
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import time

from PIL import Image

ROOT = Path(__file__).resolve().parents[1]
MARKER = 'SELECT_TARGET_0123456789_ABCDEFGHIJKLMNOPQRSTUVWXYZ'
COLOR = (231, 37, 213)
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--binary', type=Path, required=True)
parser.add_argument('--output', type=Path, required=True)
parser.add_argument('--mode', choices=['block', 'chat', 'unified', 'shell'], default='block')
args = parser.parse_args()
sys.dont_write_bytecode = True
out = args.output.resolve()
out.mkdir(parents=True, exist_ok=False, mode=0o700)
spec = importlib.util.spec_from_file_location('native_smoke', ROOT / 'scripts/native-desktop-smoke.py')
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
s = m.Smoke(args.binary.resolve(strict=True), 'x11', out)
result = {'status': 'running', 'mode': args.mode, 'cases': [],
          'scope': 'synthetic foreground Codex on private X11 desktop'}


def events():
    path = out / 'mouse.jsonl'
    return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []


def marker_bounds(label):
    s.screenshot(label)
    with Image.open(out / (label + '.png')) as image:
        image = image.convert('RGB')
        points = [(x, y) for y in range(image.height) for x in range(image.width)
                  if sum(abs(a - b) for a, b in zip(image.getpixel((x, y)), COLOR)) < 12]
    assert len(points) > 200, 'Fixture marker was not painted'
    return min(x for x, _ in points), min(y for _, y in points), max(x for x, _ in points), max(y for _, y in points)


def click(x, y, label):
    before = len(events())
    s.run(['xdotool', 'mousemove', str(x), str(y), 'mousedown', '1'])
    time.sleep(0.2)
    assert len(events()) == before, 'Mouse down before click or drag was known'
    s.run(['xdotool', 'mouseup', '1'])
    m.wait_for(lambda: len(events()) >= before + 2, 'application click pair', timeout=5)
    pair = events()[before:]
    assert [(e['code'], e['action']) for e in pair] == [(0, 'M'), (0, 'm')], pair
    assert pair[0]['col'] == pair[1]['col'] and pair[0]['row'] == pair[1]['row'], pair
    result['cases'].append(label)


def drag_copy(bounds, label):
    left, top, right, bottom = bounds
    y = (top + bottom) // 2
    for selection in ['primary', 'clipboard']:
        s.run(['xclip', '-selection', selection], input=b'UNSELECTED')
    before = len(events())
    s.run(['xdotool', 'mousemove', str(left + 1), str(y), 'mousedown', '1'])
    time.sleep(0.1)
    for step in range(1, 9):
        x = round(left + (right - left) * step / 8)
        s.run(['xdotool', 'mousemove', str(x), str(y)])
        time.sleep(0.05)
    s.screenshot(label + '-held')
    s.run(['xdotool', 'mouseup', '1'])
    time.sleep(0.3)
    primary = subprocess.run(['xclip', '-o', '-selection', 'primary'], env=s.env,
                             capture_output=True, timeout=3)
    assert primary.returncode == 0, (label, 'PRIMARY unavailable', primary.stderr,
                                     'application mouse reports', events()[before:])
    s.key('c', ('ctrl', 'shift'))
    clipboard = s.run(['xclip', '-o', '-selection', 'clipboard'], capture_output=True).stdout
    assert primary.stdout == clipboard == MARKER.encode(), (label, primary.stdout, clipboard)
    assert events()[before:] == [], ('Drag leaked application mouse reports', events()[before:])
    s.screenshot(label + '-copied')
    result['cases'].append(label)


def rectangle(bounds):
    left, top, right, bottom = bounds
    start = (left + 1, (top + bottom) // 2)
    end = (left + round(6.5 * (right - left + 1) / len(MARKER)), start[1] + bottom - top + 1)
    before = len(events())
    s.run(['xdotool', 'keydown', 'Alt_L', 'mousemove', *map(str, start), 'mousedown', '1'])
    time.sleep(0.1)
    s.run(['xdotool', 'mousemove', *map(str, end), 'mouseup', '1', 'keyup', 'Alt_L'])
    time.sleep(0.2)
    primary = s.run(['xclip', '-o', '-selection', 'primary'], capture_output=True).stdout
    assert primary == b'SELECT_\nSECOND_', primary
    assert events()[before:] == [], events()[before:]
    result['cases'].append('alt-rectangle')


def selection_pixels(bounds):
    left, top, right, bottom = bounds
    cw, ch = (right - left + 1) / len(MARKER), bottom - top + 1
    y = (top + bottom) // 2
    # Blank cells exercise the overlay itself, independently of text rasterizing.
    probes = [(round(left + 56.5 * cw), y),
              (round(left - 1.5 * cw), y + ch)]
    with Image.open(out / 'fixture.png') as image:
        baseline = [image.convert('RGB').getpixel(point) for point in probes]

    def observe(label, selected):
        s.screenshot(label)
        with Image.open(out / (label + '.png')) as image:
            image = image.convert('RGB')
            pixels = [image.getpixel(point) for point in probes]
        delta = [max(abs(a - b) for a, b in zip(pixel, base))
                 for pixel, base in zip(pixels, baseline)]
        result.setdefault('selection_pixels', []).append(
            {'frame': label, 'probes': probes, 'rgb': pixels, 'delta': delta})
        assert all(d > 20 if selected else d < 8 for d in delta), (label, selected, delta)

    def update(label, data):
        temporary = out / 'control.tmp'
        temporary.write_text(json.dumps({'id': label, 'data': data}))
        temporary.replace(out / 'control.json')
        m.wait_for(lambda: (out / 'control-ack').exists()
                   and (out / 'control-ack').read_text() == label, label)
        time.sleep(0.2)

    # Release a normal selection spanning the first line's trailing blank cells
    # and the second line's leading blank cells, as in a real transcript drag.
    click(round(left + 20 * cw), y, 'before-multiline-selection')
    before = len(events())
    s.run(['xdotool', 'mousemove', str(left + 1), str(y), 'mousedown', '1'])
    time.sleep(0.1)
    s.run(['xdotool', 'mousemove', str(round(left + 9.5 * cw)), str(y + ch),
           'mouseup', '1'])
    time.sleep(0.3)
    assert events()[before:] == [], events()[before:]
    observe('multiline-released', True)
    for index, foreground in enumerate(['31', '32', '34']):
        # The spinner is beyond the selection's final column. Foreground color
        # changes inside the selection preserve every selected character.
        update('style-' + str(index), '\x1b[?2026h\x1b[3;4H\x1b[' + foreground
               + 'm\x1b[48;2;231;37;213m' + MARKER + '\x1b[0m\x1b[4;65H' + '|/-'[index]
               + '\x1b[?2026l')
        observe('multiline-style-' + str(index), True)
    update('partial-off', '\x1b[?2026h\x1b[?1002l\x1b[4;65H*')
    observe('multiline-partial-mouse-off', True)
    update('partial-end', '\x1b[?1002h\x1b[?2026l')
    observe('multiline-partial-complete', True)
    update('changed-text', '\x1b[?2026h\x1b[4;4HCHANGE_ROW\x1b[?2026l')
    observe('multiline-invalidated', False)
    update('original-returned', '\x1b[?2026h\x1b[4;4HSECOND_ROW\x1b[?2026l')
    observe('multiline-still-invalidated', False)
    result['cases'].append('multiline-selection-pixels')


try:
    fixture = out / 'fixture'
    fixture.mkdir()
    codex = fixture / 'codex'
    shutil.copy2('/usr/bin/python3', codex)
    program = fixture / 'app.py'
    program.write_text(r'''
import json, os, re, select, sys, termios, time, tty
from pathlib import Path
root = Path(sys.argv[1])
marker = sys.argv[2]
old = termios.tcgetattr(0)
tty.setraw(0)
pattern = re.compile(rb'\x1b\[<(\d+);(\d+);(\d+)([Mm])')
pending = b''
frame = 0

def paint():
    global frame
    frame += 1
    # Keep the selection row stationary while a separate status row redraws.
    data = ('\x1b[?2026h\x1b[3;4H\x1b[38;2;0;0;0m'
            '\x1b[48;2;231;37;213m' + marker + '\x1b[0m'
            '\x1b[4;4HSECOND_ROW'
            '\x1b[6;4Hframe ' + str(frame) + '\x1b[K\x1b[?2026l')
    os.write(1, data.encode())
    (root / 'frame').write_text(str(frame))

try:
    os.write(1, b'\x1b[?1049h\x1b[2J\x1b[?25l\x1b[?1002h\x1b[?1006h')
    paint()
    (root / 'ready.json').write_text(json.dumps({'pid': os.getpid(),
        'pgid': os.getpgrp(), 'tpgid': os.tcgetpgrp(0),
        'executable': str(Path('/proc/self/exe').resolve())}))
    with (root / 'mouse.jsonl').open('a', buffering=1) as log:
        while True:
            if select.select([0], [], [], 0.04)[0]:
                data = os.read(0, 4096)
                if not data or b'\x03' in data:
                    break
                pending += data
                while match := pattern.search(pending):
                    code, col, row, action = match.groups()
                    log.write(json.dumps({'code': int(code), 'col': int(col),
                        'row': int(row), 'action': action.decode()}) + '\n')
                    pending = pending[match.end():]
                pending = pending[-128:]
            control = root / 'control.json'
            if control.exists():
                command = json.loads(control.read_text())
                control.unlink()
                os.write(1, command['data'].encode())
                (root / 'control-ack').write_text(command['id'])
            if (root / 'switch').exists():
                # Keep the same PTY and replace the foreground process with
                # a regular application requesting exactly the same modes.
                (root / 'switch').unlink()
                os.write(1, b'\x1b[?1002l\x1b[?1006l\x1b[?1049l')
                termios.tcsetattr(0, termios.TCSANOW, old)
                os.execv('/usr/bin/python3', ['python3', *sys.argv])
            if (root / 'redraw').exists():
                paint()
finally:
    os.write(1, b'\x1b[?1002l\x1b[?1006l\x1b[?25h\x1b[?1049l')
    termios.tcsetattr(0, termios.TCSANOW, old)
''')
    xvfb = s.spawn(['Xvfb', '-displayfd', '1', '-screen', '0', '1280x900x24',
                    '-nolisten', 'tcp', '-noreset'], 'xvfb')
    display = m.wait_for(lambda: next((line for line in (out / 'xvfb.log').read_text().splitlines()
                                      if line.isdecimal()), None), 'private X display')
    s.env['DISPLAY'] = ':' + display
    m.wait_for(lambda: subprocess.run(['xdpyinfo'], env=s.env, stdout=subprocess.DEVNULL,
                                      stderr=subprocess.DEVNULL, timeout=3).returncode == 0,
               'private X display readiness')
    workspace = Path(s.env['XDG_RUNTIME_DIR']) / 'workspace'
    workspace.mkdir(mode=0o700)
    s.env['JTERM_WORKSPACE_STATE_DIR'] = str(workspace)
    host = s.spawn([str(s.binary), '--jterm-session-host'], 'workspace-host')
    m.wait_for((workspace / 'run/host.sock').is_socket, 'private workspace host')
    assert host.poll() is None
    s.config.write_text(f'shell = "/bin/bash"\nterminal_mode = "{args.mode}"\nrestore_session = false\n'
                        'eva_companion_enabled = false\nascii_organism_enabled = false\n'
                        'agent_workspace_enabled = false\ninitial_width = 1100\ninitial_height = 760\n'
                        'font_family = "DejaVu Sans Mono"\nfont_size = 14\n')
    s.config.chmod(0o600)
    app = s.spawn([str(s.binary)], 'frost')

    def focus_window():
        probe = subprocess.run(['xdotool', 'search', '--onlyvisible', '--classname',
                                'io.github.beamiter.frost'], env=s.env,
                               capture_output=True, text=True, timeout=3)
        if probe.returncode or not probe.stdout.strip():
            return None
        window = probe.stdout.splitlines()[-1]
        s.run(['xdotool', 'windowfocus', '--sync', window])
        return window

    m.wait_for(focus_window, 'Frost window')
    time.sleep(1)
    s.run(['xdotool', 'mousemove', '110', '126', 'click', '1'])
    s.text(shlex.join([str(codex), str(program), str(out), MARKER]))
    s.key('Return')
    m.wait_for((out / 'ready.json').exists, 'foreground Codex fixture')
    ready = json.loads((out / 'ready.json').read_text())
    assert ready['pgid'] == ready['tpgid'] and Path(ready['executable']) == codex, ready
    result['fixture'] = ready
    time.sleep(0.4)
    bounds = marker_bounds('fixture')
    left, top, right, bottom = bounds
    x, y = (left + right) // 2, (top + bottom) // 2

    click(x, y, 'application-click')
    before = len(events())
    s.run(['xdotool', 'click', '4'])
    m.wait_for(lambda: len(events()) > before, 'application wheel', timeout=5)
    assert all(e['code'] == 64 and e['action'] == 'M' for e in events()[before:]), events()[before:]
    result['cases'].append('application-wheel')
    time.sleep(0.5)
    drag_copy(bounds, 'idle-drag')
    rectangle(bounds)
    (out / 'redraw').touch()
    frame = int((out / 'frame').read_text() or '0')
    m.wait_for(lambda: int((out / 'frame').read_text() or '0') >= frame + 3,
               'continuous synchronized output')
    click(x, y, 'live-click')
    drag_copy(bounds, 'live-drag')
    assert int((out / 'frame').read_text() or '0') > frame + 3, 'Fixture stopped redrawing'

    # A takeover while held must neither leak a release nor leave a frozen frame.
    (out / 'redraw').unlink()
    time.sleep(0.2)
    selection_pixels(bounds)
    before = len(events())
    s.run(['xdotool', 'mousemove', str(x), str(y), 'mousedown', '1'])
    time.sleep(0.1)
    (out / 'ready.json').unlink()
    (out / 'switch').touch()
    m.wait_for((out / 'ready.json').exists, 'ordinary fullscreen application')
    time.sleep(0.3)
    s.run(['xdotool', 'mouseup', '1'])
    time.sleep(0.2)
    assert events()[before:] == [], events()[before:]
    s.run(['xdotool', 'mousemove', str(left + 1), str(y), 'mousedown', '1'])
    time.sleep(0.1)
    s.run(['xdotool', 'mousemove', str(right), str(y), 'mouseup', '1'])
    m.wait_for(lambda: len(events()) >= before + 3, 'ordinary application drag', timeout=5)
    reports = [(e['code'], e['action']) for e in events()[before:]]
    assert reports[0] == (0, 'M') and (32, 'M') in reports and reports[-1] == (0, 'm'), reports
    result['cases'].append('application-takeover')
    result['status'] = 'pass'
except Exception as error:
    result.update(status='fail', error=repr(error))
    try:
        s.screenshot('failure')
    except Exception:
        pass
    raise
finally:
    s.close()
    (out / 'result.json').write_text(json.dumps(result, indent=2))
