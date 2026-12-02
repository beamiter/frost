#!/usr/bin/env python3
"""Author, review and explicitly retire a plan through Frost's real Iced work card."""
import argparse
import hashlib
import json
from pathlib import Path
import runpy
import sys
import time
from types import SimpleNamespace

parser = argparse.ArgumentParser(description=__doc__)
for name in ('binary', 'daemon', 'wm', 'jsh', 'core-source', 'coordinator-source', 'output'):
    parser.add_argument('--' + name, type=Path, required=True)
args = parser.parse_args()
for name, value in vars(args).items():
    if name != 'output':
        setattr(args, name, value.resolve(strict=True))
args.output = args.output.resolve()
args.output.mkdir(mode=0o700, parents=True, exist_ok=False)
sys.dont_write_bytecode = True
sys.path.insert(0, str(args.coordinator_source / 'tests'))
from native_windows import NativeSession, edit_setting
from native_eva_work_card import configure_provider
from native_eva_graphical_api import wire_frames

creation = args.core_source / 'tests/terminal-family/eva-draft/creation'
sys.path.insert(0, str(creation))
from rust_ui import RustCreationUI, configure_session, phrase_boxes, editor_point


class FrostPlanUI(RustCreationUI):
    def _locate(self, label, *, whole_line=False, scroll=False, timeout=25):
        result = super()._locate(label, whole_line=whole_line, scroll=scroll, timeout=timeout)
        if not scroll:
            return result
        time.sleep(1)
        previous = None
        for _ in range(8):
            self._scan()
            boxes = phrase_boxes(self._tsv, label, whole_line=whole_line)
            if len(boxes) == 1:
                current = boxes[0]
                if previous and max(abs(a - b) for a, b in zip(previous, current)) <= 1:
                    return current
                previous = current
            else:
                previous = None
            time.sleep(.25)
        raise RuntimeError('The rendered control did not settle before input: ' + label)

    def _editor(self, label, action, *, above=False):
        for _ in range(5):
            box = self._locate(label, whole_line=True, scroll=True)
            if box[3] > min(self._height * .5, 540):
                self.session.command('xdotool', 'mousemove', '--window', str(self.window),
                                     str(self._width - 10), str(self._height // 2),
                                     'click', '--repeat', '2', '--delay', '60', '5')
                time.sleep(1)
                continue
            return self._click_point(editor_point(box, self._width, self._height, above=above), action)
        raise RuntimeError('The editor row remained clipped: ' + label)

    def open_work_card(self):
        from PIL import Image, ImageOps
        self.session.focus(self.instance)
        self._scan()
        crop = self.directory / 'eva-toolbar.png'
        data = self.directory / 'eva-toolbar.tsv'
        with Image.open(self.directory / 'current.png') as source:
            pixels = ImageOps.invert(ImageOps.grayscale(source.crop((0, 0, source.width, 80))))
            pixels.point(lambda value: 0 if value < 150 else 255).resize((source.width * 4, 320)).save(crop)
        result = self.session.command(self.ocr, str(crop), 'stdout', '--psm', '11',
                                      '-c', 'tessedit_create_tsv=1', timeout=12)
        data.write_text(result.stdout)
        boxes = [box for box in phrase_boxes(result.stdout, 'Eva', scale=4)
                 if box[0] > self._width * .6 and box[3] < 80]
        assert len(boxes) == 1, 'The owned native toolbar has no unique Eva entry'
        left, top, right, bottom = boxes[0]
        self._record('native_eva_toolbar_observed', image=str(crop), ocr=str(data), box=boxes[0])
        self._click_point((round((left + right) / 2), round((top + bottom) / 2)), 'open_native_eva_toolbar')
        self._scroll_point = None
        self._locate('Plan project ID', whole_line=True, scroll=True)
        self.screenshot('eva-work-card')

    def _scan(self, *, psm=11):
        # Grey text over the selected blue Iced row needs a fixed contrast
        # pass. Every coordinate still comes from this owned window capture.
        from PIL import Image, ImageOps
        self._assert_live()
        image = self.directory / 'current.png'
        processed = self.directory / 'current-ocr.png'
        self.session.command('import', '-window', str(self.window), str(image), timeout=15)
        with Image.open(image) as source:
            self._width, self._height = source.size
            pixels = ImageOps.invert(ImageOps.grayscale(source)).point(lambda value: 0 if value < 150 else 255)
            pixels.resize((source.width * 2, source.height * 2)).save(processed)
        result = self.session.command(self.ocr, str(processed), 'stdout', '--psm', str(psm),
                                      '-c', 'tessedit_create_tsv=1', timeout=12)
        self._tsv = result.stdout
        (self.directory / 'current.tsv').write_text(self._tsv)
        self._scan_number += 1
        self._scroll_point = (self._width - 10, self._height // 2)

support = runpy.run_path(str(creation.parent / 'native.py'))
wait = support['wait_for']
session = support['private_session_type'](NativeSession, edit_setting)(SimpleNamespace(
    host=[('frost', args.binary)], daemon=args.daemon, wm=args.wm, shell=args.jsh,
    renderer='cairo', compositor='glx', screen='1840x1200', frame_sync=True,
    task_canvas=False, performance_run=True, aether_fixtures=None,
))
report = {'schema': 'frost-native-project-plans/v1', 'passed': False,
          'scope': __doc__, 'binaries': session.binary_hashes}
ui = None
wire = args.output / 'coordinator-ipc.strace'

def frames():
    if not wire.exists():
        return []
    observed = [frame for _, _, frame in wire_frames(wire.read_text(errors='replace').splitlines())]
    return [frame.get('metadata', frame) if frame.get('type') == 'host_metadata' else frame
            for frame in observed]

try:
    configure_session(session, 'frost')
    session.env.update(WGPU_BACKEND='gl', LP_NUM_THREADS='2')
    requests = configure_provider(session)
    session.start_display()
    session.daemon = session.launch('daemon', [
        '/usr/bin/strace', '-f', '-yy', '-s', '65536', '-e', 'trace=recvfrom,sendto,read,write',
        '-o', str(wire), str(session.binaries['jcompaniond']), str(requests.parent),
    ])
    wait('private coordinator listener', (session.root / 'eva.sock').is_socket)
    session.launch_host(0, instance='original')
    ui = FrostPlanUI(session, 'frost', instance='original')
    repository = session.root / 'project'
    repository.mkdir(mode=0o700)
    ui.run_failed_command(repository, profile=requests.parent)
    ui.wait_failed_fact(requests.parent)
    ui.open_work_card()

    def activate(label):
        ui._click_label(label, 'activate_' + label.replace(' ', '_'), scroll=True)

    def enter(label, value):
        ui._editor(label, 'focus_' + label.replace(' ', '_'))
        ui._keys('ctrl+a')
        ui._type(value)
        assert ui._copied_text() == value, f'Actual {label} text differs'
        ui._scan()
        ui.screenshot('entered-' + label.lower().replace(' ', '-'))
        if label in ('Plan task goal', 'Plan dependencies'):
            labels = phrase_boxes(ui._tsv, label, whole_line=True)
            values = phrase_boxes(ui._tsv, value)
            assert len(labels) == 1 and any(labels[0][3] < box[1] < labels[0][3] + 45 for box in values), \
                'Entered text is outside the intended editor row: ' + label

    project = 'frost-plan-native-fixture'
    enter('Plan project ID', project)
    activate('Assign named project')
    wait('actual project context observation', lambda: any(
        row.get('type') == 'context_observed' and row.get('context', {}).get('project_id') == project
        for row in frames()))
    activate('Project plans')
    wait('current plan catalog response', lambda: any(
        row.get('type') == 'plan_catalog' and row.get('context', {}).get('project_id') == project
        for row in frames()))
    activate('Author a plan')
    enter('Plan task ID', 'build')
    enter('Plan task goal', 'Build the reviewed fixture')
    activate('Add task')
    enter('Plan task ID', 'verify')
    enter('Plan task goal', 'Verify the reviewed fixture')
    enter('Plan dependencies', 'build')
    ui._editor('Plan task role', 'open_task_role')
    activate('testing')
    activate('Add task')
    activate('Save plan')
    wait('saved plan receipt', lambda: any(
        row.get('type') == 'plan_result' and row.get('status') == 'plan_saved'
        for row in frames()))
    activate('Review plan')
    viewed = wait('current plan view', lambda: next((row for row in reversed(frames())
        if row.get('type') == 'plan_view' and row.get('context', {}).get('project_id') == project), None))
    ui._locate('Plan review', scroll=True)
    ui._locate('Depends on build', scroll=True)
    ui.screenshot('reviewed-plan')
    creates = [row for row in frames() if row.get('type') == 'plan_create']
    assert len(creates) == 1
    graph = json.loads(creates[0]['plan_json'])
    assert [node['id'] for node in graph['tasks']] == ['build', 'verify']
    assert graph['tasks'][1]['dependencies'] == ['build']
    assert graph['tasks'][1]['role'] == 'testing'
    assert creates[0]['context']['project_id'] == project
    assert [(node['node_id'], node['state']) for node in viewed['nodes']] == [('build', 'ready'), ('verify', 'blocked')]
    assert viewed.get('retirement_digest')
    activate('Confirm retirement of reviewed plan')
    activate('Retire plan')
    wait('explicit retirement receipt', lambda: any(
        row.get('type') == 'plan_result' and row.get('status') == 'plan_retired'
        for row in frames()))
    retires = [row for row in frames() if row.get('type') == 'plan_retire']
    assert len(retires) == 1 and retires[0]['context'] == creates[0]['context']
    assert retires[0]['plan_id'] == viewed['plan_id'] and retires[0]['digest'] == viewed['retirement_digest']
    assert not requests.exists() or not requests.read_text().strip()
    ui._locate('Plan retired', scroll=True)
    ui.screenshot('retired-plan')
    report.update(passed=True, provider_requests=0, task_provider_starts=0,
                  project_id=project, plan_id=viewed['plan_id'], graph=graph,
                  authored_once=True, visible_review=True, explicit_retirement=True,
                  exact_retirement_digest=True, context=creates[0]['context'])
    (args.output / 'plan-ipc.json').write_text(json.dumps({'create': creates[0], 'view': viewed, 'retire': retires[0]}, indent=2) + '\n')
except Exception as error:
    report['error'] = f'{type(error).__name__}: {error}'
    if ui:
        try:
            ui.screenshot('failure')
        except Exception as capture_error:
            report['capture_error'] = str(capture_error)
finally:
    if ui:
        report['actions'] = ui.actions
        report['captures'] = ui.screenshots
        from shutil import copytree
        copytree(ui.directory, args.output / 'ui-evidence', dirs_exist_ok=True)
    session.close()
    report['driver_sha256'] = hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
    (args.output / 'report.json').write_text(json.dumps(report, indent=2) + '\n')
print(json.dumps({key: value for key, value in report.items() if key not in ('actions', 'captures')}))
raise SystemExit(not report['passed'])
