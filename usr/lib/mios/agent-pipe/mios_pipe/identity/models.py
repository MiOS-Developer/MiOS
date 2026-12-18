# AI-hint: pydantic models Principal / CRLEntry / ReputationScore plus the fail-closed require_trusted gate.
# AI-doc: usr/share/doc/mios/manual/identity.md
from __future__ import annotations

from typing import Optional

from pydantic import BaseModel, ConfigDict, Field

from .crl import CRL
from .errors import ExpiredPrincipalError, RevokedPrincipalError, UnknownPrincipalError


class Principal(BaseModel):
    model_config = ConfigDict(frozen=True)

    principal_id: str = Field(min_length=1)
    kid: str = ""
    not_after: Optional[float] = None  # epoch seconds; None = no expiry


class CRLEntry(BaseModel):
    model_config = ConfigDict(frozen=True)

    token_id: str = Field(min_length=1)
    reason: str = ""


class ReputationScore(BaseModel):
    model_config = ConfigDict(frozen=True)

    peer_id: str = Field(min_length=1)
    ok: int = Field(ge=0)
    bad: int = Field(ge=0)
    streak_bad: int = Field(ge=0)
    score: float = Field(ge=0.0, le=1.0)


def require_trusted(principal: Optional[Principal], crl: CRL, now: float,
                    known: Optional[set[str]] = None) -> Principal:
    """Return the principal or raise a typed IdentityError. Fail closed: a missing
    principal, an unlisted one (when `known` is given), a revoked one or an expired
    one is never admitted. Revocation is checked before expiry."""
    if principal is None:
        raise UnknownPrincipalError("")
    if known is not None and principal.principal_id not in known:
        raise UnknownPrincipalError(principal.principal_id)
    if crl.is_revoked(principal.principal_id) or (
            principal.kid and crl.is_revoked(principal.kid)):
        raise RevokedPrincipalError(principal.principal_id)
    if principal.not_after is not None and now >= principal.not_after:
        raise ExpiredPrincipalError(principal.principal_id)
    return principal
