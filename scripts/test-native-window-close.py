#!/usr/bin/env python3
"""Pure evidence-guard regressions; no native/GUI acceptance is claimed."""
import importlib.util
from pathlib import Path
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('close_fixture', Path(__file__).with_name('native-window-close.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


def identity(pid, start=10, state='S'):
    return dict(pid=pid, start_time=start, state=state, parent=1, group=pid, foreground=pid)


def words(text):
    return [dict(text=word, block_num='1', par_num='1', line_num='1',
                 left=str(i * 20), top='40', width='20', height='10')
            for i, word in enumerate(text.split())]


class EvidenceGuardTests(unittest.TestCase):
    def test_foreground_sleep_is_the_shells_live_group_leader(self):
        shell = dict(identity(31), foreground=41)
        job = dict(identity(41), parent=31)
        for owner, child, name, expected in [
            (shell, job, 'sleep', job),
            (None, job, 'sleep', None),
            (dict(shell, foreground=-1), job, 'sleep', None),
            (dict(shell, group=41), job, 'sleep', None),
            (shell, None, 'sleep', None),
            (shell, job, 'bash', None),
            (shell, dict(job, parent=30), 'sleep', None),
            (shell, dict(job, group=40), 'sleep', None),
            (shell, dict(job, state='Z'), 'sleep', None),
        ]:
            with self.subTest(owner=owner, child=child, name=name):
                states = {31: owner, 41: child}
                with patch.object(fixture, 'process_state', side_effect=states.get), \
                     patch.object(Path, 'read_text', return_value=name + '\n'):
                    self.assertEqual(fixture.foreground_sleep(31), expected)

    def test_close_button_antialiasing_keeps_the_letter_open(self):
        # Samples from the red terminal action and the blue Eva panel.
        # Grayscale alone darkens the red fringe; green alone darkens Eva's.
        for pixel, expected in [((205, 49, 49), 255), ((217, 99, 99), 255),
                                ((253, 249, 249), 0), ((114, 126, 144), 255),
                                ((213, 222, 236), 0), ((28, 41, 58), 255)]:
            with self.subTest(pixel=pixel):
                image = fixture.Image.new('RGB', (3, 2), pixel)
                mask = fixture.prepare_ocr(image)
                self.assertEqual(mask.size, (6, 4))
                self.assertEqual(mask.getextrema(), (expected, expected))
        self.assertIsNone(fixture.button(words('Clese window'), 'Close window'))

    def test_original_live_identity(self):
        a = identity(3)
        self.assertTrue(fixture.same_live_process(a, a.copy()))
        with patch.object(fixture, 'process_state', side_effect=lambda pid: identity(pid)):
            fixture.assert_jobs_live([a, identity(4)])

    def test_expired_zombie_missing_or_reused_job_rejected(self):
        a = identity(3)
        for current in [None, identity(3, state='Z'), identity(3, state='X'), identity(3, start=11), identity(4)]:
            with self.subTest(current=current):
                self.assertFalse(fixture.same_live_process(a, current))
                with patch.object(fixture, 'process_state', return_value=current):
                    with self.assertRaises(AssertionError):
                        fixture.assert_jobs_live([a, identity(4)])

    def test_hidden_job_alone_or_duplicate_does_not_prove_active_tab(self):
        a = identity(3)
        for jobs in [[], [a], [a, a.copy()]]:
            with self.subTest(jobs=jobs), self.assertRaises(AssertionError):
                fixture.assert_jobs_live(jobs)

    def test_dead_active_job_is_detected_even_when_hidden_job_lives(self):
        with patch.object(fixture, 'process_state', side_effect=lambda pid: identity(pid) if pid == 3 else None):
            with self.assertRaises(AssertionError):
                fixture.assert_jobs_live([identity(3), identity(4)])

    def test_proc_start_time_and_parent_are_read_after_final_parenthesis(self):
        fields = ['S', '31', '41', '31', '1', '41'] + ['0'] * 13 + ['987654']
        with patch.object(Path, 'read_text', return_value='41 (name with ) parens) ' + ' '.join(fields)):
            result = fixture.process_state(41)
        self.assertEqual(result, dict(pid=41, state='S', parent=31, group=41, foreground=41, start_time=987654))
        with patch.object(Path, 'read_text', side_effect=FileNotFoundError):
            self.assertIsNone(fixture.process_state(41))

    def test_remaining_terminal_or_eva_dialog_rejected(self):
        for phrase in ['Close window', 'Keep window open', 'Close anyway', 'Cancel']:
            with self.subTest(phrase=phrase), self.assertRaises(AssertionError):
                fixture.assert_dialog_absent(words(phrase))
        fixture.assert_dialog_absent(words('Terminal ready'))

    def test_empty_ocr_is_not_dismissal_evidence(self):
        for sample in [[], [dict(text=' ')]]:
            with self.subTest(sample=sample), self.assertRaises(AssertionError):
                fixture.assert_dialog_absent(sample)

    def test_literal_ocr_quote_cannot_hide_later_close_controls(self):
        # Reduced Eva-off capture: a stray quote in the terminal precedes
        # the buttons. The OCR coordinates are twice the X11 dimensions.
        tsv = (
            'level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n'
            '5\t1\t20\t1\t1\t2\t1552\t316\t34\t16\t18.003548\t"LM\n'
            '5\t1\t40\t1\t1\t1\t906\t980\t90\t22\t96.568665\tCancel\n'
            '5\t1\t41\t1\t1\t1\t1466\t980\t74\t22\t96.271790\tClose\n'
            '5\t1\t41\t1\t1\t2\t1550\t980\t106\t22\t96.334297\twindow\n'
        )
        sample = fixture.ocr_words(tsv)
        self.assertEqual([row['text'] for row in sample], ['"LM', 'Cancel', 'Close', 'window'])
        self.assertEqual(fixture.button(sample, 'Cancel'), (475, 495))
        self.assertEqual(fixture.button(sample, 'Close window'), (780, 495))
        with self.assertRaises(AssertionError):
            fixture.assert_dialog_absent(sample)

    def test_button_words_must_share_line(self):
        sample = words('Close window')
        sample[1]['line_num'] = '2'
        self.assertIsNone(fixture.button(sample, 'Close window'))
        self.assertIsNotNone(fixture.button(words('Close window'), 'Close window'))

    def test_jobs_cannot_naturally_expire_during_bounded_scenario_and_exit_waits(self):
        self.assertGreater(fixture.JOB_SECONDS, fixture.SCENARIO_SECONDS + 15 + 10)


if __name__ == '__main__':
    unittest.main()
