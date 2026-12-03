"""Parse renderer test output without executing a generator or live command."""
import json
import sys
import xml.etree.ElementTree as ET


def parse(xml):
    root = ET.fromstring(xml)
    return {
        "root": root.tag,
        "authorize_usernames": [a.attrib.get("username") for a in root.iter("authorize")],
        "parameters": [
            {"name": p.attrib.get("name"), "value": p.text}
            for p in root.iter("param")
        ],
    }


if __name__ == "__main__":
    try:
        result = parse(sys.stdin.buffer.read())
    except ET.ParseError as error:
        print(f"invalid rendered XML at {error.position}", file=sys.stderr)
        raise SystemExit(1)
    print(json.dumps(result))
