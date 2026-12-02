"""Collect the license declarations and bundled notices for a native build."""

from collections import defaultdict
from pathlib import Path
import hashlib
import os
import re
import subprocess


def write_notices(root, destination):
    registry = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry/src"
    result = subprocess.run(
        ["cargo", "tree", "--manifest-path", root / "Cargo.toml", "--locked", "--offline",
         "--edges", "normal", "--prefix", "none", "--format", "{p}|{l}"],
        check=True, capture_output=True, text=True, encoding="utf-8",
    )
    packages = {}
    for row in result.stdout.splitlines():
        package, declaration = row.split("|", 1)
        name, version, *_ = package.split()
        if name != "beforeline":
            packages[(name, version.removeprefix("v"))] = declaration.removesuffix(" (*)")

    notice_names = re.compile(r"(^|[-_. ])(?:licen[cs]e|notice|copying|copyright|ofl|ufl|unlicense)(?:$|[-_. ])", re.I)
    notices = {}
    references = defaultdict(set)
    for name, version in sorted(packages):
        for crate in registry.glob(f"*/{name}-{version}"):
            for path in sorted(crate.rglob("*")):
                font_license = name == "epaint_default_fonts" and path.name == "Hack-Regular.txt"
                if not path.is_file() or not (font_license or notice_names.search(path.name)):
                    continue
                if path.suffix.lower() not in {"", ".txt", ".md", ".rst", ".mit", ".apache", ".html"}:
                    continue
                license_text = path.read_text(encoding="utf-8", errors="replace").strip()
                if not license_text:
                    continue
                key = hashlib.sha256(license_text.encode("utf-8")).hexdigest()
                if key not in notices:
                    notices[key] = (len(notices) + 1, license_text)
                references[(name, version)].add((notices[key][0], path.relative_to(crate).as_posix()))

    with destination.open("w", encoding="utf-8", newline="\n") as stream:
        stream.write("Beforeline dependencies\nLicense declarations and bundled upstream notices from the locked dependency graph.\n\n")
        for identity, declaration in sorted(packages.items()):
            stream.write(f"{' '.join(identity)} | {declaration}\n")
            for number, name in sorted(references[identity]):
                stream.write(f"  [{number}] {name}\n")
        for number, license_text in notices.values():
            stream.write(f"\n{'=' * 70}\n[{number}]\n\n{license_text}\n")
