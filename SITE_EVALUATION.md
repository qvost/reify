# Check public-site task completion

The evaluator runs named public read-only tasks through the actual Reify CLI.
It checks discovered tools and useful results. It does not compare performance
or estimate token savings. The controlled local benchmark remains documented
in [BENCHMARKS.md](BENCHMARKS.md).

## Run selected tasks

Build the CLI and validate the manifest without making network requests:

```sh
cargo build --locked -p reify-cli --offline
python3 scripts/eval_sites.py --binary ./target/debug/reify --list
```

The offline build requires cached dependencies. Use the executable's full path
when running from outside the checkout. Public execution requires an explicit
network opt-in:

```sh
python3 scripts/eval_sites.py --binary ./target/debug/reify --allow-network \
	--task hn-search --task python-search-asyncio \
	--output-dir /tmp/reify-sites-selected
```

Omit `--task` to run the full manifest. Use `--mode profile` or `--mode fresh`
to select one discovery mode. `--chromium /absolute/path/to/chrome` selects a
browser for fresh discovery. Profile tasks deliberately use a missing browser
path so an unnoticed browser fallback cannot pass their discovery check.

Use a new output directory for every run. Run the same selection again in a
different directory when checking consistency. The evaluator does not retry
failed tasks automatically.

Use this as an occasional diagnostic. Do not run it as an unattended monitoring
service against the public targets.

## Read the report

The versioned [task manifest](tests/fixtures/sites.json) fixes the task order,
targets, arguments, expected operations, and result assertions. Each selected
task first lists its tools, then invokes the selected tool in a second CLI
process. Fresh tasks therefore perform discovery twice. This is a task
completion check, not a single-mount timing measurement.

A task passes only when the expected read-only operation exists, its discovery
mode evidence agrees with the task, and all useful-data assertions pass. An exit
status of zero alone is insufficient. A document reader cannot substitute for a
required API tool. Profile tasks require embedded-profile provenance. Fresh
tasks use `--fresh` and reject profile provenance.

`report.json` contains machine-readable outcomes. `report.md` contains the same
outcomes for review. Failed and blocked tasks remain visible beside passes.
Omitted tasks are listed separately and never count as successful work. A blocked
upstream or unavailable browser is a verification gap.

The report records the checkout revision and dirty state, executed binary
version and SHA-256, and manifest SHA-256. The checkout revision identifies the
source being inspected. The binary digest identifies what ran. These fields
alone do not prove the binary was built from that checkout.

Reports retain assertion results and output byte counts and digests. They do
not save raw upstream responses or subprocess diagnostics. Public execution
uses isolated profile and cache directories and removes ambient Reify,
telemetry, and proxy settings.

## Bounds and limits

The evaluator runs sequentially. Each CLI process has a default 45-second
deadline, configurable from 5 to 120 seconds with `--timeout`, and a combined
2 MiB output cap. It stops its owned process on timeout or excess output and
allows bounded cleanup before forcing termination. On POSIX, each invocation
starts a new session. Cleanup gives Reify six seconds after SIGINT, then
terminates its remaining process group with TERM and KILL. Descendants that
create another process group or session are outside this boundary. Windows
cleanup is limited to the direct process and requires Python 3.12 or later for
nonblocking pipe capture.

The public manifest permits HTTPS targets without URL credentials or fragments.
API tools require read-only GET provenance. Known document readers are also
allowed. The evaluator does not submit forms, send mutations, bypass challenges,
or use personal account credentials.

Public sites can change, deny requests, or limit traffic. Keep those outcomes
in the report. Change an assertion only when the task's actual contract changes,
and explain the change. This manifest does not establish support for arbitrary
websites or for protocols absent from its selected tasks.

## Verify the evaluator offline

```sh
python3 scripts/test_eval_sites.py
```

The focused tests use disposable executable fixtures and require no public
network, browser, model account, or API key. They check meaningful results,
incomplete search pages, discovery provenance, process bounds, environment
isolation, and report accounting. A passing harness test does not establish
that a live website task passed.
