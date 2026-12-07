#!/usr/bin/env python3
"""Baseline/candidate Reify campaign. Validate, freeze, then measure; never build binaries.

Each --*-identity JSON records source_revision, source_tree_sha256, binary_sha256,
profile='release', toolchain (nonblank rustc and cargo strings), and build_command.
These are supplied build provenance, not runtime attestation. Archive the build evidence.
"""
import argparse
import copy
import json
import os
from pathlib import Path
import re
import resource
import statistics
import subprocess
import sys
import time

import bench_mcp as base

ARMS = ('baseline', 'candidate')
LIFETIME = {'baseline': 'fresh renderer process per search execution',
            'candidate': 'tenant-scoped pooled renderer process with fresh request contexts'}
OWNED = ('bench_performance_campaign.py', 'test_bench_performance_campaign.py')


def order(block):
    return [(work, ARMS[0] if side == 'reify' else ARMS[1])
            for work, side in base.block_order(block)]


def read_json(path, limit=32 * base.MIB):
    return base.json_load(base.read_regular(Path(path), limit), limit)


def immutable(path, value):
    data = base.canonical(value)
    base.require(len(data) <= 32 * base.MIB, 'resource_limit', 'campaign JSON bound')
    with Path(path).open('xb') as stream:
        stream.write(data)
    Path(path).chmod(0o400)


def arm_identity(binary, path):
    identity = read_json(path, base.MIB)
    actual = base.file_identity(binary)
    # Accept the renderer lane's archived build evidence without rewriting it.
    supplied = identity
    if 'base_commit' in identity:
        identity = {**identity, 'source_revision': identity['base_commit'],
                    'source_tree_sha256': identity.get('source_inventory_sha256'),
                    'binary_sha256': identity.get('binary', {}).get('sha256'),
                    'profile': 'release' if '--release' in identity.get('command', []) else None,
                    'toolchain': {'rustc': identity.get('rustc_vV'), 'cargo': identity.get('cargo_vV')},
                    'build_command': identity.get('command')}
    base.require(isinstance(identity, dict) and
                 re.fullmatch(r'[0-9a-f]{40}', identity.get('source_revision', '')) and
                 re.fullmatch(r'[0-9a-f]{64}', identity.get('source_tree_sha256', '')) and
                 identity.get('binary_sha256') == actual['sha256'] and
                 identity.get('profile') == 'release' and
                 isinstance(identity.get('toolchain'), dict) and
                 all(isinstance(identity['toolchain'].get(name), str) and
                     bool(identity['toolchain'][name].strip()) for name in ('rustc', 'cargo')) and
                 isinstance(identity.get('build_command'), list) and bool(identity['build_command']) and
                 all(isinstance(v, str) for v in identity['build_command']),
                 'setup_error', 'incomplete or mismatched arm build identity')
    return {'binary': actual, 'supplied_build_provenance': supplied,
            'provenance_sha256': base.digest(base.read_regular(path, base.MIB)),
            'source_to_binary_attestation': 'supplied build evidence; not independently reproduced'}


def contract(args, setup):
    common = base.frozen_contract(argparse.Namespace(
        reify=args.baseline, chromium=args.chromium, tokenizer=args.tokenizer,
        comparator_setup=args.comparator_setup), setup)
    return {'campaign_version': 1, 'worker_method_version': base.METHOD_VERSION,
            'worker_contract': common,
            'driver_files': {name: base.digest(base.read_regular(Path(__file__).with_name(name), base.MIB))
                             for name in OWNED},
            'arms': {arm: arm_identity(getattr(args, arm), getattr(args, arm + '_identity')) for arm in ARMS},
            'renderer_policy': LIFETIME, 'renderer_policy_evidence': 'configured arm contract, unverified at runtime',
            'blocks': args.blocks, 'order': [order(i) for i in range(args.blocks)],
            'boundary': {'same_product_process': True, 'mounts_per_session': 1,
                         'fresh_discovery': True, 'cold': 1, 'warmup': 1, 'warm_calls': 10, 'pace_ms': 100},
            'regression_gate': {'workloads': ['document', 'records'],
                                'fraction': 0.20, 'absolute_ns': 5_000_000,
                                'rule': 'fail if median block warm latency increase exceeds both thresholds'},
            'profile_lane': 'separate, one block, one warm call; excluded from timing decisions'}


def acceptance(report, warm_calls):
    negative = report.get('workload') == 'pending-search'
    phases = ['negative'] if negative else ['cold', 'warmup'] + [f'warm-{i:02}' for i in range(warm_calls)]
    calls = report.get('calls', [])
    if report.get('status') != 'passed' or [c.get('phase') for c in calls] != phases:
        return False
    if not report.get('cleanup', {}).get('normal_cleanup') or report.get('fixture_violations'):
        return False
    if report.get('cleanup', {}).get('fixture', {}).get('capacity_rejections', 0):
        return False
    if negative:
        n = report.get('negative', {})
        return (calls[0].get('outcome') == 'expected_refusal' and n.get('execution_exercised') is True
                and n.get('expected_refusal') is True and n.get('false_completion') is False)
    continuity = report.get('continuity', {})
    return (continuity.get('same_product_process') is True and continuity.get('mounts') == 1
            and continuity.get('driver_restarts') == 0 and continuity.get('driver_remounts') == 0
            and all(c.get('outcome') == 'passed' and c.get('answer', {}).get('complete') is True
                    and c.get('request_check', {}).get('authority_ok') is True
                    and c.get('request_check', {}).get('fresh_work') is True for c in calls))


def corrected(report, arm):
    """Keep raw worker bytes intact. Supersede only its static lifetime descriptions."""
    view = copy.deepcopy(report)
    old_limit = 'Reify warm server search calls include each product-created fresh renderer browser.'
    view['limits'] = [v for v in view.get('limits', []) if v != old_limit]
    view['limits'].append('Renderer lifetime below is configured policy, not runtime attestation.')
    view.setdefault('overrides', {})['renderer_browser'] = LIFETIME[arm]
    view['renderer_lifetime'] = {'configured_policy': LIFETIME[arm], 'runtime_attestation': 'unverified'}
    view['supersession'] = {'raw_report': 'report.json',
                           'fields': ['limits: static fresh renderer sentence', 'overrides.renderer_browser'],
                           'reason': 'Inherited worker describes the historical fresh renderer only. '
                                     'This view reports the arm contract without claiming observed lifetime.'}
    view['campaign_arm'] = arm
    return view


def worker(spec):
    code = base.run_worker(spec)
    root = Path(spec['root'])
    report = read_json(root / 'report.json')
    view = corrected(report, spec['arm'])
    view['raw_report_sha256'] = base.digest(base.read_regular(root / 'report.json', 32 * base.MIB))
    immutable(root / 'campaign-session.json', view)
    return code


def session(args, setup, root, mode, block, work, arm):
    trial = root / f'block-{block}-{work}-{arm}'
    trial.mkdir(mode=0o700)
    spec = {'root': str(trial), 'mode': mode, 'side': 'reify', 'arm': arm, 'workload': work,
            'block': block, 'setup_root': str(args.comparator_setup.resolve()), 'setup': setup,
            'warm_calls': 10 if mode == 'measure' else 1,
            'reify': str(getattr(args, arm).resolve()), 'chromium': str(args.chromium.resolve()),
            'tokenizer': str(args.tokenizer.resolve())}
    immutable(trial / 'worker-input.json', spec)
    argv = ['/usr/bin/unshare', '--user', '--map-current-user', '--keep-caps', '--net', '--pid',
            '--fork', '--kill-child=SIGKILL', '--mount-proc', '--', sys.executable, '-B',
            str(Path(__file__).resolve()), '--_worker', str(trial / 'worker-input.json')]
    invocation = base.run_bounded(argv, trial,
        {'PATH': '/usr/bin:/bin', 'LANG': 'C.UTF-8', 'LC_ALL': 'C.UTF-8', 'TZ': 'UTC'},
        time.monotonic() + (38 if work == 'pending-search' else 668), 65536)
    immutable(trial / 'namespace-invocation.json', invocation)
    path = trial / 'campaign-session.json'
    report = read_json(path) if path.exists() else {'calls': [], 'status': 'failed'}
    passed = (invocation['exit_code'] == 0 and 'failure_class' not in invocation
              and acceptance(report, spec['warm_calls']))
    return {'arm': arm, 'block': block, 'workload': work, 'accepted': passed,
            'report': str(path.relative_to(root)),
            'report_sha256': base.digest(base.read_regular(path, 32 * base.MIB)) if path.exists() else None,
            'raw_report_sha256': report.get('raw_report_sha256'),
            'warm_median_ns': statistics.median([c['elapsed_ns'] for c in report['calls']
                if c['phase'].startswith('warm-')]) if passed and work != 'pending-search' else None}


def validate_manifest(manifest, current):
    base.require(manifest.get('campaign_version') == 1 and manifest.get('accepted') is True
                 and base.canonical(manifest.get('contract')) == base.canonical(current),
                 'setup_error', 'unaccepted manifest or frozen contract drift')
    outcomes = manifest.get('validation', [])
    base.require(len(outcomes) == 8 and
                 {(r['arm'], r['workload']) for r in outcomes} ==
                 {(arm, work) for arm in ARMS for work in base.WORKLOADS} and
                 all(r.get('accepted') is True and r.get('report_sha256') and r.get('raw_report_sha256')
                     for r in outcomes), 'setup_error', 'incomplete functional validation')


def regression_gates(outcomes, blocks):
    gates = {}
    for work in ('document', 'records'):
        values = {arm: [r['warm_median_ns'] for r in outcomes if r['arm'] == arm
                       and r['workload'] == work and r['accepted']] for arm in ARMS}
        complete = all(len(v) == blocks for v in values.values())
        medians = {arm: statistics.median(v) for arm, v in values.items()} if complete else {}
        regression = complete and medians['candidate'] - medians['baseline'] > 5_000_000 and \
            medians['candidate'] > medians['baseline'] * 1.20
        gates[work] = {'status': 'failed' if regression else 'passed' if complete else 'inconclusive',
                       'median_block_warm_ns': medians, 'block_warm_ns': values}
    return gates


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group(required=True)
    for mode in ('validate-only', 'measure', 'profile-only'):
        modes.add_argument('--' + mode, action='store_true')
    for name in ('baseline', 'candidate', 'baseline-identity', 'candidate-identity', 'chromium',
                 'tokenizer', 'comparator-setup', 'output-dir'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--blocks', type=int, default=5)
    parser.add_argument('--frozen-manifest', type=Path)
    parser.add_argument('--manifest-sha256')
    parser.add_argument('--experiment-id', required=True)
    args = parser.parse_args()
    base.require(sys.platform == 'linux' and 5 <= args.blocks <= 10 and
                 re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9._-]{0,63}', args.experiment_id),
                 'setup_error', 'Linux, 5..10 blocks and bounded experiment ID required')
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    root = args.output_dir.absolute()
    root.mkdir(mode=0o700)
    result = {'campaign_version': 1, 'experiment_id': args.experiment_id, 'status': 'failed'}
    try:
        setup = base.verify_setup(args.comparator_setup.resolve())
        current = contract(args, setup)
        pins = read_json(base.PINS, base.MIB)
        base.require(current['worker_contract']['binaries']['chromium']['sha256'] == pins['browser_sha256'],
                     'setup_error', 'browser pin mismatch')
        mode = 'validate' if args.validate_only else 'profile' if args.profile_only else 'measure'
        result.update(mode=mode, contract=current)
        if mode != 'validate':
            base.require(args.frozen_manifest and args.manifest_sha256, 'setup_error', 'frozen manifest required')
            data = base.read_regular(args.frozen_manifest, 32 * base.MIB)
            base.require(base.digest(data) == args.manifest_sha256, 'setup_error', 'manifest digest mismatch')
            validate_manifest(base.json_load(data, 32 * base.MIB), current)
            result['accepted_manifest_sha256'] = args.manifest_sha256
        outcomes = []
        for block in range(args.blocks if mode == 'measure' else 1):
            for work, arm in order(block):
                # Detect changed bytes/provenance before each independent session.
                base.require(base.canonical(contract(args, setup)) == base.canonical(current),
                             'setup_error', 'campaign input drift')
                outcomes.append(session(args, setup, root, mode, block, work, arm))
                base.Sanitizer().write(root / 'progress.json', {'outcomes': outcomes})
        accepted = all(r['accepted'] for r in outcomes)
        result['outcomes'] = outcomes
        if mode == 'measure':
            result['regression_gates'] = regression_gates(outcomes, args.blocks)
            accepted &= all(g['status'] == 'passed' for g in result['regression_gates'].values())
        if mode == 'validate' and accepted:
            manifest = {'campaign_version': 1, 'accepted': True, 'contract': current, 'validation': outcomes}
            immutable(root / 'accepted-manifest.json', manifest)
            result['manifest_sha256'] = base.digest(base.canonical(manifest))
        result['status'] = 'passed' if accepted else 'failed'
    except (base.Failure, OSError, ValueError, KeyError, subprocess.SubprocessError) as exc:
        result['failure'] = base.failure_record(exc, 'campaign')
    immutable(root / 'campaign-report.json', result)
    print(json.dumps({'status': result['status'], 'output_dir': str(root),
                      'manifest_sha256': result.get('manifest_sha256')}))
    return 0 if result['status'] == 'passed' else 1


if __name__ == '__main__':
    try:
        if len(sys.argv) == 3 and sys.argv[1] == '--_worker':
            resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
            sys.exit(worker(read_json(sys.argv[2], 2 * base.MIB)))
        sys.exit(main())
    except Exception as exc:
        print(json.dumps({'status': 'failed', 'failure_class': getattr(exc, 'kind', 'setup_error'),
                          'detail': type(exc).__name__}), file=sys.stderr)
        sys.exit(1)
