import signal
import subprocess
import unittest
from pathlib import Path
import runpy
from unittest.mock import Mock, call, patch


MATCHED = runpy.run_path(str(Path(__file__).with_name('native-docker-comparison.py')))
WAIT = MATCHED['wait_for_matched_launcher']


class MatchedDeadlineTests(unittest.TestCase):
    def test_success_reserves_time_for_teardown(self):
        launcher = Mock()
        launcher.wait.return_value = 0
        with patch.object(MATCHED['time'], 'monotonic', return_value=10):
            self.assertEqual(WAIT(launcher, deadline=310), 0)
        launcher.wait.assert_called_once_with(timeout=240)
        launcher.terminate.assert_not_called()

    def test_deadline_sends_term_and_reaps_during_cleanup_reserve(self):
        launcher = Mock()
        launcher.poll.return_value = None
        launcher.wait.side_effect = [subprocess.TimeoutExpired('launcher', 240), 0]
        with patch.object(MATCHED['time'], 'monotonic', side_effect=[10, 250]):
            with self.assertRaises(subprocess.TimeoutExpired):
                WAIT(launcher, deadline=310)
        launcher.terminate.assert_called_once_with()
        self.assertEqual(launcher.wait.call_args_list, [call(timeout=240), call(timeout=46)])

    def test_unresponsive_owned_group_is_killed_before_verification(self):
        launcher = Mock(pid=321)
        launcher.poll.return_value = None
        launcher.wait.side_effect = [subprocess.TimeoutExpired('launcher', 240),
                                     subprocess.TimeoutExpired('launcher', 46), -signal.SIGKILL]
        with (patch.object(MATCHED['time'], 'monotonic', side_effect=[10, 250, 296]),
              patch.object(MATCHED['os'], 'killpg') as kill):
            with self.assertRaises(subprocess.TimeoutExpired):
                WAIT(launcher, deadline=310)
        kill.assert_called_once_with(321, signal.SIGKILL)
        self.assertEqual(launcher.wait.call_args_list, [call(timeout=240), call(timeout=46), call(timeout=3)])


if __name__ == '__main__':
    unittest.main()
