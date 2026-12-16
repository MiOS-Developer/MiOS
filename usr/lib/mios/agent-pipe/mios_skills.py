# AI-hint: Compatibility re-exports for the skill routing implementation.
import importlib
import sys
import types
from typing import Any as _Any, cast as _cast


class _ShimModule(types.ModuleType):
    def __init__(self, name: str, target_name: str) -> None:
        super().__init__(name)
        self.__dict__["_target_name"] = target_name
        self.__dict__["_target_module"] = None

    def _get_target(self) -> types.ModuleType:
        module = self.__dict__["_target_module"]
        if module is None:
            module = importlib.import_module(self.__dict__["_target_name"])
            self.__dict__["_target_module"] = module
        return _cast(types.ModuleType, module)

    def __getattr__(self, name: str) -> _Any:
        target = self._get_target()
        if name == "__all__":
            return [public for public in dir(target)
                    if not public.startswith("_")]
        return getattr(target, name)

    def __setattr__(self, name: str, value: _Any) -> None:
        setattr(self._get_target(), name, value)

    def __delattr__(self, name: str) -> None:
        delattr(self._get_target(), name)

    def __dir__(self) -> list[str]:
        return dir(self._get_target())


sys.modules[__name__] = _ShimModule(
    __name__, "mios_pipe.routing.skills")
