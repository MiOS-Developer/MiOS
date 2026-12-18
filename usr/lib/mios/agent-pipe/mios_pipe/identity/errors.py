# AI-hint: typed identity errors; fail-closed trust decisions for revoked, expired and unknown principals.
# AI-doc: usr/share/doc/mios/manual/identity.md
from __future__ import annotations


class IdentityError(Exception):
    """Base of every identity trust failure. Callers must treat any subclass as DENY."""

    code = "identity_error"

    def __init__(self, principal: str, detail: str = "") -> None:
        self.principal = principal
        self.detail = detail
        super().__init__(f"{self.code}:{principal}" + (f":{detail}" if detail else ""))


class UnknownPrincipalError(IdentityError):
    code = "unknown_principal"


class RevokedPrincipalError(IdentityError):
    code = "revoked_principal"


class ExpiredPrincipalError(IdentityError):
    code = "expired_principal"


class MalformedCRLError(IdentityError):
    code = "malformed_crl"
