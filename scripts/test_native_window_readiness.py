import errno
import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('native_window', Path(__file__).with_name('test-vim9-window.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


class ReadinessTests(unittest.TestCase):
    @unittest.skipUnless(hasattr(os, 'pidfd_open'), 'requires Linux pidfds')
    def test_search_exit_detects_an_unreaped_job(self):
        try:
            os.close(os.pidfd_open(os.getpid()))
        except OSError as error:
            if error.errno in (errno.ENOSYS, errno.EPERM):
                self.skipTest('pidfd_open unavailable on this system')
            raise
        with subprocess.Popen([sys.executable, '-c', 'import sys; sys.stdin.read()'],
                              stdin=subprocess.PIPE) as job:
            with fixture.watch_search_exit(job.pid) as stopped:
                self.assertFalse(stopped())
                job.kill()
                os.waitid(os.P_PID, job.pid, os.WEXITED | os.WNOWAIT)
                # Vim may reap the job later. Its PID still exists at this point.
                os.kill(job.pid, 0)
                self.assertTrue(stopped())
                job.wait(timeout=5)
                self.assertTrue(stopped())

    def test_search_exit_falls_back_for_old_or_restricted_kernels(self):
        for code in (errno.ENOSYS, errno.EPERM):
            with self.subTest(code=code), \
                 patch.object(os, 'pidfd_open', create=True, side_effect=OSError(code, 'unavailable')), \
                 patch.object(os, 'kill', side_effect=[None, ProcessLookupError]) as probe:
                with fixture.watch_search_exit(42) as stopped:
                    self.assertFalse(stopped())
                    self.assertTrue(stopped())
                probe.assert_called_with(42, 0)

    def test_requires_authenticated_exact_native_geometry_and_buffer(self):
        ready = dict(connected=True, render_protocol=8, current='/project/first.txt', mode='n', modified=0,
                     screen_rows=32, screen_columns=85, render=dict(supported=True, rows=32, columns=85))
        self.assertTrue(fixture.input_readiness(ready, Path('/project/first.txt')))
        for changes in [dict(connected=False), dict(connected=1), dict(render_protocol=0),
                        dict(current='/project/second.txt'), dict(mode='i'), dict(modified=1),
                        dict(screen_columns=84), dict(render=dict(supported=False, rows=32, columns=85)),
                        dict(render={})]:
            with self.subTest(changes=changes):
                self.assertFalse(fixture.input_readiness({**ready, **changes}, Path('/project/first.txt')))


if __name__ == '__main__':
    unittest.main()
