#!/usr/bin/env python3
"""Characterize production X11 clipboard/UI latency with synthetic owners.
Always reports measured values. Passing this harness is not latency acceptance.
"""
import argparse
import importlib.util
import json
from pathlib import Path
import shlex
import time

p = argparse.ArgumentParser(description=__doc__)
p.add_argument('--runner', type=Path, required=True)
p.add_argument('--owner', type=Path, required=True)
p.add_argument('--binary', type=Path, required=True)
p.add_argument('--output', type=Path, required=True)
a = p.parse_args()
spec = importlib.util.spec_from_file_location('native_smoke', a.runner)
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
out = a.output.resolve()
out.mkdir(parents=True, exist_ok=False)
s = m.Smoke(a.binary.resolve(strict=True), 'x11', out)
result = {'status': 'running', 'measurements': [], 'latency_acceptance': 'not established'}
try:
    s.start_desktop()
    s.config.write_text('shell = "/bin/bash"\nterminal_mode = "normal"\nrestore_session = false\n')
    app = s.spawn([str(s.binary)], 'frost')
    m.wait_for(s.app_window, 'Frost clipboard fixture')
    time.sleep(2)
    s.select_terminal()
    identity = s.command('ready')
    for index, delay in enumerate((0, 2)):
        ready, log = out / f'owner-{index}.ready', out / f'owner-{index}.jsonl'
        owner = s.spawn(['python3', str(a.owner.resolve()), '--delay', str(delay), '--ready', str(ready), '--log', str(log)], f'owner-{index}')
        m.wait_for(ready.exists, 'synthetic clipboard owner')
        marker = out / f'input-{index}.txt'
        # A premature Return would run "true" alone and create an empty file.
        start = time.monotonic()
        s.key('v', ('ctrl', 'shift'))
        injection = time.monotonic()
        command = "true > " + shlex.quote(str(marker))
        s.run(['xdotool', 'type', '--clearmodifiers', '--delay', '0', '--', command])
        s.key('Return')
        if delay:
            resized = s.resize_terminal(identity, 960, 720)
            assert not marker.exists(), 'shell input overtook the clipboard read'
        m.wait_for(marker.exists, 'input after clipboard request', timeout=10)
        observed = time.monotonic()
        assert marker.read_bytes() == b'pasted-true'
        measurement = {'provider_delay_seconds': delay, 'trigger_to_shell_seconds': observed - start,
                       'queued_input_to_shell_seconds': observed - injection, 'observed_monotonic': observed}
        result['measurements'].append(measurement)
        def completed_replies():
            lines = log.read_text().splitlines(keepends=True)
            # The provider may still be appending the trailing JSON record.
            current = [json.loads(line) for line in lines if line.endswith('\n')]
            measurement['events'] = current
            return [e for e in current if e.get('phase') == 'reply' and e.get('accepted') and e.get('text_transfer') and start <= e.get('started_monotonic', 0) <= observed and e.get('completed_monotonic', 0) - e.get('started_monotonic', 0) >= delay]
        # The shell must wait for the text. A window resize can proceed independently.
        replies = m.wait_for(completed_replies, 'matching clipboard provider completion', timeout=delay + 3)
        events = measurement['events']
        if delay:
            reply = min(replies, key=lambda e: e['completed_monotonic'])
            measurement['request_to_resize_seconds'] = resized - reply['started_monotonic']
            assert 0 <= measurement['request_to_resize_seconds'] < 1.5, measurement
            assert resized < reply['completed_monotonic'] <= observed, measurement
        for reply in replies:
            assert any(request.get('phase') == 'request' and request.get('request_id') == reply['request_id'] and request.get('text_transfer') for request in events)
        s.screenshot(f'clipboard-{index}')
        owner.terminate()
        owner.wait(timeout=5)
    assert s.command('after-clipboard') == identity
    result['status'] = 'characterized'
    result['slow_minus_fast_seconds'] = result['measurements'][1]['queued_input_to_shell_seconds'] - result['measurements'][0]['queued_input_to_shell_seconds']
except Exception as error:
    result.update(status='failed', error=str(error))
    result['provider_events_on_failure'] = {}
    for path in out.glob('owner-*.jsonl'):
        try:
            lines = path.read_text().splitlines(keepends=True)
            result['provider_events_on_failure'][path.name] = [json.loads(line) for line in lines if line.endswith('\n')]
        except Exception as evidence_error:
            result.setdefault('provider_evidence_errors', {})[path.name] = str(evidence_error)
    # Diagnostic parsing must never replace the original failure or skip its screenshot.
    try:
        s.screenshot('clipboard-failure')
    except Exception as screenshot_error:
        result['screenshot_error'] = str(screenshot_error)
    raise
finally:
    s.close()
    (out / 'result.json').write_text(json.dumps(result, indent=2))
