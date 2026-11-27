#!/usr/bin/env python3
"""Exercise a read-only scratch image through its published loopback MCP port."""

import argparse
import io
import json
import subprocess
import tarfile
import time
import urllib.error

from smoke_release import exercise_gateway, require


def docker(*args):
    return subprocess.check_output(
        ["docker", *args], text=True, encoding="utf-8"
    ).strip()


def check_filesystem(container):
    data = subprocess.check_output(["docker", "export", container])
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
        executable = archive.getmember("reify")
        require(
            executable.isfile() and executable.mode & 0o111,
            "image CLI is not executable",
        )
        temporary = archive.getmember("tmp")
        require(
            temporary.isdir() and temporary.mode & 0o1777 == 0o1777,
            "image /tmp must be writable with its sticky bit",
        )
        licenses = archive.getmember("licenses")
        require(
            licenses.isdir() and licenses.mode & 0o555 == 0o555,
            "license directory is not readable and searchable",
        )
        for name in ("LICENSE-MIT", "LICENSE-APACHE"):
            entry = archive.getmember(f"licenses/{name}")
            require(
                entry.isfile() and entry.mode & 0o444 == 0o444,
                "image license is not readable",
            )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True)
    args = parser.parse_args()
    image = json.loads(docker("image", "inspect", args.image))[0]
    require(
        image["Config"]["User"] == "65532:65532",
        "container must run as the unprivileged user",
    )
    require(
        image["Config"]["Entrypoint"] == ["/reify"], "unexpected container entrypoint"
    )
    container = docker(
        "run",
        "--detach",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--pids-limit=128",
        "--memory=256m",
        "--tmpfs",
        "/tmp:rw,noexec,nosuid,size=16m",
        "--publish",
        "127.0.0.1::8080",
        args.image,
    )
    try:
        check_filesystem(container)
        state = json.loads(docker("inspect", container))[0]
        port = state["NetworkSettings"]["Ports"]["8080/tcp"][0]["HostPort"]
        deadline = time.monotonic() + 30
        while True:
            try:
                result = exercise_gateway(f"http://127.0.0.1:{port}/mcp")
                break
            except (urllib.error.URLError, ConnectionError):
                state = json.loads(docker("inspect", container))[0]
                require(
                    state["State"]["Running"],
                    f"container stopped: {docker('logs', container)}",
                )
                require(time.monotonic() < deadline, "container readiness timed out")
                time.sleep(0.1)
        docker("stop", "--time", "12", container)
        state = json.loads(docker("inspect", container))[0]
        require(
            state["State"]["ExitCode"] == 0,
            f"container shutdown failed: {state['State']}",
        )
        print(
            json.dumps(
                {"image": args.image, "non_root": True, "read_only": True, **result},
                sort_keys=True,
            )
        )
    finally:
        docker("rm", "--force", container)


if __name__ == "__main__":
    main()
