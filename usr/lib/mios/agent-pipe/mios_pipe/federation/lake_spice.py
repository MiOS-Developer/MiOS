# AI-hint: H6 LAKE federated pgvector Spice.ai Rust engine SSOT contract validator and OpenAI-compatible query router (task_77).
# AI-related: usr/share/mios/mios.toml, usr/lib/mios/agent-pipe/mios_pipe/memory/pg.py, tests/test-task-77-lake-federation.py
"""H6 LAKE federated query contract over pgvector shards via Spice.ai (task_77).

Provides fail-closed validation for:
1. MiOS pgvector SSOT anchoring from ``usr/share/mios/mios.toml``.
2. Spice.ai shard catalog schema (engine, SQL dialect, shard identifiers,
   dataset URIs, TLS/sslmode policy, vector dimensions, acceleration).
3. Credential literal leak detection (requires ``${secrets:...}`` or
   ``${env:...}`` placeholders; rejects inline passwords, DSN credentials,
   and raw API keys).
4. OpenAI-compatible federated query routing (``/v1/sql``, ``/v1/search``,
   ``/v1/nsql``, ``/v1/chat/completions``, ``/v1/embeddings``) with read-only
   SQL guards and RLS principal propagation.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from pathlib import Path
import re
import tomllib
from typing import Any, Mapping, Sequence

# ---------------------------------------------------------------------------
# Constants & Allow-lists (Fail-Closed)
# ---------------------------------------------------------------------------

SUPPORTED_ENGINES: frozenset[str] = frozenset({"spice.ai", "spiceai-rust"})
SUPPORTED_DIALECTS: frozenset[str] = frozenset({"postgres", "pgvector", "datafusion"})
SUPPORTED_OPENAI_ENDPOINTS: frozenset[str] = frozenset(
    {
        "/v1/sql",
        "/v1/search",
        "/v1/nsql",
        "/v1/chat/completions",
        "/v1/embeddings",
    }
)
SUPPORTED_ACCELERATION_ENGINES: frozenset[str] = frozenset(
    {"arrow", "duckdb", "sqlite", "postgres"}
)
SUPPORTED_REFRESH_MODES: frozenset[str] = frozenset({"full", "append", "changes"})
SECURE_REMOTE_SSLMODES: frozenset[str] = frozenset(
    {"require", "verify-ca", "verify-full"}
)
ALL_SSLMODES: frozenset[str] = frozenset(
    {"disable", "allow", "prefer", "require", "verify-ca", "verify-full"}
)
LOOPBACK_HOSTS: frozenset[str] = frozenset({"127.0.0.1", "localhost", "::1"})

DEFAULT_PGVECTOR_PORT = 8600
DEFAULT_PGVECTOR_INTERNAL_PORT = 5432
DEFAULT_SPICE_HTTP_PORT = 8090
DEFAULT_SPICE_FLIGHT_PORT = 50051

_SHARD_ID_RE = re.compile(r"^[a-z][a-z0-9_-]{1,63}$")
_DATASET_NAME_RE = re.compile(r"^[a-z][a-z0-9_.-]{1,127}$")
_PG_IDENT_RE = re.compile(r"^[a-zA-Z_][a-zA-Z0-9_-]{0,62}$")
_HOST_RE = re.compile(r"^[a-zA-Z0-9._:-]{1,253}$")
_PRINCIPAL_RE = re.compile(r"^[a-zA-Z0-9._:@-]{1,128}$")

# Spice.ai secret/env indirection syntax: ${secrets:key} or ${env:VAR}
_SECRET_REF_RE = re.compile(
    r"^\$\{(?:secrets|env):[A-Za-z_][A-Za-z0-9_.-]{0,127}\}$"
)
_AUTH_SECRET_REF_RE = re.compile(
    r"^(?:Bearer\s+)?\$\{(?:secrets|env):[A-Za-z_][A-Za-z0-9_.-]{0,127}\}$"
)

# Sensitive parameter key patterns that must never hold literal values.
_SENSITIVE_KEY_RE = re.compile(
    r"(?:^|_)(?:pass|password|passwd|secret|token|api_key|apikey|private_key|authorization)$",
    re.IGNORECASE,
)

# Literal credential patterns that must be rejected anywhere in URIs/headers/params.
_CREDENTIAL_LEAK_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    (
        "inline_dsn_password",
        re.compile(r"postgres(?:ql)?://[^/\s:@]+:[^/\s@]+@", re.IGNORECASE),
    ),
    (
        "openai_api_key_literal",
        re.compile(r"\bsk-(?:proj-|live-|test-)?[A-Za-z0-9_-]{16,}\b"),
    ),
    (
        "github_pat_literal",
        re.compile(r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b"),
    ),
    (
        "aws_key_literal",
        re.compile(r"\bAKIA[0-9A-Z]{16}\b"),
    ),
    (
        "bearer_token_literal",
        re.compile(r"\bBearer\s+(?!\$\{(?:secrets|env):)[A-Za-z0-9._~+/=-]{12,}\b"),
    ),
    (
        "password_kv_literal",
        re.compile(
            r"\bpassword\s*=\s*(?!\$\{(?:secrets|env):)[^\s;'\"]{3,}",
            re.IGNORECASE,
        ),
    ),
)

# Mutating SQL keywords forbidden on read-only federated lake queries.
_MUTATING_SQL_RE = re.compile(
    r"\b(?:INSERT|UPDATE|DELETE|DROP|ALTER|TRUNCATE|CREATE|GRANT|REVOKE|COPY|VACUUM)\b",
    re.IGNORECASE,
)


# ---------------------------------------------------------------------------
# Exceptions & Data Models
# ---------------------------------------------------------------------------


class LakeContractError(ValueError):
    """Fail-closed validation or routing error for H6 LAKE Spice.ai contracts."""

    def __init__(self, code: str, message: str, field_path: str = "") -> None:
        self.code = code
        self.field_path = field_path
        prefix = f"[{code}]"
        if field_path:
            prefix = f"{prefix} ({field_path})"
        super().__init__(f"{prefix} {message}")


@dataclass(frozen=True)
class PgVectorSSOT:
    """Pgvector SSOT anchors extracted from ``usr/share/mios/mios.toml``."""

    pgvector_port: int
    pgvector_internal_port: int
    service_user: str
    container_image: str
    default_bind_host: str = "127.0.0.1"


@dataclass(frozen=True)
class LakeShardSpec:
    """Validated pgvector shard entry in a Spice.ai federated LAKE catalog."""

    shard_id: str
    dataset_name: str
    from_uri: str
    host: str
    port: int
    database: str
    vector_dim: int
    sslmode: str
    enabled: bool = True
    params: Mapping[str, str] = field(default_factory=dict)
    acceleration: Mapping[str, Any] | None = None


@dataclass(frozen=True)
class LakeCatalogContract:
    """Validated H6 LAKE Spice.ai federation contract."""

    name: str
    engine: str
    dialect: str
    http_bind_host: str
    http_port: int
    flight_port: int
    shards: tuple[LakeShardSpec, ...]

    def shard_map(self) -> dict[str, LakeShardSpec]:
        return {s.shard_id: s for s in self.shards}


@dataclass(frozen=True)
class OpenAIQueryRouteRequest:
    """Inbound OpenAI-compatible federated query request for Spice.ai."""

    endpoint: str
    query: str
    model: str = "mios-lake-federator"
    dialect: str | None = None
    target_shards: tuple[str, ...] | None = None
    rls_principal: str | None = None
    top_k: int = 10
    headers: Mapping[str, str] = field(default_factory=dict)


@dataclass(frozen=True)
class QueryRoutingPlan:
    """Deterministic, validated routing plan for Spice.ai OpenAI-compatible API."""

    base_url: str
    endpoint: str
    dialect: str
    model: str
    shard_ids: tuple[str, ...]
    datasets: tuple[str, ...]
    rls_principal: str | None
    top_k: int
    read_only: bool = True


# ---------------------------------------------------------------------------
# SSOT Loader
# ---------------------------------------------------------------------------


def load_mios_pgvector_ssot(toml_path: str | Path) -> PgVectorSSOT:
    """Load pgvector SSOT anchors from ``usr/share/mios/mios.toml``."""
    path = Path(toml_path)
    if not path.is_file():
        raise LakeContractError(
            "SSOT_MISSING", f"mios.toml not found at {path}", "toml_path"
        )
    try:
        with path.open("rb") as fh:
            data = tomllib.load(fh)
    except Exception as exc:
        raise LakeContractError(
            "SSOT_PARSE_ERROR", f"Failed to parse mios.toml: {exc}", "toml_path"
        ) from exc

    ports = data.get("ports", {})
    services = data.get("services", {}).get("pgvector", {})
    sidecars = data.get("image", {}).get("sidecars", {})

    pg_port = ports.get("pgvector")
    pg_internal = ports.get("pgvector_internal")
    svc_user = services.get("user")
    pg_image = sidecars.get("pgvector")

    if not isinstance(pg_port, int) or not (1 <= pg_port <= 65535):
        raise LakeContractError(
            "SSOT_INVALID_PORT",
            f"Invalid [ports].pgvector value: {pg_port!r}",
            "ports.pgvector",
        )
    if not isinstance(pg_internal, int) or not (1 <= pg_internal <= 65535):
        raise LakeContractError(
            "SSOT_INVALID_PORT",
            f"Invalid [ports].pgvector_internal value: {pg_internal!r}",
            "ports.pgvector_internal",
        )
    if not isinstance(svc_user, str) or not svc_user.strip():
        raise LakeContractError(
            "SSOT_INVALID_SERVICE",
            "Missing [services.pgvector].user in mios.toml",
            "services.pgvector.user",
        )
    if not isinstance(pg_image, str) or "pgvector" not in pg_image:
        raise LakeContractError(
            "SSOT_INVALID_IMAGE",
            f"Missing or invalid [image.sidecars].pgvector: {pg_image!r}",
            "image.sidecars.pgvector",
        )

    return PgVectorSSOT(
        pgvector_port=pg_port,
        pgvector_internal_port=pg_internal,
        service_user=svc_user,
        container_image=pg_image,
        default_bind_host="127.0.0.1",
    )


# ---------------------------------------------------------------------------
# Credential Leak Detection (Fail-Closed)
# ---------------------------------------------------------------------------


def assert_no_credential_leak(
    value: str, field_path: str, *, require_secret_ref: bool = False
) -> None:
    """Reject literal credentials; optionally require ``${secrets:...}``/``${env:...}``."""
    if not isinstance(value, str):
        raise LakeContractError(
            "INVALID_TYPE", "Expected string value for secret check", field_path
        )
    stripped = value.strip()
    if require_secret_ref:
        pattern = (
            _AUTH_SECRET_REF_RE
            if field_path.lower().endswith("authorization")
            else _SECRET_REF_RE
        )
        if not pattern.match(stripped):
            raise LakeContractError(
                "CREDENTIAL_LITERAL_LEAK",
                "Sensitive field must use ${secrets:<name>} or ${env:<VAR>} indirection, not a literal value",
                field_path,
            )
        return

    for label, pattern in _CREDENTIAL_LEAK_PATTERNS:
        if pattern.search(stripped):
            raise LakeContractError(
                "CREDENTIAL_LITERAL_LEAK",
                f"Detected literal credential pattern ({label})",
                field_path,
            )


def _scan_mapping_for_credential_leaks(
    mapping: Mapping[str, Any], prefix: str
) -> None:
    for key, val in mapping.items():
        path = f"{prefix}.{key}" if prefix else str(key)
        is_sensitive_key = bool(_SENSITIVE_KEY_RE.search(str(key)))
        if isinstance(val, Mapping):
            _scan_mapping_for_credential_leaks(val, path)
        elif isinstance(val, str):
            assert_no_credential_leak(
                val, path, require_secret_ref=is_sensitive_key
            )
        elif is_sensitive_key and val is not None:
            raise LakeContractError(
                "CREDENTIAL_LITERAL_LEAK",
                "Sensitive field must be a ${secrets:...} or ${env:...} reference string",
                path,
            )


# ---------------------------------------------------------------------------
# Shard Catalog Validation
# ---------------------------------------------------------------------------


def validate_dialect(dialect: Any, field_path: str = "dialect") -> str:
    """Validate SQL/federation dialect against the strict allow-list."""
    if not isinstance(dialect, str) or not dialect.strip():
        raise LakeContractError(
            "INVALID_DIALECT", "Dialect must be a non-empty string", field_path
        )
    normalized = dialect.strip().lower()
    if normalized not in SUPPORTED_DIALECTS:
        raise LakeContractError(
            "INVALID_DIALECT",
            f"Unsupported dialect {dialect!r}; allowed: {sorted(SUPPORTED_DIALECTS)}",
            field_path,
        )
    return normalized


def _validate_port(value: Any, field_path: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or not (1 <= value <= 65535):
        raise LakeContractError(
            "INVALID_PORT", f"Port must be an integer in 1..65535, got {value!r}", field_path
        )
    return value


def _validate_shard(
    raw: Mapping[str, Any],
    idx: int,
    default_port: int,
) -> LakeShardSpec:
    prefix = f"shards[{idx}]"
    if not isinstance(raw, Mapping):
        raise LakeContractError(
            "INVALID_SHARD_SCHEMA", "Shard entry must be a mapping", prefix
        )

    shard_id = raw.get("shard_id")
    if not isinstance(shard_id, str) or not _SHARD_ID_RE.match(shard_id):
        raise LakeContractError(
            "INVALID_SHARD_ID",
            f"Invalid shard_id {shard_id!r}; expected {_SHARD_ID_RE.pattern}",
            f"{prefix}.shard_id",
        )

    dataset_name = raw.get("dataset_name")
    if not isinstance(dataset_name, str) or not _DATASET_NAME_RE.match(dataset_name):
        raise LakeContractError(
            "INVALID_DATASET_NAME",
            f"Invalid dataset_name {dataset_name!r}",
            f"{prefix}.dataset_name",
        )

    from_uri = raw.get("from_uri")
    if not isinstance(from_uri, str) or not from_uri.startswith("postgres:"):
        raise LakeContractError(
            "INVALID_FROM_URI",
            f"Spice.ai pgvector shard from_uri must start with 'postgres:', got {from_uri!r}",
            f"{prefix}.from_uri",
        )
    assert_no_credential_leak(from_uri, f"{prefix}.from_uri")
    table_part = from_uri[len("postgres:") :]
    if not table_part or any(ch in table_part for ch in (" ", ";", "@", "://")):
        raise LakeContractError(
            "INVALID_FROM_URI",
            f"Malformed postgres dataset target in from_uri: {from_uri!r}",
            f"{prefix}.from_uri",
        )

    host = raw.get("host")
    if not isinstance(host, str) or not _HOST_RE.match(host.strip()):
        raise LakeContractError(
            "INVALID_HOST", f"Invalid shard host: {host!r}", f"{prefix}.host"
        )
    host = host.strip()

    port = _validate_port(raw.get("port", default_port), f"{prefix}.port")

    database = raw.get("database")
    if not isinstance(database, str) or not _PG_IDENT_RE.match(database):
        raise LakeContractError(
            "INVALID_DATABASE",
            f"Invalid PostgreSQL database name: {database!r}",
            f"{prefix}.database",
        )

    vector_dim = raw.get("vector_dim")
    if (
        isinstance(vector_dim, bool)
        or not isinstance(vector_dim, int)
        or not (1 <= vector_dim <= 16000)
    ):
        raise LakeContractError(
            "INVALID_VECTOR_DIM",
            f"vector_dim must be an integer in 1..16000, got {vector_dim!r}",
            f"{prefix}.vector_dim",
        )

    params_raw = raw.get("params", {})
    if not isinstance(params_raw, Mapping):
        raise LakeContractError(
            "INVALID_PARAMS", "params must be a mapping", f"{prefix}.params"
        )
    _scan_mapping_for_credential_leaks(params_raw, f"{prefix}.params")

    # Enforce secret reference presence for pg_pass if provided or required.
    params: dict[str, str] = {str(k): str(v) for k, v in params_raw.items()}
    if "pg_pass" not in params:
        raise LakeContractError(
            "MISSING_SECRET_REF",
            "params.pg_pass must be declared using ${secrets:...} or ${env:...}",
            f"{prefix}.params.pg_pass",
        )
    assert_no_credential_leak(
        params["pg_pass"], f"{prefix}.params.pg_pass", require_secret_ref=True
    )

    sslmode = str(raw.get("sslmode", params.get("pg_sslmode", "require"))).strip().lower()
    if sslmode not in ALL_SSLMODES:
        raise LakeContractError(
            "INVALID_SSLMODE",
            f"Unsupported sslmode {sslmode!r}; allowed: {sorted(ALL_SSLMODES)}",
            f"{prefix}.sslmode",
        )
    if host not in LOOPBACK_HOSTS and sslmode not in SECURE_REMOTE_SSLMODES:
        raise LakeContractError(
            "INSECURE_REMOTE_SSLMODE",
            f"Non-loopback shard host {host!r} requires sslmode in {sorted(SECURE_REMOTE_SSLMODES)}, got {sslmode!r}",
            f"{prefix}.sslmode",
        )

    enabled = raw.get("enabled", True)
    if not isinstance(enabled, bool):
        raise LakeContractError(
            "INVALID_ENABLED", "enabled must be a boolean", f"{prefix}.enabled"
        )

    accel_raw = raw.get("acceleration")
    accel: dict[str, Any] | None = None
    if accel_raw is not None:
        if not isinstance(accel_raw, Mapping):
            raise LakeContractError(
                "INVALID_ACCELERATION",
                "acceleration must be a mapping",
                f"{prefix}.acceleration",
            )
        _scan_mapping_for_credential_leaks(accel_raw, f"{prefix}.acceleration")
        accel_engine = str(accel_raw.get("engine", "arrow")).strip().lower()
        if accel_engine not in SUPPORTED_ACCELERATION_ENGINES:
            raise LakeContractError(
                "INVALID_ACCELERATION",
                f"Unsupported acceleration engine {accel_engine!r}",
                f"{prefix}.acceleration.engine",
            )
        refresh_mode = str(accel_raw.get("refresh_mode", "full")).strip().lower()
        if refresh_mode not in SUPPORTED_REFRESH_MODES:
            raise LakeContractError(
                "INVALID_ACCELERATION",
                f"Unsupported acceleration refresh_mode {refresh_mode!r}",
                f"{prefix}.acceleration.refresh_mode",
            )
        accel = {
            "enabled": bool(accel_raw.get("enabled", True)),
            "engine": accel_engine,
            "refresh_mode": refresh_mode,
        }

    return LakeShardSpec(
        shard_id=shard_id,
        dataset_name=dataset_name,
        from_uri=from_uri,
        host=host,
        port=port,
        database=database,
        vector_dim=vector_dim,
        sslmode=sslmode,
        enabled=enabled,
        params=params,
        acceleration=accel,
    )


def validate_shard_catalog(
    catalog: Mapping[str, Any],
    *,
    ssot: PgVectorSSOT | None = None,
) -> LakeCatalogContract:
    """Validate an H6 LAKE Spice.ai shard catalog contract (fail-closed)."""
    if not isinstance(catalog, Mapping):
        raise LakeContractError("INVALID_CATALOG", "Catalog must be a mapping")

    # Scan top-level non-shard metadata for credential leaks first.
    for key, val in catalog.items():
        if key == "shards":
            continue
        if isinstance(val, Mapping):
            _scan_mapping_for_credential_leaks(val, str(key))
        elif isinstance(val, str):
            is_sensitive = bool(_SENSITIVE_KEY_RE.search(str(key)))
            assert_no_credential_leak(val, str(key), require_secret_ref=is_sensitive)

    name = catalog.get("name", "mios-h6-lake")
    if not isinstance(name, str) or not _SHARD_ID_RE.match(name):
        raise LakeContractError(
            "INVALID_CATALOG_NAME", f"Invalid catalog name: {name!r}", "name"
        )

    engine = catalog.get("engine", "")
    if not isinstance(engine, str) or engine.strip().lower() not in SUPPORTED_ENGINES:
        raise LakeContractError(
            "INVALID_ENGINE",
            f"Unsupported engine {engine!r}; allowed: {sorted(SUPPORTED_ENGINES)}",
            "engine",
        )
    engine = engine.strip().lower()

    dialect = validate_dialect(catalog.get("dialect"), "dialect")

    http_bind_host = str(catalog.get("http_bind_host", "127.0.0.1")).strip()
    if not _HOST_RE.match(http_bind_host):
        raise LakeContractError(
            "INVALID_BIND_HOST",
            f"Invalid http_bind_host: {http_bind_host!r}",
            "http_bind_host",
        )
    http_port = _validate_port(
        catalog.get("http_port", DEFAULT_SPICE_HTTP_PORT), "http_port"
    )
    flight_port = _validate_port(
        catalog.get("flight_port", DEFAULT_SPICE_FLIGHT_PORT), "flight_port"
    )
    if http_port == flight_port:
        raise LakeContractError(
            "PORT_COLLISION",
            f"http_port and flight_port cannot both be {http_port}",
            "flight_port",
        )

    raw_shards = catalog.get("shards")
    if not isinstance(raw_shards, Sequence) or isinstance(raw_shards, (str, bytes)):
        raise LakeContractError(
            "MISSING_SHARD", "Catalog must declare a non-empty 'shards' list", "shards"
        )
    if len(raw_shards) == 0:
        raise LakeContractError(
            "MISSING_SHARD", "Catalog must contain at least one pgvector shard", "shards"
        )

    default_port = ssot.pgvector_port if ssot is not None else DEFAULT_PGVECTOR_PORT
    validated: list[LakeShardSpec] = []
    seen_ids: set[str] = set()
    seen_datasets: set[str] = set()

    for idx, raw_shard in enumerate(raw_shards):
        spec = _validate_shard(raw_shard, idx, default_port)
        if spec.shard_id in seen_ids:
            raise LakeContractError(
                "DUPLICATE_SHARD_ID",
                f"Duplicate shard_id {spec.shard_id!r}",
                f"shards[{idx}].shard_id",
            )
        if spec.dataset_name in seen_datasets:
            raise LakeContractError(
                "DUPLICATE_DATASET_NAME",
                f"Duplicate dataset_name {spec.dataset_name!r}",
                f"shards[{idx}].dataset_name",
            )
        seen_ids.add(spec.shard_id)
        seen_datasets.add(spec.dataset_name)
        validated.append(spec)

    return LakeCatalogContract(
        name=name,
        engine=engine,
        dialect=dialect,
        http_bind_host=http_bind_host,
        http_port=http_port,
        flight_port=flight_port,
        shards=tuple(validated),
    )


# ---------------------------------------------------------------------------
# Spicepod Projection
# ---------------------------------------------------------------------------


def render_spicepod_manifest(contract: LakeCatalogContract) -> dict[str, Any]:
    """Project a validated ``LakeCatalogContract`` into a Spice.ai Spicepod manifest."""
    datasets: list[dict[str, Any]] = []
    for shard in contract.shards:
        if not shard.enabled:
            continue
        merged_params = {
            "pg_host": shard.host,
            "pg_port": str(shard.port),
            "pg_db": shard.database,
            "pg_sslmode": shard.sslmode,
            **dict(shard.params),
        }
        entry: dict[str, Any] = {
            "from": shard.from_uri,
            "name": shard.dataset_name,
            "params": merged_params,
            "metadata": {
                "mios_shard_id": shard.shard_id,
                "mios_vector_dim": shard.vector_dim,
            },
        }
        if shard.acceleration is not None:
            entry["acceleration"] = dict(shard.acceleration)
        datasets.append(entry)

    if not datasets:
        raise LakeContractError(
            "MISSING_SHARD",
            "No enabled shards available to project into Spicepod manifest",
            "shards",
        )

    return {
        "version": "v1",
        "kind": "Spicepod",
        "name": contract.name,
        "runtime": {
            "http": f"{contract.http_bind_host}:{contract.http_port}",
            "flight": f"{contract.http_bind_host}:{contract.flight_port}",
            "dialect": contract.dialect,
        },
        "datasets": datasets,
    }


# ---------------------------------------------------------------------------
# OpenAI-Compatible Federated Query Routing
# ---------------------------------------------------------------------------


def route_openai_query(
    contract: LakeCatalogContract,
    request: OpenAIQueryRouteRequest,
) -> QueryRoutingPlan:
    """Validate and route an OpenAI-compatible federated query over pgvector shards."""
    endpoint = request.endpoint.strip()
    if endpoint not in SUPPORTED_OPENAI_ENDPOINTS:
        raise LakeContractError(
            "UNSUPPORTED_ENDPOINT",
            f"Unsupported OpenAI-compatible endpoint {endpoint!r}; allowed: {sorted(SUPPORTED_OPENAI_ENDPOINTS)}",
            "endpoint",
        )

    dialect = (
        validate_dialect(request.dialect, "dialect")
        if request.dialect is not None
        else contract.dialect
    )

    if not isinstance(request.query, str) or not request.query.strip():
        raise LakeContractError(
            "EMPTY_QUERY", "Query payload must be a non-empty string", "query"
        )
    assert_no_credential_leak(request.query, "query")

    if request.headers:
        _scan_mapping_for_credential_leaks(request.headers, "headers")

    if endpoint == "/v1/sql" and _MUTATING_SQL_RE.search(request.query):
        raise LakeContractError(
            "MUTATING_SQL_FORBIDDEN",
            "Federated LAKE /v1/sql endpoint is read-only; mutating SQL statements are forbidden",
            "query",
        )

    if isinstance(request.top_k, bool) or not isinstance(request.top_k, int) or not (1 <= request.top_k <= 1000):
        raise LakeContractError(
            "INVALID_TOP_K",
            f"top_k must be an integer in 1..1000, got {request.top_k!r}",
            "top_k",
        )

    rls_principal = request.rls_principal
    if rls_principal is not None:
        if not isinstance(rls_principal, str) or not _PRINCIPAL_RE.match(rls_principal):
            raise LakeContractError(
                "INVALID_PRINCIPAL",
                f"Invalid RLS principal: {rls_principal!r}",
                "rls_principal",
            )

    shard_index = contract.shard_map()
    selected: list[LakeShardSpec] = []

    if request.target_shards is None:
        selected = [s for s in contract.shards if s.enabled]
        if not selected:
            raise LakeContractError(
                "MISSING_SHARD",
                "No enabled pgvector shards available for federated fan-out",
                "target_shards",
            )
    else:
        if len(request.target_shards) == 0:
            raise LakeContractError(
                "MISSING_SHARD",
                "Explicit target_shards list cannot be empty",
                "target_shards",
            )
        seen_targets: set[str] = set()
        for sid in request.target_shards:
            if sid not in shard_index:
                raise LakeContractError(
                    "MISSING_SHARD",
                    f"Requested shard {sid!r} is not registered in LAKE catalog {contract.name!r}",
                    "target_shards",
                )
            spec = shard_index[sid]
            if not spec.enabled:
                raise LakeContractError(
                    "MISSING_SHARD",
                    f"Requested shard {sid!r} is disabled in LAKE catalog {contract.name!r}",
                    "target_shards",
                )
            if sid not in seen_targets:
                selected.append(spec)
                seen_targets.add(sid)

    return QueryRoutingPlan(
        base_url=f"http://{contract.http_bind_host}:{contract.http_port}",
        endpoint=endpoint,
        dialect=dialect,
        model=request.model,
        shard_ids=tuple(s.shard_id for s in selected),
        datasets=tuple(s.dataset_name for s in selected),
        rls_principal=rls_principal,
        top_k=request.top_k,
        read_only=True,
    )
