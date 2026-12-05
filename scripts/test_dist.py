#!/usr/bin/env python3
"""Adversarial tests for release identity, archive integrity, and assembly."""

import copy
import gzip
import io
import json
from pathlib import Path
import struct
import subprocess
import tarfile
import tempfile
import tomllib
import unittest
from unittest.mock import patch
import zipfile

import dist
from smoke_container import check_filesystem


def elf(arm=False, interpreter=False, needed=False):
    data = bytearray(256)
    data[:6] = b"\x7fELF\x02\x01"
    struct.pack_into("<HH", data, 16, 2, 183 if arm else 62)
    struct.pack_into("<Q", data, 32, 64)
    struct.pack_into("<HH", data, 54, 56, 1)
    struct.pack_into(
        "<IIQQQQQQ",
        data,
        64,
        3 if interpreter else 2 if needed else 1,
        5,
        128,
        0,
        0,
        16,
        16,
        8,
    )
    if needed:
        struct.pack_into("<QQ", data, 128, 1, 1)
    return bytes(data)


def macho(arm=False, library=b"/usr/lib/libSystem.B.dylib", kind=2):
    size = ((24 + len(library) + 1 + 7) // 8) * 8
    data = bytearray(32 + size)
    data[:4] = b"\xcf\xfa\xed\xfe"
    struct.pack_into("<IIIII", data, 4, 0x100000C if arm else 0x1000007, 0, kind, 1, size)
    struct.pack_into("<III", data, 32, 0xC, size, 24)
    data[56 : 56 + len(library)] = library
    return bytes(data)


def pe(library=b"KERNEL32.dll"):
    data = bytearray(1024)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 0x3C, 128)
    data[128:132] = b"PE\0\0"
    struct.pack_into("<HH", data, 132, 0x8664, 1)
    struct.pack_into("<HH", data, 148, 240, 2)
    struct.pack_into("<H", data, 152, 0x20B)
    struct.pack_into("<II", data, 272, 0x1000, 40)
    struct.pack_into(
        "<8sIIIIIIHHI", data, 392, b".rdata\0\0", 512, 0x1000, 512, 512, 0, 0, 0, 0, 0
    )
    struct.pack_into("<IIIII", data, 512, 1, 0, 0, 0x1040, 1)
    data[576 : 576 + len(library)] = library
    return bytes(data)


def fixture_binary(target):
    if "linux" in target:
        return elf(arm=target.startswith("aarch64"))
    if "apple" in target:
        return macho(arm=target.startswith("aarch64"))
    return pe()


class CheckoutTests(unittest.TestCase):
    def test_windows_line_endings_preserve_lock_hash_and_clean_generated_declarations(self):
        with tempfile.TemporaryDirectory(prefix="reify-checkout-test-") as directory:
            source = Path(directory) / "source"
            checkout = Path(directory) / "checkout"
            source.mkdir()
            files = {
                ".gitattributes": (dist.ROOT / ".gitattributes").read_bytes(),
                "Cargo.lock": b'version = 4\n',
                "bindings/node/native.d.ts": b'export declare function fixture(): string\n',
                "bindings/node/index.d.ts": b'export * from "./native"\n',
            }
            for name, data in files.items():
                path = source / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)

            def git(cwd, *args):
                return subprocess.check_output(
                    ["git", "-c", "core.autocrlf=true", "-c", "core.safecrlf=false", *args],
                    cwd=cwd, stderr=subprocess.STDOUT,
                )

            git(source, "init", "--quiet")
            git(source, "add", ".")
            git(source, "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "fixture")
            git(source, "clone", "--quiet", "--no-local", str(source), str(checkout))
            self.assertEqual(dist.sha256((checkout / "Cargo.lock").read_bytes()), dist.sha256(files["Cargo.lock"]))
            # NAPI-RS emits LF even when Git's Windows default is core.autocrlf=true.
            for name in ("bindings/node/native.d.ts", "bindings/node/index.d.ts"):
                self.assertEqual((checkout / name).read_bytes(), files[name])
                (checkout / name).write_bytes(files[name])
            git(checkout, "diff", "--exit-code")
            self.assertEqual(git(checkout, "status", "--porcelain"), b"")


class DistributionTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="reify-dist-test-")
        self.addCleanup(self.temporary.cleanup)
        self.directory = Path(self.temporary.name)
        self.commit = "a" * 40
        self.mock_run = patch.object(dist, "run", side_effect=self.command)
        self.mock_run.start()
        self.addCleanup(self.mock_run.stop)

    def command(self, *command):
        if command == ("git", "rev-parse", "HEAD"):
            return self.commit
        if command == ("git", "status", "--porcelain"):
            return ""
        if command == ("git", "show", "-s", "--format=%ct", "HEAD"):
            return "1795737600"
        if command == ("rustc", "--version"):
            with (dist.ROOT / "rust-toolchain.toml").open("rb") as source:
                toolchain = tomllib.load(source)["toolchain"]["channel"]
            return f"rustc {toolchain} (fixture)"
        self.fail(f"unexpected command: {command}")

    def package(self, target, output=None):
        binary = self.directory / (target + ".fixture")
        binary.write_bytes(fixture_binary(target))
        output = output or self.directory / "dist"
        manifest = dist.package(target, output, binary)
        return manifest, output

    def all_packages(self):
        for config in dist.TARGETS:
            self.package(config["target"])
        for target in dist.BINDING_TARGETS:
            self.binding_package(target)
        return self.directory / "dist"

    def binding_package(self, target, output=None, *, wheel_binary=None, node_binary=None):
        output = output or self.directory / "dist"
        output.mkdir(parents=True, exist_ok=True)
        native = (
            macho(arm=target.startswith("aarch64"), kind=6)
            if target.endswith("-apple-darwin") else b"fixture-addon"
        )
        platforms = {
            "x86_64-unknown-linux-gnu": "manylinux_2_35_x86_64",
            "aarch64-unknown-linux-gnu": "manylinux_2_35_aarch64",
            "x86_64-apple-darwin": "macosx_10_12_x86_64",
            "aarch64-apple-darwin": "macosx_11_0_arm64",
            "x86_64-pc-windows-msvc": "win_amd64",
        }
        platform = platforms[target]
        wheel_name = f"shaligram_reify-{dist.version()}-cp310-abi3-{platform}.whl"
        with zipfile.ZipFile(output / wheel_name, "w") as wheel:
            wheel.writestr(
                f"shaligram_reify-{dist.version()}.dist-info/METADATA",
                f"Metadata-Version: 2.1\nName: shaligram-reify\nVersion: {dist.version()}\n",
            )
            wheel.writestr(
                f"shaligram_reify-{dist.version()}.dist-info/WHEEL",
                f"Wheel-Version: 1.0\nRoot-Is-Purelib: false\nTag: cp310-abi3-{platform}\n",
            )
            if target.endswith("-apple-darwin"):
                wheel.writestr("reify/_native.abi3.so", native if wheel_binary is None else wheel_binary)
        node_name = f"reify-node-{dist.version()}-{target}.tgz"
        with tarfile.open(output / node_name, "w:gz") as archive:
            package = json.dumps({"name": "@shaligram/reify", "version": dist.version()}).encode()
            for name, data in (("package/package.json", package), ("package/reify.node", native if node_binary is None else node_binary)):
                member = tarfile.TarInfo(name)
                member.size = len(data)
                archive.addfile(member, io.BytesIO(data))
        return dist.record_binding_manifest(target, output)

    def mutate_manifest(self, target, output, mutation):
        path = output / f"{dist.stem(target)}.json"
        manifest = json.loads(path.read_bytes())
        mutation(manifest)
        path.write_bytes(dist.json_bytes(manifest))

    def rewrite_archive(self, target, output, transform):
        manifest, files = dist.verify_package(target, output)
        transform(files)
        archive = dist.archive_bytes(target, files, 1795737600)
        (output / manifest["archive"]["name"]).write_bytes(archive)
        self.mutate_manifest(
            target,
            output,
            lambda m: m.update(
                archive={
                    "name": manifest["archive"]["name"],
                    "size": len(archive),
                    "sha256": dist.sha256(archive),
                }
            ),
        )

    def test_plan_rejects_mismatched_or_injected_tags(self):
        version = dist.version()
        for value in (
            f"v{version}.1",
            version,
            f"v{version};echo nope",
            f"v{version}\nversion=evil",
            f"../../v{version}",
        ):
            with self.subTest(tag=value), self.assertRaises(ValueError):
                dist.plan(value)
        self.assertEqual(dist.plan(f"v{version}")["version"], version)

    def test_five_explicit_native_targets(self):
        self.assertEqual(len(dist.TARGETS), 5)
        self.assertEqual(len({config["target"] for config in dist.TARGETS}), 5)
        self.assertEqual(
            {config["os"] for config in dist.TARGETS}, {"linux", "macos", "windows"}
        )

    def image_filesystem(self, overrides=None):
        entries = {
            "reify": (False, 0o555),
            "tmp": (True, 0o1777),
            "licenses": (True, 0o755),
            "licenses/LICENSE-MIT": (False, 0o444),
            "licenses/LICENSE-APACHE": (False, 0o444),
        }
        entries.update(overrides or {})
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode="w") as archive:
            for name, (directory, mode) in entries.items():
                entry = tarfile.TarInfo(name)
                entry.type = tarfile.DIRTYPE if directory else tarfile.REGTYPE
                entry.mode = mode
                archive.addfile(entry)
        return buffer.getvalue()

    def test_container_filesystem_is_usable_by_its_non_root_user(self):
        with patch(
            "smoke_container.subprocess.check_output",
            return_value=self.image_filesystem(),
        ):
            check_filesystem("fixture-container")

    def test_container_rejects_unwritable_tmp_or_unreadable_licenses(self):
        for name, entry in (
            ("tmp", (True, 0o755)),
            ("licenses", (True, 0o444)),
            ("licenses/LICENSE-MIT", (False, 0o600)),
            ("reify", (False, 0o444)),
        ):
            with (
                self.subTest(path=name),
                patch(
                    "smoke_container.subprocess.check_output",
                    return_value=self.image_filesystem({name: entry}),
                ),
            ):
                with self.assertRaises(ValueError):
                    check_filesystem("fixture-container")

    def test_unsupported_target_cannot_escape_output_directory(self):
        with self.assertRaises(ValueError):
            dist.stem("../../evil")

    def test_every_archive_round_trips_and_is_deterministic(self):
        for config in dist.TARGETS:
            target = config["target"]
            with self.subTest(target=target):
                first, out1 = self.package(target, self.directory / "first")
                second, out2 = self.package(target, self.directory / "second")
                manifest, files = dist.verify_package(target, out1)
                self.assertEqual(first, second)
                self.assertEqual(manifest, first)
                self.assertEqual(
                    (out1 / first["archive"]["name"]).read_bytes(),
                    (out2 / first["archive"]["name"]).read_bytes(),
                )
                self.assertEqual(
                    files[dist.binary_name(target)], fixture_binary(target)
                )

    def test_existing_outputs_are_preserved(self):
        target = dist.TARGETS[0]["target"]
        manifest, output = self.package(target)
        before = {path.name: path.read_bytes() for path in output.iterdir()}
        with self.assertRaises(ValueError):
            self.package(target)
        self.assertEqual(
            before, {path.name: path.read_bytes() for path in output.iterdir()}
        )
        self.assertTrue((output / manifest["archive"]["name"]).exists())

    def test_archive_byte_tamper_is_rejected(self):
        manifest, output = self.package(dist.TARGETS[0]["target"])
        archive = output / manifest["archive"]["name"]
        archive.write_bytes(archive.read_bytes() + b"tamper")
        with self.assertRaisesRegex(ValueError, "checksum"):
            dist.verify_package(manifest["target"], output)

    def test_manifest_cannot_change_archive_path(self):
        target = dist.TARGETS[0]["target"]
        _, output = self.package(target)
        self.mutate_manifest(
            target, output, lambda m: m["archive"].update(name="../../secret")
        )
        with self.assertRaisesRegex(ValueError, "filename"):
            dist.verify_package(target, output)

    def test_changed_embedded_provenance_is_rejected(self):
        target = dist.TARGETS[0]["target"]
        _, output = self.package(target)
        self.rewrite_archive(
            target, output, lambda files: files.update({"release.json": b"{}"})
        )
        with self.assertRaisesRegex(ValueError, "provenance"):
            dist.verify_package(target, output)

    def test_changed_binary_with_updated_outer_hash_is_rejected(self):
        target = dist.TARGETS[0]["target"]
        _, output = self.package(target)
        self.rewrite_archive(
            target, output, lambda files: files.update({"reify": elf() + b"tamper"})
        )
        with self.assertRaisesRegex(ValueError, "binary checksum"):
            dist.verify_package(target, output)

    def test_archive_path_traversal_is_rejected(self):
        target = dist.TARGETS[0]["target"]
        _, output = self.package(target)
        self.rewrite_archive(
            target, output, lambda files: files.update({"../../escape": b"no"})
        )
        with self.assertRaisesRegex(ValueError, "unexpected"):
            dist.verify_package(target, output)
        self.assertFalse((self.directory / "escape").exists())

    def test_missing_archive_member_is_rejected(self):
        target = dist.TARGETS[0]["target"]
        _, output = self.package(target)
        self.rewrite_archive(target, output, lambda files: files.pop("LICENSE-MIT"))
        with self.assertRaisesRegex(ValueError, "incomplete"):
            dist.verify_package(target, output)

    def test_duplicate_and_link_tar_members_are_rejected(self):
        target = dist.TARGETS[0]["target"]
        manifest, output = self.package(target)
        for link in (False, True):
            buffer = io.BytesIO()
            with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
                for _ in range(1 if link else 2):
                    member = tarfile.TarInfo(f"{dist.stem(target)}/README.md")
                    member.size = 1
                    if link:
                        member.type = tarfile.SYMTYPE
                        member.linkname = "/etc/passwd"
                    archive.addfile(member, io.BytesIO(b"x"))
            data = buffer.getvalue()
            (output / manifest["archive"]["name"]).write_bytes(data)
            self.mutate_manifest(
                target,
                output,
                lambda m: m["archive"].update(sha256=dist.sha256(data), size=len(data)),
            )
            with (
                self.subTest(link=link),
                self.assertRaisesRegex(ValueError, "regular|duplicate"),
            ):
                dist.verify_package(target, output)

    def test_dynamic_linux_binaries_are_rejected(self):
        target = dist.TARGETS[0]["target"]
        for data in (elf(interpreter=True), elf(needed=True)):
            with self.assertRaisesRegex(ValueError, "dynamic"):
                dist.binary_identity(data, target)

    def test_compressed_tar_expansion_is_bounded_before_parsing(self):
        target = dist.TARGETS[0]["target"]
        manifest, output = self.package(target)
        data = gzip.compress(b"\0" * (3 * 1024 * 1024), mtime=0)
        (output / manifest["archive"]["name"]).write_bytes(data)
        self.mutate_manifest(
            target,
            output,
            lambda value: value["archive"].update(
                size=len(data), sha256=dist.sha256(data)
            ),
        )
        with patch.object(dist, "MAX_BINARY", 1024):
            with self.assertRaisesRegex(ValueError, "decompressed tar"):
                dist.verify_package(target, output)

    def test_zip_links_and_traversal_are_rejected(self):
        target = "x86_64-pc-windows-msvc"
        manifest, output = self.package(target)
        for link in (False, True):
            buffer = io.BytesIO()
            with zipfile.ZipFile(buffer, "w") as archive:
                name = f"{dist.stem(target)}/README.md" if link else "../escape"
                entry = zipfile.ZipInfo(name)
                entry.create_system = 3
                entry.external_attr = (0o120777 if link else 0o100644) << 16
                archive.writestr(entry, b"/etc/passwd")
            data = buffer.getvalue()
            (output / manifest["archive"]["name"]).write_bytes(data)
            self.mutate_manifest(
                target,
                output,
                lambda value: value["archive"].update(
                    size=len(data), sha256=dist.sha256(data)
                ),
            )
            with (
                self.subTest(link=link),
                self.assertRaisesRegex(ValueError, "regular|unexpected"),
            ):
                dist.verify_package(target, output)

    def test_wrong_architecture_and_truncated_binaries_are_rejected(self):
        for config in dist.TARGETS:
            target = config["target"]
            for data in (b"", b"arbitrary", fixture_binary(target)[:30]):
                with (
                    self.subTest(target=target, length=len(data)),
                    self.assertRaises((ValueError, struct.error)),
                ):
                    dist.binary_identity(data, target)
        with self.assertRaisesRegex(ValueError, "architecture"):
            dist.binary_identity(elf(arm=True), dist.TARGETS[0]["target"])
        with self.assertRaisesRegex(ValueError, "architecture"):
            dist.binary_identity(macho(arm=True), "x86_64-apple-darwin")

    def test_macos_non_system_dylibs_are_rejected(self):
        for name in (
            b"@rpath/libSomething.dylib",
            b"/opt/homebrew/lib/libcrypto.dylib",
        ):
            with self.assertRaisesRegex(ValueError, "non-system"):
                dist.binary_identity(macho(library=name), "x86_64-apple-darwin")

    def test_windows_dynamic_crt_is_rejected(self):
        for name in (
            b"VCRUNTIME140.dll",
            b"MSVCP140.dll",
            b"ucrtbase.dll",
            b"api-ms-win-crt-stdio-l1-1-0.dll",
        ):
            with (
                self.subTest(library=name),
                self.assertRaisesRegex(ValueError, "dynamic C runtime"),
            ):
                dist.binary_identity(pe(name), "x86_64-pc-windows-msvc")

    def test_complete_assembly_has_real_hashes_and_no_template_tokens(self):
        output = self.all_packages()
        result = dist.assemble(output)
        self.assertEqual(result["targets"], 5)
        self.assertEqual(result["binding_targets"], 5)
        self.assertEqual(result["assets"], 23)
        formula = (output / "reify.rb").read_text(encoding="utf-8")
        self.assertNotRegex(formula, r"@[A-Z0-9_]+@")
        self.assertIn(f'version "{dist.version()}"', formula)
        bindings = json.loads((output / "bindings.json").read_bytes())
        self.assertEqual(
            {item["target"] for item in bindings["targets"]},
            set(dist.BINDING_TARGETS),
        )
        checksum_lines = (output / "SHA256SUMS").read_text().splitlines()
        self.assertEqual(len(checksum_lines), 22)
        self.assertEqual(dist.verify_checksums(output), 22)
        for line in checksum_lines:
            digest, name = line.split("  ", 1)
            self.assertEqual(dist.sha256((output / name).read_bytes()), digest)

    def test_binding_manifest_rejects_artifact_checksum_changes(self):
        output = self.all_packages()
        wheel = next(output.glob("shaligram_reify-*-manylinux_2_35_x86_64.whl"))
        wheel.write_bytes(wheel.read_bytes() + b"trailing-data")
        with self.assertRaisesRegex(ValueError, "checksum or size"):
            dist.verify_binding_manifest(dist.BINDING_TARGETS[0], output)

    def test_macos_wheel_checks_compiled_extension_architecture_and_library_type(self):
        for target in ("x86_64-apple-darwin", "aarch64-apple-darwin"):
            for index, binary in enumerate((
                macho(arm=target.startswith("x86_64"), kind=6),
                macho(arm=target.startswith("aarch64")),
                b"not-a-mach-o",
                b"",
            )):
                with self.subTest(target=target, index=index), self.assertRaisesRegex(ValueError, "Mach-O|extension size"):
                    self.binding_package(target, self.directory / f"wheel-{target}-{index}", wheel_binary=binary)

    def test_macos_node_package_checks_addon_architecture_and_library_type(self):
        for target in ("x86_64-apple-darwin", "aarch64-apple-darwin"):
            for index, binary in enumerate((
                macho(arm=target.startswith("x86_64"), kind=6),
                macho(arm=target.startswith("aarch64")),
                b"not-a-mach-o",
            )):
                with self.subTest(target=target, index=index), self.assertRaisesRegex(ValueError, "Mach-O"):
                    self.binding_package(target, self.directory / f"node-{target}-{index}", node_binary=binary)

    def test_python_wheel_filename_identity_must_match_metadata(self):
        output = self.all_packages()
        wheel = next(output.glob("shaligram_reify-*-manylinux_2_35_x86_64.whl"))
        renamed = output / wheel.name.replace("shaligram_reify", "wrong_package", 1)
        wheel.rename(renamed)
        with self.assertRaisesRegex(ValueError, "filename package identity"):
            dist.verify_wheel(renamed, dist.BINDING_TARGETS[0])

    def test_checksum_manifest_requires_exact_coverage_and_valid_digests(self):
        output = self.all_packages()
        dist.assemble(output)
        checksum_path = output / dist.CHECKSUM_NAME
        original = checksum_path.read_text(encoding="ascii")
        checksum_path.write_text("\n".join(original.splitlines()[:-1]) + "\n", encoding="ascii")
        with self.assertRaisesRegex(ValueError, "incomplete"):
            dist.verify_checksums(output)
        checksum_path.write_text(original + original.splitlines()[0] + "\n", encoding="ascii")
        with self.assertRaisesRegex(ValueError, "duplicate"):
            dist.verify_checksums(output)
        checksum_path.write_text(original, encoding="ascii")
        first_asset = output / original.splitlines()[0].split("  ", 1)[1]
        first_asset.write_bytes(first_asset.read_bytes() + b"tamper")
        with self.assertRaisesRegex(ValueError, "checksum mismatch"):
            dist.verify_checksums(output)

    def test_incomplete_and_unexpected_release_assets_are_rejected(self):
        output = self.all_packages()
        extra = output / "stale.zip"
        extra.write_bytes(b"unexpected")
        with self.assertRaisesRegex(ValueError, "unexpected"):
            dist.assemble(output)
        extra.unlink()
        (output / f"{dist.stem(dist.TARGETS[-1]['target'])}.json").unlink()
        with self.assertRaises((ValueError, FileNotFoundError)):
            dist.assemble(output)
        self.assertFalse((output / "SHA256SUMS").exists())

    def test_mixed_source_dirty_lockfile_and_toolchain_are_rejected(self):
        output = self.all_packages()
        target = dist.TARGETS[0]["target"]
        path = output / f"{dist.stem(target)}.json"
        original = json.loads(path.read_bytes())
        for key, value in (
            ("source_commit", "b" * 40),
            ("source_dirty", True),
            ("cargo_lock_sha256", "0" * 64),
            ("rustc", "rustc 0.0.0 (fixture)"),
        ):
            manifest = copy.deepcopy(original)
            manifest[key] = value
            _, files = dist.verify_package(target, output)
            files["release.json"] = dist.json_bytes(
                {k: v for k, v in manifest.items() if k != "archive"}
            )
            archive = dist.archive_bytes(target, files, 1795737600)
            (output / manifest["archive"]["name"]).write_bytes(archive)
            manifest["archive"].update(size=len(archive), sha256=dist.sha256(archive))
            path.write_bytes(dist.json_bytes(manifest))
            with self.subTest(key=key), self.assertRaises(ValueError):
                dist.assemble(output)
            # Restore both matching provenance copies before testing the next field.
            files["release.json"] = dist.json_bytes(
                {k: v for k, v in original.items() if k != "archive"}
            )
            archive = dist.archive_bytes(target, files, 1795737600)
            (output / original["archive"]["name"]).write_bytes(archive)
            path.write_bytes(dist.json_bytes(original))


if __name__ == "__main__":
    unittest.main(verbosity=2)
