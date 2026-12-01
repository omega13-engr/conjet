import unittest

from compatibility.startup_resources import cpu_seconds, owned_rows


class StartupResourceTests(unittest.TestCase):
    def test_cpu_clock_includes_days_and_subsecond_precision(self):
        self.assertAlmostEqual(cpu_seconds('2-03:04:05.25'), 183845.25)
        self.assertAlmostEqual(cpu_seconds('01:02.50'), 62.5)

    def test_process_tree_excludes_unrelated_and_tracks_nested_children(self):
        rows = owned_rows('10 1 100 00:01.00\n12 11 30 00:00.25\n'
                          '11 10 50 00:00.50\n99 1 9000 01:00.00\n', 10)
        self.assertEqual(set(rows), {10, 11, 12})
        self.assertEqual(sum(value[0] for value in rows.values()), 180 * 1024)
        self.assertEqual(sum(value[1] for value in rows.values()), 1.75)

    def test_separate_vm_root_does_not_include_other_launchd_services(self):
        rows = owned_rows('10 1 100 00:01.00\n11 10 50 00:00.50\n'
                          '20 1 1000 00:03.00\n99 1 9000 01:00.00\n', [10, 20])
        self.assertEqual(set(rows), {10, 11, 20})
        self.assertEqual(sum(value[0] for value in rows.values()), 1150 * 1024)
