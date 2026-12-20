"""Semantic comparison of two rpm-md repositories (primary, filelists, other).

Usage: python3 tests/compat/mdcompare.py <repoA> <repoB> [types] [--ignore-time-file]
Records are matched by pkgid; attribute order and whitespace are ignored.
"""
import gzip, lzma, sys, xml.etree.ElementTree as ET
from pathlib import Path

try:
    import zstandard
except ImportError:
    zstandard = None

def opener(p):
    s = str(p)
    if s.endswith(".gz"): return gzip.open(p, "rb").read()
    if s.endswith(".xz"): return lzma.open(p, "rb").read()
    if s.endswith(".zst"):
        import subprocess
        return subprocess.run(["zstd", "-dc", s], capture_output=True, check=True).stdout
    return open(p, "rb").read()

def load(root, typ):
    md = ET.fromstring(open(Path(root) / "repodata/repomd.xml", "rb").read())
    ns = {"r": "http://linux.duke.edu/metadata/repo"}
    for d in md.findall("r:data", ns):
        if d.get("type") == typ:
            loc = d.find("r:location", ns).get("href")
            return ET.fromstring(opener(Path(root) / loc))
    return None

def canon(e, ignore):
    tag = e.tag.split("}")[1] if "}" in e.tag else e.tag
    attrs = {k: v for k, v in e.attrib.items() if (tag, k) not in ignore}
    text = (e.text or "").strip()
    kids = [canon(c, ignore) for c in e]
    return (tag, tuple(sorted(attrs.items())), text, tuple(kids))

def key(pkg):
    for c in pkg:
        if c.tag.endswith("checksum"): return c.text
    return pkg.get("pkgid")

def compare(a, b, typ, ignore):
    ea, eb = load(a, typ), load(b, typ)
    pa = {key(p): p for p in ea}; pb = {key(p): p for p in eb}
    problems = 0
    if set(pa) != set(pb):
        print(f"{typ}: package sets differ: only A {len(set(pa)-set(pb))}, only B {len(set(pb)-set(pa))}")
        problems += 1
    if ea.get("packages") != eb.get("packages"):
        print(f"{typ}: packages attr {ea.get('packages')} vs {eb.get('packages')}")
    for k in sorted(set(pa) & set(pb)):
        ca, cb = canon(pa[k], ignore), canon(pb[k], ignore)
        if ca != cb:
            problems += 1
            if problems <= 5:
                name = [c.text for c in pa[k] if c.tag.endswith("name")] or [pa[k].get("name")]
                print(f"{typ}: {name[0]} differs")
                for x, y in zip(ca[3], cb[3]):
                    if x != y:
                        print("   A:", str(x)[:600]); print("   B:", str(y)[:600]); break
                else:
                    print("   child counts", len(ca[3]), len(cb[3]))
    print(f"{typ}: {len(pa)} vs {len(pb)} packages, {problems} differences")
    return problems

ignore = {("time", "file")} if "--ignore-time-file" in sys.argv else set()
a, b = sys.argv[1], sys.argv[2]
types = sys.argv[3].split(",") if len(sys.argv) > 3 and not sys.argv[3].startswith("--") else ["primary", "filelists", "other"]
total = sum(compare(a, b, t, ignore) for t in types)
sys.exit(1 if total else 0)
