#!/usr/bin/env python3
"""Prepare and revalidate the exact comparator from supplied archives, offline."""

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import resource
import selectors
import signal
import stat
import subprocess
import sys
import tarfile
import time

MIB = 1024 * 1024
PINS = Path(__file__).resolve().parents[1] / "tests/fixtures/mcp_comparator.json"
ARCHIVE_LIMITS = {"archive_bytes": 32 * MIB, "expanded_bytes": 128 * MIB,
                  "members": 512, "depth": 16, "member_bytes": 32 * MIB,
                  "preparation_seconds": 120}


class Failure(Exception):
    def __init__(self, kind, detail, envelope=None):
        super().__init__(detail)
        self.kind, self.detail, self.envelope = kind, detail, envelope


def require(condition, kind, detail, envelope=None):
    if not condition:
        raise Failure(kind, detail, envelope)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False,
                      allow_nan=False).encode("utf-8")


def read_regular(path, cap):
    """Open every segment without links; reject FIFOs before any blocking read."""
    path = Path(os.path.abspath(path))
    directory = os.open("/", os.O_RDONLY | os.O_DIRECTORY)
    try:
        for part in path.parts[1:-1]:
            nxt = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=directory)
            os.close(directory)
            directory = nxt
        fd = os.open(path.name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW, dir_fd=directory)
        try:
            before = os.fstat(fd)
            require(stat.S_ISREG(before.st_mode), "client_policy_violation", "nonregular file")
            require(before.st_size <= cap, "resource_limit", "file size bound")
            data = bytearray()
            while True:
                block = os.read(fd, min(65536, cap + 1 - len(data)))
                if not block:
                    break
                require(len(data) + len(block) <= cap, "resource_limit", "file growth bound")
                data.extend(block)
            after = os.fstat(fd)
            require((before.st_size, before.st_mtime_ns, before.st_ctime_ns) ==
                    (after.st_size, after.st_mtime_ns, after.st_ctime_ns) and
                    len(data) == before.st_size, "setup_error", "file changed while reading")
            return bytes(data)
        finally:
            os.close(fd)
    finally:
        os.close(directory)


def file_identity(path):
    resolved = Path(path).resolve(strict=True)
    return {"path": str(resolved), "sha256": digest(read_regular(resolved, 512 * MIB))}


def json_load(data, cap=4 * MIB):
    """Check structural depth, collection sizes and node count before json.loads."""
    require(len(data) <= cap, "resource_limit", "JSON byte bound")
    try:
        text = data.decode("utf-8")
    except UnicodeError:
        raise Failure("protocol_error", "JSON is not UTF-8") from None
    stack, quoted, escaped, scalar, nodes = [], False, False, False, 0
    for char in text:
        if quoted:
            if escaped:
                escaped = False
            elif char == "\\":
                escaped = True
            elif char == '"':
                quoted = False
            continue
        if char == '"':
            quoted = True
            nodes += 1
        elif char in "[{":
            stack.append(0)
            nodes += 1
            require(len(stack) <= 32, "resource_limit", "JSON depth bound")
        elif char in "]}":
            require(bool(stack), "protocol_error", "JSON delimiters")
            stack.pop()
        elif char == "," and stack:
            stack[-1] += 1
            require(stack[-1] < 4096, "resource_limit", "JSON collection bound")
        elif char in "-0123456789tfn" and not scalar:
            scalar = True
            nodes += 1
        if char in " \t\r\n,:[{}]":
            scalar = False
        # Counting object keys as nodes is deliberately conservative.
        require(nodes <= 65536, "resource_limit", "JSON node bound before parsing")
    require(not stack and not quoted, "protocol_error", "partial JSON")

    def pairs(items):
        require(len(items) == len(dict(items)), "protocol_error", "duplicate JSON key")
        return dict(items)

    try:
        value = json.loads(text, object_pairs_hook=pairs,
                           parse_constant=lambda _: (_ for _ in ()).throw(
                               Failure("protocol_error", "nonfinite JSON")))
    except (ValueError, RecursionError):
        raise Failure("protocol_error", "invalid JSON") from None
    todo, count = [value], 0
    while todo:
        item = todo.pop()
        count += 1
        require(count <= 65536, "resource_limit", "JSON node bound")
        if isinstance(item, (dict, list)):
            require(len(item) <= 4096, "resource_limit", "JSON collection bound")
            todo.extend(item.values() if isinstance(item, dict) else item)
    return value


def tree(root, max_entries=512, max_depth=16, max_bytes=128 * MIB, links=False):
    """Bound enumeration before collecting results; never descend through a link."""
    result, total = {}, 0

    def visit(directory, prefix, depth):
        nonlocal total
        require(depth <= max_depth, "resource_limit", "tree depth bound")
        with os.scandir(directory) as entries:
            for entry in entries:
                require(depth + 1 <= max_depth, "resource_limit", "tree entry depth bound")
                require(len(result) < max_entries, "resource_limit", "tree entry bound")
                name = prefix + entry.name
                st = entry.stat(follow_symlinks=False)
                if stat.S_ISDIR(st.st_mode):
                    result[name] = {"type": "directory"}
                    child = os.open(entry.name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=directory)
                    try:
                        visit(child, name + "/", depth + 1)
                    finally:
                        os.close(child)
                elif stat.S_ISREG(st.st_mode):
                    require(total + st.st_size <= max_bytes, "resource_limit", "tree byte bound")
                    data = read_regular(Path(root) / name, max_bytes - total)
                    total += len(data)
                    require(total <= max_bytes, "resource_limit", "tree byte bound after open")
                    result[name] = {"type": "file", "bytes": len(data), "sha256": digest(data)}
                elif links and stat.S_ISLNK(st.st_mode):
                    result[name] = {"type": "link", "target": os.readlink(entry.name, dir_fd=directory)}
                else:
                    raise Failure("client_policy_violation", "unexpected tree entry type")
    directory = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        visit(directory, "", 0)
    finally:
        os.close(directory)
    return dict(sorted(result.items()))


def archives(directory, pins):
    result, count, expanded = {}, 0, 0
    for pin in pins["packages"]:
        data = read_regular(Path(directory) / pin["archive"], ARCHIVE_LIMITS["archive_bytes"])
        require(digest(data) == pin["sha256"] and
                "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode() == pin["sri"] and
                hashlib.sha1(data).hexdigest() == pin["sha1"], "setup_error", "archive identity mismatch")
        import io
        files, manifest = {}, None
        # Streaming iteration avoids TarFile.getmembers and a preallocated member list.
        with tarfile.open(fileobj=io.BytesIO(data), mode="r|gz") as archive:
            seen = set()
            for member in archive:
                count += 1
                require(count <= ARCHIVE_LIMITS["members"], "resource_limit", "archive member bound")
                parts = PurePosixPath(member.name).parts
                require(parts and parts[0] == "package" and not member.name.startswith("/") and
                        ".." not in parts and "\\" not in member.name and len(parts) <= 16 and
                        member.name not in seen, "setup_error", "unsafe archive path")
                seen.add(member.name)
                require(member.isfile() or member.isdir(), "setup_error", "archive link or special entry")
                require(member.size <= 32 * MIB, "resource_limit", "archive member byte bound")
                expanded += member.size
                require(expanded <= 128 * MIB, "resource_limit", "expanded archive bound")
                if member.isfile():
                    stream = archive.extractfile(member)
                    require(stream is not None, "setup_error", "missing archive data")
                    body = stream.read(member.size + 1)
                    require(len(body) == member.size, "setup_error", "short archive member")
                    files[str(PurePosixPath(*parts[1:]))] = {
                        "type": "file", "bytes": len(body), "sha256": digest(body)}
                    if parts[1:] == ("package.json",):
                        manifest = json_load(body)
        require(len(files) == pin["files"] and sum(v["bytes"] for v in files.values()) ==
                pin["expanded_bytes"], "setup_error", "archive closure mismatch")
        require(manifest is not None and manifest["name"] == pin["name"] and manifest["version"] == pin["version"] and
                manifest.get("dependencies", {}) == pin["dependencies"] and
                not manifest.get("optionalDependencies") and not manifest.get("peerDependencies"),
                "setup_error", "unexpected dependency closure")
        result[pin["name"]] = {"files": files, "manifest": manifest}
    return result


def isolated_env(root, node):
    env = {"PATH": str(Path(node).parent) + ":/usr/bin:/bin", "HOME": str(root / "home"),
           "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8", "TZ": "UTC"}
    for key, path in {"XDG_CONFIG_HOME": "home/config", "XDG_CACHE_HOME": "home/cache",
                      "XDG_DATA_HOME": "home/data", "XDG_RUNTIME_DIR": "home/run",
                      "TMPDIR": "tmp", "TMP": "tmp", "TEMP": "tmp"}.items():
        env[key] = str(root / path)
    env.update({"NPM_CONFIG_USERCONFIG": str(root / "npm-user-empty"),
                "NPM_CONFIG_GLOBALCONFIG": str(root / "npm-global-empty"),
                "NPM_CONFIG_CACHE": str(root / "npm-cache"),
                "NPM_CONFIG_PREFIX": str(root / "npm-prefix"),
                "NPM_CONFIG_IGNORE_SCRIPTS": "true", "NPM_CONFIG_AUDIT": "false",
                "NPM_CONFIG_FUND": "false", "NPM_CONFIG_UPDATE_NOTIFIER": "false",
                "NPM_CONFIG_OFFLINE": "true", "PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD": "1",
                "PLAYWRIGHT_BROWSERS_PATH": str(root / "downloads-disabled")})
    return env


def process_identity(pid):
    try:
        with open(f"/proc/{pid}/stat", encoding="utf-8") as stream:
            raw = stream.read(16384)
    except FileNotFoundError:
        return None
    fields = raw[raw.rfind(")") + 2:].split()
    return {"pid": pid, "state": fields[0], "ppid": int(fields[1]), "pgrp": int(fields[2]),
            "session": int(fields[3]), "start_ticks": int(fields[19])}


def wait_unreaped(proc, deadline):
    """Observe exit without releasing the PID that identifies the owned group."""
    fd = os.pidfd_open(proc.pid)
    try:
        with selectors.DefaultSelector() as selector:
            selector.register(fd, selectors.EVENT_READ)
            remaining = deadline - time.monotonic()
            require(remaining > 0 and selector.select(remaining), "harness_deadline", "subprocess exit deadline")
        status = os.waitid(os.P_PID, proc.pid, os.WEXITED | os.WNOWAIT)
        return status.si_status if status.si_code == os.CLD_EXITED else -status.si_status
    finally:
        os.close(fd)


def kill_owned_group(proc, identity, seconds):
    """Signal before reaping the leader, then reap adopted group children when possible."""
    require(type(proc.pid) is int and proc.pid > 0 and proc.pid != os.getpgrp() and
            identity is not None and identity["pid"] == identity["pgrp"] == identity["session"] == proc.pid and
            proc.returncode is None, "cleanup_failure", "refusing an unowned or reaped helper group")
    current = process_identity(proc.pid)
    require(current is not None and all(current[k] == identity[k] for k in
            ("pid", "pgrp", "session", "start_ticks")), "cleanup_failure", "helper group identity changed")
    # The unreaped leader reserves its PID through the final group signal.
    end, reaped, zombies = time.monotonic() + seconds, [], []
    os.killpg(proc.pid, signal.SIGKILL)
    try:
        while True:
            members = []
            with os.scandir("/proc") as entries:
                for entry in entries:
                    require(time.monotonic() < end, "cleanup_failure", "helper group cleanup deadline")
                    member = process_identity(int(entry.name)) if entry.name.isdecimal() else None
                    if member and member["pgrp"] == member["session"] == proc.pid and member["pid"] != proc.pid:
                        require(len(members) < 64, "cleanup_failure", "helper group process bound")
                        members.append(member)
            live, zombies = [], []
            for member in members:
                if member["state"] != "Z":
                    live.append(member)
                elif member["ppid"] == os.getpid():
                    try:
                        pid, _ = os.waitpid(member["pid"], os.WNOHANG)
                        if pid:
                            reaped.append({"pid": pid, "start_ticks": member["start_ticks"]})
                    except ChildProcessError:
                        pass
                else:
                    zombies.append({"pid": member["pid"], "start_ticks": member["start_ticks"]})
            if not live:
                break
            remaining = end - time.monotonic()
            require(remaining > 0, "cleanup_failure", "helper group did not terminate")
            with selectors.DefaultSelector() as selector:
                selector.select(min(remaining, 0.02))
    finally:
        proc.wait(timeout=max(0.001, end - time.monotonic()))
    return {"identity_checked": True, "pgrp": proc.pid, "session": identity["session"],
            "leader_start_ticks": identity["start_ticks"], "signal": "SIGKILL", "survivors": [],
            "reaped_descendants": reaped, "zombies_requiring_external_reaper": zombies}


def run_bounded(argv, cwd, env, deadline, cap=2 * MIB):
    proc = subprocess.Popen(list(map(str, argv)), cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
    outputs = {"stdout": bytearray(), "stderr": bytearray()}
    record = {"argv": list(map(str, argv)), "pid": proc.pid}
    identity = process_identity(proc.pid)
    try:
        require(identity is not None, "setup_error", "helper identity unavailable")
        record["start_ticks"] = identity["start_ticks"]
        with selectors.DefaultSelector() as selector:
            for name in outputs:
                stream = getattr(proc, name)
                os.set_blocking(stream.fileno(), False)
                selector.register(stream, selectors.EVENT_READ, name)
            while selector.get_map():
                remaining = deadline - time.monotonic()
                require(remaining > 0, "harness_deadline", "subprocess deadline")
                for key, _ in selector.select(min(remaining, 0.1)):
                    block = os.read(key.fd, 65536)
                    if not block:
                        selector.unregister(key.fileobj)
                        continue
                    require(len(outputs[key.data]) + len(block) <= cap,
                            "resource_limit", "subprocess stream bound")
                    outputs[key.data].extend(block)
        wait_unreaped(proc, deadline)
    except (Failure, subprocess.TimeoutExpired) as exc:
        record.update(failure_class=getattr(exc, "kind", "harness_deadline"),
                      detail=getattr(exc, "detail", "subprocess exit deadline"))
    finally:
        try:
            record["group_cleanup"] = kill_owned_group(proc, identity, 2)
        except (Failure, OSError, subprocess.TimeoutExpired) as exc:
            record.update(failure_class="cleanup_failure", detail=getattr(exc, "detail", type(exc).__name__))
        finally:
            for name in outputs:
                getattr(proc, name).close()
    return {**record, "exit_code": proc.returncode, "exit_confirmed": proc.returncode is not None,
            "streams_complete": "failure_class" not in record,
            **{k: bytes(v).decode("utf-8", "replace") for k, v in outputs.items()}}


def verify_install(root, pins, expected):
    manifest = json_load(read_regular(root / "install/package.json", MIB))
    expected_dependencies = {p["name"]: "file:../tarballs/" + p["archive"] for p in pins["packages"]}
    require(manifest == {"name": "reify-actual-mcp-comparator", "version": "0.0.0", "private": True,
                         "dependencies": expected_dependencies}, "setup_error", "root manifest differs from pinned closure")
    lock = json_load(read_regular(root / "install/package-lock.json", 2 * MIB))
    require(lock.get("lockfileVersion") == 3 and set(lock["packages"]) ==
            {"", *("node_modules/" + p["name"] for p in pins["packages"])} and
            lock["packages"][""].get("dependencies") == expected_dependencies,
            "setup_error", "unexpected lockfile closure")
    wanted, bin_links = {}, {}
    for pin in pins["packages"]:
        name = pin["name"]
        entry = lock["packages"]["node_modules/" + name]
        require(entry.get("version") == pin["version"] and entry.get("integrity") == pin["sri"] and
                entry.get("dependencies", {}) == pin["dependencies"] and not entry.get("link") and
                entry.get("resolved") == "file:../tarballs/" + pin["archive"],
                "setup_error", "lockfile package identity")
        for relative, identity in expected[name]["files"].items():
            wanted[name + "/" + relative] = identity
        for command, target in expected[name]["manifest"].get("bin", {}).items():
            bin_links[".bin/" + command] = "../" + name + "/" + target
    actual = tree(root / "install/node_modules", links=True)
    files = {p: v for p, v in actual.items() if v["type"] == "file"}
    hidden_lock = files.pop(".package-lock.json", None)
    require(hidden_lock is not None and files == wanted, "setup_error", "installed file closure drift")
    require({p: v["target"] for p, v in actual.items() if v["type"] == "link"} == bin_links,
            "setup_error", "unexpected installed link")
    directories = {str(parent) for path in (*wanted, *bin_links) for parent in PurePosixPath(path).parents
                   if str(parent) != "."}
    require({p for p, v in actual.items() if v["type"] == "directory"} == directories,
            "setup_error", "unexpected installed directory")
    hidden = json_load(read_regular(root / "install/node_modules/.package-lock.json", 2 * MIB))
    require(set(hidden["packages"]) == set(lock["packages"]) - {""} and
            all(hidden["packages"][k] == lock["packages"][k] for k in hidden["packages"]),
            "setup_error", "hidden lock closure drift")
    return {"files": wanted, "links": bin_links,
            "lock_sha256": digest(read_regular(root / "install/package-lock.json", 2 * MIB)),
            "root_manifest_sha256": digest(read_regular(root / "install/package.json", MIB))}


def verify_setup(root, pins_path=PINS):
    pins = json_load(read_regular(pins_path, MIB))
    setup = json_load(read_regular(root / "setup.json", 2 * MIB))
    require(setup.get("schema_version") == 1 and setup.get("pins_sha256") ==
            digest(read_regular(pins_path, MIB)), "setup_error", "forged setup pins identity")
    require(setup.get("versions") == {k: pins[k + "_version"] for k in ("node", "npm")} and
            setup.get("offline") is True and setup.get("scripts_audit_fund_disabled") is True and
            setup.get("limits") == ARCHIVE_LIMITS, "setup_error", "forged preparation contract")
    expected = archives(root / "tarballs", pins)
    closure = verify_install(root, pins, expected)
    require(closure == setup["closure"], "setup_error", "forged setup closure")
    for role in ("node", "npm"):
        require(file_identity(setup[role]["path"]) == setup[role], "setup_error", "runtime identity drift")
    return setup


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tarball-dir", type=Path, required=True)
    parser.add_argument("--node", type=Path, required=True)
    parser.add_argument("--npm", type=Path, required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    args = parser.parse_args()
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    root = args.output_dir.absolute()
    root.mkdir(mode=0o700)
    report, code = {"schema_version": 1, "commands": []}, 1
    deadline = time.monotonic() + 120
    try:
        pins = json_load(read_regular(PINS, MIB))
        expected = archives(args.tarball_dir.absolute(), pins)
        for directory in ("home/config", "home/cache", "home/data", "home/run", "tmp", "install", "tarballs"):
            (root / directory).mkdir(mode=0o700, parents=True, exist_ok=True)
        for name in ("npm-user-empty", "npm-global-empty"):
            (root / name).touch(mode=0o600)
        node, npm = file_identity(args.node), file_identity(args.npm)
        env = isolated_env(root, node["path"])
        for role, argv in (("node", [node["path"], "--version"]),
                           ("npm", [node["path"], npm["path"], "--version"])):
            result = run_bounded(argv, root / "install", env, deadline)
            report["commands"].append(result)
            require(result["exit_code"] == 0 and "failure_class" not in result and
                    result["stdout"].strip() == pins[role + "_version"],
                    result.get("failure_class", "setup_error"), "unexpected runtime version")
        for pin in pins["packages"]:
            (root / "tarballs" / pin["archive"]).write_bytes(
                read_regular(args.tarball_dir.absolute() / pin["archive"], 32 * MIB))
        require(archives(root / "tarballs", pins) == expected,
                "setup_error", "archive changed during preparation")
        manifest = {"name": "reify-actual-mcp-comparator", "version": "0.0.0", "private": True,
                    "dependencies": {p["name"]: "file:../tarballs/" + p["archive"] for p in pins["packages"]}}
        (root / "install/package.json").write_bytes(canonical(manifest))
        argv = [node["path"], npm["path"], "install", "--offline", "--ignore-scripts", "--no-audit",
                "--no-fund", "--omit=dev", "--omit=optional", "--omit=peer", "--package-lock=true"]
        result = run_bounded(argv, root / "install", env, deadline)
        report["commands"].append(result)
        require(result["exit_code"] == 0 and "failure_class" not in result,
                result.get("failure_class", "setup_error"), "offline npm failed")
        setup = {"schema_version": 1, "pins_sha256": digest(read_regular(PINS, MIB)),
                 "node": node, "npm": npm, "versions": {k: pins[k + "_version"] for k in ("node", "npm")},
                 "closure": verify_install(root, pins, expected), "limits": ARCHIVE_LIMITS,
                 "offline": True, "scripts_audit_fund_disabled": True}
        (root / "setup.json").write_bytes(canonical(setup))
        verify_setup(root)
        require(time.monotonic() < deadline, "harness_deadline", "preparation verification deadline")
        report["status"], code = "passed", 0
    except (Failure, OSError, KeyError, tarfile.TarError) as exc:
        report.update(status="failed", failure_class=getattr(exc, "kind", "setup_error"),
                      detail=getattr(exc, "detail", type(exc).__name__))
    (root / "preparation.json").write_bytes(canonical(report))
    print(json.dumps({"status": report["status"], "output_dir": str(root)}))
    return code


if __name__ == "__main__":
    sys.exit(main())
