#!/usr/bin/env python3
"""Verify the pinned PTY probe repaints both pagers before quitting."""
import importlib.util
import os
from pathlib import Path
import select
import shutil
import subprocess
import sys
import tempfile
import tty
import unittest


class PagerResize(unittest.TestCase):
    def test_pinned_pager_resize_repaints_before_exit(self):
        scripts = Path(__file__).resolve().parent
        archive = scripts.parent / 'packaging/jterm-core-src.tar.gz'
        with tempfile.TemporaryDirectory() as tmp:
            folder = 'tests/terminal-family/alternate'
            subprocess.run(['tar', '-xzf', archive, '-C', tmp, folder], check=True)
            root = Path(tmp) / folder
            source = root / 'in_window.py'
            original = source.read_bytes()
            prepare = ['sh', scripts / 'prepare-native-alternate-probe.sh', root]
            source.write_bytes(original + b'\n')
            self.assertNotEqual(subprocess.run(prepare, capture_output=True).returncode, 0)
            self.assertFalse((root / 'in_window_frost.py').exists())
            source.write_bytes(original)
            subprocess.run(prepare, check=True)
            self.assertEqual(source.read_bytes(), original)
            spec = importlib.util.spec_from_file_location('alternate_probe', root / 'in_window_frost.py')
            probe = importlib.util.module_from_spec(spec)
            sys.path.insert(0, str(root))
            try:
                spec.loader.exec_module(probe)
            finally:
                sys.path.pop(0)
            env = dict(HOME=tmp, XDG_RUNTIME_DIR=tmp, PATH=os.environ['PATH'],
                       TERM='xterm-256color', LC_ALL='C.UTF-8', LESSHISTFILE='-')
            for name, expected in [('less', ['h', 'l']), ('less-X', [])]:
                with self.subTest(name=name):
                    master, slave = os.openpty()
                    try:
                        tty.setraw(slave)
                        probe.set_size(slave, 32, 104)
                        result = probe.single(slave, name, shutil.which('less'), root, env)
                        self.assertTrue(result['child_pty_resized'])
                        self.assertEqual(result['switches'], expected)
                        transcript = bytearray()
                        while select.select([master], [], [], 0)[0]:
                            transcript.extend(os.read(master, 4096))
                        self.assertGreaterEqual(transcript.count(probe.MARKER.encode()), 2)
                    finally:
                        os.close(master)
                        os.close(slave)


if __name__ == "__main__":
    unittest.main()
