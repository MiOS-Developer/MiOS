#!/usr/bin/env python3
# AI-hint: Task 2008 golden master: records the CURRENT observable output of mios-dotfiles-render {render,check,diff,capture} over every registry surface, pinned to a scratch MIOS_THEME_ROOT, and requires the Rust trycmd/insta replay suite to exist
# AI-related: usr/libexec/mios/mios-dotfiles-render, usr/share/mios/theme/templates, src/mios-rs/miosd/tests/dotfiles_golden.rs
"""Task 2008. Run: python3 tests/test-task-2008-capture-golden-master-trycmd.py [--record]

The Python engine is the oracle a port is measured against. This file pins its
output (sha256 per surface artifact, per verb transcript) against the committed
mios.toml; `--record` prints a fresh GOLDEN table after an intended change.
The Rust replay half (trycmd .toml cases + insta .snap files under
src/mios-rs/miosd/tests/) must exist too: test_rust_replay_suite_exists.
"""
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
TOOL_REL = "usr/libexec/mios/mios-dotfiles-render"

# Recorded from the unchanged engine + committed mios.toml (see --record).
GOLDEN = {
 "artifact:app-shell": "1200090773e3208c35f645f82b0f472e5ecb0e2083251427c663bfaaad760518",
 "artifact:btop": "e2c72fd8bf1d9f35b68a10b56abe7e7c116c26d323e25a1cc59378f6e1014ce5",
 "artifact:btop-conf": "185e51fdf95f3d119cb708fffda417fe0163b275f7aa04f7afe638d5143a29b8",
 "artifact:cockpit": "a72e8e5f1746ec6d19ff22e887d218c2335bf2e57ee90104371c5a91fff8d194",
 "artifact:cockpit-branding": "679ee872d29cbd607276bd19bc52e96a20afb5d442fb4b54da92aa5585efee93",
 "artifact:code-server-terminal": "89940b0ab23ce3fdd183ff63a3928cc114eea1afeb8bc0fde999e785024b9780",
 "artifact:design-reference": "604e99610266c0a797612b2282ce0f7c30c1b6777a7524e9161fd92c4144d6ea",
 "artifact:fapolicyd-rules": "5395a1df14bb8663346cd076e318ecd7b7fee654b7de41972715909986d41334",
 "artifact:fastfetch": "b03fcd5c8ba7f9fa6f42ab1d8c2b2b68e5b736b4162e442c2def2de935de1c42",
 "artifact:gecko-chrome": "ed52cd2bc4d160c05b78181a3eb6f2874d6113737dca323a192cd73097e29239",
 "artifact:gitconfig": "352fcc836b2bf6dfb1a4c842cd1636f6fcb95367898165ef31790f3d960f14d9",
 "artifact:gitconfig-live": "d681476a5ae5761c4ae2b2037cf51c6aff648f32b1c832a3de13980b04215ad3",
 "artifact:gtk4-edge": "642f4985f4bc9cb7e9cd1a7703bb47671f439925947556a036a8ebe46d707146",
 "artifact:hyprlock": "3bd298433e3e49e9151a4f1158d5f5c2301b11c75e66eb53dc691b237785c552",
 "artifact:ipa-enroll": "d7f2c97fa2de5da18691ca23cc2a882261fce9b0212976194b67193546c3f0f2",
 "artifact:oh-my-posh": "559cc5a4c819b23ff90c863735844bf0710f79b3a06c347813894b06fd0e2d15",
 "artifact:portal-autoconfig": "b2e6cd50c1acd828ee46855c5153771a64db8e8769b4d0df1130e7b8bc5b4ace",
 "artifact:portal-autoconfig-installed": "b2e6cd50c1acd828ee46855c5153771a64db8e8769b4d0df1130e7b8bc5b4ace",
 "artifact:portal-branding-prefs": "6212b1736e8aa828b9e83e91346b4d28260b035ae177c4d242f70a22530a4419",
 "artifact:portal-chrome": "b23b03a5a4ad2c699d8fe117c4913d24e2cd310c1cf404eeb67c6ff79d422076",
 "artifact:portal-lane-artifact": "12e3a5c9a28d55ca731a408b885c750bdc537e2a367454f213868e34de97720a",
 "artifact:portal-lane-full": "4f82a6750c7f956a543320f416fc9a7be3473777818d918e4b59b0a5d984d878",
 "artifact:portal-mozconfig-common": "721d2057432cd21627356a801f1ad26a5ed36ac21f255971c02c2a08a16d73f3",
 "artifact:portal-mozconfig-linux": "86e5918a18d40388f33d374677749885e372f9453fce119d88932b34decc6355",
 "artifact:portal-mozconfig-windows": "b8c862c10d1fcd00663e96e60695eb6112dda4f3fab242250a648799b7d89f20",
 "artifact:portal-policies": "345ee2edb3176ac536a2704eedc846614ac1547100afdacb80d86ebd35db2826",
 "artifact:portal-policies-installed": "345ee2edb3176ac536a2704eedc846614ac1547100afdacb80d86ebd35db2826",
 "artifact:portal-prefs": "0a4e3c9ad349efca9b0d48b10bc50824d4e5bdf58b5c826d2929cd0b93eb927a",
 "artifact:portal-prefs-installed": "0a4e3c9ad349efca9b0d48b10bc50824d4e5bdf58b5c826d2929cd0b93eb927a",
 "artifact:portal-surfer": "0951d1cc4d3c58203d061482e08cdc7a3957d0c7577d527d3fee3033f2ba121f",
 "artifact:prepare-root": "a4460d24434be74500223d7e1a2fe1fcfec2d4806f0434afda659218f96d89ce",
 "artifact:quickshell": "81e84543ed0649fff0fe7d72316472d554febabab65eb4a1b2764b26b8f92b3c",
 "artifact:rofi": "e86f97725432d5ab7eb20b855c41270c7aabe3972ac512ae790c7b1e3bf11109",
 "artifact:shell-aliases": "6770c42a97c75cc8debba8b7cae138226da9ed5f798d67dcc122d32a7027e021",
 "artifact:ssh-config": "4963b1fd6fbff1b7be0ec6131427ac2aad91b942ea31cd03d1e9eec83d672e30",
 "artifact:term-osc": "bc5491acc5af2003e4eef4998c5ee4fefd50e792560649f5b2730289839a859c",
 "artifact:theme-bridge-css": "8a0117c847418dab7852c4010a83eee71777c0bd9c25fd595897d1dbd7d7c104",
 "artifact:theme-bridge-json": "8013cbb66b02463859eafe560afa85f454b9e9eca511e229917bcbd8bf5f7ea1",
 "artifact:vscode-colors": "c36d9ddbeb817e15250683cb4f3634b1de38a258be3fa6c1c5c88522d4fb052f",
 "artifact:web": "914d151f730913354f889307d3bab04d8833d9e44da9c13a6b0a7e6a0475f5a2",
 "artifact:windows-registry": "be834eaf3c3e3d0955575e2979b5def89b838e91130f9d8f6ce0712eff2b56d3",
 "artifact:windows-terminal": "e1d5eb315d7a9daa282b6ed5ff841007d59991bc131305dc9784f72951f5a6c0",
 "artifact:wslconfig": "10fdcab2790a880924ee6fa630e2a4f1fb8ad52fd0fb814083f1a1c2292f647f",
 "capture:btop": [
  0,
  "0e94370cbbe3280bf211988ba4effc75138364d89569d3ff60e322c3697563df",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "0530a11b630ce60464e087975ed7478f59117534be530b885ea028062f73fd6b"
 ],
 "capture:no-args": [
  2,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "4632f76bf4647aa9e2051044c68581cdb500e3a2192983d151b78d9de807ccbd"
 ],
 "check-after-render": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "7f510279455a049a68b64eda47a56ed3a4ad686719b1553ace299b1719e3a94b"
 ],
 "check:app-shell": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "a30489d9760de95f36fd501188b26af25cf6b4242b78b2299fc9366f094e5741"
 ],
 "check:btop": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:btop-conf": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:cockpit": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:cockpit-branding": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "04dd51963072393399bf4c151e618f9a267b1126647e54b003feb04ad7b6e833"
 ],
 "check:code-server-terminal": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "532703c1045961b7036b8fdbfdc8485d624247bb6907ac8f035b6f33c9818e52"
 ],
 "check:design-reference": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "adb3f567775dbe40c236dc224c809c94892993a3a4aab9a68566850bbfd903c1"
 ],
 "check:fapolicyd-rules": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:fastfetch": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "37720daaad6881238c0c6b26170f5ace2f5922181b3660abfe5e159db99c5b4d"
 ],
 "check:gecko-chrome": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "314a179f8cbb4e8eb62820547546dafb38fe9f791749fe33122ed0b48eff0398"
 ],
 "check:gitconfig": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:gitconfig-live": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "1d2d114008eb4e664b53d62926f55bc01cd7481604f7ced6b0bb4d6155dea4ee"
 ],
 "check:gtk4-edge": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:hyprlock": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "d45837f9f3daa5473225910629e3f700ce368f924d71917e09e0acbd4a2d5e0a"
 ],
 "check:ipa-enroll": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:oh-my-posh": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "af24e845fde3b1d5a51215e6e4f8017a0cf2e86ba0976a73b434248d85d57055"
 ],
 "check:portal-autoconfig": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:portal-autoconfig-installed": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:portal-branding-prefs": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:portal-chrome": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:portal-lane-artifact": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:portal-lane-full": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:portal-mozconfig-common": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:portal-mozconfig-linux": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:portal-mozconfig-windows": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:portal-policies": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:portal-policies-installed": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:portal-prefs": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:portal-prefs-installed": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:portal-surfer": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:prepare-root": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:quickshell": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "f01e548015508498a23704f79658fcb934dfe722a920eeef8d75edb252762c01"
 ],
 "check:rc": 1,
 "check:rofi": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "658f27c83bdfac9cf69232653be00b1d535685154ae2a6f817e02a2df48a1133"
 ],
 "check:shell-aliases": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:ssh-config": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "check:stderr": "77bec685f8cf396e9ec78745e84a96a881bb75e0913faa0f819158b0223f8943",
 "check:stdout": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
 "check:term-osc": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "a26723882403b85eb2adf310c217189c546b98eaaed09251668f9b1ab7ba6fad"
 ],
 "check:theme-bridge-css": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "57eaff5b8fd8f5ab66b8ead437563aeb9d4fa6dce37440965e019c69260e8f66"
 ],
 "check:theme-bridge-json": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "b29aaf3694e576da4eb75ef9ec0ce28835bda56dec2d1a38ba5a7b193e4a95ce"
 ],
 "check:vscode-colors": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "f347408eb97bb788bba9c7685b4deabe32898d6dd44df5ebe665219830c0db2d"
 ],
 "check:web": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "260279d7a95759d35445b82ab1de701a11f858808ae16fabaaeccd2d5da84937"
 ],
 "check:windows-registry": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "92822e9b592b5664e6b8a7ed07f43867320d8cbad76357473917edc81bd15c4c"
 ],
 "check:windows-terminal": [
  1,
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "1ab00b9e53783969d9dc7f78df2488c78e0eba5a02e621761e83c8c876119e44"
 ],
 "check:wslconfig": [
  0,
  "20d061572bafaf0ff97cec23a71109d69fe1dc8920710215e32a9e9539f1fc0f",
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
 ],
 "diff:rc": 0,
 "diff:stderr": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
 "diff:stdout": "8fafdd85779ce010e6a8c7d04272245c7a48d57ecd5db4af053324d573127cb0",
 "render:rc": 0,
 "render:stderr": "7f510279455a049a68b64eda47a56ed3a4ad686719b1553ace299b1719e3a94b",
 "render:stdout": "227454c6393c28c7bc6cc4ddf41d37e92e98bdfb65dd9a5819ddfa477913a7b2"
}


def _sha(text):
    if isinstance(text, str):
        text = text.encode("utf-8")
    return hashlib.sha256(text).hexdigest()


def _env(root, home):
    env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
    env.update({
        "MIOS_THEME_ROOT": root, "MIOS_TOML_ROOT": root,
        "MIOS_VENDOR_TOML": os.path.join(root, "usr/share/mios/mios.toml"),
        "MIOS_VENDOR_TOML_D": os.path.join(root, "usr/lib/mios/mios.d"),
        "MIOS_HOST_TOML": "/nonexistent.toml", "MIOS_HOST_TOML_D": "/nonexistent.d",
        "MIOS_USER_TOML": "/nonexistent.toml", "MIOS_USER_TOML_D": "/nonexistent.d",
        "MIOS_BOOTSTRAP_ROOT": os.path.join(root, "no-bootstrap"),
        "HOME": home, "USERPROFILE": home, "LC_ALL": "C", "PYTHONHASHSEED": "0",
        # The engine imports mios_cli (usr/libexec/mios) before it adds usr/lib/mios to
        # sys.path, so the scratch root names both; -s (not -I) keeps PYTHONPATH honoured.
        "PYTHONPATH": os.pathsep.join(os.path.join(root, d) for d in ("usr/libexec/mios", "usr/lib/mios")),
        "PYTHONNOUSERSITE": "1",
        # The theme bridge shells out to mios-gen for keymap rows: pin it absent so the
        # recording does not depend on whether this host has the generator installed.
        "MIOS_GEN": "/nonexistent-golden-mios-gen",
    })
    return env


def _registry(root):
    """{name: (template, artifact, kind)} read through the engine itself."""
    code = ("import os,importlib.machinery as m,importlib.util as u\n"
            "l=m.SourceFileLoader('r',%r);s=u.spec_from_loader('r',l);x=u.module_from_spec(s);l.exec_module(x)\n"
            "import json;print(json.dumps({n:[v.template,x._committed_path(v),v.kind,"
            "(v.fixture.base if v.fixture else None)] for n,v in x.SURFACES.items()}))\n"
            % os.path.join(root, TOOL_REL))
    out = subprocess.run([sys.executable, "-s", "-c", code], env=_env(root, root), check=True,
                         capture_output=True, text=True).stdout
    return json.loads(out)


def build_root(tmp):
    """A MIOS_THEME_ROOT holding only what the engine reads/writes."""
    root = os.path.join(tmp, "root")
    for rel in (TOOL_REL, "usr/libexec/mios/mios_cli.py", "usr/lib/mios/mios_toml.py",
                "usr/lib/mios/mios_theme_bridge.py", "usr/lib/mios/mios_people.py",
                "usr/lib/mios/mios_db_login.py", "usr/lib/mios/mios_db_config.py",
                "usr/share/mios/reference/alias-derivation.tsv", "usr/share/mios/mios.toml"):
        os.makedirs(os.path.dirname(os.path.join(root, rel)), exist_ok=True)
        shutil.copy2(os.path.join(REPO, rel), os.path.join(root, rel))
    shutil.copytree(os.path.join(REPO, "usr/share/mios/theme"), os.path.join(root, "usr/share/mios/theme"))
    for name, (tmpl, art, kind, base) in _registry(root).items():
        src = os.path.join(REPO, art)
        if os.path.isfile(src):
            os.makedirs(os.path.dirname(os.path.join(root, art)), exist_ok=True)
            shutil.copy2(src, os.path.join(root, art))
    return root


def run(root, home, *args):
    p = subprocess.run([sys.executable, "-s", os.path.join(root, TOOL_REL), *args], env=_env(root, home),
                       capture_output=True, text=True, cwd=root)
    norm = lambda s: s.replace(root, "$ROOT").replace(home, "$HOME")
    return p.returncode, norm(p.stdout), norm(p.stderr)


def observe(tmp):
    """Every recorded observable, as {key: sha256-or-int}."""
    root = build_root(tmp)
    home = os.path.join(tmp, "home")
    os.makedirs(home)
    reg = _registry(root)
    obs = {}
    rc, out, err = run(root, home, "check")
    obs["check:rc"], obs["check:stdout"], obs["check:stderr"] = rc, _sha(out), _sha(err)
    for name in reg:
        rc, out, err = run(root, home, "check", name)
        obs[f"check:{name}"] = [rc, _sha(out), _sha(err)]
    rc, out, err = run(root, home, "diff")
    obs["diff:rc"], obs["diff:stdout"], obs["diff:stderr"] = rc, _sha(out), _sha(err)
    rc, out, err = run(root, home, "render")
    obs["render:rc"], obs["render:stdout"], obs["render:stderr"] = rc, _sha(out), _sha(err)
    for name, (tmpl, art, kind, base) in sorted(reg.items()):
        p = os.path.join(root, art)
        obs[f"artifact:{name}"] = _sha(open(p, "rb").read()) if os.path.isfile(p) else None
    rc, out, err = run(root, home, "check")  # after render: the projection is self-consistent
    obs["check-after-render"] = [rc, _sha(out), _sha(err)]
    rc, out, err = run(root, home, "capture", "btop")
    obs["capture:btop"] = [rc, _sha(out), _sha(err),
                           _sha(open(os.path.join(root, reg["btop"][0]), "rb").read())]
    obs["capture:no-args"] = list(map(lambda v: v if isinstance(v, int) else _sha(v), run(root, home)[:1] + run(root, home, "capture")[1:]))
    return obs


class GoldenMaster(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="mios-golden-")
        cls.obs = observe(cls.tmp)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def test_golden_table_recorded(self):
        self.assertTrue(GOLDEN, "GOLDEN is empty: run with --record and paste the table")
        self.assertGreaterEqual(len([k for k in GOLDEN if k.startswith("artifact:")]), 30)

    def test_output_matches_golden(self):
        self.assertEqual(sorted(self.obs), sorted(GOLDEN))
        bad = [k for k in self.obs if self.obs[k] != GOLDEN.get(k)]
        self.assertEqual(bad, [], "engine output deviates from the recorded golden master")

    def test_every_surface_renders_an_artifact(self):
        arts = {k: v for k, v in self.obs.items() if k.startswith("artifact:")}
        self.assertTrue(arts)
        missing = [k for k, v in arts.items() if v is None]
        self.assertEqual(missing, [])

    def test_check_after_render_is_clean(self):
        self.assertEqual(self.obs["check-after-render"][0], 0)

    def test_negative_token_change_alters_output(self):
        with tempfile.TemporaryDirectory(prefix="mios-golden-neg-") as tmp:
            root = build_root(tmp)
            toml = os.path.join(root, "usr/share/mios/mios.toml")
            text = open(toml, encoding="utf-8").read()
            self.assertIn('bg          = "#363450"', text)
            open(toml, "w", encoding="utf-8").write(text.replace('bg          = "#363450"', 'bg          = "#010203"', 1))
            home = os.path.join(tmp, "h")
            os.makedirs(home)
            self.assertEqual(run(root, home, "render")[0], 0)
            changed = [n for n, (t, a, k, b) in _registry(root).items()
                       if os.path.isfile(os.path.join(root, a))
                       and _sha(open(os.path.join(root, a), "rb").read()) != GOLDEN.get(f"artifact:{n}")]
            self.assertTrue(changed, "a palette edit must change at least one rendered artifact")

    def test_negative_hand_edit_is_drift(self):
        with tempfile.TemporaryDirectory(prefix="mios-golden-neg-") as tmp:
            root = build_root(tmp)
            home = os.path.join(tmp, "h")
            os.makedirs(home)
            self.assertEqual(run(root, home, "render")[0], 0)
            self.assertEqual(run(root, home, "check", "btop")[0], 0)
            path = os.path.join(root, "etc/btop/themes/mios.theme")
            open(path, "a", encoding="utf-8").write("\n# hand edit\n")
            rc, _out, err = run(root, home, "check", "btop")
            self.assertEqual(rc, 1)
            self.assertIn("drifted from SSOT projection", err)

    def test_negative_unknown_surface_and_verb(self):
        with tempfile.TemporaryDirectory(prefix="mios-golden-neg-") as tmp:
            root = build_root(tmp)
            home = os.path.join(tmp, "h")
            os.makedirs(home)
            self.assertEqual(run(root, home, "frobnicate")[0], 2)
            self.assertEqual(run(root, home, "capture", "no-such-surface")[0], 2)
            self.assertEqual(run(root, home, "render", "zz*")[0], 2)

    def test_rust_replay_suite_exists(self):
        base = os.path.join(REPO, "src/mios-rs/miosd/tests")
        self.assertTrue(os.path.isfile(os.path.join(base, "dotfiles_golden.rs")),
                        "src/mios-rs/miosd/tests/dotfiles_golden.rs (trycmd + insta replay) is missing")
        snaps = os.path.join(base, "snapshots")
        n = len([f for f in os.listdir(snaps) if f.endswith(".snap")]) if os.path.isdir(snaps) else 0
        self.assertGreaterEqual(n, 30, f"only {n} insta .snap files under {snaps}")
        cases = os.path.join(base, "cmd")
        c = len([f for f in os.listdir(cases) if f.endswith(".trycmd")]) if os.path.isdir(cases) else 0
        self.assertGreaterEqual(c, 4, f"only {c} .trycmd cases under {cases}")
        with open(os.path.join(base, "dotfiles_golden.rs")) as fh:
            rs = fh.read()
        for needle in ("insta::assert_snapshot", "trycmd::TestCases", "MIOS_THEME_ROOT"):
            self.assertIn(needle, rs)
        with open(os.path.join(REPO, "src/mios-rs/miosd/Cargo.toml")) as fh:
            cargo = fh.read()
        dev = cargo.split("[dev-dependencies]", 1)[-1]
        self.assertIn("insta", dev)
        self.assertIn("trycmd", dev)
        for f in os.listdir(snaps):  # every snapshot is non-empty text from a real artifact
            if f.endswith(".snap"):
                self.assertGreater(os.path.getsize(os.path.join(snaps, f)), 80, f)


if __name__ == "__main__":
    if "--record" in sys.argv:
        with tempfile.TemporaryDirectory(prefix="mios-golden-rec-") as t:
            print("GOLDEN = " + json.dumps(observe(t), indent=1, sort_keys=True))
        sys.exit(0)
    unittest.main()
