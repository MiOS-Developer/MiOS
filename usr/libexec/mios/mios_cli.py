# AI-hint: mios_cli -- shared --help/--version scaffold for the libexec tools.
"""mios_cli -- shared --help/--version scaffold for the libexec tools.

A tool opts in with two lines near its imports:

    import mios_cli
    mios_cli.standard_flags()          # or standard_flags(help=False) when the
                                       # tool already prints its own usage

Only an exact `--help` / `--version` argument (before any `--`) is answered;
everything else falls through untouched, so existing flag parsing is unchanged.
The usage text is the caller's module docstring. The version is the repo/image
VERSION file ([cli_contract].version_files in mios.toml lists the lookup order
for the contract test; this module keeps the same order).
"""
import os
import sys

_VERSION_FILES = ("/usr/share/mios/VERSION", "/VERSION", "/etc/mios/VERSION")


def version_string():
    here = os.path.dirname(os.path.realpath(__file__))
    cands = [os.environ.get("MIOS_VERSION_FILE", "")]
    cands += list(_VERSION_FILES) + [os.path.join(here, "..", "..", "..", "VERSION")]
    for path in cands:
        try:
            if path and os.path.isfile(path):
                with open(path, encoding="utf-8") as fh:
                    text = fh.read().strip()
                if text:
                    return text.splitlines()[0].strip()
        except OSError:
            continue
    return "unknown"


def _usage(prog, doc):
    body = (doc or "").strip()
    if not body:
        body = "%s -- MiOS tool" % prog
    return "usage: %s [--help] [--version] [args...]\n\n%s\n" % (prog, body)


def standard_flags(help=True, version=True, argv=None):
    frame = sys._getframe(1)
    if frame.f_globals.get("__name__") != "__main__":
        return
    args = list(sys.argv[1:] if argv is None else argv)
    if "--" in args:
        args = args[: args.index("--")]
    prog = os.path.basename(frame.f_globals.get("__file__") or sys.argv[0])
    if version and "--version" in args:
        sys.stdout.write("%s %s\n" % (prog, version_string()))
        sys.stdout.flush()
        raise SystemExit(0)
    if help and "--help" in args:
        sys.stdout.write(_usage(prog, frame.f_globals.get("__doc__")))
        sys.stdout.flush()
        raise SystemExit(0)
