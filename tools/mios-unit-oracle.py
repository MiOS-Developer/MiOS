#!/usr/bin/env python3
# AI-hint: Python reference renderer for [units.*]; the oracle the Rust mios-unit-gen differential suite diffs against.
# AI-related: tools/native/mios-unit-gen/tests/differential.rs, tests/test-task-1983-prove-rust-unit-renderer.py
"""Reference renderer for ``[units.<name>]`` tables (usr/lib/systemd/system).

Reads a TOML document on stdin (or ``--toml FILE``) and prints one JSON object
``{unit_name: body}``. It deliberately restates the rendering contract of
``render_units`` in ``mios-unit-gen`` in a second language and does not resolve
``${MIOS_*}`` placeholders; documents carrying ``$`` are out of its scope.

Contract: optional unit ``comment`` first; sections ordered Unit, the type
section, Install, then the rest, ties by name; a section ``comment`` precedes
its header; ``comment_<n>`` keys are in-section prose; ``Key#<n>`` is a repeated
directive ``Key``; strings and array strings emit ``K=V`` (empty values kept),
booleans ``yes``/``no``, integers decimal; any other value is skipped.
"""
import json
import sys
import tomllib

TYPE_SECTIONS = {"service", "path", "timer", "socket", "mount", "automount",
                 "swap", "slice", "scope"}


def section_rank(name):
    low = name.lower()
    if low == "unit":
        return (0, name)
    if low in TYPE_SECTIONS:
        return (1, name)
    if low == "install":
        return (2, name)
    return (3, name)


def directive_name(key):
    name, sep, n = key.rpartition("#")
    if sep and name and n and n.isascii() and n.isdigit():
        return name
    return key


def with_newline(text):
    return text if text.endswith("\n") else text + "\n"


def render_unit(sections):
    out = ""
    comment = sections.get("comment")
    if isinstance(comment, str):
        out += with_newline(comment)
    for sec in sorted((k for k in sections if k != "comment"), key=section_rank):
        table = sections[sec]
        if not isinstance(table, dict):
            continue
        if out and not out.endswith("\n\n"):
            out += "\n"
        if isinstance(table.get("comment"), str):
            out += with_newline(table["comment"])
        out += "[%s]\n" % sec
        for key, val in table.items():
            if key == "comment":
                continue
            if key.startswith("comment") and isinstance(val, str):
                out += with_newline(val)
                continue
            name = directive_name(key)
            if isinstance(val, str):
                out += "%s=%s\n" % (name, val)
            elif isinstance(val, list):
                for item in val:
                    if isinstance(item, str):
                        out += "%s=%s\n" % (name, item)
            elif isinstance(val, bool):
                out += "%s=%s\n" % (name, "yes" if val else "no")
            elif isinstance(val, int):
                out += "%s=%d\n" % (name, val)
    return out


def render_units(doc):
    rendered = {}
    units = doc.get("units")
    if isinstance(units, dict):
        for filename in sorted(units):
            if isinstance(units[filename], dict):
                body = render_unit(units[filename])
                if body:
                    rendered[filename] = body
    return rendered


def main(argv):
    if "--toml" in argv:
        with open(argv[argv.index("--toml") + 1], "rb") as fh:
            text = fh.read().decode("utf-8")
    else:
        text = sys.stdin.buffer.read().decode("utf-8")
    sys.stdout.buffer.write(json.dumps(render_units(tomllib.loads(text)),
                                       ensure_ascii=False, sort_keys=True).encode("utf-8"))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
