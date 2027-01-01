#!/usr/bin/env python3
# AI-hint: Consolidated MiOS AI-stack unit tests: accelerator router, audit chain, GPU sched, paged attention, prompt cache, skills, spec decoding, synthetic QA, kernels, TTS, visual RAG, VRAM.
"""Consolidated unit tests for the MiOS AI stack (usr/libexec/mios/ai)."""
from __future__ import annotations

import os
import sys
import unittest
import importlib.util
import json
import os
import sys
import tempfile
import unittest


# ===== merged from tests/test-ai.py (prefix ma_) =====
"""Adversarial stress tests: Synthetic Training Q&A Data Pipeline (task_327)    - Secret redactor: nested keys (JSON/YAML/TOML/Env), multi-line keys (RSA/EC/SSH), tokens, bearer auth    - Secret redactor: multi-word passwords inside quotes    - Secret redactor: false-positive preservation on standard prose and config keys    - Hierarchical markdown parser: 6-level deep headers, header level jumping, headers inside code blocks    - Unclosed code fences, malformed tables, empty sections, unicode/emoji handling    - Q&A synthesis schema adherence & JSONL single-line validation"""


import importlib.util
import json
import shutil
import tempfile

ma__HERE = os.path.dirname(os.path.abspath(__file__))
ma__ROOT = os.path.normpath(os.path.join(ma__HERE, ".."))
ma__SYNTH_QA_PATH = os.path.join(ma__ROOT, "usr", "libexec", "mios", "ai", "synthetic_qa.py")

# Import synthetic_qa
ma_spec_sq = importlib.util.spec_from_file_location("synthetic_qa", ma__SYNTH_QA_PATH)
if ma_spec_sq and ma_spec_sq.loader:
    ma_synthetic_qa = importlib.util.module_from_spec(ma_spec_sq)
    sys.modules[ma_spec_sq.name] = ma_synthetic_qa
    ma_spec_sq.loader.exec_module(ma_synthetic_qa)
else:
    raise ImportError(f"Cannot load synthetic_qa from {ma__SYNTH_QA_PATH}")

class ma_TestSyntheticQAAdversarial(unittest.TestCase):
    """Adversarial stress testing for task_327 Synthetic Training Q&A Data Pipeline."""

    def setUp(self):
        self.temp_dir = tempfile.mkdtemp(prefix="mios_adv_synqa_")
        self.parser = ma_synthetic_qa.MarkdownHierarchicalParser()
        self.redactor = ma_synthetic_qa.SecretRedactor()
        self.synthesizer = ma_synthetic_qa.QASynthesizer()
        self.pipeline = ma_synthetic_qa.SyntheticQAPipeline(
            parser=self.parser,
            redactor=self.redactor,
            synthesizer=self.synthesizer,
        )

    def tearDown(self):
        if os.path.exists(self.temp_dir):
            shutil.rmtree(self.temp_dir, ignore_errors=True)

    def test_secret_redactor_nested_keys_and_formats(self):
        """Stress: Various nested assignment syntaxes in JSON, YAML, TOML, and Env."""
        cases = [
            ('password = "SecretPassword123!"', 'password: "<REDACTED_SECRET>"'),
            ('passwd = \'admin_pass_999\'', 'passwd: "<REDACTED_SECRET>"'),
            ('secret_key = "abc123secret"', 'secret_key: "<REDACTED_SECRET>"'),
            ('client_secret = "xyz987secret"', 'client_secret: "<REDACTED_SECRET>"'),
            ('  password: SuperSecretYAML', '  password: "<REDACTED_SECRET>"'),
            ('  secret_key: "TopSecret"', '  secret_key: "<REDACTED_SECRET>"'),
            ('PASSWORD: MyPassword', 'PASSWORD: "<REDACTED_SECRET>"'),
            ('Secret_Key: "Key123"', 'Secret_Key: "<REDACTED_SECRET>"'),
        ]
        for inp, expected_substring in cases:
            redacted = self.redactor.redact(inp)
            self.assertIn(expected_substring, redacted, f"Failed on input: {inp}")

    def test_secret_redactor_multiline_private_keys(self):
        """Stress: Multi-line RSA, EC, and OPENSSH private keys."""
        rsa_key = """-----BEGIN RSA PRIVATE KEY----- MIIEowIBAAKCAQEA0Z3v9x4p... ...MULTILINE DATA... -----END RSA PRIVATE KEY-----"""

        ec_key = """-----BEGIN EC PRIVATE KEY----- MHcCAQEEIIz4... -----END EC PRIVATE KEY-----"""

        ssh_key = """-----BEGIN OPENSSH PRIVATE KEY----- b3BlbnNzaC1rZXktdjEAAAAA... -----END OPENSSH PRIVATE KEY-----"""

        for key in [rsa_key, ec_key, ssh_key]:
            wrapped = f"Config header\n{key}\nConfig footer"
            redacted = self.redactor.redact(wrapped)
            self.assertNotIn("MULTILINE DATA", redacted)
            self.assertNotIn("b3BlbnNzaC", redacted)
            self.assertIn("<REDACTED_PRIVATE_KEY>", redacted)

    def test_secret_redactor_tokens_and_ssh_keys(self):
        """Stress: API tokens, GitHub PATs, Bearer headers, and public keys."""
        text = (
            "API key: sk-abcdef1234567890abcdef1234567890\n"
            "PAT: ghp_123456789012345678901234567890123456\n"
            "Auth: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.e30.ZRrHA1JJ\n"
            "Key: ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGo4 user@host\n"
            "Key2: ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQC user@host\n"
        )
        redacted = self.redactor.redact(text)
        self.assertIn("<REDACTED_API_KEY>", redacted)
        self.assertIn("<REDACTED_GITHUB_TOKEN>", redacted)
        self.assertIn("<REDACTED_BEARER_TOKEN>", redacted)
        self.assertIn("<REDACTED_SSH_KEY>", redacted)
        self.assertNotIn("sk-abcdef1234567890abcdef1234567890", redacted)
        self.assertNotIn("ghp_123456789012345678901234567890123456", redacted)

    def test_secret_redactor_false_positive_preservation(self):
        """Ensure standard architectural text and parameter names are NOT corrupted."""
        benign_prose = (
            "The system prompt defines the authentication architecture.\n"
            "All passwords must meet complexity requirements defined in the security manual.\n"
            "The secret key derivation function uses HKDF-SHA256.\n"
            "Token bucket rate limiting is applied at the gateway.\n"
        )
        redacted = self.redactor.redact(benign_prose)
        self.assertIn("complexity requirements", redacted)
        self.assertIn("HKDF-SHA256", redacted)
        self.assertIn("Token bucket", redacted)

    def test_parser_deeply_nested_headers_and_level_jumping(self):
        """Stress: 6 header levels and abrupt jumps (e.g. # to ####)."""
        md_text = """# Level 1 Title

This is the top level overview chapter of the system architecture.

## Level 2 Component

Description of the component with enough words to satisfy word count threshold.

### Level 3 Subsystem

Detailed subsystem description containing architecture rules and operational details.

###### Level 6 Deep Leaf

Extremely nested operational parameter specifications with full details.

## Level 2 Sibling

A sibling section at level 2 popping all intermediate headers off stack."""
        chunks = self.parser.parse_text(md_text, doc_path="doc/deep.md")
        self.assertGreaterEqual(len(chunks), 4)

        # Check leaf chunk hierarchy
        leaf = next((c for c in chunks if "Level 6 Deep Leaf" in c.section_title), None)
        self.assertIsNotNone(leaf)
        self.assertIn("Level 1 Title", leaf.hierarchy)
        self.assertIn("Level 2 Component", leaf.hierarchy)
        self.assertIn("Level 3 Subsystem", leaf.hierarchy)

        # Check sibling chunk hierarchy
        sibling = next((c for c in chunks if "Level 2 Sibling" in c.section_title), None)
        self.assertIsNotNone(sibling)
        self.assertIn("Level 1 Title", sibling.hierarchy)
        self.assertNotIn("Level 3 Subsystem", sibling.hierarchy)
        self.assertNotIn("Level 6 Deep Leaf", sibling.hierarchy)

    def test_parser_headers_inside_code_blocks(self):
        """Stress: Markdown headers inside code fences must NOT be parsed as headers."""
        md_text = """# Outer Header

Here is an example python script containing comments with pound signs:

```python
# This is a python comment, not a markdown header
# Another comment
def hello():
    return True
```

This section concludes the explanation with sufficient descriptive words."""
        chunks = self.parser.parse_text(md_text, doc_path="doc/code_block.md")
        self.assertEqual(len(chunks), 1)
        self.assertEqual(chunks[0].section_title, "Outer Header")
        self.assertEqual(len(chunks[0].code_blocks), 1)
        self.assertIn("# This is a python comment", chunks[0].code_blocks[0]["code"])

    def test_parser_unclosed_code_fence_and_malformed_tables(self):
        """Stress: Unclosed code fences and malformed tables must not crash."""
        md_text = """# Unclosed Fence Test

Here is text before unclosed fence.

```sh
echo "unclosed code fence"

| col1 | col2 |
| --- | --- |
| val1 | val2 |

More descriptive text to satisfy the minimum word count threshold for this chunk."""
        chunks = self.parser.parse_text(md_text, doc_path="doc/unclosed.md")
        self.assertEqual(len(chunks), 1)

    def test_parser_unicode_and_special_characters(self):
        """Stress: CJK, emojis, mathematical symbols, special markdown characters."""
        md_text = """# 🚀 MiOS 架构规范 (Architecture)

MiOS 是一个不可变的 bootc/OCI Fedora 工作站与本地 AI 操作系统 🌟。

## 🔐 安全与加密 (Security & Crypto)

采用 Ed25519 签名与 ChaCha20-Poly1305 AEAD 加密算法，保证跨节点通信安全。
数学公式: $\\mathcal{H}(k, m) = \\text{HMAC-SHA256}(k, m)$。"""
        chunks = self.parser.parse_text(md_text, doc_path="doc/unicode.md")
        self.assertGreaterEqual(len(chunks), 2)
        sec_chunk = chunks[1]
        self.assertIn("安全与加密", sec_chunk.section_title)
        self.assertIn("ChaCha20-Poly1305", sec_chunk.content)

    def test_qa_synthesis_and_jsonl_export_schema_compliance(self):
        """Stress: End-to-end multi-chunk generation, redaction, and strict JSONL verification."""
        test_file = os.path.join(self.temp_dir, "input.md")
        with open(test_file, "w", encoding="utf-8") as f:
            f.write(
                "# Secret Storage Subsystem\n\n"
                "The secret storage subsystem manages sensitive configurations.\n\n"
                "## Credential Provisioning\n\n"
                "Credentials are provided via configuration files:\n\n"
                "```toml\n"
                "[auth]\n"
                "password = 'UnredactedSecretPassword123!'\n"
                "api_key = 'sk-123456789012345678901234567890'\n"
                "```\n\n"
                "This ensures the service can authenticate securely against local endpoints.\n"
            )

        chunks = self.pipeline.harvest_docs([self.temp_dir])
        records = self.pipeline.generate_dataset(chunks, redact=True)
        self.assertGreaterEqual(len(records), 1)

        # Verify no secret leaked into synthesized records
        for rec in records:
            for msg in rec["messages"]:
                self.assertNotIn("UnredactedSecretPassword123!", msg["content"])
                self.assertNotIn("sk-123456789012345678901234567890", msg["content"])

        # Export and verify line-by-line JSON validity
        out_jsonl = os.path.join(self.temp_dir, "dataset.jsonl")
        self.pipeline.export_jsonl(records, out_jsonl)

        with open(out_jsonl, "r", encoding="utf-8") as f:
            lines = f.readlines()

        self.assertEqual(len(lines), len(records))
        for line in lines:
            parsed = json.loads(line.strip())
            self.assertIn("messages", parsed)
            self.assertIn("metadata", parsed)
            # Verify system prompt identity
            sys_msg = parsed["messages"][0]
            self.assertEqual(sys_msg["role"], "system")
            self.assertIn("MiOS-Opencode", sys_msg["content"])

def ma_main() -> int:
    loader = unittest.TestLoader()
    suite = unittest.TestSuite([
        loader.loadTestsFromTestCase(ma_TestSyntheticQAAdversarial),
    ])
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


# ===== merged from tests/test-ai.py (prefix sq_) =====
"""
Automated unit tests for hierarchical markdown header parsing, context preservation,
multi-turn Q&A synthesis, secret and token redaction, and JSONL dataset generation.
"""
import shutil

sq__HERE = os.path.dirname(os.path.abspath(__file__))
sq__ROOT = os.path.normpath(os.path.join(sq__HERE, ".."))
sq__SYNTH_QA_PATH = os.path.join(sq__ROOT, "usr", "libexec", "mios", "ai", "synthetic_qa.py")

sq_spec = importlib.util.spec_from_file_location("synthetic_qa", sq__SYNTH_QA_PATH)
if sq_spec and sq_spec.loader:
    sq_synthetic_qa = importlib.util.module_from_spec(sq_spec)
    sys.modules[sq_spec.name] = sq_synthetic_qa
    sq_spec.loader.exec_module(sq_synthetic_qa)
else:
    raise ImportError(f"Could not load synthetic_qa module from {sq__SYNTH_QA_PATH}")

class sq_TestSyntheticQAPipeline(unittest.TestCase):
    """Validates markdown parsing, secret redaction, Q&A synthesis, and JSONL export."""

    def setUp(self):
        self.temp_dir = tempfile.mkdtemp(prefix="mios_test_synqa_")
        self.output_jsonl = os.path.join(self.temp_dir, "synthetic_dataset.jsonl")
        self.parser = sq_synthetic_qa.MarkdownHierarchicalParser()
        self.redactor = sq_synthetic_qa.SecretRedactor()
        self.synthesizer = sq_synthetic_qa.QASynthesizer()
        self.pipeline = sq_synthetic_qa.SyntheticQAPipeline(
            parser=self.parser,
            redactor=self.redactor,
            synthesizer=self.synthesizer,
        )

    def tearDown(self):
        if os.path.exists(self.temp_dir):
            shutil.rmtree(self.temp_dir, ignore_errors=True)

    def test_hierarchical_markdown_parsing(self):
        sample_md = """# MiOS Architectural Specification

Overview of the immutable bootc Fedora workstation and local AI operating system.

## Memory Subsystem

The memory subsystem manages pgvector persistence and KV-cache paging.

### PostgreSQL and PgVector Configuration

Here is the setup configuration for pgvector:

```toml
[pgvector]
port = 5432
data_dir = "/var/lib/mios/pgvector"
```

| Parameter | Default | Purpose |
| --- | --- | --- |
| port | 5432 | Database port |
| mode | dedicated | Service lifecycle |
"""
        chunks = self.parser.parse_text(sample_md, doc_path="doc/arch.md")
        self.assertGreaterEqual(len(chunks), 2)

        # Find the pgvector subsection chunk
        pg_chunk = next(c for c in chunks if "PostgreSQL" in c.section_title)
        self.assertEqual(pg_chunk.section_title, "PostgreSQL and PgVector Configuration")
        self.assertIn("Memory Subsystem", pg_chunk.hierarchy)
        self.assertEqual(len(pg_chunk.code_blocks), 1)
        self.assertEqual(pg_chunk.code_blocks[0]["lang"], "toml")
        self.assertIn("port = 5432", pg_chunk.code_blocks[0]["code"])
        self.assertEqual(len(pg_chunk.tables), 1)

    def test_secret_and_token_redaction(self):
        raw_text = (
            "Connecting to cluster using api_key = 'sk-abcdef1234567890abcdef1234567890' "
            "with Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.secret and password='SuperSecretPassword123!'."
        )
        redacted = self.redactor.redact(raw_text)
        self.assertNotIn("sk-abcdef1234567890", redacted)
        self.assertNotIn("SuperSecretPassword123!", redacted)
        self.assertIn("<REDACTED_API_KEY>", redacted)
        self.assertIn("<REDACTED_SECRET>", redacted)

    def test_private_key_redaction(self):
        key_text = (
            "-----BEGIN OPENSSH PRIVATE KEY-----\n"
            "b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAACFwAAAAdzc2gtcn\n"
            "-----END OPENSSH PRIVATE KEY-----"
        )
        redacted = self.redactor.redact(f"Host key: {key_text}")
        self.assertNotIn("b3BlbnNzaC", redacted)
        self.assertIn("<REDACTED_PRIVATE_KEY>", redacted)

    def test_qa_synthesis_format_and_roles(self):
        chunk = sq_synthetic_qa.MarkdownChunk(
            doc_path="cat/ADR-0008.md",
            doc_title="ADR 0008",
            section_title="Unified Installer Surface",
            hierarchy=["ADR 0008", "Unified Installer Surface"],
            content="The unified installer coordinates Total Root Merge in Phase-1, overlaying bootstrap files on target root.",
            code_blocks=[{"lang": "bash", "code": "bash install.sh --merge-root"}],
        )

        records = self.synthesizer.synthesize_qa_pairs(chunk)
        self.assertGreaterEqual(len(records), 2)

        for rec in records:
            self.assertIn("messages", rec)
            self.assertIn("metadata", rec)
            msgs = rec["messages"]
            self.assertEqual(msgs[0]["role"], "system")
            self.assertEqual(msgs[1]["role"], "user")
            self.assertEqual(msgs[2]["role"], "assistant")
            self.assertIn("MiOS", msgs[0]["content"])

    def test_end_to_end_harvest_and_jsonl_export(self):
        doc_file = os.path.join(self.temp_dir, "test_guide.md")
        with open(doc_file, "w", encoding="utf-8") as f:
            f.write(
                "# Node Discovery Protocol\n\n"
                "Nodes communicate over 16-byte fixed binary frames using UDP gossip and TCP framing.\n\n"
                "## Frame Header Structure\n\n"
                "The header structure contains magic 0x4D49, version, opcode, node ID, payload len, and CRC32.\n\n"
                "```rust\npub struct FrameHeader {\n    magic: u16,\n    version: u8,\n}\n```\n"
            )

        chunks = self.pipeline.harvest_docs([self.temp_dir])
        self.assertGreaterEqual(len(chunks), 1)

        records = self.pipeline.generate_dataset(chunks, max_samples=5)
        self.assertGreaterEqual(len(records), 1)

        exported_count = self.pipeline.export_jsonl(records, self.output_jsonl)
        self.assertEqual(exported_count, len(records))
        self.assertTrue(os.path.exists(self.output_jsonl))

        # Validate valid JSON on every line
        with open(self.output_jsonl, "r", encoding="utf-8") as f:
            lines = f.readlines()
        self.assertEqual(len(lines), len(records))
        for line in lines:
            parsed = json.loads(line)
            self.assertIn("messages", parsed)
            self.assertGreaterEqual(len(parsed["messages"]), 3)

def sq_main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(sq_TestSyntheticQAPipeline)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


def main() -> int:
    rc = 0 if unittest.main(argv=[sys.argv[0]], exit=False).result.wasSuccessful() else 1
    return rc


if __name__ == "__main__":
    sys.exit(main())
