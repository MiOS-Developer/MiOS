#!/usr/bin/env python3
# AI-hint: Tests of ci-suites.py, the suite lists that CI reads before any Rust program is built: package closure, options and CPU quota.
# AI-related: tools/ci-suites.py, src/mios-rs/mios-gate/src/port/ci_suites.rs
import importlib.util
import tempfile
import unittest
from fractions import Fraction
from pathlib import Path
from unittest import mock

SPEC = importlib.util.spec_from_file_location("ci_suites", Path(__file__).with_name("ci-suites.py"))
suites = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(suites)


class CiSuites(unittest.TestCase):
    def packages(self, **sections):
        ci = {"fedora": {"package_sets": ["a"], "packages": ["extra", "one"], "repos": ["r", "r"]}}
        with mock.patch.object(suites, "_load_packages", return_value=sections):
            return suites.fedora_arguments("/", ci, "--dnf-packages")

    def test_packages_follow_their_sections(self):
        a = {"pkgs": ["one"], "requires_sections": ["b"]}
        self.assertEqual(self.packages(a=a, b={"pkgs": ["two"]}), ["two", "one", "extra"])
        for b, why in (({"pkgs": ["x"], "requires_sections": ["a"]}, "cyclic"),
                       ({"pkgs": ["x"], "enable": False}, "disabled"), ({"pkgs": []}, "is empty"),
                       ({"pkgs": ["--nogpgcheck"]}, "argument tokens"), (None, "missing")):
            with self.subTest(why), self.assertRaisesRegex(ValueError, why):
                self.packages(a=a, b=b)

    def test_an_exclusion_is_bound_to_one_repository(self):
        rows = {"repo_excludepkgs": {"ms": ["dotnet*", "aspnet*"]}}
        self.assertEqual(suites.dnf_exclude_options(rows), ["--setopt=ms.excludepkgs=dotnet*,aspnet*"])
        for bad in ({"ms": []}, {"ms": ["a,b"]}, {"m s": ["a"]}):
            with self.subTest(bad), self.assertRaises(ValueError):
                suites.dnf_exclude_options({"repo_excludepkgs": bad})
        self.assertTrue(suites.dnf_options_violations(rows, "dnf install $packages"))

    def test_a_quota_lowers_the_cpu_count(self):
        with tempfile.TemporaryDirectory() as tmp:
            group, quota = Path(tmp, "cgroup"), Path(tmp, "cpu.max")
            group.write_text("0::/\n")
            mounts = Path(tmp, "mounts")
            mounts.write_text(f"1 0 0:1 / {tmp} rw - cgroup2 cgroup rw\n")
            got = lambda: suites._effective_cpu_capacity(affinity=range(8), cgroup_file=group, mountinfo_file=mounts)
            self.assertEqual(got(), 8)
            quota.write_text("150000 100000\n")
            self.assertEqual(got(), Fraction(3, 2))
            quota.write_text("0 100000\n")
            self.assertRaises(ValueError, got)


if __name__ == "__main__":
    unittest.main()
