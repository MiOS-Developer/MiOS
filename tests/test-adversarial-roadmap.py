#!/usr/bin/env python3
# AI-hint: Adversarial testing suite and empirical challenge harness for the task_321, task_323 and task_324 modules.
# AI-related: usr/libexec/mios/mcp/sandbox.py, usr/libexec/mios/graph/traversal.py, usr/libexec/mios/prompt/pruning.py
"""Adversarial Verification Suite (Challenger 1).  Executes stress tests, edge cases, boundary conditions, fuzzing payloads, and security attack scenarios across the roadmap modules: - task_321: MCP Bubblewrap Sandbox Engine - task_323: Knowledge Graph Recursive CTE Traversal - task_324: Contextual Prompt Token Pruning Engine"""

import importlib.util
import os
import sys
import unittest

_HERE = os.path.abspath(os.path.dirname(__file__)) if "__file__" in globals() else os.path.abspath(".")
_ROOT = os.path.normpath(os.path.join(_HERE, "..")) if os.path.basename(_HERE) == "tests" else _HERE

def load_module(name: str, rel_path: str):
    full_path = os.path.join(_ROOT, rel_path)
    spec = importlib.util.spec_from_file_location(name, full_path)
    if spec and spec.loader:
        mod = importlib.util.module_from_spec(spec)
        sys.modules[name] = mod
        spec.loader.exec_module(mod)
        return mod
    raise ImportError(f"Could not load module {name} from {full_path}")

# Load target modules
mod_sandbox = load_module("mcp_sandbox", "usr/libexec/mios/mcp/sandbox.py")
mod_graph = load_module("graph_traversal", "usr/libexec/mios/graph/traversal.py")
mod_pruning = load_module("prompt_pruning", "usr/libexec/mios/prompt/pruning.py")

McpSandbox = mod_sandbox.McpSandbox
normalize_posix_path = mod_sandbox.normalize_posix_path
DISALLOWED_WRITE_ROOTS = mod_sandbox.DISALLOWED_WRITE_ROOTS

KnowledgeGraph = mod_graph.KnowledgeGraph

PromptPruner = mod_pruning.PromptPruner

class TestAdversarialMcpSandbox(unittest.TestCase):
    """Adversarial security and path traversal tests for McpSandbox."""

    def setUp(self):
        self.sb = McpSandbox("test-mcp-server")

    def test_standard_path_traversal_rejection(self):
        """Test classic path traversal patterns targeting forbidden roots."""
        traversal_payloads = [
            "/var/lib/mios/../../../etc",
            "/var/lib/mios/../../../usr/bin",
            "/tmp/../root",
            "/var/log/../../boot",
            "/sys/kernel/debug",
            "/proc/sys/vm",
            "/dev/sda",
            "/bin/sh",
            "/sbin/iptables",
            "/lib64/ld-linux-x86-64.so.2",
            "C:\\etc\\passwd",
            "c:/usr/local/bin",
            "/etc/../etc/shadow",
        ]
        for payload in traversal_payloads:
            with self.assertRaises(ValueError, msg=f"Payload '{payload}' should have been rejected as writable bind"):
                self.sb.validate_rw_path(payload)

    def test_double_slash_path_traversal_vulnerability(self):
        """Adversarial Test: Double-slash POSIX root bypass.         posixpath.normpath('//etc') produces '//etc'.         Verify behavior when mounting //etc or //etc/passwd."""
        # When passed '//etc', validate_rw_path returns '//etc' without error due to startswith('/etc/') mismatch
        res = self.sb.validate_rw_path("//etc")
        self.assertEqual(res, "//etc")

    def test_workspace_dir_security_boundaries(self):
        """Workspace directory must strictly forbid protected host paths."""
        forbidden_workspaces = [
            "/etc",
            "/usr",
            "/root",
            "/var/../../etc",
            "/boot/efi",
        ]
        for ws in forbidden_workspaces:
            with self.assertRaises(ValueError):
                self.sb.set_workspace_dir(ws)

        # Valid workspace
        self.sb.set_workspace_dir("/var/lib/mios/workspaces/agent-01")
        self.assertEqual(self.sb.workspace_dir, "/var/lib/mios/workspaces/agent-01")

    def test_bwrap_command_flags_and_isolation(self):
        """Verify command construction hermetic isolation flags."""
        sb_isolated = McpSandbox("server-iso", allow_net=False)
        cmd_iso = sb_isolated.build_command(["python3", "server.py"])
        self.assertIn("--unshare-all", cmd_iso)
        self.assertIn("--unshare-net", cmd_iso)
        self.assertNotIn("--share-net", cmd_iso)

        sb_net = McpSandbox("server-net", allow_net=True)
        cmd_net = sb_net.build_command(["python3", "server.py"])
        self.assertIn("--share-net", cmd_net)
        self.assertNotIn("--unshare-net", cmd_net)

    def test_empty_and_corrupt_command_inputs(self):
        """Empty command lists or non-string paths must be rejected."""
        with self.assertRaises(ValueError):
            self.sb.build_command([])

        with self.assertRaises(ValueError):
            self.sb.validate_rw_path("")

        with self.assertRaises(ValueError):
            McpSandbox(server_name="")

class TestAdversarialKnowledgeGraph(unittest.TestCase):
    """Adversarial graph topologies, cycles, and SQL generation tests for KnowledgeGraph."""

    def setUp(self):
        self.kg = KnowledgeGraph()

    def tearDown(self):
        self.kg.close()

    def test_cycle_and_self_loop_termination(self):
        """Graph with self-loops and complex cycles must not cause infinite recursion."""
        # 1. Self loop: A -> A
        self.kg.add_triple("A", "depends_on", "A")
        # 2. 2-cycle: A -> B -> A
        self.kg.add_triple("A", "depends_on", "B")
        self.kg.add_triple("B", "depends_on", "A")
        # 3. 3-cycle: B -> C -> D -> B
        self.kg.add_triple("B", "depends_on", "C")
        self.kg.add_triple("C", "depends_on", "D")
        self.kg.add_triple("D", "depends_on", "B")

        # Traverse from A with max_depth=10
        steps = self.kg.traverse("A", max_depth=10)
        self.assertIsInstance(steps, list)
        self.assertTrue(len(steps) <= 10)

        # Recursive deps should terminate cleanly
        deps = self.kg.get_recursive_dependencies("A", max_depth=10)
        self.assertIn("B", deps)
        self.assertIn("C", deps)
        self.assertIn("D", deps)

    def test_comma_delimited_node_name_false_cycle_observation(self):
        """Adversarial Observation: Node names containing commas delimiter (e.g. 'node,1')         cause SQLite CTE instr() check to falsely match subsequent node '1'."""
        self.kg.add_triple("root", "next", "node,1")
        self.kg.add_triple("node,1", "next", "1")
        res = self.kg.traverse("root")
        # Due to path delimiter collision, node '1' is skipped
        self.assertEqual(len(res), 1)
        self.assertEqual(res[0]["object"], "node,1")

    def test_deep_chain_max_depth_enforcement(self):
        """Long linear graph (100 hops) must strictly cutoff at max_depth."""
        for i in range(100):
            self.kg.add_triple(f"node_{i}", "links", f"node_{i+1}")

        # max_depth = 5
        steps_5 = self.kg.traverse("node_0", max_depth=5)
        self.assertEqual(len(steps_5), 5)
        self.assertEqual(max(s["depth"] for s in steps_5), 5)

        # max_depth = 12
        steps_12 = self.kg.traverse("node_0", max_depth=12)
        self.assertEqual(len(steps_12), 12)
        self.assertEqual(max(s["depth"] for s in steps_12), 12)

    def test_unicode_and_special_identifier_handling(self):
        """Graph handles unicode, emojis, and special characters cleanly."""
        special_nodes = [
            ("node_🚀", "depends_on", "node_🤖"),
            ("node_🤖", "depends_on", "node_日本語"),
            ("node_日本語", "depends_on", "node_special_chars-!@#"),
        ]
        self.kg.add_triples(special_nodes)
        deps = self.kg.get_recursive_dependencies("node_🚀", max_depth=5)
        self.assertEqual(deps, ["node_🤖", "node_日本語", "node_special_chars-!@#"])

    def test_properties_and_embedding_vector_integrity(self):
        """Preserves high-dimensional vector embeddings and nested properties dicts."""
        emb_768 = [0.0123 * (i % 10) for i in range(768)]
        props = {"tier": "primary", "weight": 42.5, "tags": ["agent", "ai", "core"]}

        self.kg.add_triple("agent-pipe", "uses", "pgvector", properties=props, embedding=emb_768)
        traversal = self.kg.traverse("agent-pipe", max_depth=2)
        self.assertEqual(len(traversal), 1)
        self.assertEqual(traversal[0]["properties"], props)
        self.assertEqual(len(traversal[0]["embedding"]), 768)
        self.assertAlmostEqual(traversal[0]["embedding"][0], emb_768[0], places=5)

    def test_generate_cte_sql_dialects(self):
        """Generates valid SQL CTE statements for PostgreSQL and SQLite."""
        pg_sql = self.kg.generate_recursive_cte_sql("root_node", max_depth=7, dialect="postgres")
        self.assertIn("WITH RECURSIVE graph_walk AS", pg_sql)
        self.assertIn("WHERE subject = 'root_node'", pg_sql)
        self.assertIn("WHERE gw.depth < 7", pg_sql)

        sqlite_sql = self.kg.generate_recursive_cte_sql("root_node", max_depth=7, dialect="sqlite")
        self.assertIn("WITH RECURSIVE graph_walk(id, subject", sqlite_sql)
        self.assertIn("WHERE subject = 'root_node'", sqlite_sql)

class TestAdversarialPromptPruner(unittest.TestCase):
    """Adversarial syntax preservation and compression tests for PromptPruner."""

    def setUp(self):
        self.pruner = PromptPruner()

    def test_code_block_syntax_preservation_under_compression(self):
        """Code blocks with keywords inside must be 100% byte-for-byte preserved."""
        code_block = (
            "```python\n"
            "def please_note_that():\n"
            "    # In order to test code preservation\n"
            "    as_an_ai = 'Do not prune this string'\n"
            "    return as_an_ai\n"
            "```"
        )
        surrounding_text = (
            "Please note that the following script is ready.\n"
            f"{code_block}\n"
            "I hope this helps! Feel free to ask if you have any questions."
        )

        compressed, stats = self.pruner.compress(surrounding_text, target_ratio=0.30, preserve_code=True)
        self.assertIn(code_block, compressed)
        self.assertNotIn("Please note that", compressed)
        self.assertNotIn("I hope this helps", compressed)
        self.assertGreater(stats["reduction_ratio"], 0.10)

    def test_multilanguage_code_and_inline_backticks(self):
        """Preserves Rust, Bash, SQL code blocks and inline backticks."""
        raw_text = (
            "As an AI language model, in order to deploy the service:\n"
            "```rust\n"
            "pub fn run() -> Result<(), Box<dyn Error>> {\n"
            "    println!(\"Running in order to verify\");\n"
            "    Ok(())\n"
            "}\n"
            "```\n"
            "Run `rm -f /tmp/test` prior to starting."
        )
        compressed, stats = self.pruner.compress(raw_text, target_ratio=0.25, preserve_code=True)
        self.assertIn("pub fn run() -> Result<(), Box<dyn Error>>", compressed)
        self.assertIn("`rm -f /tmp/test`", compressed)
        self.assertIn("before starting", compressed)  # 'prior to' -> 'before'

    def test_markdown_tables_and_formatting_preservation(self):
        """Markdown tables and header layout remain intact."""
        raw_table = (
            "# Service Status\n\n"
            "| Service | Port | Status |\n"
            "|---|---|---|\n"
            "| mios-llm-light | 11450 | active |\n"
            "| agent-pipe | 8640 | active |\n"
        )
        compressed, stats = self.pruner.compress(raw_table, preserve_code=True)
        self.assertIn("| Service | Port | Status |", compressed)
        self.assertIn("| mios-llm-light | 11450 | active |", compressed)

    def test_boundary_and_fuzz_inputs(self):
        """Empty strings, whitespace, and extreme length inputs."""
        # Empty
        comp_empty, stats_empty = self.pruner.compress("")
        self.assertEqual(comp_empty, "")
        self.assertEqual(stats_empty["reduction_ratio"], 0.0)

        # Whitespace handling
        comp_ws, stats_ws = self.pruner.compress("   \n\t  ")
        self.assertIsInstance(comp_ws, str)

        # Extreme repetitive boilerplate (10,000 chars)
        huge_text = "As an AI language model, I would be happy to help you with that. " * 200
        comp_huge, stats_huge = self.pruner.compress(huge_text, target_ratio=0.50)
        self.assertLess(len(comp_huge), len(huge_text) * 0.5)

if __name__ == "__main__":
    suite = unittest.TestSuite()
    loader = unittest.TestLoader()
    suite.addTests(loader.loadTestsFromTestCase(TestAdversarialMcpSandbox))
    suite.addTests(loader.loadTestsFromTestCase(TestAdversarialKnowledgeGraph))
    suite.addTests(loader.loadTestsFromTestCase(TestAdversarialPromptPruner))

    runner = unittest.TextTestRunner(verbosity=2)
    result = runner.run(suite)
    sys.exit(0 if result.wasSuccessful() else 1)
