"""Ensure the image installs every Python CLI before projecting its wrapper."""
import ast
from pathlib import Path
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
tree = ast.parse((ROOT / "usr/libexec/mios/mios-mcp-server").read_text())
functions = {f.name:f for f in tree.body if isinstance(f, ast.FunctionDef)}
namespace = {}
exec(compile(ast.Module([functions["_python_agent_packages"]], []), "agent-clis", "exec"), namespace)
packages = namespace["_python_agent_packages"]


class PayloadTests(unittest.TestCase):
    def test_registry(self):
        cfg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["agent_cli"]
        self.assertTrue({cfg["aider_package"], cfg["vibe_package"]}.issubset(packages(cfg)))
        body = ast.unparse(functions["_install_agent_clis"])
        self.assertLess(body.index("_python_agent_packages(cfg)"), body.index("_project_agent_wrappers(cfg)"))

    def test_scope_and_duplicates(self):
        row = dict(name="example", kind="python", package="example")
        self.assertEqual(packages(dict(tools=[row,row,dict(row,kind="cloud",package="other"),
                         dict(row,system_owned=True,package="host")])),["example"])

    def test_invalid(self):
        for value in (None, "", "--help"):
            with self.assertRaises(ValueError):
                packages(dict(tools=[dict(name="missing", kind="python", package=value)]))


if __name__ == "__main__":
    unittest.main()
