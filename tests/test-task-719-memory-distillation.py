#!/usr/bin/env python3
# AI-hint: Two-sided unit tests for task_719 deterministic memory distillation and non-blocking vector reindex contract.
# AI-related: usr/lib/mios/agent-pipe/mios_memory_distill.py
import importlib.util, os, threading, unittest

P = os.path.join(os.path.dirname(__file__), "..", "usr/lib/mios/agent-pipe/mios_memory_distill.py")
spec = importlib.util.spec_from_file_location("md", P)
md = importlib.util.module_from_spec(spec); spec.loader.exec_module(md)
V = lambda n, d=md.EMBED_DIM: [[0.0] * d for _ in range(n)]


class Positive(unittest.TestCase):
    def test_nonblocking_swap(self):
        i = md.Index(); i.reindex(["a"], V(1))
        old = i.read()
        held = threading.Lock(); held.acquire()
        self.assertEqual(i.read(), old)  # reads unaffected during contention
        held.release()
        i.reindex(["b", "a"], V(2))
        self.assertEqual(i.read(), ("a", "b"))
        self.assertEqual(old, ("a",))  # old snapshot immutable

    def test_vendor_neutral(self):
        self.assertNotIn("claude", md.sanitize("claude says hi").lower())
        self.assertNotIn("session-id", md.sanitize("x session-id abc y"))

    def test_deterministic(self):
        self.assertEqual(md.distill(["b", "a", "a"]), md.distill(["a", "b"]))


class Negative(unittest.TestCase):
    def test_blocking_lock_fails_closed(self):
        i = md.Index(); i.reindex(["a"], V(1))
        lk = threading.Lock(); lk.acquire()
        with self.assertRaises(md.DistillError):
            i.reindex(["z"], V(1), write_lock=lk)
        self.assertEqual(i.read(), ("a",))

    def test_secret_pii(self):
        for t in ["api_key=abc", "mail me a@b.com", "sk-abcdefgh12"]:
            with self.assertRaises(md.DistillError):
                md.sanitize(t)

    def test_bad_dim(self):
        i = md.Index()
        with self.assertRaises(md.DistillError):
            i.reindex(["a"], V(1, 5))
        self.assertEqual(i.read(), ())


if __name__ == "__main__":
    unittest.main()
