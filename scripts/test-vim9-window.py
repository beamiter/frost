#!/usr/bin/env python3
"""Exercise Frost's real Iced/Vim9 window with native XTest input.

Run under X11/Xvfb after cargo build --locked --bin frost:
  xvfb-run -a -s '-screen 0 1600x1000x24' python3 scripts/test-vim9-window.py target/debug/frost

Requires Python's standard library, xdotool, libX11, Vim 9 and ripgrep. All
files/configuration are isolated. Successful exit must be Vim's normal exit,
not a forced process termination or XDestroyWindow. This is not a Wayland or
physical-GPU/IME certification.
"""
from __future__ import annotations

from contextlib import contextmanager
import ctypes as C
import ctypes.util
import errno
import json
import os
import re
from pathlib import Path
import select
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time

from native_vim_snapshot import (VIM_RENDER_SAMPLE, FixtureSnapshotReader, require_unchanged_quickfix,
                                 validate_quickfix)


def require(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def vim_string(value: Path) -> str:
    return "'" + str(value).replace("'", "''") + "'"


def read(path: Path) -> str:
    try:
        return path.read_text()
    except FileNotFoundError:
        return ""


@contextmanager
def watch_search_exit(pid: int):
    """Track the exact job across the Stop click, independently of Vim's waitpid."""
    require(pid > 0, 'Invalid slow search PID')
    if hasattr(os, 'pidfd_open'):
        try:
            fd = os.pidfd_open(pid)
        except OSError as error:
            if error.errno not in (errno.ENOSYS, errno.EPERM):
                raise
        else:
            # A pidfd becomes readable on exit, even while the process is still
            # a zombie. kill(pid, 0) also succeeds for zombies and reused PIDs.
            try:
                yield lambda: bool(select.select([fd], [], [], 0)[0])
            finally:
                os.close(fd)
            return

    # Preserve the original probe on platforms without Linux pidfds.
    def pid_gone():
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return True
        return False

    yield pid_gone


def snapshot(path: Path) -> dict[str, bytes]:
    return {str(file.relative_to(path)): file.read_bytes() for file in path.rglob('*') if file.is_file()}


# The IDE's own bounded, data-only workbench store (jterm_core vim9_workspace):
# per-project panel layout/search options and palette command IDs. Everything
# else under XDG_STATE_HOME is terminal state the IDE must never touch.
IDE_WORKBENCH_STORE = re.compile(r'jterm/vim9/(?:workspace-[0-9a-f]{16}-frost|recent-commands)\.json')


def terminal_state(files: dict[str, bytes]) -> dict[str, bytes]:
    return {name: content for name, content in files.items() if not name.startswith('jterm/vim9/')}


def require_workbench_store_only(files: dict[str, bytes], forbidden: list[bytes]) -> None:
    for name, content in files.items():
        if not name.startswith('jterm/vim9/'):
            continue
        require(IDE_WORKBENCH_STORE.fullmatch(name) is not None, f'IDE wrote outside its workbench store: {name}')
        json.loads(content)
        require(not any(fragment in content for fragment in forbidden),
                f'IDE workbench store {name} is not data-only')


def edited_buffer(state_path: Path, expected_file: Path, expected_text: list[str]) -> bool:
    """Read Vim's actual current buffer, independently of TextChanged delivery."""
    try:
        state = json.loads(state_path.read_text())
    except (FileNotFoundError, json.JSONDecodeError):
        return False
    require(isinstance(state, dict), 'Invalid Vim sample: expected an object')
    require(type(state.get('buffer')) is int and state['buffer'] > 0,
            'Invalid Vim sample: missing buffer identity')
    require(isinstance(state.get('current'), str), 'Invalid Vim sample: missing current filename')
    require(type(state.get('modified')) is int and state['modified'] in (0, 1),
            'Invalid Vim sample: missing modified state')
    require(isinstance(state.get('text'), list) and all(isinstance(line, str) for line in state['text']),
            'Invalid Vim sample: missing buffer text')
    require(isinstance(state.get('buffers'), list), 'Invalid Vim sample: missing listed buffers')
    for buffer in state['buffers']:
        require(isinstance(buffer, dict) and type(buffer.get('number')) is int
                and isinstance(buffer.get('name'), str), 'Invalid Vim sample: invalid listed buffer')
    name = str(expected_file)
    return (state['current'] == name and state['modified'] == 1 and state['text'] == expected_text
            and any(buffer['number'] == state['buffer'] and buffer['name'] == name
                    for buffer in state['buffers']))


def input_readiness(sample: dict, expected_file: Path) -> bool:
    """Observe the authenticated producer and its native frame without sending a key."""
    render = sample.get('render', {})
    return (sample.get('connected') is True and type(sample.get('render_protocol')) is int
            and sample['render_protocol'] > 0 and sample.get('current') == str(expected_file)
            and sample.get('mode') == 'n' and sample.get('modified') == 0
            and render.get('supported') is True
            and type(render.get('rows')) is int and render['rows'] > 0
            and type(render.get('columns')) is int and render['columns'] > 0
            and render['rows'] == sample.get('screen_rows')
            and render['columns'] == sample.get('screen_columns'))


def x11_input_state() -> dict:
    """Read the server's focus and held keys without injecting any input."""
    lib = C.CDLL(ctypes.util.find_library('X11') or 'libX11.so.6')
    lib.XOpenDisplay.argtypes = [C.c_char_p]
    lib.XOpenDisplay.restype = C.c_void_p
    lib.XGetInputFocus.argtypes = [C.c_void_p, C.POINTER(C.c_ulong), C.POINTER(C.c_int)]
    lib.XQueryKeymap.argtypes = [C.c_void_p, C.POINTER(C.c_char)]
    lib.XCloseDisplay.argtypes = [C.c_void_p]
    display = lib.XOpenDisplay(None)
    require(bool(display), 'Cannot inspect the test X11 display')
    try:
        focus, revert_to = C.c_ulong(), C.c_int()
        lib.XGetInputFocus(display, C.byref(focus), C.byref(revert_to))
        keys = C.create_string_buffer(32)
        lib.XQueryKeymap(display, keys)
        return {'focus_window': focus.value, 'revert_to': revert_to.value,
                'pressed_keycodes': [key for key in range(256) if keys.raw[key // 8] & (1 << (key % 8))]}
    finally:
        lib.XCloseDisplay(display)


def preserve_failure(root: Path, window: int | None, error: BaseException, elapsed: float) -> None:
    """Keep the failed fixture and real state before terminating its process."""
    destination = Path(os.environ.get('FROST_VIM9_WINDOW_ARTIFACTS', str(root) + '-artifacts'))
    destination = destination.resolve() / root.name
    destination.mkdir(parents=True, exist_ok=False)
    report = {'error': repr(error), 'elapsed_seconds': elapsed, 'window': window,
              'legacy_observations': {name: read(root / name) for name in
                                      ('ready', 'mode', 'current', 'position', 'modified', 'windows', 'buffers')},
              'vim_state': read(root / 'diagnostic-state.json'),
              'quickfix_raw': read(root / 'quickfix.json')}
    pid = read(root / 'slow-search.pid').strip()
    if pid.isdecimal():
        report['slow_search_pid'] = int(pid)
        try:
            status = read(Path('/proc') / pid / 'status')
            report['slow_search_status'] = [line for line in status.splitlines()
                                            if line.startswith(('State:', 'PPid:', 'Sig', 'ShdPnd:'))]
        except OSError as capture_error:
            report['slow_search_error'] = repr(capture_error)
    try:
        report['x11'] = x11_input_state()
    except Exception as capture_error:
        report['x11_error'] = repr(capture_error)
    try:
        result = subprocess.run(['import', '-window', str(window) if window else 'root',
                                 str(destination / 'failure-window.png')],
                                capture_output=True, text=True, timeout=5)
        report['screenshot_returncode'] = result.returncode
        if result.stderr:
            report['screenshot_stderr'] = result.stderr
    except Exception as capture_error:
        report['screenshot_error'] = repr(capture_error)
    # Archive these synthetic files so upload-artifact does not reject the
    # deliberately exercised filename containing |. The original names and
    # vimrc remain intact inside the archive; omit runtime sockets and caches.
    try:
        with tarfile.open(destination / 'fixture.tar.gz', 'w:gz') as archive:
            for path in sorted(root.iterdir()):
                if path.name not in ('runtime', 'cache', 'diagnostic-state.json.tmp'):
                    archive.add(path, arcname='fixture/' + path.name)
    except Exception as capture_error:
        report['fixture_archive_error'] = repr(capture_error)
    (destination / 'failure.json').write_text(json.dumps(report, indent=2) + '\n')
    print('FAILURE EVIDENCE: ' + str(destination), file=sys.stderr, flush=True)
    print(json.dumps(report, indent=2), file=sys.stderr, flush=True)


def wm_delete(window: int) -> None:
    """Send the same ICCCM request as a WM close button, without destroying X resources."""
    lib = C.CDLL(ctypes.util.find_library('X11') or 'libX11.so.6')
    class Data(C.Union):
        _fields_ = [('b', C.c_char * 20), ('s', C.c_short * 10), ('l', C.c_long * 5)]
    class ClientMessage(C.Structure):
        _fields_ = [('type', C.c_int), ('serial', C.c_ulong), ('send_event', C.c_int),
                    ('display', C.c_void_p), ('window', C.c_ulong), ('message_type', C.c_ulong),
                    ('format', C.c_int), ('data', Data)]
    class Event(C.Union):
        _fields_ = [('client', ClientMessage), ('pad', C.c_long * 24)]
    lib.XOpenDisplay.argtypes = [C.c_char_p]
    lib.XOpenDisplay.restype = C.c_void_p
    lib.XInternAtom.argtypes = [C.c_void_p, C.c_char_p, C.c_int]
    lib.XInternAtom.restype = C.c_ulong
    lib.XSendEvent.argtypes = [C.c_void_p, C.c_ulong, C.c_int, C.c_long, C.POINTER(Event)]
    lib.XSendEvent.restype = C.c_int
    lib.XFlush.argtypes = [C.c_void_p]
    lib.XCloseDisplay.argtypes = [C.c_void_p]
    display = lib.XOpenDisplay(None)
    require(bool(display), 'Cannot open the test X11 display')
    try:
        event = Event()
        event.client.type = 33  # ClientMessage
        event.client.send_event = 1
        event.client.display = display
        event.client.window = window
        event.client.message_type = lib.XInternAtom(display, b'WM_PROTOCOLS', 0)
        event.client.format = 32
        event.client.data.l[0] = lib.XInternAtom(display, b'WM_DELETE_WINDOW', 0)
        require(lib.XSendEvent(display, window, 0, 0, C.byref(event)) != 0, 'WM close request was not delivered')
        lib.XFlush(display)
    finally:
        lib.XCloseDisplay(display)


def main() -> None:
    require(len(sys.argv) == 2, 'Usage: test-vim9-window.py PATH_TO_FROST')
    binary = Path(sys.argv[1]).resolve(strict=True)
    require(bool(os.environ.get('DISPLAY')), 'Run this test under X11 or xvfb-run')
    require(shutil.which('xdotool') is not None, 'Install xdotool')
    with tempfile.TemporaryDirectory(prefix='frost-vim9-window-') as directory:
        root = Path(directory)
        started = time.monotonic()
        window = None

        def trace(event: str, **details) -> None:
            with (root / 'input-timeline.jsonl').open('a') as timeline:
                timeline.write(json.dumps({'elapsed_seconds': time.monotonic() - started,
                                           'event': event, **details}) + '\n')

        home, project, state, data = [root / value for value in ('home', 'project', 'state', 'data')]
        for folder in (home, project, state, data, root / 'config', root / 'cache', root / 'runtime'):
            folder.mkdir(mode=0o700)
        # This suite exercises optional workbench controls. Native buffer smoke
        # coverage separately verifies the new chrome-free default viewport.
        frost_config = root / 'config' / 'frost'
        frost_config.mkdir()
        (frost_config / 'config.toml').write_text(
            '[vim9]\nnative_buffer = true\ntoolbar = true\n'
            'buffer_tabs = true\nstatus_bar = true\n'
            'project_panel = true\ntool_panel = true\n'
        )
        (frost_config / 'config.toml').chmod(0o600)
        (state / 'existing-workspace.bin').write_bytes(b'shell-state-must-remain-untouched\x00\xff')
        (data / 'existing-data.bin').write_bytes(b'existing-terminal-data\x00')
        before_state, before_data = snapshot(state), snapshot(data)
        first, second = project / 'first.txt', project / 'second odd |%#.txt'
        first.write_text('original\n')
        second.write_text('second\n')
        nested = project / 'src'
        nested.mkdir()
        quick_a, quick_b = nested / 'deep needle a.rs', nested / 'deep needle b.rs'
        quick_a.write_text('line one\nline two\nline three\n')
        quick_b.write_text('line one\nline two\nline three\n')
        (project / '.git').mkdir()
        (project / '.gitignore').write_text('ignored/\n')
        ignored = project / 'ignored'
        ignored.mkdir()
        # An exact filename match would outrank both fuzzy matches if ignore
        # handling regressed, so selecting the second result detects it.
        (ignored / 'dpndl').write_text('not a quick-open candidate\n')
        search_rs = project / 'search-target.rs'
        search_rs.write_text('jtermneedle\nJTermNeedle\nJTERMNEEDLE\njtermneedles\njtermother\n')
        (project / 'search-target.txt').write_text('jtermneedle\n')
        quickfix = root / 'quickfix.json'
        location = root / 'location.json'
        slow_search = root / 'slow-search.pid'
        binary_path = root / 'bin'
        binary_path.mkdir()
        ripgrep = shutil.which('rg')
        require(ripgrep is not None, 'Install ripgrep')
        # Forward every normal search/index to actual ripgrep. One deliberate
        # slow query creates a cancellable process without spawning descendants.
        rg_wrapper = binary_path / 'rg'
        rg_wrapper.write_text(
            '#!' + sys.executable + '\nimport os, sys, time\n'
            'from pathlib import Path\n'
            'if "JTERM_SLOW_NATIVE" in sys.argv[1:]:\n'
            f'    Path({str(slow_search)!r}).write_text(str(os.getpid()))\n'
            '    time.sleep(30)\n'
            f'os.execv({ripgrep!r}, [{ripgrep!r}, *sys.argv[1:]])\n'
        )
        rg_wrapper.chmod(0o700)
        position, windows, buffers = [root / name for name in ('position', 'windows', 'buffers')]
        ready, modified, current, mode = [root / name for name in ('ready', 'modified', 'current', 'mode')]
        diagnostic_state = root / 'diagnostic-state.json'
        diagnostic_temporary = root / 'diagnostic-state.json.tmp'
        vimrc = (
            'set nocompatible nomore noswapfile\nset shortmess+=I\n'
            'set errorformat=%f:%l:%c:%m\n'
            'set notermguicolors\n'
            'highlight FrostNativeReady guifg=#19c3a7 ctermfg=196\n'
            'autocmd BufEnter * syntax match FrostNativeReady /^original$/\n'
            f'autocmd VimEnter * call writefile(["ready"], {vim_string(ready)})\n'
            f'autocmd ModeChanged * call writefile([v:event.new_mode], {vim_string(mode)})\n'
            f'autocmd BufEnter * call writefile([expand("%:p")], {vim_string(current)})\n'
            f'autocmd TextChanged,TextChangedI,BufWritePost * call writefile([string(&modified)], {vim_string(modified)})\n'
            # Channel callbacks can move the actual cursor without immediately
            # firing CursorMoved. Sample Vim's real position independently.
            'function! FrostInputRender() abort\n'
            f"{VIM_RENDER_SAMPLE}"
            "  return {'supported': frame.supported, 'rows': frame.rows, 'columns': frame.columns}\n"
            'endfunction\n'
            'let g:frost_fixture_sample_seq = 0\n'
            'function! FrostRecordCursor(timer)\n'
            '  let g:frost_fixture_sample_seq += 1\n'
            f'  call writefile([printf("%d:%d", line("."), col("."))], {vim_string(position)})\n'
            f'  call writefile([string(winnr("$"))], {vim_string(windows)})\n'
            f'  call writefile(map(getbufinfo({{"buflisted": 1}}), {{_, info -> info.name}}), {vim_string(buffers)})\n'
            f'  call writefile([json_encode(extend(getqflist({{"items": 0, "title": 0, "idx": 0}}), {{"sample_seq": g:frost_fixture_sample_seq}}))], {vim_string(quickfix)})\n'
            f'  call writefile([json_encode([expand("%:p"), line("."), col(".")])], {vim_string(location)})\n'
            # This independent sample distinguishes missing text input from a
            # TextChanged observation that did not fire. It changes no editor
            # state and never consumes or manufactures a key.
            f'  call writefile([json_encode({{"sample_seq": g:frost_fixture_sample_seq, "connected": get(g:, "jterm_vim9_connected", v:false), "render_protocol": get(g:, "jterm_vim9_render_protocol", 0), "render": FrostInputRender(), "screen_rows": &lines, "screen_columns": &columns, "version": v:versionlong, "mode": mode(1), "state": state("mSa"), "buffer": bufnr(), "window": win_getid(), "current": expand("%:p"), "line": line("."), "column": col("."), "modified": &modified, "changedtick": b:changedtick, "text": getline(1, min([line("$"), 100])), "buffers": map(getbufinfo({{"buflisted": 1}}), {{_, info -> {{"number": info.bufnr, "name": info.name}}}}), "errmsg": v:errmsg, "cmdline": getcmdline()}})], {vim_string(diagnostic_temporary)})\n'
            f'  call rename({vim_string(diagnostic_temporary)}, {vim_string(diagnostic_state)})\n'
            'endfunction\n'
            "autocmd VimEnter * call timer_start(40, function('FrostRecordCursor'), {'repeat': -1})\n"
        )
        (home / '.vimrc').write_text(vimrc)
        env = dict(os.environ, HOME=str(home), XDG_CONFIG_HOME=str(root / 'config'),
                   XDG_CACHE_HOME=str(root / 'cache'), XDG_STATE_HOME=str(state),
                   XDG_DATA_HOME=str(data), XDG_RUNTIME_DIR=str(root / 'runtime'),
                   LIBGL_ALWAYS_SOFTWARE='1', ICED_BACKEND='wgpu',
                   WINIT_X11_SCALE_FACTOR='1', PATH=str(binary_path) + os.pathsep + os.environ.get('PATH', ''))
        for variable in ('WAYLAND_DISPLAY', 'VIMINIT', 'EXINIT', 'GVIMINIT'):
            env.pop(variable, None)
        log_path = root / 'window.log'
        with log_path.open('wb') as log:
            process = subprocess.Popen([str(binary), '--ide', str(first)], cwd=project, env=env, stdout=log, stderr=log)
            try:
                def wait(predicate, description, timeout=15.0):
                    trace('wait_start', description=description, timeout=timeout)
                    deadline = time.monotonic() + timeout
                    while True:
                        value = predicate()
                        if value:
                            trace('wait_pass', description=description)
                            return value
                        require(process.poll() is None, f'Window exited unexpectedly while {description}: {read(log_path)[-8000:]}')
                        require(time.monotonic() < deadline, f'Timed out {description}: {read(log_path)[-8000:]}')
                        time.sleep(0.04)

                def xdo(*args: str) -> str:
                    trace('xdotool_start', args=args)
                    if args and args[0] == 'type' and args[-1] in ('inative-gui ', 'iGOTO-'):
                        try:
                            trace('x11_before_edit', x11=x11_input_state(), window=window)
                        except Exception as capture_error:
                            trace('x11_observation_error', error=repr(capture_error))
                    result = subprocess.check_output(['xdotool', *args], env=env, text=True, timeout=5).strip()
                    trace('xdotool_finish', args=args, output=result)
                    return result

                def visible_window():
                    result = subprocess.run(
                        ['xdotool', 'search', '--onlyvisible', '--name', '^Frost - Vim9 IDE$'],
                        env=env, text=True, capture_output=True, timeout=5,
                    )
                    windows = result.stdout.splitlines()
                    return windows[-1] if result.returncode == 0 and windows else None

                wait(lambda: read(ready) == 'ready\n', 'waiting for real Vim startup', 30)
                window = int(wait(visible_window, 'waiting for the visible WGPU window', 30))
                xdo('windowsize', '--sync', str(window), '1200', '700')
                xdo('windowfocus', '--sync', str(window))
                def visible_native_marker():
                    # GUI-only RGB differs from its cterm fallback, witnessing
                    # the host-painted native frame rather than producer state.
                    image = subprocess.check_output(['import', '-window', str(window), '-depth', '8', 'ppm:-'],
                                                    env=env, timeout=5)
                    header = image.split(b'\n', 3)
                    require(len(header) == 4 and header[0] == b'P6' and header[2] == b'255', 'Invalid native readiness image')
                    width, height = map(int, header[1].split())
                    require(0 < width <= 4096 and 0 < height <= 4096 and len(header[3]) == width * height * 3,
                            'Invalid native readiness geometry')
                    pixels = header[3]
                    at = pixels.find(bytes((0x19, 0xc3, 0xa7)))
                    while at >= 0:
                        if at % 3 == 0:
                            return True
                        at = pixels.find(bytes((0x19, 0xc3, 0xa7)), at + 1)
                    return False

                previous_readiness = None
                def ready_for_input():
                    nonlocal previous_readiness
                    try:
                        sample = json.loads(diagnostic_state.read_text())
                    except (FileNotFoundError, json.JSONDecodeError):
                        return False
                    if not input_readiness(sample, first) or x11_input_state()['focus_window'] != window:
                        previous_readiness = None
                        return False
                    witness = (sample['sample_seq'], sample['screen_rows'], sample['screen_columns'])
                    before = previous_readiness
                    previous_readiness = witness
                    return witness if before and witness[0] > before[0] and witness[1:] == before[1:] and visible_native_marker() else False
                witness = wait(ready_for_input, 'authenticated native frame and focused first-input readiness')
                trace('first_input_ready', sample_seq=witness[0], rows=witness[1], columns=witness[2], window=window, native_rgb=True)
                print('Native first-input witness: ' + json.dumps({'sample_seq': witness[0], 'rows': witness[1],
                      'columns': witness[2], 'window': window, 'native_rgb': True}), flush=True)
                # No --window option: xdotool uses real XTest events, not a
                # synthetic application-level key message.
                xdo('type', '--clearmodifiers', '--delay', '30', 'inative-gui ')
                xdo('key', '--clearmodifiers', 'Escape')
                wait(lambda: edited_buffer(diagnostic_state, first, ['native-gui original']),
                     'editing the real Vim buffer')
                # Save immediately after Escape, while Vim may still be
                # finishing terminal key decoding. The request must reach its
                # next safe state instead of requiring another manual save.
                xdo('key', '--clearmodifiers', 'ctrl+shift+s')
                wait(lambda: read(first) == 'native-gui original\n', 'saving immediately after Escape with native Save All')
                wait(lambda: read(mode) == 'n\n', 'returning to Vim normal mode')

                xdo('key', '--clearmodifiers', 'ctrl+shift+o')
                time.sleep(0.2)
                xdo('key', '--clearmodifiers', 'ctrl+a')
                xdo('type', '--clearmodifiers', '--delay', '5', str(second))
                xdo('key', '--clearmodifiers', 'Return')
                wait(lambda: read(current).strip() == str(second), 'opening a special filename through the native form')
                xdo('type', '--clearmodifiers', '--delay', '30', 'idirty ')
                xdo('key', '--clearmodifiers', 'Escape')
                wait(lambda: edited_buffer(diagnostic_state, second, ['dirty second']),
                     'making the second buffer dirty')
                wait(lambda: read(mode) == 'n\n', 'finishing the second edit')

                wm_delete(window)
                time.sleep(0.8)
                require(process.poll() is None, 'WM close discarded a modified Vim buffer')
                require(read(second) == 'second\n', 'Close implicitly saved a dirty file')
                xdo('key', '--clearmodifiers', 'ctrl+shift+s')
                wait(lambda: read(second) == 'dirty second\n', 'saving after dirty-close refusal')
                # Quick Open is a native project filename picker, including
                # subsequence matching and keyboard result selection. The
                # ignored exact match must never displace either fuzzy result.
                xdo('key', '--clearmodifiers', 'ctrl+shift+p')
                time.sleep(0.8)
                xdo('type', '--clearmodifiers', '--delay', '30', 'dpndl')
                time.sleep(0.25)
                xdo('key', '--clearmodifiers', 'Down')
                xdo('key', '--clearmodifiers', 'Return')
                wait(lambda: read(current).strip() == str(quick_b), 'opening the selected recursive fuzzy match')

                xdo('key', '--clearmodifiers', 'ctrl+shift+g')
                time.sleep(0.2)
                xdo('key', '--clearmodifiers', 'ctrl+a')
                xdo('type', '--clearmodifiers', '--delay', '30', '2:3')
                xdo('key', '--clearmodifiers', 'Return')
                wait(lambda: read(position).strip() == '2:3', 'jumping through the native line:column form')
                xdo('key', '--clearmodifiers', 'alt+Left')
                wait(lambda: read(current).strip() == str(quick_b) and read(position).strip() == '1:1',
                     'returning to the prior Vim location with native Alt+Left')
                xdo('key', '--clearmodifiers', 'alt+Right')
                wait(lambda: read(current).strip() == str(quick_b) and read(position).strip() == '2:3',
                     'moving forward through the same Vim jump list with native Alt+Right')
                xdo('type', '--clearmodifiers', '--delay', '30', 'iGOTO-')
                xdo('key', '--clearmodifiers', 'Escape')
                wait(lambda: edited_buffer(diagnostic_state, quick_b,
                                           ['line one', 'liGOTO-ne two', 'line three']),
                     'editing after native line navigation')
                wait(lambda: read(mode) == 'n\n', 'finishing the edit before native buffer actions')
                xdo('key', '--clearmodifiers', 'ctrl+shift+w')
                time.sleep(0.35)
                require(read(current).strip() == str(quick_b), 'Close buffer discarded unsaved changes')
                require(read(quick_b) == 'line one\nline two\nline three\n', 'Close buffer implicitly saved')
                xdo('key', '--clearmodifiers', 'ctrl+s')
                wait(lambda: read(quick_b) == 'line one\nliGOTO-ne two\nline three\n', 'saving with native Ctrl+S')
                xdo('key', '--clearmodifiers', 'ctrl+shift+Page_Up')
                wait(lambda: read(current).strip() == str(second), 'switching to the previous buffer')
                xdo('key', '--clearmodifiers', 'ctrl+shift+Page_Down')
                wait(lambda: read(current).strip() == str(quick_b), 'switching to the next buffer')
                xdo('key', '--clearmodifiers', 'ctrl+shift+w')
                wait(lambda: read(current).strip() in {str(first), str(second)}, 'closing the saved current buffer')
                # This intentionally follows NextBuffer immediately. Resolving
                # the target from the UI's last 80 ms snapshot closes the wrong
                # (previous) buffer instead of the actual current Vim buffer.
                def closed_only_current():
                    names = read(buffers).splitlines()
                    return str(second) in names and str(quick_b) not in names
                wait(closed_only_current, 'retaining the previous buffer after rapid current-buffer close')

                xdo('key', '--clearmodifiers', 'ctrl+shift+p')
                time.sleep(0.2)
                xdo('type', '--clearmodifiers', '--delay', '20', 'no_such_project_file_xyz')
                xdo('key', '--clearmodifiers', 'Escape')
                time.sleep(0.15)
                require(process.poll() is None, 'Cancelling empty Quick Open closed the editor')
                # Click the first split control in the native tools strip. The
                # independent Vim sampler must observe a real second window.
                xdo('mousemove', '--window', str(window), '130', '54')
                xdo('click', '1')
                wait(lambda: read(windows).strip() == '2', 'splitting through the native toolbar')

                quickfix_reader = FixtureSnapshotReader(quickfix, validate_quickfix)

                def qf_items(query: str, count: int):
                    value = quickfix_reader.poll()
                    if value is not None and value['title'] == 'Search: ' + query and len(value['items']) == count:
                        return value['items']
                    return None

                # The default form preserves literal smart-case matching.
                # Results are sampled from Vim's real quickfix list, not the UI.
                xdo('key', '--clearmodifiers', 'ctrl+shift+f')
                time.sleep(0.2)
                xdo('type', '--clearmodifiers', '--delay', '20', 'jtermneedle')
                xdo('key', '--clearmodifiers', 'Return')
                wait(lambda: qf_items('jtermneedle', 5), 'searching with the default native smart-case form')

                def search_control(dx: int, dy: int):
                    # This fixture fixes the viewport and X11 scale above. The
                    # native search card is centered; these are control centers
                    # relative to that center, not synthetic reducer messages.
                    xdo('mousemove', '--window', str(window), str(600 + dx), str(350 + dy))
                    xdo('click', '1')

                xdo('key', '--clearmodifiers', 'ctrl+shift+f')
                time.sleep(0.25)
                search_control(-132, -14)  # Match case
                search_control(-93, 19)  # Whole word
                search_control(0, 54)  # File glob
                xdo('type', '--clearmodifiers', '--delay', '20', '*.rs')
                xdo('key', '--clearmodifiers', 'Return')
                exact = wait(lambda: qf_items('jtermneedle', 1),
                             'applying native match-case, whole-word and file-glob controls')
                require(exact[0]['lnum'] == 1, 'Filtered search selected the wrong source line')

                xdo('key', '--clearmodifiers', 'ctrl+shift+f')
                time.sleep(0.25)
                search_control(-66, -14)  # Ignore case
                search_control(-262, 19)  # Regular expression
                search_control(0, -55)  # Query
                xdo('key', '--clearmodifiers', 'ctrl+a')
                expression = '^jterm(needle|other)$'
                xdo('type', '--clearmodifiers', '--delay', '20', expression)

                def editor_location():
                    # Vim's sampler may be in writefile() while the test reads.
                    # Parse one complete record rather than comparing a partial
                    # empty file or independently sampled filename/coordinates.
                    try:
                        value = json.loads(read(location))
                    except (ValueError, OSError):
                        return None
                    return value if isinstance(value, list) and len(value) == 3 else None

                previous_location = wait(editor_location, 'sampling Vim before native form navigation')
                xdo('key', '--clearmodifiers', 'alt+Left')
                time.sleep(0.15)
                current_location = wait(editor_location, 'sampling Vim after native form navigation')
                require(current_location == previous_location,
                        f'Native form navigation moved Vim: {previous_location!r} -> {current_location!r}')
                xdo('key', '--clearmodifiers', 'Return')
                regex_rows = wait(lambda: qf_items(expression, 4),
                                  'applying native regex and ignore-case with retained whole-word/glob options')
                require({item['lnum'] for item in regex_rows} == {1, 2, 3, 5},
                        'Regex/case options did not reach the actual ripgrep search')

                xdo('key', '--clearmodifiers', 'ctrl+shift+f')
                time.sleep(0.2)
                xdo('key', '--clearmodifiers', 'ctrl+a')
                xdo('type', '--clearmodifiers', '--delay', '10', 'JTERM_SLOW_NATIVE')
                xdo('key', '--clearmodifiers', 'Return')
                slow_pid = int(wait(lambda: read(slow_search), 'starting the deliberately slow cancellable search'))
                with watch_search_exit(slow_pid) as stopped:
                    xdo('key', '--clearmodifiers', 'ctrl+shift+f')
                    time.sleep(0.25)
                    require(not stopped(), 'Slow search exited before the Stop search click')
                    trace('slow_search_running', pid=slow_pid)
                    search_control(-58, 137)  # Stop search, without closing the form
                    wait(stopped, 'cancelling the real search job through the native Stop search button', 5)
                # Acquire fresh, complete data, then compare once. Retrying a
                # complete-but-different list could conceal a real regression.
                cancelled_quickfix = quickfix_reader.fresh(
                    process, 'sampling quickfix after the cancelled search stopped')
                trace('cancelled_search_quickfix', snapshot=cancelled_quickfix,
                      expected_title='Search: ' + expression, expected_items=regex_rows)
                require_unchanged_quickfix(cancelled_quickfix, 'Search: ' + expression, regex_rows)
                xdo('key', '--clearmodifiers', 'Escape')

                # The native build form must preserve literal user review and
                # then start the same typed async build path as its Apply button.
                built = project / 'native-build.marker'
                xdo('key', '--clearmodifiers', 'ctrl+shift+b')
                time.sleep(0.2)
                xdo('type', '--clearmodifiers', '--delay', '10', "printf 'first.txt:1:1:build diagnostic\\n'; printf 'built\\n' > native-build.marker; exit 3")
                xdo('key', '--clearmodifiers', 'Return')
                wait(lambda: read(built) == 'built\n', 'building through the native form')
                time.sleep(0.3)
                wm_delete(window)
                require(process.wait(timeout=10) == 0, 'Saved editor did not exit gracefully')
                after_state = snapshot(state)
                require(terminal_state(after_state) == before_state, 'IDE changed persistent terminal state')
                # No argv, shell command or editor text reaches the store.
                require_workbench_store_only(after_state, [b'native-build.marker', b'printf', b'original'])
                require(snapshot(data) == before_data, 'IDE changed persistent terminal data')
                print('PASS: real XTest edit, native save/open/build, search case/regex/whole-word/glob controls and job cancellation, recursive fuzzy picker and selection, line:column jump and back/forward, native split, buffer navigation/dirty-close refusal, WM dirty-close refusal, graceful exit, unchanged terminal state/data')
            except BaseException as error:
                try:
                    trace('failure', error=repr(error))
                    preserve_failure(root, window, error, time.monotonic() - started)
                except Exception as capture_error:
                    print(f'Failure evidence capture failed: {capture_error!r}', file=sys.stderr, flush=True)
                raise
            finally:
                # Cleanup applies only to this explicitly created test process
                # after a failure. It is never evidence for a successful exit.
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=3)


if __name__ == '__main__':
    main()
