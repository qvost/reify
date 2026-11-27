#!/usr/bin/env python3
"""Build and verify release archives. Requires Python 3.11+ and Git."""

import argparse
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
TARGETS = json.loads((ROOT / "packaging/targets.json").read_text(encoding="utf-8"))
MAX_BINARY = 256 * 1024 * 1024
MAX_ARCHIVE = 256 * 1024 * 1024
DOCS = ("README.md", "LICENSE-MIT", "LICENSE-APACHE")
SEMVER = re.compile(
    r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-(?:[0-9A-Za-z-]+\.)*[0-9A-Za-z-]+)?\Z"
)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def run(*command):
    return subprocess.check_output(
        command, cwd=ROOT, text=True, encoding="utf-8"
    ).strip()


def version():
    with (ROOT / "Cargo.toml").open("rb") as source:
        value = tomllib.load(source)["workspace"]["package"]["version"]
    require(
        SEMVER.fullmatch(value),
        "workspace version must be a release SemVer without build metadata",
    )
    if "-" in value:
        require(
            all(
                not (part.isdigit() and len(part) > 1 and part[0] == "0")
                for part in value.split("-", 1)[1].split(".")
            ),
            "numeric prerelease identifiers cannot have leading zeroes",
        )
    return value


def plan(tag=""):
    value = version()
    if tag:
        require(tag == f"v{value}", f"release tag must equal v{value}, got {tag!r}")
    return {"version": value, "matrix": {"include": TARGETS}}


def target_info(target):
    matches = [item for item in TARGETS if item["target"] == target]
    require(len(matches) == 1, f"unsupported release target: {target}")
    return matches[0]


def stem(target):
    target_info(target)
    return f"reify-{version()}-{target}"


def binary_name(target):
    return "reify.exe" if target_info(target)["os"] == "windows" else "reify"


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def json_bytes(value):
    return (json.dumps(value, sort_keys=True, indent=2) + "\n").encode()


def bounded_file(path, limit=MAX_ARCHIVE):
    require(
        path.is_file() and not path.is_symlink(), f"expected a regular file: {path}"
    )
    require(0 < path.stat().st_size <= limit, f"file size outside 1..{limit}: {path}")
    with path.open("rb") as source:
        data = source.read(limit + 1)
    require(len(data) <= limit, f"file grew past the size limit: {path}")
    return data


def binary_identity(data, target):
    """Check executable architecture, Linux dynamic dependencies, and Windows CRT."""
    config = target_info(target)

    def unpack(format_, offset):
        require(
            0 <= offset <= len(data) - struct.calcsize(format_),
            "truncated executable header",
        )
        return struct.unpack_from(format_, data, offset)

    if config["os"] == "linux":
        require(
            data[:6] == b"\x7fELF\x02\x01",
            "expected a 64-bit little-endian ELF executable",
        )
        kind, machine = unpack("<HH", 16)
        require(kind in (2, 3), "ELF must be an executable or static PIE")
        require(
            machine == (183 if target.startswith("aarch64") else 62),
            "ELF architecture does not match target",
        )
        (phoff,) = unpack("<Q", 32)
        phsize, phcount = unpack("<HH", 54)
        require(phsize == 56 and 0 < phcount < 1024, "invalid ELF program header table")
        for index in range(phcount):
            entry = unpack("<IIQQQQQQ", phoff + index * phsize)
            require(entry[0] != 3, "Linux release binary has a dynamic interpreter")
            if entry[0] == 2:
                offset, size = entry[2], entry[5]
                require(
                    size % 16 == 0 and size <= len(data), "invalid ELF dynamic table"
                )
                for position in range(offset, offset + size, 16):
                    tag, _ = unpack("<QQ", position)
                    require(
                        tag != 1,
                        "Linux release binary has a dynamic library dependency",
                    )
        return
    if config["os"] == "macos":
        require(
            data[:4] == b"\xcf\xfa\xed\xfe",
            "expected a single-architecture 64-bit Mach-O executable",
        )
        cpu, _, kind, ncommands, command_size = unpack("<IIIII", 4)
        require(
            cpu == (0x100000C if target.startswith("aarch64") else 0x1000007),
            "Mach-O architecture does not match target",
        )
        require(kind == 2 and ncommands < 4096, "invalid Mach-O executable")
        position, end = 32, 32 + command_size
        require(end <= len(data), "truncated Mach-O load commands")
        for _ in range(ncommands):
            command, size = unpack("<II", position)
            require(size >= 8 and position + size <= end, "invalid Mach-O load command")
            if command in (0xC, 0x80000018, 0x8000001F, 0x20, 0x80000023):
                (name_offset,) = unpack("<I", position + 8)
                require(24 <= name_offset < size, "invalid Mach-O library name")
                name = data[position + name_offset : position + size].split(b"\0", 1)[0]
                require(
                    name.startswith((b"/usr/lib/", b"/System/Library/")),
                    "macOS release depends on a non-system library",
                )
            position += size
        require(position == end, "Mach-O load command size mismatch")
        return
    require(data[:2] == b"MZ", "expected a Windows PE executable")
    (offset,) = unpack("<I", 0x3C)
    require(data[offset : offset + 4] == b"PE\0\0", "invalid PE signature")
    machine, sections = unpack("<HH", offset + 4)
    optional_size, flags = unpack("<HH", offset + 20)
    require(
        machine == 0x8664 and flags & 2 and not flags & 0x2000,
        "expected an x86-64 PE executable, not a DLL",
    )
    optional = offset + 24
    (magic,) = unpack("<H", optional)
    require(magic == 0x20B and optional_size >= 128, "invalid PE32+ optional header")
    import_rva, import_size = unpack("<II", optional + 120)
    require(0 < sections < 1024, "invalid PE section count")
    table = []
    for index in range(sections):
        entry = unpack("<8sIIIIIIHHI", optional + optional_size + index * 40)
        table.append((entry[2], entry[3], entry[4]))

    def raw_address(rva):
        for address, size, raw in table:
            if address <= rva < address + size:
                result = raw + rva - address
                require(result < len(data), "PE RVA exceeds file size")
                return result
        raise ValueError("PE import RVA is outside the file-backed sections")

    require(
        import_rva and 20 <= import_size <= len(data),
        "PE import table missing or invalid",
    )
    for index in range(min(import_size // 20, 4096)):
        entry = unpack("<IIIII", raw_address(import_rva + index * 20))
        if not any(entry):
            return
        name = raw_address(entry[3])
        end = data.find(b"\0", name, min(name + 256, len(data)))
        require(end > name, "unterminated PE import name")
        name = data[name:end].lower()
        require(
            not name.startswith(
                (b"vcruntime", b"msvcp", b"msvcr", b"ucrtbase", b"api-ms-win-crt-")
            ),
            "Windows release depends on a dynamic C runtime",
        )
    raise ValueError("PE import table has no terminator")


def archive_bytes(target, files, epoch):
    name = stem(target)
    output = io.BytesIO()
    if target_info(target)["archive"] == "zip":
        with zipfile.ZipFile(
            output, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9
        ) as archive:
            for filename, data in sorted(files.items()):
                entry = zipfile.ZipInfo(f"{name}/{filename}", (1980, 1, 1, 0, 0, 0))
                entry.create_system = 3
                entry.external_attr = (
                    0o100755 if filename == binary_name(target) else 0o100644
                ) << 16
                entry.compress_type = zipfile.ZIP_DEFLATED
                archive.writestr(entry, data)
    else:
        with gzip.GzipFile(
            fileobj=output, mode="wb", filename="", mtime=0
        ) as compressed:
            with tarfile.open(
                fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT
            ) as archive:
                for filename, data in sorted(files.items()):
                    entry = tarfile.TarInfo(f"{name}/{filename}")
                    entry.size = len(data)
                    entry.mode = 0o755 if filename == binary_name(target) else 0o644
                    entry.mtime = epoch
                    archive.addfile(entry, io.BytesIO(data))
    return output.getvalue()


def write_new(path, data):
    with path.open("xb") as output:
        output.write(data)


def package(target, output_dir, binary=None):
    config = target_info(target)
    data = bounded_file(
        binary or ROOT / "target" / target / "release" / binary_name(target), MAX_BINARY
    )
    binary_identity(data, target)
    metadata = {
        "schema_version": 1,
        "version": version(),
        "target": target,
        "linkage": config["linkage"],
        "source_commit": run("git", "rev-parse", "HEAD"),
        "source_dirty": bool(run("git", "status", "--porcelain")),
        "cargo_lock_sha256": sha256((ROOT / "Cargo.lock").read_bytes()),
        "rustc": run("rustc", "--version"),
        "binary": {
            "name": binary_name(target),
            "sha256": sha256(data),
            "size": len(data),
        },
    }
    files = {name: (ROOT / name).read_bytes() for name in DOCS}
    files.update({binary_name(target): data, "release.json": json_bytes(metadata)})
    archive_name = f"{stem(target)}.{config['archive']}"
    archive = archive_bytes(
        target, files, int(run("git", "show", "-s", "--format=%ct", "HEAD"))
    )
    require(len(archive) <= MAX_ARCHIVE, "release archive exceeds size limit")
    record = {
        **metadata,
        "archive": {
            "name": archive_name,
            "sha256": sha256(archive),
            "size": len(archive),
        },
    }
    output_dir.mkdir(parents=True, exist_ok=True)
    manifest_path = output_dir / f"{stem(target)}.json"
    require(
        not (output_dir / archive_name).exists() and not manifest_path.exists(),
        "release outputs already exist; use a fresh directory",
    )
    write_new(output_dir / archive_name, archive)
    write_new(manifest_path, json_bytes(record))
    return record


def verify_package(target, output_dir):
    config = target_info(target)
    manifest_path = output_dir / f"{stem(target)}.json"
    manifest = json.loads(bounded_file(manifest_path, 64 * 1024))
    require(
        manifest["schema_version"] == 1
        and manifest["version"] == version()
        and manifest["target"] == target,
        "release metadata identity mismatch",
    )
    require(manifest["linkage"] == config["linkage"], "release linkage mismatch")
    archive_name = f"{stem(target)}.{config['archive']}"
    require(manifest["archive"]["name"] == archive_name, "archive filename mismatch")
    data = bounded_file(output_dir / archive_name)
    require(
        sha256(data) == manifest["archive"]["sha256"]
        and len(data) == manifest["archive"]["size"],
        "archive checksum or size mismatch",
    )
    expected = {
        f"{stem(target)}/{name}"
        for name in (*DOCS, "release.json", binary_name(target))
    }
    files = {}

    def add(name, size, stream):
        require(
            name in expected and name not in files,
            "unexpected or duplicate archive member",
        )
        require(
            0 < size <= MAX_BINARY
            and sum(map(len, files.values())) + size <= MAX_BINARY + 1024 * 1024,
            "unpacked archive exceeds size limit",
        )
        contents = stream.read(size + 1)
        require(len(contents) == size, "truncated archive member")
        files[name] = contents

    if config["archive"] == "zip":
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            for member in archive.infolist():
                mode = member.external_attr >> 16
                require(
                    mode & 0o170000 == 0o100000, "ZIP member must be a regular file"
                )
                with archive.open(member) as stream:
                    add(member.filename, member.file_size, stream)
    else:
        # Bound decompression before tarfile can allocate extended-header data.
        with gzip.GzipFile(fileobj=io.BytesIO(data), mode="rb") as compressed:
            unpacked = compressed.read(MAX_BINARY + 2 * 1024 * 1024 + 1)
        require(
            len(unpacked) <= MAX_BINARY + 2 * 1024 * 1024,
            "decompressed tar exceeds size limit",
        )
        with tarfile.open(fileobj=io.BytesIO(unpacked), mode="r:") as archive:
            for member in archive:
                require(member.isfile(), "tar member must be a regular file")
                if member.name.endswith("/reify"):
                    require(
                        member.mode & 0o111, "tar executable has no execute permission"
                    )
                with archive.extractfile(member) as stream:
                    add(member.name, member.size, stream)
    require(set(files) == expected, "release archive is incomplete")
    files = {name.split("/", 1)[1]: value for name, value in files.items()}
    metadata = {key: value for key, value in manifest.items() if key != "archive"}
    require(
        json.loads(files["release.json"]) == metadata,
        "archive and external provenance differ",
    )
    binary = files[binary_name(target)]
    require(
        manifest["binary"]
        == {"name": binary_name(target), "sha256": sha256(binary), "size": len(binary)},
        "binary checksum or size mismatch",
    )
    binary_identity(binary, target)
    return manifest, files


def smoke(target, output_dir):
    from smoke_release import smoke as smoke_binary

    manifest, files = verify_package(target, output_dir)
    with tempfile.TemporaryDirectory(prefix="reify-extracted-release-") as directory:
        binary = Path(directory) / binary_name(target)
        binary.write_bytes(files[binary_name(target)])
        binary.chmod(0o755)
        result = smoke_binary(binary, manifest["version"])
    return {"target": target, **result}


def assemble(output_dir):
    manifests = [verify_package(config["target"], output_dir)[0] for config in TARGETS]
    commit = run("git", "rev-parse", "HEAD")
    lock = sha256((ROOT / "Cargo.lock").read_bytes())
    with (ROOT / "rust-toolchain.toml").open("rb") as source:
        toolchain = tomllib.load(source)["toolchain"]["channel"]
    for manifest in manifests:
        require(
            manifest["source_commit"] == commit,
            "artifact was built from a different commit",
        )
        require(
            manifest["source_dirty"] is False,
            "refusing a release built from a dirty checkout",
        )
        require(
            manifest["cargo_lock_sha256"] == lock,
            "artifact lockfile differs from the checkout",
        )
        require(
            manifest["rustc"].startswith(f"rustc {toolchain} "),
            "artifact Rust toolchain does not match the pin",
        )
    formula = (
        (ROOT / "packaging/homebrew/reify.rb.in")
        .read_text(encoding="utf-8")
        .replace("@VERSION@", version())
    )
    for manifest in manifests:
        key = "@SHA256_" + manifest["target"].upper().replace("-", "_") + "@"
        formula = formula.replace(key, manifest["archive"]["sha256"])
    require(
        not re.search(r"@[A-Z0-9_]+@", formula), "unresolved Homebrew template token"
    )
    names = set()
    for manifest in manifests:
        names.update((manifest["archive"]["name"], f"{stem(manifest['target'])}.json"))
    require(
        {path.name for path in output_dir.iterdir()} == names,
        "release directory contains unexpected or stale files",
    )
    write_new(output_dir / "reify.rb", formula.encode())
    names.add("reify.rb")
    checksums = "".join(
        f"{sha256(bounded_file(output_dir / name))}  {name}\n" for name in sorted(names)
    )
    write_new(output_dir / "SHA256SUMS", checksums.encode())
    return {
        "version": version(),
        "source_commit": commit,
        "targets": len(manifests),
        "assets": len(names) + 1,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)
    subparsers.add_parser("plan")
    for name in ("package", "smoke", "assemble"):
        subparser = subparsers.add_parser(name)
        subparser.add_argument("--output-dir", type=Path, required=True)
        if name != "assemble":
            subparser.add_argument(
                "--target",
                required=True,
                choices=[target["target"] for target in TARGETS],
            )
        if name == "package":
            subparser.add_argument("--binary", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "plan":
            for key, value in plan(os.environ.get("RELEASE_TAG", "")).items():
                print(
                    f"{key}={json.dumps(value, separators=(',', ':')) if isinstance(value, dict) else value}"
                )
            return
        if args.command == "package":
            result = package(args.target, args.output_dir, args.binary)
        elif args.command == "smoke":
            result = smoke(args.target, args.output_dir)
        else:
            result = assemble(args.output_dir)
        print(json.dumps(result, sort_keys=True))
    except (
        ValueError,
        OSError,
        KeyError,
        TypeError,
        struct.error,
        subprocess.SubprocessError,
        tarfile.TarError,
        zipfile.BadZipFile,
    ) as error:
        print(f"reify distribution: {error}", file=sys.stderr)
        raise SystemExit(1) from error


if __name__ == "__main__":
    main()
