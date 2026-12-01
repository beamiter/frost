#!/usr/bin/env python3
"""Create an isolated, source-identical Smithay lib-test workspace; never edit vendor."""

import argparse
import json
from pathlib import Path
import subprocess
import sys

from isolated_cargo import run_cargo
from provider_test_workspace import create_smithay_workspace


def features(data):
    packages = {p["id"]: (p["name"], p["version"]) for p in data["packages"]}
    return {packages[n["id"]]: sorted(n["features"]) for n in data["resolve"]["nodes"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    root = args.root.resolve(strict=True)
    subprocess.run([sys.executable, str(root / "scripts/verify-provider-sources.py")], check=True)
    report = create_smithay_workspace(
        root, args.output, root / "scripts/provider-acceptance/smithay-tests.lock"
    )
    output = args.output.resolve()

    # Check actual provider-specific feature resolution, not merely declarations.
    # Other host-only consumers may legitimately add features to shared libc/rustix.
    host = next(
        line.split(": ", 1)[1]
        for line in subprocess.check_output(["rustc", "-vV"], text=True).splitlines()
        if line.startswith("host: ")
    )

    def metadata(manifest):
        return json.loads(
            run_cargo(
                manifest,
                ["metadata", "--locked", "--filter-platform", host, "--format-version", "1"],
                stdout=subprocess.PIPE,
                check=True,
                text=True,
            ).stdout
        )

    isolated = features(metadata(output / "Cargo.toml"))
    production = features(metadata(root / "scripts/provider-acceptance/Cargo.toml"))
    keys = [
        ("smithay-clipboard", "0.7.3"),
        ("smithay-client-toolkit", "0.20.0"),
        ("wayland-client", "0.31.15"),
        ("wayland-backend", "0.3.17"),
    ]
    for key in keys:
        if key not in isolated or key not in production:
            raise ValueError(f"required provider missing from resolved graph: {key}")
        if isolated[key] != production[key]:
            raise ValueError(
                f"provider feature drift: {key}; isolated={isolated[key]}; host={production[key]}"
            )
    report["matched_provider_features"] = [
        {"package": name, "version": version, "features": isolated[(name, version)]}
        for name, version in keys
    ]
    report["shared_dependency_feature_differences"] = [
        {"package": key[0], "version": key[1], "isolated": value, "host": production.get(key)}
        for key, value in isolated.items()
        if value != production.get(key)
    ]
    (output / "source-identity.json").write_text(json.dumps(report, indent=2) + "\n")
    print(
        json.dumps(
            {
                "status": "pass",
                "workspace": str(output),
                "source_files_verified": len(report["files"]),
                "normal_manifest_semantics": "unchanged",
            }
        )
    )


if __name__ == "__main__":
    main()
