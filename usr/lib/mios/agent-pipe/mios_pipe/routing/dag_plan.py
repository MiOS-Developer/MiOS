# AI-hint: Research-claim parsing split out of dag_exec.py; no module state, re-imported there as parse_research_claims.
# AI-doc: usr/share/doc/mios/manual/routing.md
# AI-related: ./dag_exec.py

from __future__ import annotations

import re

def parse_research_claims(output_str: str) -> list[dict]:
    output_str = (output_str or "").strip()
    if not output_str:
        return []

    import json
    try:
        start_idx = min(output_str.find('['), output_str.find('{'))
        end_idx = max(output_str.rfind(']'), output_str.rfind('}'))
        if start_idx != -1 and end_idx != -1 and start_idx < end_idx:
            json_candidate = output_str[start_idx:end_idx+1]
            data = json.loads(json_candidate)
            claims = []
            if isinstance(data, dict):
                if "claim" in data:
                    claims.append({"claim": data.get("claim"), "source": data.get("source")})
                elif "claims" in data and isinstance(data["claims"], list):
                    for c in data["claims"]:
                        if isinstance(c, dict) and "claim" in c:
                            claims.append({"claim": c.get("claim"), "source": c.get("source")})
            elif isinstance(data, list):
                for item in data:
                    if isinstance(item, dict) and "claim" in item:
                        claims.append({"claim": item.get("claim"), "source": item.get("source")})
            if claims:
                return [c for c in claims if c.get("claim")]
    except Exception:
        pass

    claims = []
    lines = output_str.split("\n")
    for line in lines:
        line = line.strip()
        if not line:
            continue
        if "claim" in line.lower() or "fact" in line.lower() or "source" in line.lower():
            parts = line.split("Source:")
            if len(parts) == 2:
                c = parts[0].replace("Claim:", "").replace("claim:", "").strip()
                s = parts[1].strip()
                claims.append({"claim": c, "source": s})
                continue
        if "[" in line and "]" in line:
            cites = re.findall(r"\[([^\]]+)\]", line)
            if cites:
                clean_claim = re.sub(r"\[[^\]]+\]", "", line).strip()
                claims.append({"claim": clean_claim, "source": ", ".join(cites)})

    if not claims:
        for line in lines[:5]:
            if len(line) > 20 and re.search(r"\b\d{3,}\b|http", line):
                claims.append({"claim": line, "source": "web_search"})

    return [c for c in claims if c.get("claim")]
