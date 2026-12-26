#!/usr/bin/env python3
"""Exercise exact host mouse adapter and pinned engine without desktop services.

TerminalState's non-wire bookkeeping is a fixture. The exact current host
callbacks/report methods run over the pinned shared VT parser and mode owner.
Display/history scheduling and native pointer acceptance remain outside scope.
"""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
source = (ROOT / 'src/terminal.rs').read_text()


def item(marker, source=source):
    assert source.count(marker) == 1, marker
    start = source.index(marker)
    opening = source.index('{', start)
    depth, end = 1, opening + 1
    while depth:
        depth += (source[end] == '{') - (source[end] == '}')
        end += 1
    return source[start:end]


# Mode parsing/mutation now belongs to the pinned shared VT owner. Compile the
# current host's real callbacks and report methods rather than resurrecting its
# removed set_mode table. Display/history hooks remain fixture-only no-ops.
assert source.count('NativeTerminal::feed_frost(self, input, stream_start);') == 1
assert item('FrostCsiEffect::Mode(effect) => {').count('self.apply_mode_effect(effect);') == 1
code = """#![allow(dead_code)]
use jterm_engine::{
    protocol_state::{ProtocolState, TerminalModes},
    native_terminal::{NativeTerminal, NativeProfile, NativeTerminalHost, NativeEffect},
    parser::{Parser, ParserLimits, ParserProfile},
    screen::ScreenState,
    frost_csi::{FrostCsiHost, FrostCsiEffect},
    native_alternate::{NativeAlternateHost, NativeAlternateState, NativeAlternateHook, FrostAlternateHost, FrostAlternateState},
    colors::DynamicColorState, grid::Color,
};
struct TerminalState {
    vt: NativeTerminal,
    projection_scroll_guard: relative_scroll_admission::ScrollGuard,
    native_wheel_generation: Option<u64>,
    output_buffer: Vec<u8>,
    background: Color,
    saved_background: Color,
    colors: DynamicColorState,
    saved_colors: DynamicColorState,
}
impl TerminalState {
    fn new(cols: usize, rows: usize) -> Self {
        Self {
            vt: NativeTerminal::adopt(NativeProfile::FrostLegacy,
                ScreenState::new_frost_legacy(rows,cols),
                ProtocolState::with_modes(Self::initial_protocol_modes()),
                Parser::with_profile(ParserLimits {pending_bytes:16384,kitty_recovery_bytes:16384}, ParserProfile::FrostLegacyV1)),
            projection_scroll_guard: relative_scroll_admission::ScrollGuard::default(),
            native_wheel_generation: Some(1),
            output_buffer: Vec::new(), background:Color::Black,saved_background:Color::Black,
            colors:DynamicColorState::default(),saved_colors:DynamicColorState::default(),
        }
    }
    fn process_input(&mut self,input:&[u8]) { NativeTerminal::feed_frost(self,input,None); }
    fn process_batch(&mut self,input:&[u8]) { self.process_input(input); }
    // No inline transcript in this fixture. Use the host's real scope and
    // pointer checks, including the alternate-screen and pixel-mode gates.
    fn inline_cli_owner_floor(&self) -> Option<usize> { None }
    fn apply_alternate_mode(&mut self,mode:u16,enabled:bool)->bool { jterm_engine::native_alternate::apply_frost_mode(self,mode,enabled) }
    fn finish_synchronized_output(&mut self) { panic!("sync-output lifecycle is not exercised by mouse wire fixtures"); }
}
impl NativeTerminalHost for TerminalState {
    fn native_terminal(&mut self)->&mut NativeTerminal { &mut self.vt }
    fn native_effect(&mut self,effect:NativeEffect<'_>) {
        match effect {NativeEffect::ObserveTakeover|NativeEffect::CaptureBytes(_)=>{},_=>panic!("unexpected non-mode native effect")}
    }
}
impl NativeAlternateHost for TerminalState {
    fn alternate_state(&mut self)->NativeAlternateState<'_> {NativeAlternateState {screen:&mut self.vt.screen,protocol:&mut self.vt.protocol,global_background:&mut self.background}}
    fn alternate_hook(&mut self,_:NativeAlternateHook) {}
}
impl FrostAlternateHost for TerminalState {
    fn frost_alternate_state(&mut self)->FrostAlternateState<'_> {
        FrostAlternateState {native:NativeAlternateState {screen:&mut self.vt.screen,protocol:&mut self.vt.protocol,global_background:&mut self.background},disabled:false,saved_background:&mut self.saved_background,colors:&mut self.colors,saved_colors:&mut self.saved_colors}
    }
}
impl FrostCsiHost for TerminalState {
    fn allow_alt_archive(&self)->bool {false}
    fn background_is_dark(&self)->bool {true}
    fn graphic_width(_:char)->usize {1}
    fn csi_effect(&mut self,effect:FrostCsiEffect<'_>) {
        match effect {FrostCsiEffect::Mode(effect)=>self.apply_mode_effect(effect),_=>panic!("unexpected non-mode CSI")}
    }
"""
code += item('fn csi_state(') + '\n}\nimpl TerminalState {\n'
for marker in [
    'fn initial_protocol_modes(', 'fn apply_mode_effect(',
    'pub fn get_mouse_report(', 'pub fn get_mouse_release_report(',
    'pub fn is_mouse_enabled(', 'pub fn is_mouse_motion_enabled(',
    'pub fn enable_pixel_mouse(', 'pub fn pixel_mouse_mode(',
    'pub fn inline_cli_scope_floor(', 'pub fn application_owns_pointer(',
    'pub fn reports_cell_hover(', 'pub fn native_wheel_generation(',
    'fn retire_native_wheel(',
]:
    code += item(marker) + '\n'
guard = (ROOT / 'src/relative_scroll_admission.rs').read_text()
assert guard.count('\n#[cfg(test)]') == 1
code += '}\nmod relative_scroll_admission {\n' + guard.split('\n#[cfg(test)]',1)[0] + '\n}\n'
code += '#[cfg(test)]\n#[path = ' + json.dumps(str(ROOT / 'src/terminal/mouse_reporting_tests.rs')) + '] mod mouse_reporting_tests;\n'
manifest = (ROOT / 'Cargo.toml').read_text()
dependency = next(line for line in manifest.splitlines() if line.startswith('jterm_engine = '))
lock = tomllib.loads((ROOT / 'Cargo.lock').read_text())
smallvec = [p['version'] for p in lock['package'] if p['name'] == 'smallvec']
assert len(smallvec) == 1
dependency += '\nsmallvec = "=' + smallvec[0] + '"'
with tempfile.TemporaryDirectory(prefix='frost-mouse-') as temp:
    path = Path(temp)
    (path / 'src').mkdir()
    (path / 'src/lib.rs').write_text(code)
    (path / 'Cargo.toml').write_text('[package]\nname="frost-host-mouse-test"\nversion="0.0.0"\nedition="2021"\n[dependencies]\n' + dependency + '\n')
    command = [os.environ.get('CARGO', 'cargo'), 'test', '--manifest-path', str(path / 'Cargo.toml')]
    subprocess.run(command, check=True)
    subprocess.run([command[0], 'clippy', '--manifest-path', str(path / 'Cargo.toml'), '--all-targets', '--', '-D', 'warnings'], check=True)
    # Prove unchanged independent expectations reject lost SGR admission.
    # A host that loses SGR after the shared transaction must still fail the
    # unchanged independent byte expectations. Do not mutate the pinned engine.
    feed = 'NativeTerminal::feed_frost(self,input,None);'
    assert code.count(feed) == 1
    mutant = code.replace(feed, feed + ' self.vt.protocol.modes_mut().remove(&1006);')
    (path / 'src/lib.rs').write_text(mutant)
    result = subprocess.run(command, capture_output=True, text=True)
    assert result.returncode != 0 and 'test result: FAILED' in result.stdout, (result.stdout, result.stderr)
    assert 'test mouse_reporting_tests::shared_mouse_all_mode_combinations_preserve_encoding_precedence ... FAILED' in result.stdout
    print('Compiled missing-SGR admission mutant rejected by unchanged wire expectations')
print('Host callback + pinned shared VT wire tests passed; no desktop or pointer provider was used.')
