import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location('native_window', Path(__file__).with_name('test-vim9-window.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


class ReadinessTests(unittest.TestCase):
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
