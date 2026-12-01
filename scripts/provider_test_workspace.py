"""Prepare the reviewed Smithay test workspace without invoking Cargo."""

import hashlib
import json
from pathlib import Path
import re
import shutil
import tomllib


def create_smithay_workspace(root: Path, output: Path, lock: Path) -> dict:
    """Copy reviewed provider sources and a supplied lock into a fresh workspace.

    The caller verifies the production inputs before preparation and checks the
    resolved graph afterward. This function only removes the exact reviewed
    example-only dev-dependency; it neither resolves nor updates dependencies.
    """
    root = root.resolve(strict=True)
    if output.exists() or output.is_symlink():
        raise ValueError("refuse to overwrite an existing workspace")
    output = output.resolve()
    if output.is_relative_to(root):
        raise ValueError("test workspace must be outside the checkout")
    if output.exists():
        raise ValueError("refuse to overwrite an existing workspace")
    lock = lock.resolve(strict=True)
    lock_bytes = lock.read_bytes()
    source = root / "vendor/smithay-clipboard"
    original_bytes = (source / "Cargo.toml").read_bytes()
    original = original_bytes.decode("utf-8")
    before = tomllib.loads(original)
    expected_dev = {
        "sctk": {
            "version": "0.20.0",
            "features": ["calloop", "xkbcommon"],
            "default-features": False,
            "package": "smithay-client-toolkit",
        }
    }
    if before.get("dev-dependencies") != expected_dev:
        raise ValueError("upstream dev-dependency contract changed")
    # Retain all normal dependencies, package metadata, features and test bodies.
    modified, count = re.subn(
        r"(?ms)^\[dev-dependencies\.sctk\]\n.*?(?=^\[|\Z)", "", original
    )
    if count != 1:
        raise ValueError("expected exactly one example-only sctk dev-dependency section")
    expected = dict(before)
    del expected["dev-dependencies"]
    if tomllib.loads(modified) != expected:
        raise ValueError("normal manifest semantics changed during test preparation")
    modified_bytes = modified.encode("utf-8")

    output.mkdir(parents=True)
    copied_source = output / "smithay-clipboard"
    shutil.copytree(source, copied_source)
    (copied_source / "Cargo.toml").write_bytes(modified_bytes)
    # JSON strings are valid TOML basic strings, including absolute paths.
    (output / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["smithay-clipboard"]\nresolver = "2"\n\n'
        "[patch.crates-io]\nwayland-client = { path = "
        + json.dumps(str(root / "vendor/wayland-client"))
        + " }\n",
        encoding="utf-8",
    )
    (output / "Cargo.lock").write_bytes(lock_bytes)
    files = []
    for path in sorted(source.rglob("*")):
        if not path.is_file():
            continue
        relative = path.relative_to(source)
        if relative == Path("Cargo.toml"):
            continue
        data = path.read_bytes()
        if (copied_source / relative).read_bytes() != data:
            raise ValueError(f"copied provider source differs: {relative}")
        files.append({"path": str(relative), "sha256": hashlib.sha256(data).hexdigest()})
    return {
        "status": "pass",
        "files": files,
        "original_manifest_sha256": hashlib.sha256(original_bytes).hexdigest(),
        "test_manifest_sha256": hashlib.sha256(modified_bytes).hexdigest(),
        "omitted_example_only_dev_dependencies": expected_dev,
        "normal_manifest_semantics": "unchanged",
        "lock_sha256": hashlib.sha256(lock_bytes).hexdigest(),
    }
