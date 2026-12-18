#!/usr/bin/env python3
"""task 3572: collector off Jaeger v1; GenAI attribute key and vLLM endpoint from the SSOT."""
import pathlib, re, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
T = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


def v1(image):
    return "all-in-one" in image


class Otel(unittest.TestCase):
    def test_sidecar_is_not_jaeger_v1(self):
        img = T["image"]["sidecars"]["otelcol"]
        self.assertFalse(v1(img), img)
        self.assertRegex(img, r"jaegertracing/jaeger:2\.|otel/opentelemetry-collector-contrib")

    def test_quadlet_uses_v2_and_binds_ssot_ports(self):
        c = T["containers"]["mios-otelcol"]["Container"]
        self.assertFalse(v1(c["Image"]), c["Image"])
        self.assertIn(T["image"]["sidecars"]["otelcol"], c["Image"])
        self.assertIn("MIOS_PORTS_OTELCOL_OTLP", c["Exec"])
        self.assertIn("MIOS_PORTS_OTELCOL_UI", c["Exec"])
        self.assertFalse(any(e.startswith("COLLECTOR_OTLP") for e in c["Environment"]))

    def test_bound_images_follow(self):
        self.assertNotIn("docker.io/jaegertracing/all-in-one:latest", (ROOT / "usr/share/mios/mios.toml").read_text())

    def test_genai_key_is_ssot(self):
        self.assertEqual(T["observability"]["genai_semconv"], "gen_ai.provider.name")
        self.assertNotEqual(T["observability"]["genai_semconv"], "gen_ai.system")

    def test_vllm_traces_endpoint_from_observability_key(self):
        ex = T["containers"]["mios-llm-heavy"]["engine"]["vllm"]["Container"]["Exec"]
        self.assertRegex(ex, r"--otlp-traces-endpoint \$\{MIOS_OBSERVABILITY_OTEL_ENDPOINT:-")
        self.assertNotIn("--otlp-traces-endpoint http", ex)

    def test_negative_detectors(self):
        self.assertTrue(v1("docker.io/jaegertracing/all-in-one:latest"))
        self.assertNotEqual("gen_ai.system", T["observability"]["genai_semconv"])


if __name__ == "__main__":
    unittest.main()
