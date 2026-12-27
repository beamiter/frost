#!/usr/bin/env python3
"""Run real projection kernels without compiling/starting the desktop shell.

Extracts production types, compression, planning, materialization, mapping and
pure selected-text copying verbatim. Only TerminalState storage/constructor is a
fixture: no parser, cache admission, application mode routing or provider exists
here. The same Rust property module also runs in the normal Frost test binary.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
source = (ROOT / 'src/terminal.rs').read_text()


def between(start, end):
    return source[source.index(start):source.index(end)]


def item(marker, text=source):
    start = text.index(marker)
    opening = text.index('{', start)
    depth, end = 1, opening + 1
    while depth:
        depth += (text[end] == '{') - (text[end] == '}')
        end += 1
    return text[start:end]


code = '#![allow(dead_code)]\nuse smallvec::SmallVec;\n'
# Use the same engine cell types as the live terminal, never a test-only copy.
shared_start = source.index('pub use jterm_engine::{')
code += source[shared_start:source.index(';', shared_start) + 1] + '\n'
code += 'use jterm_engine::HyperlinkId;\n'
code += 'use jterm_engine::native_rich_text::NativeRichRow;\n'
code += 'use jterm_engine::selection::wide_atomic_selection_columns;\n'
code += 'use jterm_engine::grid::{RegionDirection, RegionWrapPolicy, StyleFlags, SearchLine}; use jterm_engine::WrapMargin; use jterm_engine::parser::{Parser, ParserLimits, ParserProfile};\n'
code += 'use jterm_engine::retained_history::{RetainedHistory, RetainedRow};\n'
code += 'use std::{borrow::Cow, collections::{BTreeMap, BTreeSet, HashMap, VecDeque}, sync::atomic::{AtomicU64, Ordering}};\n'
code += '#[path = ' + json.dumps(str(ROOT / 'src/terminal/visible_rows.rs')) + '] mod visible_rows; use visible_rows::{VisibleRows, RowView};\n'
code += item('thread_local!') + '\n'
code += 'const MAX_TERMINAL_COLS: usize = 1024; const MAX_TERMINAL_ROWS: usize = 512;\n'
layout_start = source.rfind('#[derive', 0, source.index('struct RawRowLayout {'))
assert layout_start >= 0
types = source[layout_start:source.index('#[derive(Clone, Debug, PartialEq, Eq)]\nstruct ProjectedViewportCacheKey')]

# The native canvas suite needs the full TerminalState/parser. Its registration
# sits between production viewport items but belongs to the normal app tests.
canvas_tests = '#[cfg(test)]\n#[path = "terminal/canvas_tests.rs"]\nmod canvas_tests;\n'
assert types.count(canvas_tests) == 1
code += types.replace(canvas_tests, '')
# The projection policy takes the production presentation mode. Include its
# declaration and methods without pulling in the desktop configuration loader.
config = (ROOT / 'src/config.rs').read_text()
mode = config.index('pub enum TerminalMode {')
start = config.rfind('#[derive', 0, mode)
assert start >= 0
code += '\nmod config {\nuse serde::{Deserialize, Serialize};\n'
code += config[start:mode] + item('pub enum TerminalMode {', config) + '\n'
code += item('impl TerminalMode {', config) + '\n}\n'
# Viewport failure metadata now lives in the admission module. Keep its real
# declarations, without importing the full admission/cache implementation into
# this pure-kernel harness or substituting a test-only error type.
budget = (ROOT / 'src/terminal/projection_budget.rs').read_text()
for marker in ['pub enum ProjectionResource {', 'pub enum ProjectionUnavailable {']:
    start = budget.rfind('#[derive', 0, budget.index(marker))
    assert start >= 0, marker
    code += budget[start:budget.index(marker)] + item(marker, budget) + '\n'
code += '#[derive(Clone, Copy, Debug, PartialEq, Eq)]\n' + item('enum ProjectedTopAnchor')
# These contiguous types include the pure copy helper and selection anchors.
start = source.index('#[derive(Debug)]\nstruct ProjectedLine')
end = source.index('\n}', source.index('impl ProjectedSelectionEndpoint {', start)) + 2
code += source[start:end]
chat = (ROOT / 'src/chat_mode.rs').read_text()
# Paint metadata is the only Chat dependency of these kernels. Extract the
# actual declarations independently of nearby comments or unrelated controls.
code += '\nmod chat_mode {\n'
for marker in ['pub enum ChatRole {', 'pub struct ChatRow {']:
    declaration = item(marker, chat)
    start = chat.rfind('#[derive', 0, chat.index(marker))
    assert start >= 0, marker
    code += chat[start:chat.index(marker)] + declaration + '\n'
code += '}\n'
code += '''
struct TerminalState { scrollback: RetainedHistory<ScrollbackLine>, vt: jterm_engine::native_terminal::NativeTerminal }
impl TerminalState {
    fn new(cols: usize, rows: usize) -> Self {
        let mut screen = jterm_engine::screen::ScreenState::new_frost_legacy(rows, cols);
        screen.enable_extended_rendition();
        Self { scrollback: RetainedHistory::default(), vt: jterm_engine::native_terminal::NativeTerminal::adopt(
            jterm_engine::native_terminal::NativeProfile::FrostLegacy, screen,
            jterm_engine::protocol_state::ProtocolState::with_modes(jterm_engine::native_reset::frost_initial_modes()),
            Parser::with_bounded_profile(ParserLimits {pending_bytes: 1 << 20, kitty_recovery_bytes: jterm_engine::kitty_graphics::MAX_CONTROL_BYTES}, ParserProfile::FrostLegacyV1).expect("fixed Frost parser limits are valid")) }
    }
'''
for method in ['identity_projection_plan', 'projected_row_real_column_bounds', 'materialize_projection_plan', 'materialize_projection_plan_with_margin', 'projection_indexes']:
    code += item('fn ' + method + '(') + '\n'
code += '}\n'
code += '#[cfg(test)]\n#[path = ' + json.dumps(str(ROOT / 'src/terminal/projection_properties.rs')) + '] mod projection_properties;\n'
# Verify the production caller still retains the original admission guards.
caller = item('fn copy_projected_selection_counted(')
assert 'projection_plan_key_matches_current_source(plan_key)' in caller
assert 'plan.plan_revision != selection.plan_revision' in caller
assert 'copy_projected_cells_with_clusters(' in caller
for evidence in ['&self.scrollback', '&self.vt.screen.grid', 'self.native_rich_enabled',
                 'self.omit_word_wrap_gap()', 'ledger']:
    assert evidence in caller, evidence
# Ordinary selections use the native setting. The word gesture may also
# omit a proven gap, but only while it belongs to the current grid.
gap_policy = item('fn omit_word_wrap_gap(')
for evidence in ['self.native_wrap_growth_enabled', '.word_selection_origin', '*version == self.grid_version']:
    assert evidence in gap_policy, evidence
with tempfile.TemporaryDirectory(prefix='frost-projection-') as temp:
    path = Path(temp)
    (path / 'src').mkdir()
    library = path / 'src/lib.rs'
    library.write_text(code)
    (path / 'Cargo.toml').write_text('''[package]
name = "frost-projection-properties"
version = "0.0.0"
edition = "2021"
[dependencies]
serde = { version = "1.0", features = ["derive"] }
smallvec = "=1.15.2"
[profile.test]
opt-level = 1
'''.replace('[dependencies]\n', '[dependencies]\n' + next(line for line in (ROOT / 'Cargo.toml').read_text().splitlines() if line.startswith('jterm_engine = ')) + '\n'))
    command = [os.environ.get('CARGO', 'cargo'), 'test', '--manifest-path', str(path / 'Cargo.toml'), '-j', '1', '--', '--nocapture']
    subprocess.run(command[:-2] + [os.environ['FROST_PROJECTION_TEST'], '--', '--exact', '--nocapture'] if os.environ.get('FROST_PROJECTION_TEST') else command, check=True)
    if os.environ.get('FROST_PROJECTION_TEST'):
        audit = Path(os.environ['FROST_PROJECTION_REPORT_DIR']) if os.environ.get('FROST_PROJECTION_REPORT_DIR') else None
        if audit:
            audit.mkdir(parents=True, exist_ok=True)
            (audit / 'current-kernel.rs').write_text(code)
        selected = command[:-2] + [os.environ['FROST_PROJECTION_TEST'], '--', '--exact', '--nocapture']
        # These counterfactual kernels must fail the same positive named oracle,
        # leaving the independent model and literal counterexamples untouched.
        atomic = 'if selection.mode == SelectionMode::Block {\n                wide_atomic_selection_columns'
        assert code.count(atomic) == 1
        for name, replacement in [('strict-column-block', 'if false {\n                wide_atomic_selection_columns'),
                                  ('normal-expanded-like-block', 'if true {\n                wide_atomic_selection_columns')]:
            library.write_text(code.replace(atomic, replacement, 1))
            result = subprocess.run(selected, capture_output=True, text=True)
            if audit:
                (audit / (name + '.rs')).write_text(library.read_text())
                (audit / (name + '.log')).write_text(result.stdout + result.stderr)
            assert result.returncode != 0 and 'test result: FAILED' in result.stdout, (name,result.stdout,result.stderr)
            assert os.environ['FROST_PROJECTION_TEST'] + ' ... FAILED' in result.stdout
            print('Compiled selection-policy mutant rejected by the same named oracle: ' + name)
        print('Targeted current named projection oracle and selection-policy negative controls passed.')
        sys.exit(0)
    # The independent tagged-cell/text oracle must reject real kernel regressions,
    # not just compile the extracted declarations. Mutate only the temporary crate;
    # production source, properties, corpus and expected values stay untouched.
    mutants = [
        ('lost-source-column',
         'col: self.raw_col_start + cell.col - self.view_col_start,',
         'col: self.raw_col_start,'),
        ('copied-wide-continuation',
         'if !cell.flags.wide_continuation() {\n                        if let Some(text) = rich',
         'if true {\n                        if let Some(text) = rich'),
    ]
    for name, original, mutated in mutants:
        assert code.count(original) == 1 and original != mutated, name
        library.write_text(code.replace(original, mutated, 1))
        env = os.environ.copy()
        env['FROST_PROJECTION_CASE'] = '0'
        env['FROST_PROJECTION_STEPS'] = '16'
        result = subprocess.run(command[:-2] + [
            'projection_properties::seeded_projection_ten_thousand_sequences',
            '--', '--exact', '--nocapture'], env=env, capture_output=True, text=True)
        assert result.returncode != 0 and 'test result: FAILED' in result.stdout, (
            name, result.stdout, result.stderr)
        assert 'seeded_projection_ten_thousand_sequences ... FAILED' in result.stdout, name
        print('Compiled projection kernel mutant rejected by unchanged oracle: ' + name)
print('Real projection kernel properties passed; no parser, window or clipboard provider was used.')
