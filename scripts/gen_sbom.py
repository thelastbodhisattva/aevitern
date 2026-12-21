#!/usr/bin/env python3
"""Zero-dependency CycloneDX 1.5 JSON SBOM generator for Cargo workspaces.

Reads Cargo.lock and Cargo.toml and emits a valid CycloneDX 1.5 JSON document
listing every locked crate with name, version, purl, and SHA-256 checksum.
Works on Python 3.8+ without third-party packages.
"""

from __future__ import annotations

import argparse
import datetime
import json
import pathlib
import re
import sys
import uuid
from typing import Any


def _parse_toml_file(path: pathlib.Path) -> dict[str, Any] | None:
    try:
        import tomllib  # Python 3.11+
    except ImportError:
        return None
    with path.open("rb") as fh:
        return tomllib.load(fh)


def _parse_cargo_toml_fallback(text: str) -> dict[str, str]:
    meta: dict[str, str] = {}
    in_ws_pkg = False
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("["):
            in_ws_pkg = line == "[workspace.package]"
            continue
        if in_ws_pkg:
            m = re.match(r'^([A-Za-z0-9_-]+)\s*=\s*"([^"]*)"', line)
            if m:
                meta[m.group(1)] = m.group(2)
    return meta


def _parse_cargo_lock_fallback(text: str) -> list[dict[str, Any]]:
    packages: list[dict[str, Any]] = []
    current: dict[str, Any] | None = None
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line == "[[package]]":
            if current is not None:
                packages.append(current)
            current = {}
            continue
        if current is None:
            continue
        m = re.match(r'^([A-Za-z0-9_-]+)\s*=\s*"([^"]*)"', line)
        if m:
            current[m.group(1)] = m.group(2)
    if current is not None:
        packages.append(current)
    return packages


def load_workspace_metadata(cargo_toml_path: pathlib.Path) -> dict[str, str]:
    parsed = _parse_toml_file(cargo_toml_path)
    if parsed is not None:
        ws_pkg = parsed.get("workspace", {}).get("package", {})
        return {
            "version": str(ws_pkg.get("version", "")),
            "license": str(ws_pkg.get("license", "")),
            "repository": str(ws_pkg.get("repository", "")),
            "homepage": str(ws_pkg.get("homepage", "")),
        }
    return _parse_cargo_toml_fallback(cargo_toml_path.read_text(encoding="utf-8"))


def load_locked_packages(cargo_lock_path: pathlib.Path) -> list[dict[str, Any]]:
    parsed = _parse_toml_file(cargo_lock_path)
    if parsed is not None:
        pkgs = parsed.get("package", [])
        return [p for p in pkgs if isinstance(p, dict)]
    return _parse_cargo_lock_fallback(cargo_lock_path.read_text(encoding="utf-8"))


BUILD_ONLY_CRATES = frozenset({
    "aho-corasick",
    "autocfg",
    "bindgen",
    "cc",
    "cexpr",
    "clang-sys",
    "find-msvc-tools",
    "glob",
    "lazy_static",
    "lazycell",
    "libloading",
    "minimal-lexical",
    "nom",
    "peeking_take_while",
    "pkg-config",
    "prettyplease",
    "regex",
    "regex-automata",
    "regex-syntax",
    "rustc-hash",
    "rustc_version",
    "semver",
    "shlex",
    "sqlite-wasm-rs",
    "vcpkg",
    "version_check",
    "wasi",
})

WORKSPACE_CRATES = frozenset({
    "evitern-core",
    "evitern-runtime",
    "evitern-cli",
})


def build_sbom(
    tag: str,
    ws_meta: dict[str, str],
    packages: list[dict[str, Any]],
) -> dict[str, Any]:
    version = tag.lstrip("v") if tag else ws_meta.get("version", "0.0.0")
    timestamp = (
        datetime.datetime.now(datetime.timezone.utc)
        .replace(microsecond=0)
        .isoformat()
        .replace("+00:00", "Z")
    )

    root_component: dict[str, Any] = {
        "type": "application",
        "bom-ref": f"pkg:cargo/aevitern@{version}",
        "name": "aevitern",
        "version": version,
        "purl": f"pkg:cargo/aevitern@{version}",
    }
    if ws_meta.get("license"):
        root_component["licenses"] = [{"license": {"id": ws_meta["license"]}}]
    if ws_meta.get("repository"):
        root_component["externalReferences"] = [
            {"type": "vcs", "url": ws_meta["repository"]}
        ]

    components: list[dict[str, Any]] = []
    for pkg in packages:
        name = pkg.get("name")
        pkg_version = pkg.get("version")
        if not name or not pkg_version or name in WORKSPACE_CRATES:
            continue
        purl = f"pkg:cargo/{name}@{pkg_version}"
        scope = "excluded" if name in BUILD_ONLY_CRATES else "required"
        comp: dict[str, Any] = {
            "type": "library",
            "bom-ref": purl,
            "name": name,
            "version": pkg_version,
            "purl": purl,
            "scope": scope,
        }
        checksum = pkg.get("checksum")
        if isinstance(checksum, str) and checksum:
            comp["hashes"] = [{"alg": "SHA-256", "content": checksum}]
        components.append(comp)

    return {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "serialNumber": f"urn:uuid:{uuid.uuid4()}",
        "version": 1,
        "metadata": {
            "timestamp": timestamp,
            "tools": [
                {
                    "vendor": "aevitern",
                    "name": "gen_sbom.py",
                    "version": "1.0.0",
                }
            ],
            "component": root_component,
        },
        "components": components,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Generate a CycloneDX 1.5 JSON SBOM from Cargo.lock and Cargo.toml."
    )
    parser.add_argument("--tag", required=True, help="Release tag (e.g. v0.5.0)")
    parser.add_argument("--out", required=True, help="Output JSON file path")
    parser.add_argument(
        "--root",
        default=str(pathlib.Path(__file__).resolve().parent.parent),
        help="Workspace root containing Cargo.toml and Cargo.lock",
    )
    args = parser.parse_args(argv)

    root = pathlib.Path(args.root).resolve()
    cargo_toml = root / "Cargo.toml"
    cargo_lock = root / "Cargo.lock"
    if not cargo_toml.is_file():
        print(f"ERROR: Cargo.toml not found at {cargo_toml}", file=sys.stderr)
        return 1
    if not cargo_lock.is_file():
        print(f"ERROR: Cargo.lock not found at {cargo_lock}", file=sys.stderr)
        return 1

    ws_meta = load_workspace_metadata(cargo_toml)
    packages = load_locked_packages(cargo_lock)
    sbom = build_sbom(args.tag, ws_meta, packages)

    out_path = pathlib.Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(sbom, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote CycloneDX 1.5 SBOM with {len(sbom['components'])} components to {out_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
