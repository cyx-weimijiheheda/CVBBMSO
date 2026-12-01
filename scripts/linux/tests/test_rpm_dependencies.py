"""Regression tests for malformed literal RPM dependency expressions."""
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location('verify_rpm', Path(__file__).resolve().parents[1] / 'verify-rpm.py')
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class RpmDependenciesTests(unittest.TestCase):
    def test_rejects_literal_version_expression(self):
        for dependency in ['glibc >= 2.39', 'glibc>=2.39', 'libstdc++ >= 13']:
            with self.subTest(dependency=dependency):
                with self.assertRaises(ValueError):
                    module.validate_names([dependency])

    def test_accepts_capabilities_and_rich_dependencies(self):
        module.validate_names(['glibc', 'libc.so.6(GLIBC_2.39)(64bit)', '(kf6-kconfig or kf5-kconfig-core)'])


if __name__ == '__main__':
    unittest.main()
