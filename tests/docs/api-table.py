#!/usr/bin/env python3
"""Prints the endpoint table of docs/api/05.Endpoints.md from the OpenAPI document.

    python3 -I tests/docs/api-table.py           # markdown table on stdout
    python3 -I tests/docs/api-table.py --check   # compare with the router

--check compares three sources and exits with 1 on any difference:
  * crates/rr-web/openapi.json (paths, methods, x-required-role)
  * the ROUTES table in crates/rr-web/src/api.rs (method, path, access)
  * the .route(...) calls in crates/rr-web/src/api.rs and auth_api.rs
"""

import json
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
OPENAPI = ROOT / "crates/rr-web/openapi.json"
API_RS = ROOT / "crates/rr-web/src/api.rs"
ROUTER_FILES = [API_RS, ROOT / "crates/rr-web/src/auth_api.rs"]
METHODS = ("get", "post", "put", "delete", "patch")
ACCESS = {
    "VIEWER": "viewer",
    "OPERATOR": "operator",
    "ADMIN": "admin",
    "Access::Public": "public",
    "Access::Authenticated": "authenticated",
    "Access::Personal": "personal",
}


def openapi_routes():
    doc = json.loads(OPENAPI.read_text())
    out = []
    for path, ops in doc["paths"].items():
        for method, op in ops.items():
            if method not in METHODS:
                continue
            summary = " ".join(op.get("summary", "").split())
            out.append((method, path, op.get("x-required-role", "?"), summary))
    return out


def routes_table():
    """(method, path, access) from `pub const ROUTES` in api.rs."""
    text = API_RS.read_text()
    block = text.split("pub const ROUTES", 1)[1].split("];", 1)[0]
    rows = re.findall(r'\(\s*"(\w+)",\s*"([^"]+)",\s*([\w:]+(?:\([\w:]+\))?)\s*\)', block)
    return [(m, p, ACCESS.get(a, a)) for m, p, a in rows]


def router_routes():
    """(method, path) from the .route(...) calls; `{*path}` becomes `{path}`."""
    out = []
    for f in ROUTER_FILES:
        text = f.read_text()
        for m in re.finditer(r'\.route\(\s*"([^"]+)",(.*?)\)\s*$', text, re.M):
            path = m.group(1).replace("{*", "{")
            if not path.startswith("/api/"):
                continue
            for method in re.findall(r"\b(" + "|".join(METHODS) + r")\(", m.group(2)):
                out.append((method, path))
    return out


def table():
    rows = sorted(openapi_routes(), key=lambda r: (r[1], METHODS.index(r[0])))
    print("| Method | Path | Minimum role | Description |")
    print("|---|---|---|---|")
    for method, path, role, summary in rows:
        summary = summary.replace("|", "\\|")
        print(f"| {method.upper()} | `{path}` | {role} | {summary} |")


def check():
    doc = {(m, p): r for m, p, r, _ in openapi_routes()}
    tab = {(m, p): a for m, p, a in routes_table()}
    rt = set(router_routes())
    problems = []

    def diff(a, b, an, bn):
        for k in sorted(set(a) - set(b)):
            problems.append(f"{k[0].upper()} {k[1]}: in {an}, not in {bn}")

    diff(doc, tab, "openapi.json", "ROUTES")
    diff(tab, doc, "ROUTES", "openapi.json")
    diff(rt, doc, "router", "openapi.json")
    diff(doc, rt, "openapi.json", "router")
    for k in sorted(set(doc) & set(tab)):
        if doc[k] != tab[k]:
            problems.append(f"{k[0].upper()} {k[1]}: openapi.json says {doc[k]}, ROUTES says {tab[k]}")
    for p in problems:
        print(p, file=sys.stderr)
    print(f"{len(doc)} documented, {len(tab)} in ROUTES, {len(rt)} routed; {len(problems)} differences", file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    if sys.argv[1:] == ["--check"]:
        sys.exit(check())
    if sys.argv[1:]:
        sys.exit(__doc__)
    table()
