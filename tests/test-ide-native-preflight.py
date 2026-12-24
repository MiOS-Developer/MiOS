"""Native IDE base validation, with synthetic local inputs and no vendor credentials."""
import hashlib
import importlib.machinery
import importlib.util
import json
from pathlib import Path

import pytest

ROOT=Path(__file__).resolve().parents[1]
loader=importlib.machinery.SourceFileLoader("ide_native",str(ROOT/"usr/libexec/mios/mios-ide-native-preflight"))
spec=importlib.util.spec_from_loader(loader.name,loader)
mod=importlib.util.module_from_spec(spec)
loader.exec_module(mod)
verify=mod.verify


@pytest.fixture
def image(tmp_path):
    cfg={"linux_prefix":"/usr/lib/mios/agent-cli","native_assets":{}}
    for name, fmt in (("grok","binary"),("cursor-agent","tar.gz")):
        version="1.0"
        sha=hashlib.sha256(name.encode()).hexdigest()
        cfg["native_assets"][name]={"version":version,"format":fmt,"test":{"sha256":sha}}
        base=tmp_path / cfg["linux_prefix"].lstrip("/") / "native"
        destination=base / (name+"-"+version)
        destination.mkdir(parents=True)
        payload=destination/name
        payload.write_text(name)
        payload.chmod(0o755)
        (base/name).symlink_to(Path(cfg["linux_prefix"])/"native"/destination.name/name)
        (destination/".mios-release.json").write_text(json.dumps({"version":version,"sha256":sha}))
        wrapper=tmp_path/"usr/bin"/name
        wrapper.parent.mkdir(parents=True,exist_ok=True)
        wrapper.write_text("test")
        wrapper.chmod(0o755)
        if name=="grok":
            (destination/"official-runtime-manifest.tsv").write_text("fixture")
            node=destination/"runtime/fixture/node/bin/node"
            node.parent.mkdir(parents=True)
            node.write_text("fixture")
            node.chmod(0o755)
    return tmp_path,cfg


def test_pinned_base_passes(image):
    verify(*image,"test")


@pytest.mark.parametrize("missing",["usr/bin/grok","usr/bin/cursor-agent","usr/lib/mios/agent-cli/native/grok-1.0/grok","usr/lib/mios/agent-cli/native/cursor-agent","usr/lib/mios/agent-cli/native/grok-1.0/official-runtime-manifest.tsv"])
def test_missing_payload_fails_closed(image,missing):
    root,cfg=image
    (root/missing).unlink()
    with pytest.raises(ValueError):
        verify(root,cfg,"test")


def test_tampered_grok_fails_closed(image):
    root,cfg=image
    (root/"usr/lib/mios/agent-cli/native/grok-1.0/grok").write_text("tampered")
    with pytest.raises(ValueError,match="checksum"):
        verify(root,cfg,"test")


def test_ide_layer_checks_base_before_editor():
    source=(ROOT/"usr/share/mios/ide/Containerfile").read_text()
    assert "COPY --from=mios /usr/libexec/mios/mios-ide-native-preflight" in source
    assert source.index("RUN python3 /usr/libexec/mios/mios-ide-native-preflight") < source.index("RUN --mount=type=bind,from=editor")


if __name__ == "__main__":
    raise SystemExit(pytest.main(["-p", "no:cacheprovider", __file__]))
