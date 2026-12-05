#!/usr/bin/env python3
"""Build and verify release archives. Requires Python 3.11+ and Git."""

import argparse
from email.parser import BytesParser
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
BINDING_TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
)
MAX_BINARY = 256 * 1024 * 1024
MAX_ARCHIVE = 256 * 1024 * 1024
DOCS = ("README.md", "LICENSE-MIT", "LICENSE-APACHE")
CHECKSUM_NAME = "SHA256SUMS"
MAX_BINDING_METADATA = 64 * 1024
MAX_BINDING_UNPACKED = 256 * 1024 * 1024
MAX_BINDING_MEMBERS = 10_000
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


def wheel_target(platform_tag):
    if platform_tag.endswith("_x86_64"):
        if platform_tag.startswith(("manylinux", "musllinux", "linux_")):
            return "x86_64-unknown-linux-gnu"
        if platform_tag.startswith("macosx_"):
            return "x86_64-apple-darwin"
    if platform_tag.endswith("_aarch64") and platform_tag.startswith(
        ("manylinux", "musllinux", "linux_")
    ):
        return "aarch64-unknown-linux-gnu"
    if platform_tag.endswith("_arm64") and platform_tag.startswith("macosx_"):
        return "aarch64-apple-darwin"
    if platform_tag == "win_amd64":
        return "x86_64-pc-windows-msvc"
    raise ValueError(f"unsupported Python wheel platform tag: {platform_tag}")


def wheel_metadata(data):
    try:
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            members = archive.infolist()
            require(len(members) <= MAX_BINDING_MEMBERS, "Python wheel has too many members")
            names = [member.filename for member in members]
            require(len(names) == len(set(names)), "duplicate Python wheel member")
            metadata_members = [member for member in members if member.filename.endswith(".dist-info/METADATA")]
            wheel_members = [member for member in members if member.filename.endswith(".dist-info/WHEEL")]
            require(len(metadata_members) == len(wheel_members) == 1, "invalid Python wheel metadata")

            def read_metadata(member):
                require(member.file_size <= MAX_BINDING_METADATA, "Python wheel metadata exceeds size limit")
                with archive.open(member) as source:
                    contents = source.read(MAX_BINDING_METADATA + 1)
                require(len(contents) == member.file_size, "truncated Python wheel metadata")
                return contents

            metadata = BytesParser().parsebytes(read_metadata(metadata_members[0]))
            wheel_text = read_metadata(wheel_members[0]).decode("utf-8")
    except (OSError, zipfile.BadZipFile, UnicodeDecodeError) as error:
        raise ValueError("invalid Python wheel archive") from error
    tags = {
        line.partition(":")[2].strip()
        for line in wheel_text.splitlines()
        if line.startswith("Tag:")
    }
    require(tags, "Python wheel has no compatibility tags")
    return metadata, tags


def verify_wheel_identity(filename, target, metadata, tags):
    distribution = re.sub(r"[-_.]+", "_", metadata.get("Name", "")).lower()
    require(
        distribution == "shaligram_reify" and metadata.get("Version") == version(),
        "Python wheel package identity mismatch",
    )
    filename_parts = filename[:-4].split("-")
    require(filename.endswith(".whl") and len(filename_parts) >= 5, "invalid Python wheel filename")
    filename_distribution = re.sub(r"[-_.]+", "_", filename_parts[0]).lower()
    require(
        filename_distribution == distribution and filename_parts[1] == version(),
        "Python wheel filename package identity mismatch",
    )
    python_tags, abi_tags, platform_tags = (part.split(".") for part in filename_parts[-3:])
    filename_tags = {
        f"{python_tag}-{abi_tag}-{platform_tag}"
        for python_tag in python_tags
        for abi_tag in abi_tags
        for platform_tag in platform_tags
    }
    require(
        filename_tags == tags
        and all(python_tag == "cp310" for python_tag in python_tags)
        and set(abi_tags) == {"abi3"},
        "Python wheel filename tags do not match its metadata",
    )
    filename_targets = {wheel_target(platform) for platform in platform_tags}
    require(filename_targets == {target}, "Python wheel target mismatch")


def verify_wheel(path, target):
    data = bounded_file(path)
    metadata, tags = wheel_metadata(data)
    verify_wheel_identity(path.name, target, metadata, tags)
    if target.endswith("-apple-darwin"):
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            extensions = [
                member for member in archive.infolist()
                if member.filename.startswith("reify/_native.")
                and member.filename.endswith(".so")
            ]
            require(len(extensions) == 1, "expected one compiled Python extension")
            extension = extensions[0]
            require(0 < extension.file_size <= MAX_BINARY, "invalid Python extension size")
            with archive.open(extension) as source:
                binary = source.read(MAX_BINARY + 1)
            require(len(binary) == extension.file_size, "truncated Python extension")
            macos_binding_identity(binary, target)
    return data


def macos_binding_identity(data, target):
    """Check the compiled library itself rather than trusting archive names or tags."""
    require(
        len(data) >= 32 and data[:4] == b"\xcf\xfa\xed\xfe",
        "expected a single-architecture 64-bit Mach-O binding",
    )
    cpu, _, kind = struct.unpack_from("<III", data, 4)
    require(
        cpu == (0x100000C if target.startswith("aarch64") else 0x1000007),
        "Mach-O binding architecture does not match target",
    )
    require(kind == 6, "expected a Mach-O dynamic library binding")


def verify_node_package(path, target):
    data = bounded_file(path)
    try:
        with gzip.GzipFile(fileobj=io.BytesIO(data), mode="rb") as compressed:
            unpacked = compressed.read(MAX_BINDING_UNPACKED + 1)
        require(len(unpacked) <= MAX_BINDING_UNPACKED, "Node package exceeds unpacked size limit")
        with tarfile.open(fileobj=io.BytesIO(unpacked), mode="r:") as archive:
            members = []
            names = set()
            for member in archive:
                require(len(members) < MAX_BINDING_MEMBERS, "Node package has too many members")
                require(
                    member.name not in ("", ".")
                    and member.name not in names
                    and not member.name.startswith("/")
                    and ".." not in Path(member.name).parts
                    and (member.isfile() or member.isdir()),
                    "Node package contains an unsafe member",
                )
                members.append(member)
                names.add(member.name)
            package_files = [member for member in members if member.name == "package/package.json"]
            addons = [member for member in members if member.name == "package/reify.node"]
            require(
                len(package_files) == len(addons) == 1
                and package_files[0].isfile()
                and addons[0].isfile()
                and 0 < addons[0].size <= MAX_BINARY
                and package_files[0].size <= MAX_BINDING_METADATA,
                "Node tarball is incomplete or has duplicate package files",
            )
            with archive.extractfile(package_files[0]) as package_stream:
                package = json.loads(package_stream.read(MAX_BINDING_METADATA + 1))
            if target.endswith("-apple-darwin"):
                with archive.extractfile(addons[0]) as addon_stream:
                    binary = addon_stream.read(MAX_BINARY + 1)
                require(len(binary) == addons[0].size, "truncated Node addon")
                macos_binding_identity(binary, target)
    except (OSError, tarfile.TarError, json.JSONDecodeError, UnicodeDecodeError) as error:
        raise ValueError("invalid Node package tarball") from error
    require(
        isinstance(package, dict)
        and package.get("name") == "@shaligram/reify"
        and package.get("version") == version(),
        "Node package identity mismatch",
    )
    expected = f"reify-node-{version()}-{target}.tgz"
    require(path.name == expected, "Node package target or filename mismatch")
    return data


def binding_artifacts(target, output_dir):
    wheels = [path for path in output_dir.glob("*.whl") if path.is_file()]
    matching = []
    for path in wheels:
        data = bounded_file(path)
        metadata, tags = wheel_metadata(data)
        if all(wheel_target(tag.rsplit("-", 1)[-1]) == target for tag in tags):
            verify_wheel_identity(path.name, target, metadata, tags)
            matching.append(path)
    require(len(matching) == 1, f"expected one Python wheel for {target}")
    wheel = matching[0]
    verify_wheel(wheel, target)
    node = output_dir / f"reify-node-{version()}-{target}.tgz"
    verify_node_package(node, target)
    return (
        {"kind": "python-wheel", "name": wheel.name},
        {"kind": "node-package", "name": node.name},
    )


def binding_manifest_path(target, output_dir):
    require(target in BINDING_TARGETS, f"unsupported binding target: {target}")
    return output_dir / f"binding-build-{target}.json"


def record_binding_manifest(target, output_dir):
    artifacts = binding_artifacts(target, output_dir)
    records = []
    for artifact in artifacts:
        path = output_dir / artifact["name"]
        data = bounded_file(path)
        records.append({**artifact, "size": len(data), "sha256": sha256(data)})
    record = {
        "schema_version": 1,
        "version": version(),
        "target": target,
        "source_commit": run("git", "rev-parse", "HEAD"),
        "source_dirty": bool(run("git", "status", "--porcelain")),
        "cargo_lock_sha256": sha256((ROOT / "Cargo.lock").read_bytes()),
        "rustc": run("rustc", "--version"),
        "artifacts": records,
    }
    write_new(binding_manifest_path(target, output_dir), json_bytes(record))
    return record


def verify_binding_manifest(target, output_dir):
    manifest = json.loads(bounded_file(binding_manifest_path(target, output_dir), 64 * 1024))
    require(
        manifest.get("schema_version") == 1
        and manifest.get("version") == version()
        and manifest.get("target") == target,
        "binding manifest identity mismatch",
    )
    require(manifest.get("source_commit") == run("git", "rev-parse", "HEAD"), "binding source commit mismatch")
    require(manifest.get("source_dirty") is False, "binding was built from a dirty checkout")
    require(
        manifest.get("cargo_lock_sha256") == sha256((ROOT / "Cargo.lock").read_bytes()),
        "binding lockfile mismatch",
    )
    with (ROOT / "rust-toolchain.toml").open("rb") as source:
        toolchain = tomllib.load(source)["toolchain"]["channel"]
    require(
        isinstance(manifest.get("rustc"), str)
        and manifest["rustc"].startswith(f"rustc {toolchain} "),
        "binding Rust toolchain mismatch",
    )
    expected = binding_artifacts(target, output_dir)
    records = manifest.get("artifacts")
    require(isinstance(records, list) and len(records) == len(expected), "binding manifest artifacts mismatch")
    for item, expected_item in zip(records, expected, strict=True):
        require(
            isinstance(item, dict)
            and item.get("kind") == expected_item["kind"]
            and item.get("name") == expected_item["name"],
            "binding manifest artifact identity mismatch",
        )
        data = bounded_file(output_dir / expected_item["name"])
        require(
            item.get("size") == len(data) and item.get("sha256") == sha256(data),
            "binding artifact checksum or size mismatch",
        )
    return manifest


def verify_checksums(output_dir):
    checksum_path = output_dir / CHECKSUM_NAME
    contents = bounded_file(checksum_path, 1024 * 1024).decode("ascii")
    require(contents.endswith("\n"), "checksum manifest must end with a newline")
    checksums = {}
    for line in contents.splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  ([A-Za-z0-9._+-]+)", line)
        require(match is not None, "invalid checksum manifest line")
        digest, name = match.groups()
        require(name != CHECKSUM_NAME and name not in checksums, "duplicate or recursive checksum entry")
        checksums[name] = digest
    actual = {
        path.name
        for path in output_dir.iterdir()
        if path.name != CHECKSUM_NAME
    }
    require(actual == set(checksums), "checksum manifest is incomplete or has unexpected entries")
    for name, digest in checksums.items():
        path = output_dir / name
        require(path.is_file() and not path.is_symlink(), f"invalid release asset: {name}")
        require(sha256(bounded_file(path)) == digest, f"checksum mismatch: {name}")
    return len(checksums)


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
    binding_manifests = [
        verify_binding_manifest(target, output_dir) for target in BINDING_TARGETS
    ]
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
    names = {"bindings.json"}
    input_names = set()
    for manifest in manifests:
        input_names.update((manifest["archive"]["name"], f"{stem(manifest['target'])}.json"))
    for manifest in binding_manifests:
        input_names.update(item["name"] for item in manifest["artifacts"])
    build_manifests = {binding_manifest_path(target, output_dir).name for target in BINDING_TARGETS}
    require(
        {path.name for path in output_dir.iterdir()}
        == input_names | build_manifests,
        "release directory contains unexpected or stale files",
    )
    names.update(input_names)
    names.add("reify.rb")
    binding_release = {
        "schema_version": 1,
        "version": version(),
        "source_commit": commit,
        "cargo_lock_sha256": lock,
        "rustc": f"rustc {toolchain}",
        "targets": [
            {"target": manifest["target"], "artifacts": manifest["artifacts"]}
            for manifest in binding_manifests
        ],
    }
    require(
        {item["target"] for item in binding_release["targets"]} == set(BINDING_TARGETS),
        "binding release target set is incomplete",
    )
    write_new(output_dir / "reify.rb", formula.encode())
    write_new(output_dir / "bindings.json", json_bytes(binding_release))
    for target in BINDING_TARGETS:
        binding_manifest_path(target, output_dir).unlink()
    checksums = "".join(
        f"{sha256(bounded_file(output_dir / name))}  {name}\n" for name in sorted(names)
    )
    write_new(output_dir / CHECKSUM_NAME, checksums.encode())
    verify_checksums(output_dir)
    return {
        "version": version(),
        "source_commit": commit,
        "targets": len(manifests),
        "binding_targets": len(binding_manifests),
        "assets": len(names) + 1,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)
    subparsers.add_parser("plan")
    for name in ("package", "smoke", "assemble", "verify", "binding-manifest"):
        subparser = subparsers.add_parser(name)
        subparser.add_argument("--output-dir", type=Path, required=True)
        if name in ("package", "smoke", "binding-manifest"):
            subparser.add_argument(
                "--target",
                required=True,
                choices=(
                    [target["target"] for target in TARGETS]
                    if name in ("package", "smoke")
                    else BINDING_TARGETS
                ),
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
        elif args.command == "binding-manifest":
            result = record_binding_manifest(args.target, args.output_dir)
        elif args.command == "verify":
            result = {"assets": verify_checksums(args.output_dir)}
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
        UnicodeDecodeError,
    ) as error:
        print(f"reify distribution: {error}", file=sys.stderr)
        raise SystemExit(1) from error


if __name__ == "__main__":
    main()
