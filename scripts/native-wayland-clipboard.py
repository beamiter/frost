#!/usr/bin/env python3
"""Actual Frost/compositor clipboard transfers with synthetic bounded owners."""
import argparse
import importlib.util
import json
from pathlib import Path
import shlex
import subprocess
import time

p = argparse.ArgumentParser(description=__doc__)
for name in ('runner', 'binary', 'owner', 'output'):
    p.add_argument('--' + name, type=Path, required=True)
a = p.parse_args()
spec = importlib.util.spec_from_file_location('native_smoke', a.runner)
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
out = a.output.resolve()
out.mkdir(parents=True, exist_ok=False)
s = m.Smoke(a.binary.resolve(strict=True), 'wayland', out)
# libwayland may prefer an inherited display FD over WAYLAND_DISPLAY.
s.env.pop('WAYLAND_SOCKET', None)
result = {'status': 'running', 'cases': [], 'excluded': ['allocation accounting', 'eight concurrent provider admissions', 'PRIMARY', 'idle owned-source write', 'legacy synchronous widget read']}


# A public Bash readline binding observes the real foreground shell buffer.
# It does not insert, execute, consume, or repair clipboard text.
line_capture = out / 'readline-bytes.bin'
s.env['FROST_SMOKE_LINE_CAPTURE'] = str(line_capture)
with (Path(s.env['HOME']) / '.bash_profile').open('a') as profile:
    profile.write(r"""
__frost_capture_line() {
    local __frost_capture_trace=0
    [[ $- == *x* ]] && __frost_capture_trace=1
    set +x
    printf %s "$READLINE_LINE" > "$FROST_SMOKE_LINE_CAPTURE.tmp"
    mv "$FROST_SMOKE_LINE_CAPTURE.tmp" "$FROST_SMOKE_LINE_CAPTURE"
    if (( __frost_capture_trace )); then set -x; fi
}
bind -x '"\C-x\C-g":__frost_capture_line'
""")


def exact_pending_line(expected, label):
    deadline = time.monotonic() + 5
    attempts = 0
    observed = b''
    while time.monotonic() < deadline:
        # Retry only this read-only observation chord, never paste or Return.
        line_capture.unlink(missing_ok=True)
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        subprocess.run(['wtype', '-s', '250', '-M', 'ctrl', '-k', 'x', '-k', 'g', '-m', 'ctrl', '-s', '50'],
                       env=s.env, check=True, timeout=remaining)
        attempts += 1
        until = min(deadline, time.monotonic() + 0.3)
        while not line_capture.exists() and time.monotonic() < until:
            time.sleep(0.01)
        if line_capture.exists():
            observed = line_capture.read_bytes()
            (out / (label + '.bin')).write_bytes(observed)
            if observed == expected:
                (out / (label + '.json')).write_text(json.dumps({'exact_bytes': len(observed), 'observation_chords': attempts}))
                s.screenshot(label)
                return
    raise AssertionError({'pending_line_expected_hex': expected.hex(), 'observed_hex': observed.hex()})



def events(log, complete=False):
    lines = log.read_text().splitlines(keepends=True)
    if lines and not lines[-1].endswith('\n'):
        assert not complete, 'incomplete final owner event'
        lines.pop()  # A live writer may be between write and newline.
    return [json.loads(line) for line in lines if line.startswith('{')]


def wait_event(log, phase, timeout=5):
    return m.wait_for(lambda: next((e for e in events(log) if e['phase'] == phase), None), 'owner ' + phase, timeout)


def owner(case, scenario, payload, delay=0):
    control = out / (case + '-control')
    control.mkdir()
    body = out / (case + '-synthetic-payload')
    body.write_bytes(payload)
    proc = s.spawn([str(a.owner.resolve(strict=True)), str(control), scenario, str(delay), 'clipboard', str(body)], case + '-owner')
    m.wait_for((control / 'ready').exists, case + ' owner ready')
    return proc, control, out / (case + '-owner.log')


def command(text, filename, timeout=3):
    marker = out / filename
    s.text(text)
    s.key('Return')
    m.wait_for(marker.exists, 'exact shell command ' + filename, timeout)
    assert marker.read_bytes() == b'ok', marker.read_bytes().hex()

try:
    s.start_desktop()
    # Keep seat capability stable; each additional wtype still changes focus/offer.
    s.spawn(['wtype', '-s', '600000', '-k', 'F24'], 'clipboard-seat-keyboard')
    cases = [('small', 'finite', b"printf ok > small-result", 0),
             ('delayed', 'finite', b'printf %s pasted-', 2000),
             ('empty', 'finite', b'', 2000),
             ('stalled', 'stalled', b'', 0),
             ('oversized', 'finite', b'X' * (1024 * 1024 + 1), 0),
             ('continuous', 'continuous', b'', 0),
             ('revoked', 'finite', b'REVOKED_POISON', 2000),
             ('teardown', 'stalled', b'', 0),
             ('hotplug-cancel', 'finite', b'HOTPLUG_POISON', 2000)]
    for case, scenario, payload, delay in cases:
        entry = {'name': case, 'status': 'running'}
        result['cases'].append(entry)
        s.config.write_text('shell = "/bin/bash"\nterminal_mode = "normal"\nrestore_session = false\n')
        app = s.spawn([str(s.binary)], case + '-frost')
        m.wait_for(s.app_window, case + ' window')
        time.sleep(1)
        s.select_terminal()
        s.text('cd ' + shlex.quote(str(out)))
        s.key('Return')
        identity = s.command(case + '-ready')
        proc, control, log = owner(case, scenario, payload, delay)
        started = time.monotonic()
        keyboard = None
        marker = case + '-responsive'
        if case != 'small':
            # One virtual keyboard owns paste AND queued input. Creating another
            # wtype while pending emits leave/enter and replaces the offer.
            keys = ['wtype', '-s', '250', '-M', 'ctrl', '-M', 'shift', '-k', 'v',
                    '-m', 'shift', '-m', 'ctrl', '-']
            if case not in ('teardown', 'hotplug-cancel'):
                suffix = 'true > ' if case == 'delayed' else 'printf ok > '
                keys += ['-d', '8', suffix + marker, '-k', 'Return']
            # Parent owns termination after every transfer/input oracle; no key
            # follows this finite hold. An early exit is a test failure.
            keys += ['-s', '30000']
            # wtype 0.4's empty stdin operand blocks without changing keymap.
            # Close it only after request evidence (and revoke acknowledgement).
            keyboard_log = open(out / (case + '-persistent-keyboard.log'), 'w')
            s.logs.append(keyboard_log)
            keyboard_env = s.env.copy()
            keyboard_env.pop('WAYLAND_DEBUG', None)
            keyboard = subprocess.Popen(keys, env=keyboard_env, stdin=subprocess.PIPE,
                                        stdout=keyboard_log, stderr=keyboard_log)
            s.processes.append(keyboard)
        else:
            s.key('v', ('ctrl', 'shift'))
        request = wait_event(log, 'request')
        request_observed = time.monotonic()
        entry['request_observed_monotonic'] = request_observed
        if keyboard is not None:
            assert keyboard.poll() is None, 'persistent keyboard exited before request'
            assert not (out / marker).exists(), 'queued input preceded observed owner request'

        if case == 'small':
            wait_event(log, 'complete')
            exact_pending_line(payload, 'small-pasted-before-enter')
            s.key('Return')
            m.wait_for((out / 'small-result').exists, 'small payload executed')
            assert (out / 'small-result').read_bytes() == b'ok'
            wait_event(log, 'complete')
        elif case == 'teardown':
            keyboard.stdin.close()
            close = s.close_app(app)
            entry['close_observation'] = close
            entry['window_close_seconds'] = close['exited'] - close['approved']
            assert entry['window_close_seconds'] < 1.5, 'window close waited for transfer timeout'
            closed = wait_event(log, 'reader-closed')
            entry['request_to_pipe_close_seconds'] = closed['monotonic'] - request['monotonic']
            assert entry['request_to_pipe_close_seconds'] < 3, 'pipe closed only at read deadline'
        else:
            if case == 'revoked':
                (control / 'revoke').touch()
                revoke_ack = wait_event(log, 'revoked')
            # Fast failures may finish before the first key. Start a fresh
            # command only once the owner has observed the end of the read.
            if case in ('revoked', 'continuous', 'oversized'):
                m.wait_for(lambda: any(e['phase'] in ('complete', 'reader-closed') for e in events(log)),
                           'clipboard transfer ends', 5)
            if case == 'hotplug-cancel':
                # Deliberate replacement of the virtual keyboard must invalidate
                # the old offer. Keep this negative separate from latency cases.
                assert not any(e['phase'] == 'reader-closed' for e in events(log)), 'offer retired before deliberate hotplug'
                keyboard.stdin.close()
                entry['replacement_started_monotonic'] = time.monotonic()
                # The replacement keymap invalidates the offer. Its queued
                # suffix must not survive cancellation or join a fresh line.
                s.text('printf ok > hotplug-queued')
                s.key('Return')
                wait_event(log, 'reader-closed', 2)
                exact_pending_line(b'', 'hotplug-cancel-rejected')
                assert not (out / 'hotplug-queued').exists(), 'cancelled input reached the shell'
                entry['input_released_monotonic'] = time.monotonic()
                command('printf ok > ' + marker, marker)
            else:
                entry['input_released_monotonic'] = time.monotonic()
                keyboard.stdin.close()  # EOF only: no stdin text/keymap replacement.
                if case in ('delayed', 'empty', 'stalled'):
                    # PTY writes are ordered behind the paste. A real resize
                    # still reaches this PTY while the clipboard pipe is open.
                    resized = s.resize_terminal(identity, 1120, 800)
                    entry['request_to_resize_seconds'] = resized - request['monotonic']
                    assert 0 <= entry['request_to_resize_seconds'] < 1.5, entry
                    assert not (out / marker).exists(), 'input overtook the pending read'
                if case in ('delayed', 'empty'):
                    complete = wait_event(log, 'complete')
                    assert complete['monotonic'] - request['monotonic'] >= 2
                    assert resized < complete['monotonic']
                if case == 'stalled':
                    closed = wait_event(log, 'reader-closed')
                    assert 2.5 <= closed['monotonic'] - request['monotonic'] < 5, closed
                if case in ('stalled', 'empty'):
                    # A failed read must discard the queued command and Return.
                    exact_pending_line(b'', case + '-rejected')
                    assert not (out / marker).exists(), 'failed paste released queued input'
                    entry['queued_input_discarded'] = True
                else:
                    m.wait_for((out / marker).exists, 'exact shell command ' + marker, 3)
                    expected = b'pasted-true' if case == 'delayed' else b'ok'
                    assert (out / marker).read_bytes() == expected
                assert keyboard.poll() is None, 'keyboard disappeared during transfer'

            observed = time.monotonic()
            assert request['monotonic'] <= request_observed <= observed
            if not entry.get('queued_input_discarded'):
                entry['shell_observed_monotonic'] = observed
                entry['request_to_shell_seconds'] = observed - request['monotonic']
                assert request_observed <= entry['input_released_monotonic'] <= observed
                entry['queued_input_to_shell_seconds'] = observed - entry['input_released_monotonic']
            if case == 'revoked':
                assert observed - request['monotonic'] < 1.5, entry
            if case in ('revoked', 'hotplug-cancel', 'continuous'):
                closed = wait_event(log, 'reader-closed')
                assert closed['monotonic'] - request['monotonic'] < 5, closed
                if case == 'revoked':
                    assert closed['monotonic'] < request['monotonic'] + 2, 'old pipe survived until payload/deadline'
                    assert closed['monotonic'] - revoke_ack['monotonic'] < 1, 'revocation did not promptly close old pipe'
                if case == 'hotplug-cancel':
                    assert closed['monotonic'] >= entry['replacement_started_monotonic'], 'offer retired before deliberate hotplug'
                    assert closed['monotonic'] - request['monotonic'] < 2, 'stale offer survived until provider reply'
                    assert not any(e['phase'] == 'complete' for e in events(log)), 'old offer unexpectedly completed'
                if case == 'continuous':
                    assert closed['bytes'] <= 1024 * 1024 + 262144, closed
            if keyboard is not None:
                assert keyboard.poll() is None, 'keyboard disappeared before transfer oracle'
            if 'request_to_resize_seconds' in entry:
                s.resize_terminal(identity, 1280, 900)
            # No rejected/revoked prefix may leak into a later shell command.
            clean = case + '-clean'
            command('printf ok > ' + clean, clean)
            if entry.get('queued_input_discarded'):
                assert not (out / marker).exists(), 'late release after a failed paste'
            if case == 'hotplug-cancel':
                assert not (out / 'hotplug-queued').exists(), 'late release after hotplug'
        if keyboard is not None:
            assert keyboard.poll() is None, 'keyboard disappeared before all transfer/input oracles'
            keyboard.terminate()
            keyboard.wait(timeout=3)
        entry['events'] = events(log)
        entry['elapsed_seconds'] = time.monotonic() - started
        if case != 'teardown':
            assert s.command(case + '-identity') == identity
            s.screenshot(case + '-completed')
            s.close_app(app)
        (control / 'stop').touch()
        proc.wait(timeout=5)
        assert proc.returncode == 0
        entry['status'] = 'pass'
    result['status'] = 'pass'
except Exception as error:
    result.update(status='fail', error=str(error))
    try:
        s.screenshot('failure')
    except Exception:
        pass
    raise
finally:
    try:
        s.close()
    finally:
        evidence_error = None
        try:
            result['owner_events'] = {path.name: events(path, complete=True) for path in out.glob('*-owner.log')}
        except Exception as log_error:
            evidence_error = log_error
            result.update(status='fail', owner_log_error=str(log_error))
        (out / 'result.json').write_text(json.dumps(result, indent=2))
        if evidence_error is not None:
            raise RuntimeError('Owner evidence parse failed after cleanup') from evidence_error
