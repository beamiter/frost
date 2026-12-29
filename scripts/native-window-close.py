#!/usr/bin/env python3
"""Exercise native whole-window confirmation with a real job in a hidden tab."""
import argparse
import csv
import importlib.util
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import select
import time
import sys
if sys.version_info < (3, 11):
    import tomli
    sys.modules["tomllib"] = tomli
from PIL import Image, ImageChops, ImageOps


def wait(check, label, seconds=25):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(.1)
    raise AssertionError('Timed out: ' + label)


# Keep fixture work alive longer than the required CI step's four-minute budget.
# An expired sleep must never masquerade as work terminated by GUI close.
JOB_SECONDS = 600
SCENARIO_SECONDS = 240


def process_state(pid):
    try:
        fields = Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()
        return dict(pid=int(pid), state=fields[0], parent=int(fields[1]),
                    group=int(fields[2]), foreground=int(fields[5]),
                    start_time=int(fields[19]))
    except FileNotFoundError:
        return None


def foreground_sleep(shell):
    # This fixture launches a single external command, so its process group
    # leader is the job itself. The shell's tpgid also works on kernels that
    # omit the optional /proc/<pid>/task/<pid>/children file.
    owner = process_state(shell)
    if not owner or owner['foreground'] <= 0 or owner['foreground'] == owner['group']:
        return None
    pid = owner['foreground']
    try:
        if Path(f'/proc/{pid}/comm').read_text().strip() != 'sleep':
            return None
    except FileNotFoundError:
        return None
    state = process_state(pid)
    if (state and state['parent'] == shell and state['group'] == pid
            and state['state'] not in ('Z', 'X')):
        return state
    return None


def same_live_process(identity, current):
    return (current is not None and current['pid'] == identity['pid']
            and current['start_time'] == identity['start_time']
            and current['state'] not in ('Z', 'X'))


def assert_jobs_live(jobs):
    assert len(jobs) == 2, 'Expected hidden and active tab jobs'
    assert len({job['pid'] for job in jobs}) == 2, 'Jobs must be distinct'
    for job in jobs:
        assert same_live_process(job, process_state(job['pid'])), \
            'Original foreground job exited or its PID was reused'


def prepare_ocr(image):
    # The red button bleeds into antialiased white glyphs in grayscale,
    # filling the hole in the "o" in "Close". Cap the brightness at green
    # to suppress red fringes while retaining grayscale on Eva's blue panel.
    brightness = ImageChops.darker(ImageOps.grayscale(image), image.getchannel('G'))
    inverted = ImageOps.invert(brightness)
    mask = inverted.point(lambda value: 255 if value > 130 else 0)
    return mask.resize((image.width * 2, image.height * 2))


def ocr_words(tsv):
    # Tesseract emits literal quotes in its tab-separated text field.
    # Treating a leading quote as CSV syntax can swallow later button rows.
    rows = csv.DictReader(io.StringIO(tsv), delimiter='\t', quoting=csv.QUOTE_NONE)
    return [row for row in rows if row['text'].strip()]


def visible_control(words):
    return next((phrase for phrase in ('Close window', 'Keep window open', 'Close anyway', 'Cancel')
                 if button(words, phrase) is not None), None)


def assert_dialog_absent(words):
    assert words and any(row.get('text', '').strip() for row in words), 'No OCR text to establish dialog dismissal'
    phrase = visible_control(words)
    assert phrase is None, 'Close confirmation remained visible: ' + phrase


def button(words, phrase):
    target = phrase.lower().split()
    for index in range(len(words) - len(target) + 1):
        chunk = words[index:index+len(target)]
        if [r['text'].lower() for r in chunk] == target and len({(r['block_num'], r['par_num'], r['line_num']) for r in chunk}) == 1:
            left = min(int(r['left']) for r in chunk)
            right = max(int(r['left']) + int(r['width']) for r in chunk)
            top = min(int(r['top']) for r in chunk)
            bottom = max(int(r['top']) + int(r['height']) for r in chunk)
            return ((left+right)//4, (top+bottom)//4)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repo', type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--eva', choices=('on', 'off'), required=True)
    args = parser.parse_args()
    os.umask(0o077)
    repo, out = args.repo.resolve(), args.output.resolve()
    import tomllib
    app_name = tomllib.loads((repo / 'Cargo.toml').read_text())['package']['name']
    out.mkdir(parents=True, exist_ok=False)
    spec = importlib.util.spec_from_file_location('native', repo / 'scripts/native-desktop-smoke.py')
    native = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(native)
    smoke = native.Smoke(args.binary.resolve(), 'x11', out)
    smoke.env['EVA_COMPANION_SOCKET'] = smoke.env['XDG_RUNTIME_DIR'] + '/missing-eva.sock'
    smoke.env.pop('EVA_COMPANION_MODE', None)
    smoke.config.write_text('shell = "/bin/bash"\nterminal_mode = "normal"\n'
                            'initial_width = 1100\ninitial_height = 800\nrestore_session = false\n'
                            f'eva_companion_enabled = {str(args.eva == "on").lower()}\n'
                            + ('app_renderer = "glow"\n' if app_name == 'ember' else ''))
    binary_hash = hashlib.sha256()
    with args.binary.resolve().open('rb') as executable:
        for chunk in iter(lambda: executable.read(1024 * 1024), b''):
            binary_hash.update(chunk)
    result = dict(app=app_name, eva=args.eva, backend='x11', display='Xvfb',
                  input='xdotool synthetic X11 events', physical_input=False,
                  binary_sha256=binary_hash.hexdigest())
    observation = 0
    scenario_started = time.monotonic()

    def rows(label):
        nonlocal observation
        observation += 1
        name = f'{observation:03}-{label}'
        smoke.screenshot(name)
        image = Image.open(out / (name + '.png')).convert('RGB')
        prepared = prepare_ocr(image)
        prepared.save(out / (name + '-ocr.png'))
        env = dict(smoke.env, OMP_THREAD_LIMIT='1')
        text = subprocess.check_output(['tesseract', str(out / (name + '-ocr.png')), 'stdout', '--psm', '11', 'tsv'],
                                       env=env, text=True, stderr=subprocess.DEVNULL, timeout=30)
        (out / (name + '.tsv')).write_text(text)
        return ocr_words(text)

    def observe_button(label, phrase):
        return wait(lambda: button(rows(label), phrase), label)

    def click(point):
        smoke.run(['xdotool', 'mousemove', '--sync', str(point[0]), str(point[1]), 'click', '1'])

    def request_close():
        smoke.key('F4', ('alt',))
        return observe_button('terminal-confirmation', 'Close window')

    def observe_dismissal(label):
        # A software renderer can still present the previous frame after
        # input. Wait for the controls to disappear without repeating input.
        def dismissed():
            sample = rows(label)
            assert app.poll() is None
            assert_jobs_live(jobs)
            if visible_control(sample):
                return False
            assert_dialog_absent(sample)
            return True

        wait(dismissed, label)

    try:
        xvfb_log = (out / 'xvfb.log').open('w')
        smoke.logs.append(xvfb_log)
        xvfb = subprocess.Popen(['Xvfb', '-displayfd', '1', '-screen', '0', '1280x900x24', '-nolisten', 'tcp'],
                                env=smoke.env, stdout=subprocess.PIPE, stderr=xvfb_log, text=True)
        smoke.processes.append(xvfb)
        assert select.select([xvfb.stdout], [], [], 15)[0], 'Xvfb did not allocate display'
        number = xvfb.stdout.readline().strip()
        assert number.isdigit() and xvfb.poll() is None, 'Xvfb exited before readiness'
        smoke.env['DISPLAY'] = ':' + number
        smoke.spawn(['openbox', '--sm-disable'], 'openbox')
        time.sleep(.5)
        app = smoke.app = smoke.spawn([str(args.binary.resolve())], app_name)
        wait(smoke.app_window, 'native app window')
        time.sleep(1)
        jobs, shells = [], []

        def start_job(label):
            marker = out / (label + '-shell.pid')
            # The second marker is produced only by a command accepted in the
            # newly active tab; a missed tab shortcut cannot satisfy this proof.
            import shlex
            smoke.text(f'printf "%s\\n" "$$" > {shlex.quote(str(marker))}; sleep {JOB_SECONDS}')
            smoke.key('Return')
            shell = int(wait(lambda: marker.read_text().strip() if marker.exists() else None,
                             label + ' shell identity'))
            assert shell not in shells, 'New tab must own a different shell'
            job = wait(lambda: foreground_sleep(shell), label + ' real foreground sleep')
            shells.append(shell)
            jobs.append(job)
            result[label] = dict(shell_pid=shell, job_pid=job['pid'],
                                 job_start_time=job['start_time'], group=job['group'])

        start_job('hidden')
        smoke.key('t', ('ctrl', 'shift'))
        time.sleep(.5)
        start_job('active')
        assert_jobs_live(jobs)
        point = request_close()
        assert app.poll() is None
        assert_jobs_live(jobs)
        smoke.key('c', ('ctrl',))
        time.sleep(.3)
        assert_jobs_live(jobs)  # Includes the actually active foreground job.
        click(observe_button('cancel-button', 'Cancel'))
        time.sleep(.3)
        assert app.poll() is None
        assert_jobs_live(jobs)
        observe_dismissal('after-cancel')
        result['cancel_preserves_job'] = True
        request_close()
        smoke.key('Escape')
        time.sleep(.3)
        assert app.poll() is None
        assert_jobs_live(jobs)
        observe_dismissal('after-escape')
        result['escape_preserves_job'] = True
        point = request_close()
        assert_jobs_live(jobs)
        assert time.monotonic() - scenario_started < SCENARIO_SECONDS, 'Scenario exceeded step budget'
        click(point)
        if args.eva == 'on':
            click(observe_button('eva-keep-open', 'Keep window open'))
            time.sleep(.3)
            assert app.poll() is None
            assert_jobs_live(jobs)
            observe_dismissal('after-eva-cancel')
            # Cancelling Eva withdrawal revokes the earlier terminal approval.
            point = request_close()
            assert_jobs_live(jobs)
            click(point)
            result['eva_cancel_revokes_terminal_approval'] = True
            point = observe_button('eva-force-close', 'Close anyway')
            assert_jobs_live(jobs)
            assert time.monotonic() - scenario_started < SCENARIO_SECONDS, 'Scenario exceeded step budget'
            click(point)
        wait(lambda: app.poll() is not None, 'confirmed app exit', 15)
        assert app.returncode == 0, f'app exited with {app.returncode}'
        wait(lambda: all(not same_live_process(job, process_state(job['pid'])) for job in jobs),
             'confirmed close terminates both original foreground jobs', 10)
        result.update(confirmed_exit=True, job_terminated=True, hidden_tab_checked=True, modal_blocks_sigint=True, status='pass')
    except BaseException as error:
        result.update(status='fail', error=str(error))
        try:
            smoke.screenshot('failure')
        except Exception:
            pass
        raise
    finally:
        (out / 'result.json').write_text(json.dumps(result, indent=2))
        smoke.close()
    print(json.dumps(result))


if __name__ == '__main__':
    main()

