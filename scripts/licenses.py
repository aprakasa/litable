"""Collects the licenses of everything that ends up in the Litable binary.

Usage: python scripts/licenses.py <rust target> <output directory>

Writes third-party.txt, with every license and notice file of the crates built
for that target, and rust-standard-library.html, which comes with the compiler.
Fails when a crate has no license file and no standard text for its license is
in packaging/licenses, so nothing is left out unnoticed.
"""

import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
STANDARD_TEXTS = ROOT / "packaging" / "licenses"
LICENSE_FILE = re.compile(
    r"(un)?licen[sc]e|copying|copyright|notice|third.?party|patents|authors", re.I
)
OWN_LICENSE = re.compile(r"(un)?licen[sc]e|copying", re.I)
NOT_TEXT = {".rs", ".json", ".toml", ".py", ".js", ".ts", ".c", ".h", ".html", ".svg"}
# Crates whose license files only cover a part of them: here, the icons.
INCOMPLETE = {"gpui-kit-assets"}
# Wayland protocol files carry their license inside.
PROTOCOL_LICENSE = re.compile(r"<copyright>(.*?)</copyright>", re.S)
RULE = "=" * 80


def run(*command):
    return subprocess.run(
        command, cwd=ROOT, check=True, stdout=subprocess.PIPE, encoding="utf-8"
    ).stdout


def shipped_crates(target):
    """The packages linked into the binary, without build tools, macros and tests."""
    tree = run(
        "cargo", "tree", "--locked", "--target", target,
        "--edges", "normal,no-proc-macro", "--prefix", "none", "--format", "{p}",
    )
    shipped = {tuple(line.split()[:2]) for line in tree.splitlines() if line}
    metadata = json.loads(
        run("cargo", "metadata", "--locked", "--format-version", "1",
            "--filter-platform", target)
    )
    crates = [
        package
        for package in metadata["packages"]
        if package["source"] and (package["name"], "v" + package["version"]) in shipped
    ]
    # Everything in the tree except Litable itself.
    if len(crates) != len(shipped) - 1:
        sys.exit(f"Found {len(crates)} of the {len(shipped) - 1} crates")
    return sorted(crates, key=lambda crate: (crate["name"].lower(), crate["version"]))


def read(path):
    text = path.read_text(encoding="utf-8-sig", errors="replace")
    return "\n".join(line.rstrip() for line in text.splitlines()).strip("\n")


def license_texts(crate):
    """Pairs of a title and a text for one crate."""
    folder = Path(crate["manifest_path"]).parent
    files = {
        path
        for path in folder.rglob("*")
        if path.is_file()
        and LICENSE_FILE.match(path.name)
        and path.suffix.lower() not in NOT_TEXT
        # Test data is not part of the binary.
        and not any("tests" in part for part in path.relative_to(folder).parts)
    }
    if crate["license_file"]:
        files.add(folder / crate["license_file"])
    texts = [(path.relative_to(folder).as_posix(), read(path)) for path in sorted(files)]
    own = crate["license_file"] or any(
        path.parent == folder and OWN_LICENSE.match(path.name) for path in files
    )
    if crate["name"] in INCOMPLETE or not own:
        texts.append(standard_text(crate))
    for path in sorted(folder.rglob("*.xml")):
        for notice in PROTOCOL_LICENSE.findall(read(path)):
            notice = notice.replace("<![CDATA[", "").replace("]]>", "").strip("\n ")
            texts.append((path.relative_to(folder).as_posix(), notice))
    return [(title, text) for title, text in texts if text]


def standard_text(crate):
    names = re.findall(r"[\w.+-]+", crate["license"] or "")
    for path in sorted(STANDARD_TEXTS.glob("*.txt")):
        # An "AND" needs more than one text, which has to be looked at by hand.
        if path.stem in names and "AND" not in names:
            return f"standard {path.stem} text, not included in the crate", read(path)
    sys.exit(f"No license text for {crate['name']} {crate['version']}: {crate['license']}")


def write_report(crates, path):
    numbers = {}
    overview = []
    for crate in crates:
        name, version = crate["name"], crate["version"]
        overview.append(f"{name} {version}")
        overview.append(f"    License: {crate['license'] or 'see the text'}")
        if crate["authors"]:
            overview.append(f"    Authors: {', '.join(crate['authors'])}")
        overview.append(f"    Source:  https://crates.io/crates/{name}/{version}")
        for title, text in license_texts(crate):
            number = numbers.setdefault(text, len(numbers) + 1)
            overview.append(f"    Text {number}: {title}")
        overview.append("")

    lines = [
        "Litable contains the open source packages listed here. Each one names its",
        "license, the place to get its source code and its license texts, which follow",
        "the list. SQLite, which is also included, is in the public domain.",
        "",
        "The licenses of the Rust standard library are in rust-standard-library.html.",
        "",
        *overview,
    ]
    for text, number in numbers.items():
        lines += [RULE, f"Text {number}", RULE, "", text, ""]
    path.write_text("\n".join(lines), encoding="utf-8", newline="\n")
    print(f"{path}: {len(crates)} crates, {len(numbers)} texts")


def main():
    target, output = sys.argv[1], Path(sys.argv[2])
    output.mkdir(parents=True, exist_ok=True)
    write_report(shipped_crates(target), output / "third-party.txt")
    sysroot = Path(run("rustc", "--print", "sysroot").strip())
    shutil.copy(
        sysroot / "share" / "doc" / "rust" / "COPYRIGHT-library.html",
        output / "rust-standard-library.html",
    )


if __name__ == "__main__":
    main()
