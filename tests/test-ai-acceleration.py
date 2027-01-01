#!/usr/bin/env python3
# AI-hint: Checks that the streaming KV cache stays inside its window over a very long generation.
# AI-related: usr/lib/mios/ai/streaming_llm.py
"""Unit test of the bounded KV cache behind endless generation."""

import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "lib", "mios", "ai"))

from streaming_llm import StreamingLLMManager


class TestStreamingLLM(unittest.TestCase):
    def test_streamingllm_memory_bounds_100k(self):
        """Verify 100,000 tokens generation keeps memory strictly bounded within window."""
        mgr = StreamingLLMManager(sink_size=4, window_size=1024)

        for i in range(100_000):
            _ = mgr.append_token(i % 50000)

        self.assertEqual(mgr.cache.total_tokens_seen, 100_000)
        self.assertEqual(mgr.cache.current_allocated_tokens, 1024)
        self.assertEqual(len(mgr.cache.sink_tokens), 4)


if __name__ == "__main__":
    unittest.main()
