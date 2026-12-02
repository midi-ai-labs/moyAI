"""Write the third-party notices for the Windows installer.

The notices cover every registry package that `cargo metadata` resolves for
x86_64-pc-windows-msvc as a normal or build dependency of moyAI, and the npm
packages whose code is in the bundled screen or the embedded Mermaid checker
(@tauri-apps/api, Vite's helpers, and Mermaid with its production
dependencies). License and notice files are copied from the local package sources,
unchanged except for line endings; nothing is downloaded. Run it after `npm ci` whenever
Cargo.lock or package-lock.json changes, and commit the result:

    python scripts/third-party-notices.py installer/THIRD_PARTY_NOTICES.txt
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NOTICE_FILE = re.compile(r"^(licen[cs]e|copying|notice|unlicense|copyright)([-._].*)?$", re.I)
NPM_PACKAGES = ["@tauri-apps/api", "vite"]
# Packages whose production dependencies are bundled too. Mermaid is in the
# screen bundle and in assets/mermaid/mermaid-check.js, which the binary embeds.
NPM_PACKAGE_TREES = ["mermaid"]
# Code compiled into the binary whose license file is below the crate root.
NESTED_NOTICES = {"rquickjs-sys": ["quickjs/LICENSE"]}
RULE = "=" * 78
THIN = "-" * 78


def cargo_packages():
    output = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked",
         "--filter-platform", "x86_64-pc-windows-msvc"],
        cwd=ROOT, check=True, capture_output=True, text=True, encoding="utf-8",
    ).stdout
    metadata = json.loads(output)
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    workspace = set(metadata["workspace_members"])
    seen, pending = set(), list(workspace)
    while pending:
        current = pending.pop()
        if current in seen:
            continue
        seen.add(current)
        for dep in nodes[current]["deps"]:
            kinds = {kind["kind"] for kind in dep["dep_kinds"]}
            if kinds - {"dev"}:
                pending.append(dep["pkg"])
    selected = [packages[pid] for pid in seen - workspace]
    return sorted(selected, key=lambda p: (p["name"], p["version"]))


def notice_files(directory):
    return sorted(
        (path for path in directory.iterdir() if path.is_file() and NOTICE_FILE.match(path.name)),
        key=lambda path: path.name.lower(),
    )


def section(name, version, license_text, source, body):
    return "\n".join([
        RULE,
        f"Package: {name} {version}",
        f"Declared license: {license_text or 'not declared'}",
        f"Notice source: {source}",
        THIN,
        body.rstrip("\n"),
        "",
    ])


def package_sections(name, version, license_text, directory):
    files = notice_files(directory)
    if not files:
        return [section(name, version, license_text, "none in the package",
                        "The package includes no license or notice file.")]
    return [
        section(name, version, license_text, path.name,
                path.read_text(encoding="utf-8", errors="replace"))
        for path in files
    ]


def npm_tree_directories(roots):
    """The installed directories of `roots` and their production dependencies,
    resolved with Node's lookup rules from package-lock.json."""
    lock = json.loads((ROOT / "package-lock.json").read_text(encoding="utf-8"))["packages"]

    def resolve(name, from_key):
        base = from_key
        while True:
            candidate = f"{base}/node_modules/{name}" if base else f"node_modules/{name}"
            if candidate in lock:
                return candidate
            if not base:
                return None
            index = base.rfind("/node_modules/")
            base = base[:index] if index >= 0 else ""

    selected, pending = set(), [resolve(name, "") for name in roots]
    while pending:
        key = pending.pop()
        if key is None or key in selected:
            continue
        selected.add(key)
        for dependency in lock[key].get("dependencies", {}):
            pending.append(resolve(dependency, key))
    return [ROOT / key for key in selected]


def npm_sections(directory):
    manifest = json.loads((directory / "package.json").read_text(encoding="utf-8"))
    license_text = manifest.get("license")
    if isinstance(license_text, dict):
        license_text = license_text.get("type")
    return package_sections(manifest["name"], manifest["version"], license_text, directory)


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    sections = []
    for package in cargo_packages():
        directory = Path(package["manifest_path"]).parent
        sections += package_sections(package["name"], package["version"],
                                     package.get("license"), directory)
        for relative in NESTED_NOTICES.get(package["name"], []):
            path = directory / relative
            sections.append(section(package["name"], package["version"], package.get("license"),
                                    relative, path.read_text(encoding="utf-8", errors="replace")))
    npm_directories = [ROOT / "node_modules" / name for name in NPM_PACKAGES]
    # Sort by name and version: a set has no stable order, and two versions of
    # one package (commander 7 and 8) must not swap places between runs.
    def name_and_version(path):
        manifest = json.loads((path / "package.json").read_text(encoding="utf-8"))
        return manifest["name"], manifest["version"]

    tree = sorted(npm_tree_directories(NPM_PACKAGE_TREES), key=name_and_version)
    for directory in npm_directories + [path for path in tree if path not in npm_directories]:
        sections += npm_sections(directory)
    header = "\n".join([
        "THIRD-PARTY NOTICES",
        "",
        "These notices cover the registry packages that Cargo resolves for the",
        "moyAI Windows x64 build, conservatively including build-time packages",
        "(including the QuickJS engine compiled into moyAI), and the npm packages",
        "whose code is in the bundled screen or the embedded Mermaid checker",
        "(@tauri-apps/api, Vite's helpers, and Mermaid with its dependencies).",
        "License and notice files are reproduced from the local package sources",
        "unchanged except for line endings. Nothing was downloaded.",
        "",
        "",
    ])
    Path(sys.argv[1]).write_text(header + "\n".join(sections), encoding="utf-8", newline="")


if __name__ == "__main__":
    main()
