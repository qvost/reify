# Reify distribution

This document describes the CLI release contract. Python wheels and Node addons
use the [native binding build process](bindings/README.md) and are separate
release assets, not files inside the CLI archives.

## Release targets and runtime dependencies

[`packaging/targets.json`](packaging/targets.json) defines the release matrix.
The release workflow builds each target on a native runner and tests the
extracted executable before accepting its archive:

| Platform | Rust target | Archive | Runtime dependency |
| --- | --- | --- | --- |
| Linux x86-64 | `x86_64-unknown-linux-musl` | `.tar.gz` | Linux kernel, no dynamic loader or C library |
| Linux ARM64 | `aarch64-unknown-linux-musl` | `.tar.gz` | Linux kernel, no dynamic loader or C library |
| macOS Intel | `x86_64-apple-darwin` | `.tar.gz` | macOS 13 or later, system libraries |
| macOS Apple silicon | `aarch64-apple-darwin` | `.tar.gz` | macOS 13 or later, system libraries |
| Windows x86-64 | `x86_64-pc-windows-msvc` | `.zip` | Windows system DLLs, C runtime linked statically |

Rust and native dependencies are linked into the executable. macOS does not
provide a fully static system executable target. Windows still imports operating
system DLLs. The packager checks architecture and rejects dynamic Linux
dependencies, non-system macOS libraries, and dynamic Windows CRT imports.

Live browser discovery and `reify bench` require a separately installed
Chromium executable. Set `REIFY_CHROMIUM_PATH` or pass `--chromium` to select it.
Embedded profile mounting requires no browser. API execution requires outbound
network access and appropriate credentials. Public TLS roots are compiled into
the Rust transport. The CLI has no custom enterprise CA configuration flag.

Release archives are unsigned. macOS binaries are not Developer ID signed or
notarized. Use your organization's normal review process or build from source
when operating-system policy rejects an unsigned download.

## Chromium sandbox requirements

Managed discovery, search rendering, and native benchmarks request Chromium's
platform sandbox by default. Older Reify builds always passed `--no-sandbox`.
The new default can reject root or restricted deployments that previously
launched a browser. HTTP, SSR, and embedded-profile paths keep working without
a browser.

Run Chromium as a non-root user with the browser's required system libraries
and sandbox permissions. Select a supported installed executable with
`--chromium /absolute/path/to/chromium`. On Ubuntu, AppArmor can restrict user
namespaces for downloaded Chromium builds. Prefer an approved executable or a
deployment policy scoped to that executable. Reify does not change AppArmor,
sysctls, container capabilities, or setuid helpers.

If Chromium reports `Running as root without --no-sandbox is not supported.` or
`No usable sandbox!`, Reify returns a bounded startup error. It does not switch
executables or disable the sandbox automatically. `reify doctor` checking the
browser version does not verify sandbox startup.

An operator can opt out with `--chromium-sandbox disabled` or
`REIFY_CHROMIUM_SANDBOX=disabled`. This disables Chromium's sandbox and reduces
protection from malicious pages. An explicit `--chromium-sandbox enabled`
overrides a disabling environment value. Library users configure
`ChromiumLaunchOptions` on `ProbeEngine`; MCP tool arguments cannot change the
policy.

The setting records the requested launch policy. It does not attest that every
platform sandbox layer is active. Native macOS and Windows browser checks remain
required before claiming that a specific deployment supports the new default.
The scratch image below contains no Chromium and needs no sandbox exception.

## Install a release archive

Open the repository's [GitHub releases](https://github.com/qvost/reify/releases)
and select a published version. CLI archives and native binding packages are
release assets. Homebrew tap and container registry publication require separate
configuration.

Each archive is named `reify-<version>-<target>.<extension>`. For version 0.2.10,
the Linux x86-64 archive is `reify-0.2.10-x86_64-unknown-linux-musl.tar.gz`.
Download your archive and `SHA256SUMS` from the same release. Inspect the expected
filename and compare its SHA-256 before extraction:

```sh
# Linux. Compare the output with the matching line in SHA256SUMS.
sha256sum reify-0.2.10-x86_64-unknown-linux-musl.tar.gz

# macOS. Use your downloaded architecture's filename.
shasum -a 256 reify-0.2.10-aarch64-apple-darwin.tar.gz
```

On Windows, use PowerShell:

```powershell
Get-FileHash .\reify-0.2.10-x86_64-pc-windows-msvc.zip -Algorithm SHA256
Expand-Archive .\reify-0.2.10-x86_64-pc-windows-msvc.zip -DestinationPath .\reify-download
.\reify-download\reify-0.2.10-x86_64-pc-windows-msvc\reify.exe --version
```

On Linux or macOS, extract the matching archive and move the executable to a
directory on your `PATH`:

```sh
tar -xzf reify-0.2.10-x86_64-unknown-linux-musl.tar.gz
mkdir -p "$HOME/.local/bin"
install -m 755 reify-0.2.10-x86_64-unknown-linux-musl/reify "$HOME/.local/bin/reify"
"$HOME/.local/bin/reify" --version
```

Replace both filenames for another target. Every archive has one directory
containing `reify` or `reify.exe`, `README.md`, both license files, and
`release.json`. An adjacent `<archive-stem>.json` records the archive checksum.
The embedded provenance records the binary checksum, source commit, dirty-tree
indicator, lockfile checksum, Rust compiler, version, target, and linkage policy.
Checksums detect corruption. They do not authenticate a compromised release.

## Use the Homebrew template

Release assembly fills [`packaging/homebrew/reify.rb.in`](packaging/homebrew/reify.rb.in)
with the exact version and SHA-256 values from all four Unix archives. The
rendered `reify.rb` is attached to the release and included in `SHA256SUMS`.
Its formula selects the host operating system and CPU architecture.

To publish a tap, review the generated formula and place it in that tap's
`Formula/reify.rb`. The template contains no placeholder production hashes and
does not name an existing tap. The formula requires a separate Chromium
installation for live discovery. It checks `--version` and the embedded catalog
with `brew test reify`.

## Install a native binding package

Each release also includes five platform-specific Python `abi3` wheels and five
Node package tarballs. Each wheel supports CPython 3.10 and later. Node tarballs
contain the native addon, loader, declarations, and package README. The release
does not publish either package to PyPI or npm.

For example, install a Linux x86-64 Python wheel with
`python -m pip install ./shaligram_reify-0.2.10-cp310-abi3-manylinux_2_35_x86_64.whl`.
Install the Node package with
`npm install ./reify-node-0.2.10-x86_64-unknown-linux-gnu.tgz`. Select the package
for the current operating system and CPU architecture. `bindings.json` lists
the target, filename, size, and SHA-256 for each binding artifact; `SHA256SUMS`
covers the binding manifest and every release asset.

## Run the scratch container

Build the image from the repository root:

```sh
docker build --tag reify:local .
docker run --rm --read-only --cap-drop=ALL --security-opt=no-new-privileges \
	--tmpfs /tmp:rw,noexec,nosuid,size=16m \
	-p 127.0.0.1:8080:8080 reify:local
```

The default command starts a gateway on container port 8080. Publish it to
host loopback as shown. The scratch image contains the CLI and licenses, runs
as UID/GID `65532:65532`, and has no shell, package manager, or Chromium.
The image supports embedded and installed community profiles. Some discovery
paths can read server-rendered documents, but browser discovery and `bench`
cannot run in this image. Use a native installation with Chromium for those
operations.

Profile selection needs no writable volume. To install community profiles,
prepare a host directory with an independently reviewed `trust.json`. Give UID
65532 write access, mount the directory at `/profiles`, and run `pull` explicitly:

```sh
docker run --rm --mount type=bind,src=/absolute/profile-store,dst=/profiles \
	reify:local pull api.example.com --registry https://registry.example.com/profiles/
```

The domain, registry, and trust file above are configuration examples. After a
successful pull, mount the directory read-only into the gateway:

```sh
docker run --rm --read-only --cap-drop=ALL --security-opt=no-new-privileges \
	--tmpfs /tmp:rw,noexec,nosuid,size=16m \
	--mount type=bind,src=/absolute/profile-store,dst=/profiles,readonly \
	-p 127.0.0.1:8080:8080 reify:local
```

Restart the gateway after changing profiles or trust policy. Follow the
[community profile contract](COMMUNITY_PROFILES.md) for key scope, expiry,
rollback history, and credential handling. The Dockerfile builds the host
architecture. BuildKit can also build `linux/amd64` and `linux/arm64` images
with native workers or configured emulation. CI exercises Linux x86-64.

## Verify a local package

Python 3.11 or later and the repository's pinned Rust toolchain are required
for distribution tooling. On Debian or Ubuntu, install `musl-tools`, then run:

```sh
rustup target add x86_64-unknown-linux-musl
cargo build --locked --release -p reify-cli --target x86_64-unknown-linux-musl
python scripts/dist.py package --target x86_64-unknown-linux-musl --output-dir /tmp/reify-dist
python scripts/dist.py smoke --target x86_64-unknown-linux-musl --output-dir /tmp/reify-dist
python scripts/test_dist.py
```

Use a new output directory. `package` validates the binary, writes a deterministic
archive, and refuses to overwrite existing outputs. Tar entries use the source
commit time. Gzip headers and ZIP entries use fixed timestamps. With the same
Python and zlib versions, identical executable, source metadata, and document
bytes produce identical archive bytes. This is reproducible packaging, not a
claim of reproducible compiler output.

`smoke` validates both metadata copies and every checksum, then executes a
temporary extracted binary. It checks the version, help, all 25 profiles and
40 tools, installer dry-run behavior, the real loopback MCP route, profile
mounting, schemas, input rejection, resource/prompt lists, JSON/SSE equivalence,
and shutdown. It points Chromium at a nonexistent path to prove profile mounting
works without browser discovery. A local HTTP fixture also checks live document
discovery and a complete tool result with exactly one upstream invocation. The
check does not call a public API.

To run the container check after building an image:

```sh
python scripts/smoke_container.py --image reify:local
```

The check runs the image with a read-only root, no Linux capabilities, a 256 MiB
memory limit, a 128-process limit, and a loopback-only random host port. It
exercises the real MCP route and checks clean shutdown on `docker stop`.

## CI and release workflow

[`ci.yml`](.github/workflows/ci.yml) runs on branch pushes, pull requests, manual
dispatch, and reusable workflow calls. It checks formatting, the full workspace
test suite, warning-denied Clippy, and distribution tests on Linux x86-64,
macOS ARM64, and Windows x86-64. A separate Linux job builds a static release,
checks the extracted package, builds the Dockerfile, and checks the container.
It also builds and exercises the Python and Node binding packages. Branch and
pull-request runs omit the nine opt-in Chromium correctness scenarios. Manual
dispatch and reusable callers can enable them with `browser_contracts: true`.
Browser benchmarks and package registry publication are outside this workflow.

[`release.yml`](.github/workflows/release.yml) accepts version tag pushes and
manual dispatch. A tag must equal `v<workspace.package.version>`. It first runs
the complete CI workflow with `browser_contracts: true`, including the nine Linux
Chromium correctness scenarios and their retained evidence. Only a passing
quality workflow permits the five native CLI builds and binding jobs to start.
Assembly rejects missing targets, mixed source commits, dirty checkouts,
lockfile/compiler mismatches, malformed archives, and stale extra files. It also
builds and installs platform-specific Python wheels and Node tarballs for Linux
x86-64/ARM64, macOS Intel/Apple silicon, and Windows x86-64. Assembly validates
each package's version and target, checks its per-target build manifest against
the source commit and lockfile, and rejects missing, changed, or unexpected
assets. Intel macOS binding imports run on `macos-15-intel`; Apple silicon uses
`macos-15`. Each binding job tests installed Python and Node packages when its
host target matches the artifact target. Assembly emits five CLI archives, five
CLI manifests, ten binding packages, `bindings.json`, `reify.rb`, and
`SHA256SUMS`. Its 22 entries cover every other asset in the 23-file bundle and
are verified before upload.

The independent signed-publisher check in `scripts/verify-profiles.sh --release`
is a separate local release check. CI runs its Rust test cases through the
workspace suite, but does not invoke the full OpenSSL signing, CLI pull,
idempotence, tamper-refusal and offline-catalog sequence. Installed MCP client
compatibility checks also remain separate. Run these checks and record their
results before tagging; a passing release workflow does not supply that evidence.

Manual dispatch stores the complete `release-bundle` as a workflow artifact
without publishing a release. A matching version tag creates a draft release,
uploads every asset, and publishes only after all uploads succeed. Existing
releases or drafts cause publication to fail instead of replacing assets. If
an interrupted upload leaves a draft, inspect that draft and its run before
removing it and rerunning. Do not move a published version tag.

Only the final publication job has `contents: write`. Checkouts disable persisted
credentials. Actions, the Dockerfile frontend, and the Rust container base are
pinned by commit or digest. The workflow does not upload a container image or
publish to crates.io, PyPI, npm, or a Homebrew tap. GitHub's
[release guidance](https://docs.github.com/en/repositories/releasing-projects-on-github/managing-releases-in-a-repository)
also recommends attaching assets to a draft before publishing an immutable
release. Platform details follow the
[Rust linkage reference](https://doc.rust-lang.org/reference/linkage.html)
and the [runner inventory](https://github.com/actions/runner-images).

The Linux verification recorded for this change is local. Native macOS,
Windows, and Linux ARM64 workflow execution requires their runners. Workflow
definitions and format checks alone do not establish that those platforms
have passed. No release is published by editing these files.
