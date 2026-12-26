"""Scan files that will be published for personal data, host paths and typographic characters.

  python3 -I scripts/scan.py [path ...]     default: the whole repository, minus ignored and vendored files

The user name, host name and git identity of the machine are looked up at run time. SCAN_TERMS may name a file outside
the repository with more terms, one per line.
"""
import getpass
import os
import re
import socket
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SKIP_DIRS = {".git", ".work", "target", "node_modules", "dist", "out", "cache", "broadcast", "__pycache__", "data"}
SKIP_PATHS = {ROOT / "contracts/vendor", ROOT / "reports/raw", ROOT / "vendor", ROOT / "bench/tools"}
LOCKS = {"Cargo.lock", "package-lock.json"}
# Too common to search for.
GENERIC = {"root", "user", "ubuntu", "runner", "localhost", "build", "admin", "debian", "fedora", "test", "demo"}

TYPOGRAPHIC = re.compile("[\u2010-\u2015\u2018-\u201f\u2026\u2212]")
HOST_PATH = re.compile(r"/home/[a-z0-9_.-]+|/Users/[A-Za-z0-9_.-]+|[A-Z]:\\Users\\", re.I)
EMAIL = re.compile(r"[\w.+-]+@[\w-]+(?:\.[\w-]+)*\.[a-z]{2,}", re.I)
EXAMPLE_MAIL = re.compile(r"@(?:[\w-]+\.)*(?:example\.(?:com|org|net)|[\w-]+\.(?:test|invalid|example)|b\.org)$", re.I)


def git(key):
    try:
        return subprocess.run(["git", "config", "--global", key], capture_output=True, text=True).stdout.strip()
    except OSError:
        return ""


def private_terms(package_author):
    terms = {getpass.getuser(), socket.gethostname().split(".")[0], git("user.name"), git("user.email")}
    extra = os.environ.get("SCAN_TERMS")
    if extra:
        terms |= {t.strip() for t in Path(extra).read_text().splitlines()}
    return {t for t in terms if len(t) > 3 and t.lower() not in GENERIC and t.lower() not in package_author.lower()}


def files(paths):
    for p in paths:
        if p.is_file():
            yield p
            continue
        for base, dirs, names in os.walk(p):
            base = Path(base)
            dirs[:] = [d for d in dirs if d not in SKIP_DIRS and base / d not in SKIP_PATHS]
            yield from (base / n for n in names)


def main():
    given = [Path(a).resolve() for a in sys.argv[1:]]
    author = re.search(r"^authors = (.*)$", (ROOT / "Cargo.toml").read_text(), re.M).group(1)
    allowed_mail = set(EMAIL.findall(author))
    terms = private_terms(author)
    term_re = re.compile("|".join(r"(?<![a-z0-9])%s(?![a-z0-9])" % re.escape(t) for t in terms), re.I) if terms else None
    bad = seen = 0
    for path in files(given or [ROOT]):
        try:
            text = path.read_text(encoding="utf-8")
        except (UnicodeDecodeError, OSError):
            continue
        seen += 1
        name = path.relative_to(ROOT) if path.is_relative_to(ROOT) else path
        for number, line in enumerate(text.splitlines(), 1):
            found = []
            # Lock files and built bundles are not our prose.
            if not given and path.name not in LOCKS and TYPOGRAPHIC.search(line):
                found.append("typographic character")
            if HOST_PATH.search(line):
                found.append("host path")
            if path.name not in LOCKS and any(
                    m not in allowed_mail and not EXAMPLE_MAIL.search(m) for m in EMAIL.findall(line)):
                found.append("email address")
            if term_re and term_re.search(line):
                found.append("private term")
            for kind in found:
                print(f"{name}:{number}: {kind}")
                bad += 1
    print(f"{seen} files scanned, {bad} findings")
    return 1 if bad or not seen else 0


if __name__ == "__main__":
    sys.exit(main())
