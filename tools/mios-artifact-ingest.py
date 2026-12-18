#!/usr/bin/env python3
# AI-hint: the ingest validator for the daily out-of-loop artifact bundle. It alone may print ACCEPTED ([artifacts.daily].ingest_validator).
# AI-related: usr/share/mios/templates/artifact-prompt, usr/share/mios/mios.toml [artifacts.daily]
"""mios-artifact-ingest.py <bundle-dir>: exit 0 and print "VERDICT: ACCEPTED" only
when sft.jsonl and dpo.jsonl follow the OpenAI chat / preference formats and
every manifest.json `files` entry matches the bytes and sha256 on disk."""
import hashlib, json, sys
from pathlib import Path

DPO_KEYS = {"input", "preferred_output", "non_preferred_output"}


def _one_assistant(v):
    return (isinstance(v, list) and len(v) == 1 and isinstance(v[0], dict)
            and v[0].get("role") == "assistant"
            and isinstance(v[0].get("content"), str) and v[0]["content"].strip() != "")


def check_sft(line):
    r = json.loads(line)
    m = r["messages"] if set(r) == {"messages"} else None
    if not m or m[-1].get("role") != "assistant" or not str(m[-1].get("content", "")).strip():
        return "sft record must be exactly {messages} ending in a non-empty assistant turn"
    if any(x.get("role") not in ("system", "user", "assistant") for x in m):
        return "sft record has an unknown role"


def check_dpo(line):
    r = json.loads(line)
    if set(r) != DPO_KEYS:
        return "dpo record keys must be exactly input/preferred_output/non_preferred_output"
    msgs = r["input"].get("messages") if isinstance(r["input"], dict) else None
    if not msgs or msgs[-1].get("role") != "user":
        return "dpo input.messages must end with a user turn"
    if not (_one_assistant(r["preferred_output"]) and _one_assistant(r["non_preferred_output"])):
        return "each dpo output must be one non-empty assistant message"
    if r["preferred_output"] == r["non_preferred_output"]:
        return "dpo preferred and non-preferred are identical"


def validate(bundle):
    errs = []
    for name, fn in (("sft.jsonl", check_sft), ("dpo.jsonl", check_dpo)):
        p = bundle / name
        lines = p.read_text(encoding="utf-8").splitlines() if p.is_file() else []
        lines = [l for l in lines if l.strip()]
        if not lines:
            errs.append(f"{name}: missing or empty")
        for i, l in enumerate(lines, 1):
            try:
                e = fn(l)
            except (ValueError, KeyError, TypeError, AttributeError) as x:
                e = f"unparseable ({type(x).__name__})"
            if e:
                errs.append(f"{name}:{i}: {e}")
    try:
        man = json.loads((bundle / "manifest.json").read_text(encoding="utf-8"))
        for f in man.get("files", []):
            b = (bundle / f["name"]).read_bytes()
            if len(b) != f["bytes"] or hashlib.sha256(b).hexdigest() != f["sha256"]:
                errs.append(f"manifest: {f['path']} bytes/sha256 mismatch")
    except (OSError, ValueError, KeyError, TypeError) as x:
        errs.append(f"manifest.json: unusable ({type(x).__name__})")
    return errs


def main(argv):
    if len(argv) != 2:
        print("usage: mios-artifact-ingest.py <bundle-dir>", file=sys.stderr)
        return 2
    errs = validate(Path(argv[1]))
    for e in errs:
        print(e)
    print("VERDICT: REJECTED" if errs else "VERDICT: ACCEPTED")
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
