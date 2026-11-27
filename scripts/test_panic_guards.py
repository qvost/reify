#!/usr/bin/env python3
"""Compile negative probes against each workspace library's actual panic guard."""

import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PROBES = {
    "unwrap_used": "value.unwrap()",
    "expect_used": 'value.expect("guard probe")',
    "panic": 'panic!("guard probe")',
    "todo": "todo!()",
    "unimplemented": "unimplemented!()",
    "unreachable": "unreachable!()",
}
LIBRARY_KINDS = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"}


def main():
    driver = shutil.which("clippy-driver")
    if driver is None:
        raise RuntimeError("clippy-driver is required; install the pinned Clippy component")
    metadata = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--no-deps", "--locked", "--format-version=1"],
            cwd=ROOT,
            text=True,
            encoding="utf-8",
        )
    )
    libraries = [
        (package["name"], Path(target["src_path"]))
        for package in metadata["packages"]
        if package["id"] in metadata["workspace_members"]
        for target in package["targets"]
        if LIBRARY_KINDS.intersection(target["kind"])
    ]
    if not libraries:
        raise RuntimeError("no workspace libraries discovered")
    with tempfile.TemporaryDirectory(prefix="reify-panic-guards-") as directory:
        source = Path(directory) / "probe.rs"
        output = Path(directory) / "probe.rmeta"
        for name, path in libraries:
            guards = [
                attribute
                for attribute in re.findall(
                    r"#!\[.*?\]", path.read_text(encoding="utf-8"), re.DOTALL
                )
                if all("clippy::" + lint in attribute for lint in PROBES)
            ]
            if len(guards) != 1:
                raise RuntimeError(f"{name}: expected one production panic guard in {path}")
            probes = {**PROBES, "control": "value.unwrap_or(false)"}
            for lint, expression in probes.items():
                source.write_text(
                    guards[0]
                    + "\npub fn probe(value: Option<bool>) -> bool { "
                    + expression
                    + " }\n",
                    encoding="utf-8",
                )
                result = subprocess.run(
                    [
                        driver,
                        str(source),
                        "--crate-type=lib",
                        "--edition=2024",
                        "--emit=metadata",
                        "--error-format=json",
                        "-o",
                        str(output),
                    ],
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    check=False,
                )
                diagnostics = [
                    json.loads(line)
                    for line in result.stderr.splitlines()
                    if line.startswith("{")
                ]
                errors = {
                    item["code"]["code"]
                    for item in diagnostics
                    if item.get("code") and item.get("level") == "error"
                }
                if lint == "control":
                    valid = result.returncode == 0
                else:
                    valid = result.returncode != 0 and "clippy::" + lint in errors
                if not valid:
                    raise RuntimeError(f"{name}: {lint} guard probe failed\n{result.stderr}")
    print(
        f"Verified {len(libraries)} library guards: "
        f"{len(libraries) * len(PROBES)} rejected panic probes and "
        f"{len(libraries)} accepted controls"
    )


if __name__ == "__main__":
    main()
