#!/usr/bin/env python3
# AI-hint: MiOS-Xbox on the field drive: checks that the Windows ESD named in mios.toml [field.xbox] is the one Microsoft's own catalog lists (address, sha256, SSOT language, [windows.xbox.source] edition), finds the media/WinPE/edition images inside it, and renders the MiOS part of the install media from [windows.xbox] -- an autounattend.xml whose only job is to start <media_dir>/install.cmd, that script (lists the disks with model, size and volumes; erases only the disk a person picks and confirms by typing "<confirm_word> <number>"; anything else turns the machine off with every disk unchanged), the installed system's unattend.xml (local accounts, region, OOBE, gaming home, theme), the registry settings and the identity files (cursors, fonts, background, OEM logo). Credentials come from the layered SSOT and are never printed.
# AI-related: installation/field-image.sh, usr/libexec/mios/win/xbox/render_spec.py, usr/libexec/mios/win/xbox/answer.py, usr/share/mios/mios.toml, tests/test-mios-xbox-field-media.py
# AI-functions: check_catalog, image_layout, render_media, main
"""MiOS-Xbox install media for the field drive.

  field_media.py catalog CATALOG.xml            the [field.xbox] ESD is the one Microsoft's catalog lists
  field_media.py layout  ESD                    prints "MEDIA PE SETUP INSTALL" image numbers
  field_media.py render  --out DIR --cursor-zip ZIP [--windows-build TEXT]

Exit 0 ok; 2 a check failed or a setting is missing (named); 1 usage. Credentials are never printed."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import xml.etree.ElementTree as ET
from typing import Any, Dict, List, Optional, Tuple

_HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, _HERE)
import answer  # noqa: E402
import render_spec  # noqa: E402
from render_spec import mios_toml  # noqa: E402

_TREE = answer._TREE
UNS = answer.UNS
NS = {"u": UNS}
# characters an SSOT text may hold to be echoed safely by cmd.exe (no & | < > ^ % ! and no quotes)
SAFE_TEXT = re.compile(r"[A-Za-z0-9 .,:;'/\-_+=?()#@*]*")
LETTER = re.compile(r"[D-WYZ]")   # never A-C (floppy/system habits) and never X (WinPE itself)
# image numbers inside Microsoft's ESD: the setup media has no Windows edition; the two WinPE images are
# EditionID WindowsPE (the one the header marks bootable is Windows Setup); the editions follow
PE_EDITION = "windowspe"


class MediaError(Exception):
    """A check failed or a setting is missing (named, never a secret)."""


# ---------------------------------------------------------------------------
# SSOT
# ---------------------------------------------------------------------------

def layers() -> List[str]:
    return [p for p in mios_toml.layer_paths() if os.path.isfile(p)]


def merged() -> Dict[str, Any]:
    return mios_toml.load_merged(layers())


def _get(tree: Dict[str, Any], dotted: str) -> Any:
    cur: Any = tree
    for part in dotted.split("."):
        if not isinstance(cur, dict) or part not in cur:
            raise MediaError(f"mios.toml has no [{dotted.rsplit('.', 1)[0]}].{dotted.rsplit('.', 1)[-1]}")
        cur = cur[part]
    return cur


def _text(m: Dict[str, Any], key: str) -> str:
    v = _get(m, f"field.xbox.text.{key}")
    if not isinstance(v, str) or not v.strip() or not SAFE_TEXT.fullmatch(v):
        raise MediaError(f"[field.xbox.text].{key}: must be plain text (letters, digits, spaces, . , : ; ' / - _ + = ? ( ) # @ *)")
    return v


def language_tag(m: Dict[str, Any]) -> str:
    """The SSOT locale as Microsoft's catalog writes it (en_US.UTF-8 -> en-us)."""
    ref = _get(m, "windows.xbox.source.language_ref")
    return render_spec._lang_tag(str(_get(m, ref)), ref).lower()


# ---------------------------------------------------------------------------
# Microsoft's catalog and the ESD
# ---------------------------------------------------------------------------

def check_catalog(catalog: str, m: Dict[str, Any]) -> Dict[str, str]:
    """The [field.xbox] ESD must be listed in Microsoft's Product XML with the same sha256, for the SSOT language
    and the [windows.xbox.source] edition and architecture. Returns that catalog entry."""
    url = str(_get(m, "field.xbox.esd_url"))
    sha = str(_get(m, "field.xbox.esd_sha256")).lower()
    lang = language_tag(m)
    edition = str(_get(m, "windows.xbox.source.edition")).lower()
    arch = {"amd64": "x64", "arm64": "arm64"}.get(str(_get(m, "windows.xbox.source.arch")).lower(), "")
    try:
        root = ET.parse(catalog).getroot()
    except (ET.ParseError, OSError) as e:
        raise MediaError(f"{catalog}: not Microsoft's product catalog ({e})") from e
    files = [{c.tag: (c.text or "").strip() for c in f} for f in root.iter("File")]
    same = [f for f in files if f.get("FilePath") == url]
    if not same:
        raise MediaError("[field.xbox].esd_url is not in Microsoft's catalog ([field.xbox].catalog_url)")
    if any(f.get("Sha256", "").lower() != sha for f in same):
        raise MediaError("[field.xbox].esd_sha256 is not the sha256 Microsoft's catalog gives for esd_url")
    if any(f.get("LanguageCode", "").lower() != lang for f in same):
        raise MediaError(f"[field.xbox].esd_url is not the {lang} file (the SSOT language, [windows.xbox.source].language_ref)")
    if arch and any(f.get("Architecture", "").lower() != arch for f in same):
        raise MediaError(f"[field.xbox].esd_url is not for {arch} ([windows.xbox.source].arch)")
    hit = [f for f in same if f.get("Edition", "").lower() == edition]
    if not hit:
        raise MediaError(f"Microsoft's catalog does not offer edition {edition!r} ([windows.xbox.source].edition) in esd_url")
    return hit[0]


def parse_wim_info(text: str) -> Tuple[int, List[Dict[str, str]]]:
    """`wimlib-imagex info` text -> (boot index, [{Index, Name, Edition ID, ...}])."""
    boot = 0
    images: List[Dict[str, str]] = []
    for line in text.splitlines():
        k, sep, v = line.partition(":")
        if not sep:
            continue
        k, v = k.strip(), v.strip()
        if k == "Boot Index" and not images:
            boot = int(v) if v.isdigit() else 0
        elif k == "Index":
            images.append({"Index": v})
        elif images:
            images[-1].setdefault(k, v)
    return boot, images


def image_layout(info_text: str, edition: str) -> Tuple[int, int, int, int]:
    """(media, pe, setup, install) image numbers of Microsoft's ESD; anything else is refused."""
    boot, images = parse_wim_info(info_text)
    media = [int(i["Index"]) for i in images if not i.get("Edition ID")]
    pe = [int(i["Index"]) for i in images if i.get("Edition ID", "").lower() == PE_EDITION]
    inst = [int(i["Index"]) for i in images if i.get("Edition ID", "").lower() == edition.lower()]
    if len(media) != 1:
        raise MediaError(f"the ESD has {len(media)} setup-media images (expected 1)")
    if len(pe) != 2 or boot not in pe:
        raise MediaError("the ESD does not hold the two WinPE images with Windows Setup as its boot image")
    if len(inst) != 1:
        raise MediaError(f"the ESD has {len(inst)} images of edition {edition!r} ([windows.xbox.source].edition)")
    return media[0], [p for p in pe if p != boot][0], boot, inst[0]


# ---------------------------------------------------------------------------
# install.cmd: the only thing that erases a disk, and only after the typed confirmation
# ---------------------------------------------------------------------------

INSTALL_CMD = r'''@echo off
rem MiOS-Xbox disk choice and installation, rendered by usr/libexec/mios/win/xbox/field_media.py from
rem mios.toml [field.xbox] and [windows.xbox]. Do not edit; re-render. Windows Setup starts it (autounattend.xml);
rem it never returns: it restarts into Windows, turns the machine off (cancel) or stops on an error.
setlocal EnableExtensions EnableDelayedExpansion
title @@TITLE@@
set "HERE=%~dp0"
set "MEDIA=%~d0"
set "ESD=%MEDIA%\sources\install.esd"
set "T=%TEMP%\mios-xbox"
set "SYS=@@SYS@@"
set "WIN=@@WIN@@"
set "WORD=@@WORD@@"
if not exist "%T%" mkdir "%T%"

:list
cls
echo.
echo   @@TITLE@@
echo.
echo   @@INTRO@@
echo   @@READING@@
set "FW=BIOS"
wpeutil UpdateBootInfo >nul 2>&1
for /f "tokens=3" %%a in ('reg query HKLM\System\CurrentControlSet\Control /v PEFirmwareType 2^>nul ^| find "0x"') do if "%%a"=="0x2" set "FW=UEFI"
echo list disk>"%T%\list.txt"
diskpart /s "%T%\list.txt" >"%T%\disks.txt"
set "DISKS="
set "BLOCKED="
cls
echo.
echo   @@TITLE@@
echo.
echo   @@INTRO@@
echo   @@DISKS@@
echo.
rem Windows Setup's WinPE has find.exe only (no regular-expression search); the header line is not Online
for /f "tokens=2,3,4,5" %%a in ('type "%T%\disks.txt" ^| find "  Disk "') do (
    if /i "%%b"=="Online" (
        set "DISKS=!DISKS! %%a"
        set "SIZE_%%a=%%c %%d"
        call :show %%a
    )
)
if not defined DISKS goto cancel
echo.
set "CHOICE="
set /p "CHOICE=  @@CHOOSE@@"
if not defined CHOICE goto cancel
set "OK="
for %%n in (!DISKS!) do if "%%n"=="!CHOICE!" set "OK=1"
if not defined OK (
    echo   @@NOT_A_DISK@@
    pause
    goto list
)
for %%n in (!BLOCKED!) do if "%%n"=="!CHOICE!" (
    echo   @@IS_STICK@@
    pause
    goto list
)
if exist %SYS%:\ goto busy
if exist %WIN%:\ goto busy

cls
echo.
echo   @@WARN@@
echo.
call :show !CHOICE!
echo.
echo   @@CONFIRM@@  %WORD% !CHOICE!
echo   @@OTHER_CANCELS@@
echo.
set "ANSWER="
set /p "ANSWER=  > "
if /i not "!ANSWER!"=="%WORD% !CHOICE!" goto cancel

rem ---- confirmed: from here on the chosen disk, and only that disk, is changed ----
cls
echo.
echo   @@WORKING@@
echo.
(
    echo select disk !CHOICE!
    echo clean
    if "!FW!"=="UEFI" (
        echo convert gpt
        echo create partition efi size=@@EFI_MB@@
        echo format quick fs=fat32 label="System"
        echo assign letter=%SYS%
        echo create partition msr size=@@MSR_MB@@
    ) else (
        echo convert mbr
        echo create partition primary size=@@EFI_MB@@
        echo format quick fs=ntfs label="System"
        echo active
        echo assign letter=%SYS%
    )
    echo create partition primary
    echo format quick fs=ntfs label="Windows"
    echo assign letter=%WIN%
)>"%T%\part.txt"
diskpart /s "%T%\part.txt" || goto failed
dism /Apply-Image /ImageFile:"%ESD%" /Index:1 /ApplyDir:%WIN%:\ @@COMPACT@@|| goto failed
xcopy "%HERE%image\*" %WIN%:\ /e /h /k /y /q || goto failed
reg load HKLM\MiOS_SW %WIN%:\Windows\System32\config\SOFTWARE >nul || goto failed
reg load HKLM\MiOS_SYS %WIN%:\Windows\System32\config\SYSTEM >nul || goto failed
reg load HKLM\MiOS_DEFU %WIN%:\Users\Default\NTUSER.DAT >nul || goto failed
set "REGFAIL="
reg import "%HERE%registry.reg" || set "REGFAIL=1"
reg unload HKLM\MiOS_DEFU >nul
reg unload HKLM\MiOS_SYS >nul
reg unload HKLM\MiOS_SW >nul
if defined REGFAIL goto failed
if not exist %WIN%:\Windows\Panther mkdir %WIN%:\Windows\Panther
copy /y "%HERE%unattend.xml" %WIN%:\Windows\Panther\unattend.xml >nul || goto failed
bcdboot %WIN%:\Windows /s %SYS%: /f !FW! || goto failed
if not exist %WIN%:\ProgramData\MiOS\logs mkdir %WIN%:\ProgramData\MiOS\logs
copy /y "%HERE%manifest.json" %WIN%:\ProgramData\MiOS\field-media.json >nul
copy /y "%T%\part.txt" %WIN%:\ProgramData\MiOS\logs\field-partition.txt >nul
echo.
echo   @@DONE@@
ping -n @@WAIT@@ 127.0.0.1 >nul
wpeutil reboot
goto halt

:show
rem one disk: number, size, model and its volumes; the install media is marked and cannot be chosen
set "N=%~1"
(echo select disk %N%& echo detail disk)>"%T%\detail.txt"
diskpart /s "%T%\detail.txt" >"%T%\d%N%.txt"
set "MODEL="
set "ST=0"
set "VOLS=0"
set "MINE="
for /f "usebackq delims=" %%l in ("%T%\d%N%.txt") do (
    set "L=%%l"
    if "!ST!"=="1" (
        set "MODEL=!L!"
        set "ST=2"
    )
    if "!ST!"=="0" if not "!L:is now the selected disk=!"=="!L!" set "ST=1"
    if "!L:~0,9!"=="Boot Disk" if not "!L:Yes=!"=="!L!" set "MINE=1"
    if "!L:~2,7!"=="Volume " if /i "!L:~15,1!"=="%MEDIA:~0,1%" set "MINE=1"
@@LABEL_TESTS@@
)
if defined MINE set "BLOCKED=!BLOCKED! %N%"
if defined MINE (
    echo   Disk %N%   !SIZE_%N%!   !MODEL!   [@@STICK@@]
) else (
    echo   Disk %N%   !SIZE_%N%!   !MODEL!
)
for /f "usebackq delims=" %%l in ("%T%\d%N%.txt") do (
    set "L=%%l"
    if "!L:~2,7!"=="Volume " if not "!L:~9,3!"=="###" (
        echo          !L:~2!
        set /a VOLS+=1
    )
)
if "!VOLS!"=="0" echo          ^(@@EMPTY@@^)
exit /b 0

:busy
echo   @@LETTERS_BUSY@@
pause
goto cancel

:cancel
cls
echo.
echo   @@CANCELLED@@
ping -n 6 127.0.0.1 >nul
wpeutil shutdown
goto halt

:failed
echo.
echo   @@FAILED@@
goto halt

:halt
pause >nul
goto halt
'''


def _cmd_echo(s: str) -> str:
    """Text for `echo` inside or outside a ( ) block: parentheses escaped for cmd.exe."""
    return s.replace("(", "^(").replace(")", "^)")


def render_install_cmd(m: Dict[str, Any]) -> bytes:
    fx = _get(m, "field.xbox")
    setup = _get(m, "windows.xbox.settings.setup")
    word = str(fx.get("confirm_word", ""))
    if not re.fullmatch(r"[A-Z]{3,16}", word):
        raise MediaError("[field.xbox].confirm_word: 3 to 16 capital letters")
    sys_l, win_l = str(fx.get("system_letter", "")), str(fx.get("windows_letter", ""))
    if not LETTER.fullmatch(sys_l) or not LETTER.fullmatch(win_l) or sys_l == win_l:
        raise MediaError("[field.xbox].system_letter / windows_letter: two different letters D-W, Y or Z")
    for k in ("efi_mb", "msr_mb"):
        if not isinstance(setup.get(k), int) or setup[k] <= 0:
            raise MediaError(f"[windows.xbox.settings.setup].{k}: a positive number of MB")
    wait = fx.get("reboot_wait_s")
    if not isinstance(wait, int) or not 0 <= wait <= 600:
        raise MediaError("[field.xbox].reboot_wait_s: 0 to 600")
    # the volumes that mark the install media: this drive's partitions and the ISO itself
    labels = [str(_get(m, k)) for k in ("field.image.label", "field.image.ventoy_efi_label",
                                         "field.repo_partition.label", "windows.xbox.build.iso_label")]
    for lb in labels:
        if not re.fullmatch(r"[A-Za-z0-9_-]{1,11}", lb):
            raise MediaError(f"label {lb!r}: 1 to 11 of A-Z a-z 0-9 _ - (diskpart shows 11 characters)")
    tests = "\n".join(f'    if "!L:~2,7!"=="Volume " if not "!L: {lb} =!"=="!L!" set "MINE=1"' for lb in labels)
    values = {
        "TITLE": _text(m, "title"), "INTRO": _text(m, "intro"), "DISKS": _text(m, "disks"), "READING": _text(m, "reading"),
        "CHOOSE": _text(m, "choose"), "NOT_A_DISK": _text(m, "not_a_disk"), "IS_STICK": _text(m, "is_stick"),
        "WARN": _text(m, "warn"), "CONFIRM": _text(m, "confirm"), "OTHER_CANCELS": _text(m, "other_cancels"),
        "WORKING": _text(m, "working"), "DONE": _text(m, "done"), "STICK": _text(m, "stick"),
        "EMPTY": _text(m, "empty"), "LETTERS_BUSY": _text(m, "letters_busy"), "CANCELLED": _text(m, "cancelled"),
        "FAILED": _text(m, "failed"),
    }
    out = INSTALL_CMD
    for k, v in values.items():
        # the set /p prompt sits inside quotes, where a caret would be printed; every other text is a command word
        out = out.replace(f"@@{k}@@", v if k == "CHOOSE" else _cmd_echo(v))
    out = out.replace("@@SYS@@", sys_l).replace("@@WIN@@", win_l).replace("@@WORD@@", word)
    out = out.replace("@@EFI_MB@@", str(setup["efi_mb"])).replace("@@MSR_MB@@", str(setup["msr_mb"]))
    out = out.replace("@@COMPACT@@", "/Compact " if fx.get("compact") is True else "")
    out = out.replace("@@WAIT@@", str(wait + 1)).replace("@@LABEL_TESTS@@", tests)
    if "@@" in out:
        raise MediaError("install.cmd: a placeholder was left unrendered")
    return answer._crlf(out).decode("utf-8").encode("ascii")


# ---------------------------------------------------------------------------
# answer files
# ---------------------------------------------------------------------------

def _passes(xml: bytes) -> ET.Element:
    ET.register_namespace("", UNS)
    ET.register_namespace("wcm", answer.WCM)
    return ET.fromstring(xml)


def _serialize(root: ET.Element, what: str) -> bytes:
    ET.indent(root, space="  ")
    return ('<?xml version="1.0" encoding="utf-8"?>\n'   # pin-gate:allow (XML declaration, not a version pin)
            f"<!-- MiOS-Xbox {what}, rendered by usr/libexec/mios/win/xbox/field_media.py from mios.toml "
            "[windows.xbox] and [field.xbox]. Do not edit; re-render. -->\n"
            + ET.tostring(root, encoding="unicode") + "\n").encode("utf-8")


def render_answer_files(doc: Dict[str, Any], media_dir: str) -> Tuple[bytes, bytes]:
    """(autounattend.xml for the ISO root, unattend.xml for the installed system).

    autounattend.xml keeps only the windowsPE pass: language, licence terms, the generic install key, and one
    command that starts install.cmd in a window of its own. It has no DiskConfiguration and no InstallTo: should
    install.cmd be missing, Windows Setup asks for the disk itself and erases nothing on its own.
    unattend.xml is answer.py's answer file without the windowsPE pass (specialize + oobeSystem)."""
    full = answer.render_answer_file(doc)
    pe_root = _passes(full)
    for s in list(pe_root):
        if s.get("pass") != "windowsPE":
            pe_root.remove(s)
    for comp in pe_root.iter(f"{{{UNS}}}component"):
        if comp.get("name") != "Microsoft-Windows-Setup":
            continue
        for tag in ("DiskConfiguration", "ImageInstall"):
            for e in comp.findall(f"u:{tag}", NS):
                comp.remove(e)
        rs = ET.SubElement(comp, f"{{{UNS}}}RunSynchronous")
        c = ET.SubElement(rs, f"{{{UNS}}}RunSynchronousCommand", {f"{{{answer.WCM}}}action": "add"})
        ET.SubElement(c, f"{{{UNS}}}Order").text = "1"
        ET.SubElement(c, f"{{{UNS}}}Path").text = (
            'cmd.exe /c for %i in (C D E F G H I J K L M N O P Q R S T U V W Y Z) do @if exist '
            f'%i:\\{media_dir}\\install.cmd start "MiOS-Xbox" /wait cmd.exe /c %i:\\{media_dir}\\install.cmd')
        ET.SubElement(c, f"{{{UNS}}}Description").text = "MiOS-Xbox: choose and confirm the disk"
    if len(pe_root.findall(".//u:RunSynchronousCommand", NS)) != 1:
        raise MediaError("answer.py rendered no windowsPE Microsoft-Windows-Setup component")
    sys_root = _passes(full)
    for s in list(sys_root):
        if s.get("pass") == "windowsPE":
            sys_root.remove(s)
    return _serialize(pe_root, "install media answer file"), _serialize(sys_root, "installed-system answer file")


def render_registry(doc: Dict[str, Any], skip: List[str]) -> bytes:
    """answer.py's registry, without the owners of software this media does not install."""
    d = dict(doc)
    d["registry"] = [r for r in doc["registry"]
                     if not any(str(r.get("owner", "")) == s or str(r.get("owner", "")).startswith(s + ".") for s in skip)]
    return answer.render_registry(d)


# ---------------------------------------------------------------------------
# the whole MiOS part of the media
# ---------------------------------------------------------------------------

def render_media(out: str, cursor_zip: str, windows_build: str = "", m: Optional[Dict[str, Any]] = None) -> Dict[str, Any]:
    m = m if m is not None else merged()
    fx = _get(m, "field.xbox")
    media_dir = str(fx.get("media_dir", ""))
    if not re.fullmatch(r"[A-Za-z0-9-]{1,32}", media_dir):
        raise MediaError("[field.xbox].media_dir: a plain folder name")
    skip = fx.get("registry_skip", [])
    if not isinstance(skip, list):
        raise MediaError("[field.xbox].registry_skip: a list")
    doc = render_spec.render(m, layers(), published_default_ok=fx.get("allow_published_password") is True)
    pin_key = str(_get(m, "field.xbox.cursor_pin"))
    pin = _get(m, f"{pin_key}.assets.windows")
    want = str(pin.get("sha256", "")).lower()
    if answer._sha256(cursor_zip) != want:
        raise MediaError(f"{cursor_zip}: not the sha256 of [{pin_key}.assets.windows]")
    if pin.get("name") != doc["identity"]["cursor"]["asset"]:
        raise MediaError(f"[{pin_key}.assets.windows].name is not [theme.cursor_windows].asset")
    inputs = {"identity": {"cursor_archive": {"path": cursor_zip, "sha256": want, "asset": pin["name"]}}}
    base = os.path.join(out, media_dir)
    if os.path.exists(base):
        raise MediaError(f"{base} exists already (render into a fresh directory)")
    rows = answer.stage_identity(doc, inputs, os.path.join(base, "image"), _TREE)
    auto, unattend = render_answer_files(doc, media_dir)
    answer._write(os.path.join(out, "autounattend.xml"), auto)
    answer._write(os.path.join(base, "unattend.xml"), unattend, 0o600)
    answer._write(os.path.join(base, "registry.reg"), render_registry(doc, [str(s) for s in skip]))
    answer._write(os.path.join(base, "install.cmd"), render_install_cmd(m))
    manifest = {
        "schema": "mios-xbox-field-media/1",
        "windows": {"catalog": str(_get(m, "field.xbox.catalog_url")), "catalog_sha256": str(_get(m, "field.xbox.catalog_sha256")),
                    "esd": str(_get(m, "field.xbox.esd_url")), "esd_sha256": str(_get(m, "field.xbox.esd_sha256")),
                    "edition": str(_get(m, "windows.xbox.source.edition")), "build": windows_build},
        "cursor": {"pin": pin_key, "asset": pin["name"], "sha256": want},
        "identity": rows,
        "registry_skipped": skip,
    }
    answer._write(os.path.join(base, "manifest.json"), (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode("utf-8"))
    return manifest


def main(argv: Optional[List[str]] = None) -> int:
    ap = argparse.ArgumentParser(prog="field_media.py", description="MiOS-Xbox install media for the field drive")
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("catalog", help="the [field.xbox] ESD is the one Microsoft's catalog lists")
    c.add_argument("catalog")
    lay = sub.add_parser("layout", help='print "MEDIA PE SETUP INSTALL" image numbers of the ESD')
    lay.add_argument("esd")
    r = sub.add_parser("render", help="the MiOS part of the media")
    r.add_argument("--out", required=True)
    r.add_argument("--cursor-zip", required=True)
    r.add_argument("--windows-build", default="")
    a = ap.parse_args(argv)
    try:
        if a.cmd == "catalog":
            check_catalog(a.catalog, merged())
        elif a.cmd == "layout":
            info = subprocess.run(["wimlib-imagex", "info", a.esd], capture_output=True, text=True, check=False)
            if info.returncode:
                raise MediaError(f"{a.esd}: wimlib-imagex info failed: {info.stderr.strip()}")
            print(*image_layout(info.stdout, str(_get(merged(), "windows.xbox.source.edition"))))
        else:
            render_media(a.out, a.cursor_zip, a.windows_build)
    except (MediaError, answer.PayloadError, render_spec.SpecError) as e:
        print(f"field_media: {e}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
