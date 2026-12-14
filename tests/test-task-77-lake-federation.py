#!/usr/bin/env python3
# AI-hint: Two-sided unittest suite for task_77 (H6 LAKE federated pgvector Spice.ai Rust engine contract, OpenAI-compatible routing, and fail-closed negative controls).
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/lake_spice.py, usr/share/mios/mios.toml
"""Two-sided unittest suite for task_77: H6 LAKE federated pgvector Spice.ai contract."""

from __future__ import annotations

import os
import sys
import unittest
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
_LIB = _REPO / "usr" / "lib" / "mios" / "agent-pipe"
if str(_LIB) not in sys.path:
    sys.path.insert(0, str(_LIB))

from mios_pipe.federation.lake_spice import (  # noqa: E402
    DEFAULT_PGVECTOR_PORT,
    LakeContractError,
    OpenAIQueryRouteRequest,
    load_mios_pgvector_ssot,
    render_spicepod_manifest,
    route_openai_query,
    validate_shard_catalog,
)


def _valid_catalog(default_port: int = DEFAULT_PGVECTOR_PORT) -> dict[str, Any]:
    return {
        "name": "mios-h6-lake",
        "engine": "spice.ai",
        "dialect": "pgvector",
        "http_bind_host": "127.0.0.1",
        "http_port": 8090,
        "flight_port": 50051,
        "shards": [
            {
                "shard_id": "shard-x570-local",
                "dataset_name": "mios_lake.x570.knowledge",
                "from_uri": "postgres:knowledge",
                "host": "127.0.0.1",
                "port": default_port,
                "database": "mios",
                "vector_dim": 1536,
                "sslmode": "prefer",
                "enabled": True,
                "params": {
                    "pg_user": "mios",
                    "pg_pass": "${secrets:mios_pgvector_x570_pass}",
                },
                "acceleration": {
                    "enabled": True,
                    "engine": "arrow",
                    "refresh_mode": "append",
                },
            },
            {
                "shard_id": "shard-blade-02",
                "dataset_name": "mios_lake.blade02.knowledge",
                "from_uri": "postgres:knowledge",
                "host": "100.64.0.22",
                "port": default_port,
                "database": "mios",
                "vector_dim": 1536,
                "sslmode": "verify-full",
                "enabled": True,
                "params": {
                    "pg_user": "mios",
                    "pg_pass": "${env:MIOS_PGVECTOR_BLADE02_PASS}",
                },
            },
            {
                "shard_id": "shard-cold-standby",
                "dataset_name": "mios_lake.cold.knowledge",
                "from_uri": "postgres:knowledge",
                "host": "100.64.0.99",
                "port": default_port,
                "database": "mios",
                "vector_dim": 1536,
                "sslmode": "require",
                "enabled": False,
                "params": {
                    "pg_user": "mios",
                    "pg_pass": "${secrets:mios_pgvector_cold_pass}",
                },
            },
        ],
    }


class TestTask77LakeFederationPositive(unittest.TestCase):
    """Positive controls for SSOT anchoring, shard catalog schema, and OpenAI routing."""

    def test_ssot_loads_real_mios_toml_pgvector_anchors(self) -> None:
        ssot = load_mios_pgvector_ssot(_REPO / "usr" / "share" / "mios" / "mios.toml")
        self.assertEqual(ssot.pgvector_port, 8600)
        self.assertEqual(ssot.pgvector_internal_port, 5432)
        self.assertEqual(ssot.service_user, "mios-pgvector")
        self.assertIn("pgvector", ssot.container_image)
        self.assertEqual(ssot.default_bind_host, "127.0.0.1")

    def test_valid_multi_shard_catalog_and_spicepod_projection(self) -> None:
        ssot = load_mios_pgvector_ssot(_REPO / "usr" / "share" / "mios" / "mios.toml")
        contract = validate_shard_catalog(_valid_catalog(ssot.pgvector_port), ssot=ssot)

        self.assertEqual(contract.engine, "spice.ai")
        self.assertEqual(contract.dialect, "pgvector")
        self.assertEqual(len(contract.shards), 3)

        manifest = render_spicepod_manifest(contract)
        self.assertEqual(manifest["version"], "v1")
        self.assertEqual(manifest["kind"], "Spicepod")
        self.assertEqual(manifest["runtime"]["http"], "127.0.0.1:8090")
        self.assertEqual(manifest["runtime"]["dialect"], "pgvector")
        # Disabled shard must be excluded from active Spicepod datasets.
        self.assertEqual(len(manifest["datasets"]), 2)
        self.assertEqual(
            [d["name"] for d in manifest["datasets"]],
            ["mios_lake.x570.knowledge", "mios_lake.blade02.knowledge"],
        )
        # Ensure secret indirection is preserved verbatim.
        self.assertEqual(
            manifest["datasets"][0]["params"]["pg_pass"],
            "${secrets:mios_pgvector_x570_pass}",
        )

    def test_openai_compatible_fanout_and_targeted_routing(self) -> None:
        contract = validate_shard_catalog(_valid_catalog())

        # Fan-out across all enabled shards on /v1/search
        plan_fanout = route_openai_query(
            contract,
            OpenAIQueryRouteRequest(
                endpoint="/v1/search",
                query="federated pgvector HNSW recall tuning",
                rls_principal="alice@mios.local",
                top_k=5,
                headers={"Authorization": "Bearer ${secrets:spice_http_token}"},
            ),
        )
        self.assertEqual(plan_fanout.base_url, "http://127.0.0.1:8090")
        self.assertEqual(plan_fanout.endpoint, "/v1/search")
        self.assertEqual(plan_fanout.dialect, "pgvector")
        self.assertEqual(
            plan_fanout.shard_ids, ("shard-x570-local", "shard-blade-02")
        )
        self.assertEqual(plan_fanout.rls_principal, "alice@mios.local")
        self.assertTrue(plan_fanout.read_only)

        # Targeted read-only SQL route on /v1/sql with explicit dialect override
        plan_sql = route_openai_query(
            contract,
            OpenAIQueryRouteRequest(
                endpoint="/v1/sql",
                query="SELECT id, content FROM mios_lake.x570.knowledge LIMIT 10",
                dialect="datafusion",
                target_shards=("shard-x570-local", "shard-x570-local"),
                rls_principal="owner",
            ),
        )
        self.assertEqual(plan_sql.dialect, "datafusion")
        self.assertEqual(plan_sql.shard_ids, ("shard-x570-local",))
        self.assertEqual(plan_sql.datasets, ("mios_lake.x570.knowledge",))

    def test_supported_openai_endpoints_and_dialects(self) -> None:
        for dialect in ("postgres", "PGVECTOR", "DataFusion"):
            cfg = _valid_catalog()
            cfg["dialect"] = dialect
            contract = validate_shard_catalog(cfg)
            self.assertEqual(contract.dialect, dialect.lower())

        contract = validate_shard_catalog(_valid_catalog())
        for endpoint in ("/v1/nsql", "/v1/chat/completions", "/v1/embeddings"):
            plan = route_openai_query(
                contract,
                OpenAIQueryRouteRequest(
                    endpoint=endpoint,
                    query="summarize recent pgvector telemetry",
                    target_shards=("shard-blade-02",),
                ),
            )
            self.assertEqual(plan.endpoint, endpoint)
            self.assertEqual(plan.shard_ids, ("shard-blade-02",))


class TestTask77LakeFederationNegativeControls(unittest.TestCase):
    """Fail-closed negative controls: missing shard, invalid dialect, credential leak, TLS, read-only SQL."""

    def test_negative_missing_shard_in_catalog(self) -> None:
        cfg_empty = _valid_catalog()
        cfg_empty["shards"] = []
        with self.assertRaises(LakeContractError) as ctx:
            validate_shard_catalog(cfg_empty)
        self.assertEqual(ctx.exception.code, "MISSING_SHARD")

        cfg_none = _valid_catalog()
        del cfg_none["shards"]
        with self.assertRaises(LakeContractError) as ctx2:
            validate_shard_catalog(cfg_none)
        self.assertEqual(ctx2.exception.code, "MISSING_SHARD")

    def test_negative_missing_shard_on_query_route(self) -> None:
        contract = validate_shard_catalog(_valid_catalog())

        # Unregistered shard
        with self.assertRaises(LakeContractError) as ctx:
            route_openai_query(
                contract,
                OpenAIQueryRouteRequest(
                    endpoint="/v1/search",
                    query="find docs",
                    target_shards=("shard-does-not-exist",),
                ),
            )
        self.assertEqual(ctx.exception.code, "MISSING_SHARD")

        # Disabled shard requested explicitly
        with self.assertRaises(LakeContractError) as ctx2:
            route_openai_query(
                contract,
                OpenAIQueryRouteRequest(
                    endpoint="/v1/search",
                    query="find docs",
                    target_shards=("shard-cold-standby",),
                ),
            )
        self.assertEqual(ctx2.exception.code, "MISSING_SHARD")

        # Empty explicit target_shards
        with self.assertRaises(LakeContractError) as ctx3:
            route_openai_query(
                contract,
                OpenAIQueryRouteRequest(
                    endpoint="/v1/search",
                    query="find docs",
                    target_shards=(),
                ),
            )
        self.assertEqual(ctx3.exception.code, "MISSING_SHARD")

    def test_negative_invalid_dialect_rejected(self) -> None:
        for bad_dialect in ("mysql", "sqlite", "mongodb", "", "postgres; DROP TABLE users"):
            cfg = _valid_catalog()
            cfg["dialect"] = bad_dialect
            with self.assertRaises(LakeContractError) as ctx:
                validate_shard_catalog(cfg)
            self.assertEqual(ctx.exception.code, "INVALID_DIALECT")

        contract = validate_shard_catalog(_valid_catalog())
        with self.assertRaises(LakeContractError) as ctx2:
            route_openai_query(
                contract,
                OpenAIQueryRouteRequest(
                    endpoint="/v1/sql",
                    query="SELECT 1",
                    dialect="oracle_plsql",
                ),
            )
        self.assertEqual(ctx2.exception.code, "INVALID_DIALECT")

    def test_negative_credential_literal_leak_in_catalog_params(self) -> None:
        # Raw plaintext password in pg_pass
        cfg_raw_pass = _valid_catalog()
        cfg_raw_pass["shards"][0]["params"]["pg_pass"] = "super_secret_plaintext_123"
        with self.assertRaises(LakeContractError) as ctx:
            validate_shard_catalog(cfg_raw_pass)
        self.assertEqual(ctx.exception.code, "CREDENTIAL_LITERAL_LEAK")

        # Missing pg_pass entirely
        cfg_no_pass = _valid_catalog()
        del cfg_no_pass["shards"][0]["params"]["pg_pass"]
        with self.assertRaises(LakeContractError) as ctx2:
            validate_shard_catalog(cfg_no_pass)
        self.assertEqual(ctx2.exception.code, "MISSING_SECRET_REF")

        # Raw OpenAI API key leaked in non-secret parameter
        cfg_api_key = _valid_catalog()
        cfg_api_key["shards"][0]["params"]["note"] = "sk-proj-1234567890abcdefghijklmnop"
        with self.assertRaises(LakeContractError) as ctx3:
            validate_shard_catalog(cfg_api_key)
        self.assertEqual(ctx3.exception.code, "CREDENTIAL_LITERAL_LEAK")

    def test_negative_credential_literal_leak_in_uri_and_routing_request(self) -> None:
        # Inline DSN password in from_uri
        cfg_dsn = _valid_catalog()
        cfg_dsn["shards"][0]["from_uri"] = "postgres://mios:leakedpass@127.0.0.1:8600/mios"
        with self.assertRaises(LakeContractError) as ctx:
            validate_shard_catalog(cfg_dsn)
        self.assertEqual(ctx.exception.code, "CREDENTIAL_LITERAL_LEAK")

        contract = validate_shard_catalog(_valid_catalog())

        # Raw Bearer token in OpenAI request headers
        with self.assertRaises(LakeContractError) as ctx2:
            route_openai_query(
                contract,
                OpenAIQueryRouteRequest(
                    endpoint="/v1/search",
                    query="search embeddings",
                    headers={"Authorization": "Bearer rawtokenvalue1234567890"},
                ),
            )
        self.assertEqual(ctx2.exception.code, "CREDENTIAL_LITERAL_LEAK")

        # Inline password= in query payload
        with self.assertRaises(LakeContractError) as ctx3:
            route_openai_query(
                contract,
                OpenAIQueryRouteRequest(
                    endpoint="/v1/sql",
                    query="SELECT * FROM dblink('host=10.0.0.1 password=mysecretpass', 'SELECT 1')",
                ),
            )
        self.assertEqual(ctx3.exception.code, "CREDENTIAL_LITERAL_LEAK")

    def test_negative_insecure_remote_sslmode_rejected(self) -> None:
        cfg = _valid_catalog()
        cfg["shards"][1]["sslmode"] = "disable"
        with self.assertRaises(LakeContractError) as ctx:
            validate_shard_catalog(cfg)
        self.assertEqual(ctx.exception.code, "INSECURE_REMOTE_SSLMODE")

    def test_negative_mutating_sql_and_unsupported_endpoint_and_duplicate_shard(self) -> None:
        contract = validate_shard_catalog(_valid_catalog())

        with self.assertRaises(LakeContractError) as ctx:
            route_openai_query(
                contract,
                OpenAIQueryRouteRequest(
                    endpoint="/v1/sql",
                    query="DELETE FROM mios_lake.x570.knowledge WHERE id = 1",
                ),
            )
        self.assertEqual(ctx.exception.code, "MUTATING_SQL_FORBIDDEN")

        with self.assertRaises(LakeContractError) as ctx2:
            route_openai_query(
                contract,
                OpenAIQueryRouteRequest(
                    endpoint="/v1/admin/exec",
                    query="whoami",
                ),
            )
        self.assertEqual(ctx2.exception.code, "UNSUPPORTED_ENDPOINT")

        cfg_dup = _valid_catalog()
        cfg_dup["shards"][1]["shard_id"] = cfg_dup["shards"][0]["shard_id"]
        with self.assertRaises(LakeContractError) as ctx3:
            validate_shard_catalog(cfg_dup)
        self.assertEqual(ctx3.exception.code, "DUPLICATE_SHARD_ID")


if __name__ == "__main__":
    unittest.main(verbosity=2)
