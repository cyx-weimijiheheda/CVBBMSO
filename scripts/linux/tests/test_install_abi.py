"""Exercise the installer ABI gate before it can modify a system."""
import os
from pathlib import Path
import subprocess
import unittest

COMMON = Path(__file__).resolve().parents[3] / 'deploy/linux/install-common.sh'


class InstallerAbiTests(unittest.TestCase):
    def check(self, version):
        return subprocess.run(
            ['sh', '-c', '. "$1"; getconf() { printf "%s\\n" "$TEST_LIBC"; }; cv_check_abi', 'test', str(COMMON)],
            env={**os.environ, 'TEST_LIBC': version}, capture_output=True, text=True,
        )

    def test_supported_glibc_versions(self):
        for version in ['glibc 2.39', 'glibc 2.39.1', 'glibc 2.40', 'glibc 3.0']:
            with self.subTest(version=version):
                self.assertEqual(self.check(version).returncode, 0)

    def test_older_or_unidentifiable_libc_is_rejected(self):
        for version in ['glibc 2.38', 'glibc 2.35', 'musl', '', 'glibc 2.', 'glibc unknown', 'glibc 99']:
            with self.subTest(version=version):
                self.assertNotEqual(self.check(version).returncode, 0)


if __name__ == '__main__':
    unittest.main()
