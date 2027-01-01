#!/usr/bin/env python3
"""Execute production OSC52 callback/owner gates with synthetic clipboard/PTY sinks.

No OS clipboard or PTY is opened. Terminal encoding and platform scheduling are
explicit test doubles; native cargo tests separately exercise real encoding.
"""
import json
import os
import re
from pathlib import Path
import subprocess
import tempfile

root = Path(__file__).resolve().parents[1]
source = (root / 'src/main.rs').read_text().split('#[cfg(test)]\nmod tests {')[0]
terminal = (root / 'src/terminal.rs').read_text()

def item(source, marker):
    start = source.index(marker)
    brace = source.index('{', start)
    depth, end = 1, brace + 1
    while depth:
        depth += (source[end] == '{') - (source[end] == '}')
        end += 1
    return source[start:end]

helpers = '\n'.join(item(source, 'fn ' + name + '(') for name in (
    'defer_osc52_refusal', 'complete_osc52_read',
    'host_clipboard_completion_matches', 'release_host_clipboard_state'))
methods = '\n'.join(item(source, 'fn ' + name + '(') for name in (
    'host_clipboard_read_blocked_for', 'try_begin_host_clipboard_read',
    'finish_host_clipboard_read', 'release_host_clipboard_read', 'session_by_identity'))
callback = item(source, 'Message::Osc52Query(id, fd, generation, terminator, content) =>')
cap = source.split('const MAX_CLIPBOARD_RESPONSE_BYTES:', 1)[1].split(';', 1)[0]
assert 'self.osc52.admit(' in item(terminal, 'fn handle_osc_52(')
if 'JTERM_ENGINE_SOURCE' in os.environ:
    engine = Path(os.environ['JTERM_ENGINE_SOURCE'])
else:
    # This harness compiles for the host. An offline native build need not
    # populate the registry cache with unrelated Windows or mobile packages.
    version = subprocess.check_output(
        [os.environ.get('RUSTC', 'rustc'), '-vV'], text=True, cwd=root)
    host = next(line.removeprefix('host: ') for line in version.splitlines()
                if line.startswith('host: '))
    metadata = json.loads(subprocess.check_output([
        'cargo', 'metadata', '--offline', '--locked', '--format-version=1',
        '--filter-platform', host], cwd=root))
    engine = Path(next(p['manifest_path'] for p in metadata['packages'] if p['name'] == 'jterm_engine')).parent
clipboard = (engine / 'src/clipboard.rs').read_text()
query = item(clipboard, 'if data == "?"').replace('self.pending_queries', 'self.pending_osc52_clipboard_queries')
query = query.replace('MAX_CLIPBOARD_QUERIES', clipboard.split('pub const MAX_CLIPBOARD_QUERIES: usize = ', 1)[1].split(';', 1)[0])
query = query.replace('terminator', 'self.osc_reply_terminator')
# Bind the actual async message producer and close path to the tested gates.
compact = ''.join(source.split())
assert '.map(move|c|{Message::Osc52Query(id,fd,generation,terminator,c)}).abortable()' in compact
close = item(source, 'fn close_session(')
assert 'self.sessions.remove(index)' in close
assert 'self.release_host_clipboard_read(closed_id, closed_fd)' in close
# Runtime IDs never reset or get reused. The phone compares the next ID
# before and after a launch to distinguish success from a failed allocation.
reset = re.compile(r'\bself\s*\.\s*next_id\s*=(?!=)')
assert reset.search('self.next_id = 0;') and reset.search('self.next_id=0;')
assert not reset.search('if self.next_id == id {')
assert not reset.search(source)
# Every successful terminal allocation advances the same monotonic source.
# Keep this audited list explicit when a new attach-only view is introduced.
allocators = (
    'new_session_at_with_mode', 'install_or_update_jsh', 'execute_tab_menu_action',
    'split', 'connect_remote_profile', 'spawn_cli_tab',
    'task_open_terminal', 'open_owned_validation_terminal', 'task_start_validation',
)
for entry in ('new_session_at', 'new_session_with_mode', 'open_phone_tab'):
    assert item(source, 'fn ' + entry + '(').count('self.new_session_at_with_mode(') == 1, entry
# Direct agent launches and prepared CLI launches share one allocator.
# The Codex branch reaches it indirectly via open_cli_tab.
for entry in ('agent_launch_in_tab', 'open_cli_tab', 'open_phone_tab'):
    assert item(source, 'fn ' + entry + '(').count('self.spawn_cli_tab(') == 1, entry
assert 'self.open_cli_tab(cli_tab::Cli::Codex)' in item(source, 'fn agent_launch_in_tab(')
assert source.count('self.next_id += 1;') == len(allocators)
for name in allocators:
    assert item(source, 'fn ' + name + '(').count('self.next_id += 1;') == 1, name
for body in (helpers, methods, callback, query):
    assert 'log::' not in body and 'debug_log!' not in body
fixture = (root / 'scripts/osc52_ownership_harness.rs').read_text()
fixture = fixture.replace('// HELPERS', helpers).replace('// METHODS', methods)
fixture = fixture.replace('// CALLBACK', callback).replace('// QUERY', query)
fixture = fixture.replace('// CAP', 'const MAX_CLIPBOARD_RESPONSE_BYTES:' + cap + ';')
variants = [('current', fixture),
    ('fd-only regression', fixture.replace('session.id == id && session.master_fd == fd', 'session.master_fd == fd')),
    ('revocation regression', fixture.replace('if allow_clipboard_read && content.len()', 'if content.len()')),
    ('size regression', fixture.replace('content.len() <= MAX_CLIPBOARD_RESPONSE_BYTES', 'true')),
    ('owner-release regression', fixture.replace('*owner == Some((id, fd))', 'owner.is_some()')),
    ('generation regression', fixture.replace('current_generation == generation', 'true'))]
with tempfile.TemporaryDirectory(prefix='frost-osc52-') as temp:
    path = Path(temp)
    for name, code in variants:
        (path / 'test.rs').write_text(code)
        subprocess.run([os.environ.get('RUSTC', 'rustc'), '--edition=2021', '--test',
                        str(path / 'test.rs'), '-o', str(path / 'tests')], check=True)
        result = subprocess.run([str(path / 'tests')], capture_output=True, text=True)
        print(name + ':\n' + result.stdout)
        assert (result.returncode == 0) == (name == 'current'), result.stderr
print('Production OSC52 ownership checks passed; five deliberate regressions rejected.')
