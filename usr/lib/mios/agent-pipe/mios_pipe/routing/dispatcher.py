# AI-hint: WS-A11/WS-3 server.py decomposition -- Stage 1c: the pure Dispatcher.
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

from typing import Any, Callable, Dict, Optional

class Dispatcher:
    """Routes RouteDecision.mode -> the injected handler for that mode."""

    def __init__(self, handlers: Optional[Dict[str, Callable]] = None, *,
                 default_mode: str = "agent") -> None:
        self._handlers: Dict[str, Callable] = dict(handlers or {})
        self._default = str(default_mode)

    @staticmethod
    def _mode_of(decision: Any) -> str:
        m = getattr(decision, "mode", None)
        if m is None and isinstance(decision, dict):
            m = decision.get("mode")
        return str(m or "")

    async def run(self, decision: Any, **ctx) -> Any:
        """Run the decision via its mode handler. Falls back to the default-mode
        handler for an unknown/missing mode; raises KeyError if neither exists
        (a fail-loud wiring error, not a runtime degrade)."""
        mode = self._mode_of(decision)
        handler = self._handlers.get(mode) or self._handlers.get(self._default)
        if handler is None:
            raise KeyError(
                f"mios_dispatcher: no handler for mode {mode!r} and no "
                f"'{self._default}' fallback (handlers wired: {self.modes()})")
        return await handler(decision, **ctx)

    def modes(self) -> list:
        return sorted(self._handlers)

    def can_handle(self, mode: str) -> bool:
        return str(mode) in self._handlers or self._default in self._handlers
