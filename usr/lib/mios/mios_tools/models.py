# AI-hint: pydantic v2 models for the mios.toml sections tools consume; a renamed or mistyped key is an error, not a silent default.
# AI-related: /usr/share/mios/mios.toml, usr/lib/mios/mios_tools/config.py
# AI-functions: MiosConfig, Ports, Colors, Sigstore, NohcAllowlist, AiVllm, AiSglang, Migration, TemplateSpec
"""Typed models of the mios.toml sections tools read. Sections not modelled
here stay reachable as raw tables through MiosConfig's extra fields."""

from __future__ import annotations

from typing import Any, Dict, List, Optional

from pydantic import BaseModel, StrictBool, ConfigDict, Field, field_validator, model_validator

_HEX = r"^#[0-9A-Fa-f]{6}$"


class _Strict(BaseModel):
    """Known keys are typed; unknown keys are kept (SSOT grows faster than models)."""
    model_config = ConfigDict(extra="allow")


class _Closed(BaseModel):
    """Every key must be declared: a misspelled key raises."""
    model_config = ConfigDict(extra="forbid")


class Migration(_Closed):
    use_rust_resolver_shell: StrictBool
    use_rust_resolver_powershell: StrictBool
    use_rust_resolver_python: StrictBool
    use_rust_resolver_install_env: StrictBool
    use_compiled_oscontrol: StrictBool
    use_compiled_ainode: StrictBool
    codemode_require_sandbox: Optional[StrictBool] = None
    use_rust_mcp_runner: Optional[StrictBool] = None
    use_rust_argval: Optional[StrictBool] = None
    use_native_vfio: Optional[StrictBool] = None
    use_rust_unit_gen: Optional[StrictBool] = None
    use_rust_tune: Optional[StrictBool] = None
    use_rust_names_registry: Optional[StrictBool] = None
    use_rust_version_check: Optional[StrictBool] = None
    use_rust_value_dup: Optional[StrictBool] = None
    use_rust_projector: Optional[StrictBool] = None
    rust_surfaces: Optional[List[str]] = None
    max_bash_scripts: Optional[int] = Field(default=None, ge=0)
    min_cargo_tests: Optional[int] = Field(default=None, ge=0)
    unit_families: Dict[str, Any] = Field(default_factory=dict)
    native: Dict[str, Any] = Field(default_factory=dict)


class Ports(_Strict):
    """Scalar keys are TCP/UDP ports (int, 0..65535) or the stack_id offset."""
    stack_id: int = Field(ge=0)
    categories: Dict[str, Dict[str, Any]] = Field(default_factory=dict)
    stale_fallbacks: List[Any] = Field(default_factory=list)
    unbound: List[str] = Field(default_factory=list)
    internal_pairs: Dict[str, str] = Field(default_factory=dict)

    @model_validator(mode="after")
    def _extras_are_ports(self) -> "Ports":
        for k, v in (self.model_extra or {}).items():
            if isinstance(v, bool) or not isinstance(v, int) or not 0 <= v <= 65535:
                raise ValueError(f"[ports].{k} must be an integer port 0..65535, got {v!r}")
        return self

    def port(self, name: str) -> int:
        """Port by key; KeyError (not a silent default) when the key is absent."""
        v = (self.model_extra or {}).get(name)
        if v is None:
            raise KeyError(f"[ports].{name} is not defined in mios.toml")
        return int(v)

    def as_dict(self) -> Dict[str, int]:
        return dict(self.model_extra or {})


class Colors(_Strict):
    """Every value is a #RRGGBB hex colour."""

    @model_validator(mode="after")
    def _hex(self) -> "Colors":
        import re
        for k, v in (self.model_extra or {}).items():
            if not isinstance(v, str) or not re.match(_HEX, v):
                raise ValueError(f"[colors].{k} must be #RRGGBB, got {v!r}")
        return self

    def as_dict(self) -> Dict[str, str]:
        return dict(self.model_extra or {})


class SigstoreScope(_Strict):
    transport: str
    scope: str
    type: str
    key_paths: List[str] = Field(default_factory=list)
    signed_identity: str = "matchRepository"

    @field_validator("type")
    @classmethod
    def _type(cls, v: str) -> str:
        if v not in ("insecureAcceptAnything", "reject", "sigstoreSigned"):
            raise ValueError(f"unknown containers-policy requirement type {v!r}")
        return v


class Sigstore(_Strict):
    cosign_major: Optional[int] = Field(default=None, ge=1)
    cosign_release_url: str = ""
    policy_mode: str = "insecureAcceptAnything"
    allowed_identities: List[Any] = Field(default_factory=list)
    scopes: List[SigstoreScope] = Field(default_factory=list)

    @field_validator("policy_mode")
    @classmethod
    def _mode(cls, v: str) -> str:
        if v not in ("insecureAcceptAnything", "reject"):
            raise ValueError(f"policy_mode must be insecureAcceptAnything or reject, got {v!r}")
        return v


class NohcAllowlist(_Closed):
    exempt_files: List[str] = Field(default_factory=list)
    exempt_patterns: List[str] = Field(default_factory=list)
    loopback_port_keys: List[str] = Field(default_factory=list)


class SecretKeys(_Strict):
    keys: List[str] = Field(default_factory=list)


class Security(_Strict):
    sigstore: Sigstore = Field(default_factory=Sigstore)
    nohc_allowlist: NohcAllowlist = Field(default_factory=NohcAllowlist)
    secret_keys: SecretKeys = Field(default_factory=SecretKeys)


class AiVllm(_Strict):
    enable: StrictBool
    served_name: str
    gpu_util: float = Field(gt=0, le=1)
    max_model_len: int = Field(gt=0)
    kv_cache_dtype: str
    load_format: str
    quantization: str = ""
    tool_call_parser: str
    prefix_caching: StrictBool
    v1_engine: StrictBool


class AiSglang(_Strict):
    enable: StrictBool
    bake_model: str
    served_name: str
    mem_fraction: float = Field(gt=0, le=1)
    tool_parser: str
    reasoning_parser: str = ""
    kv_cache_dtype: str
    load_format: str
    hierarchical_cache: StrictBool
    unified_radix_tree: StrictBool


class Ai(_Strict):
    vllm: AiVllm
    sglang: AiSglang


class TemplateSpec(_Strict):
    match: str = ""
    comment: str = ""
    required_header: StrictBool = False
    required_markers: List[str] = Field(default_factory=list)
    generated: StrictBool = False
    scaffold: StrictBool = False


class MiosConfig(_Strict):
    """Typed root. Modelled: migration, ports, colors, security (sigstore,
    nohc_allowlist, secret_keys), ai (vllm, sglang), templates."""
    migration: Migration
    ports: Ports
    colors: Colors
    security: Security
    ai: Ai
    templates: Dict[str, Any] = Field(default_factory=dict)

    @field_validator("templates")
    @classmethod
    def _templates(cls, v: Dict[str, Any]) -> Dict[str, Any]:
        for name, spec in v.items():
            if name == "placeholders":  # a table of substitution tokens, not a template
                continue
            if not isinstance(spec, dict):
                raise ValueError(f"[templates.{name}] must be a table")
            TemplateSpec.model_validate(spec)
        return v
