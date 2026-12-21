"""Downloads a deterministic random sample of packages from an rpm-md repository.

Usage: python3 -I tests/compat/sample.py <base-url> <count> <max-bytes> <out-dir>
Reads repodata/repomd.xml and primary.xml from <base-url>, picks <count>
packages no larger than <max-bytes> (seeded, so the same upstream state gives
the same sample) and downloads them into <out-dir>/Packages/. For
comparisons with createrepo_c (tests/compat/compare-createrepo.sh).
"""
import concurrent.futures
import gzip
import lzma
import random
import sys
import urllib.request
import xml.etree.ElementTree as ET
from pathlib import Path

NS = {"r": "http://linux.duke.edu/metadata/repo", "c": "http://linux.duke.edu/metadata/common"}


def fetch(url, attempts=4):
    for i in range(attempts):
        try:
            with urllib.request.urlopen(url, timeout=120) as r:
                return r.read()
        except (OSError, TimeoutError):
            if i == attempts - 1:
                raise


def decompress(name, data):
    if name.endswith(".gz"):
        return gzip.decompress(data)
    if name.endswith(".xz"):
        return lzma.decompress(data)
    if name.endswith(".zst"):
        import subprocess
        return subprocess.run(["zstd", "-dc"], input=data, capture_output=True, check=True).stdout
    return data


def main():
    base, count, max_bytes, out = sys.argv[1].rstrip("/") + "/", int(sys.argv[2]), int(sys.argv[3]), Path(sys.argv[4])
    repomd = ET.fromstring(fetch(base + "repodata/repomd.xml"))
    href = next(d.find("r:location", NS).get("href") for d in repomd.findall("r:data", NS) if d.get("type") == "primary")
    primary = ET.fromstring(decompress(href, fetch(base + href)))
    pkgs = []
    for p in primary.findall("c:package", NS):
        loc = p.find("c:location", NS).get("href")
        size = int(p.find("c:size", NS).get("package"))
        if size <= max_bytes and p.find("c:arch", NS).text != "src" and ".." not in loc and not loc.startswith("/"):
            pkgs.append(loc)
    pkgs.sort()
    random.Random(4711).shuffle(pkgs)
    pick = pkgs[:count]
    dest = out / "Packages"
    dest.mkdir(parents=True, exist_ok=True)

    def get(loc):
        target = dest / Path(loc).name
        if not target.exists():
            target.write_bytes(fetch(base + loc))
        return target.stat().st_size

    with concurrent.futures.ThreadPoolExecutor(16) as ex:
        total = sum(ex.map(get, pick))
    print(f"{len(pick)} packages, {total / 1e6:.0f} MB in {dest}")


if __name__ == "__main__":
    main()
