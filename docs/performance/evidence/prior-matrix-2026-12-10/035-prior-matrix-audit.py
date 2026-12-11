"""Audit saved Service04 receipts only. Does not import or execute Reify code."""

from collections import Counter
import hashlib
import json
from pathlib import Path
import sys
import tarfile
import tomllib


EVIDENCE = Path('$HOME/.t3/worktrees/reify/perf-zero-error-evidence-20261210/private/production-speed-20261210')
OUTPUT = Path(__file__).with_name('035-prior-matrix-evidence.json')


def read(path):
    return json.loads(path.read_text())


def sha(path):
    digest = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(block)
    return digest.hexdigest()


def target(sample, pair, concurrency):
    name = sample['stratum']
    if 'hit' in name:
        return None
    if name.startswith('api_'):
        mode = 'large-nostore' if 'large' in name else 'expired' if 'expired' in name else 'small-miss'
        nonce = f"p{pair}-c{concurrency}-i{sample['index']}" if mode in ('expired', 'small-miss') else 'stable'
        return '/api/' + mode + '?nonce=' + nonce
    return '/docs/' + ('small-nostore' if 'small' in name else 'large-nostore')


def encoded(value):
    return json.dumps(value, separators=(',', ':'), sort_keys=True).encode()


def inventory(root):
    rows, digest = [], hashlib.sha256()
    for path in sorted(root.rglob('*'), key=lambda p: p.relative_to(root).as_posix()):
        assert not path.is_symlink()
        if path.is_dir():
            continue
        assert path.is_file() and path.stat().st_nlink == 1
        name, body = path.relative_to(root).as_posix(), path.read_bytes()
        rows.append({'path': name, 'sha256': hashlib.sha256(body).hexdigest(),
                     'size_bytes': len(body), 'mode': path.stat().st_mode & 0o777})
        digest.update(name.encode() + b'\0' + body)
    return rows, digest.hexdigest()


def identity_and_cleanup():
    p, root = EVIDENCE, Path('$WORKSPACE')
    c = root / 'target/reify-evidence/production-speed-20261210'
    comp = c / 'candidate-composite-03'
    h = Path('$HOME/.t3/worktrees/reify/perf-mixed-api-document-suite/private/production-20261209-attempt-02')
    worktree = p.parent.parent
    static = {k: p / v for k, v in {
        'service_contracts': 'test-measurement-service-04.py',
        'service_contract_log': 'measurement-service-04-contract-tests-04.log',
        'builder': 'build-candidate-04.py', 'service': 'measurement-service-04.py',
        'matrix_engine': 'measurement-service-03.py', 'service_unit': 'reify-measurement-04.service',
        'correction_patch': 'umask-replay-correction-01.patch', 'correction_manifest': 'umask-replay-correction-01.json',
        'protocol': 'protocol.md', 'prior_profiles': 'historical-profiles-after-rerun.json',
        'profile_before': 'temp-profiles-before-service-04.json',
        'prior_partials_manifest': 'prior-partials-manifest-service-03.json',
        'service03_diagnosis': 'measurement-service-03-diagnosis.json',
        'service03_release': 'measurement-service-03-resource-release.json'}.items()}
    static.update({k: c / v for k, v in {
        'composite_archive': 'candidate-composite-03/candidate-source.tar',
        'composite_sidecar': 'candidate-composite-03/candidate-source.json',
        'composite_freeze': 'candidate-composite-03/freeze-receipt.json',
        'composite_patch': 'candidate-composite-03/umask-replay-correction.patch',
        'composite_base_archive': 'base-v0.2.9.tar', 'source_before_manifest': 'source-before.json',
        'prior13_patch': 'prior13-integration.patch', 'runtime_patch': 'runtime-integration.patch',
        'harness_v4_patch': 'harness-integration-v4.patch',
        'runtime_status': 'runtime-status.md', 'regression_status': 'regression-status.md'}.items()})
    static.update(runner=worktree / 'scripts/benchmark-production-mixed.py',
                  contracts=worktree / 'scripts/test-benchmark-production-mixed.py',
                  python_runtime=Path(sys.executable).resolve(), flock_binary=Path('/usr/bin/flock'),
                  chromium=Path('$HOME/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome'),
                  baseline_v028=h / 'bin/reify-v0.2.8', baseline_v028_receipt=h / 'reify-v0.2.8-receipt.json',
                  baseline_v029=h / 'bin/reify-v0.2.9', baseline_v029_receipt=h / 'reify-v0.2.9-receipt.json',
                  runtime_release=Path('$HOME/.t3/worktrees/reify/fix-admission-speed-20261210/private/runtime-admission-20261210-attempt01/release-receipt.json'),
                  regression_release=Path('$HOME/.t3/worktrees/reify/perf-latency-cause-20261210/private/latency-cause-20261210/resource-release.json'))
    service = read(p / 'measurement-service-04-result.json')
    grant = read(p / 'measurement-service-04-grant-02.json')
    frozen = read(p / 'measurement-service-04-frozen-inputs.json')
    actual_static = {k: sha(v) for k, v in static.items()}
    assert actual_static == service['input_hashes_before'] == grant['input_hashes'] == frozen['static_inputs']
    assert sha(p / 'measurement-service-04-frozen-inputs.json') == service['frozen_inputs_sha256']
    assert inventory(p / 'candidate-build-03')[0] == frozen['build_tree']
    assert inventory(p / 'candidate-preflight-02')[0] == frozen['preflight_tree']
    assert {name: sha(p / name) for name in frozen['execution_files']} == frozen['execution_files']
    partials = read(p / 'prior-partials-manifest-service-03.json')
    for row in partials['files']:
        file = p / row['path']
        assert sha(file) == row['sha256'] and file.stat().st_size == row['size_bytes']
        assert file.stat().st_mode & 0o777 == row['mode']
    assert all((p / row['path']).is_dir() and (p / row['path']).stat().st_mode & 0o777 == row['mode']
               for row in partials['directories'])
    historical = read(p / 'historical-input-hashes.json')
    assert all(sha(Path(row['path'])) == row['sha256'] and Path(row['path']).stat().st_size == row['bytes']
               and oct(Path(row['path']).stat().st_mode & 0o777) == row['mode'] for row in historical)
    identities = []
    for receipt_path in [h / 'reify-v0.2.8-receipt.json', h / 'reify-v0.2.9-receipt.json', p / 'candidate-build-03/receipt.json']:
        receipt = read(receipt_path)
        binary, source = Path(receipt['binary_path']), receipt['source_identity']
        assert sha(binary) == receipt['binary_sha256'] and binary.stat().st_mode & 0o222 == 0
        source_root, archive = Path(source['source_path']), Path(source['archive_path'])
        source_rows, tree_hash = inventory(source_root)
        assert tree_hash == source['source_tree_sha256'] and sha(archive) == source['archive_sha256']
        tar_rows, tar_inventory = [], []
        with tarfile.open(archive) as snapshot:
            assert len({m.name for m in snapshot}) == len(snapshot.getmembers())
            for m in sorted(snapshot.getmembers(), key=lambda m: m.name):
                assert m.isdir() or m.isfile()
                row = {'path': m.name, 'size_bytes': m.size, 'mode': m.mode & 0o777,
                       'kind': 'directory' if m.isdir() else 'file'}
                if m.isfile():
                    body = snapshot.extractfile(m).read()
                    assert body == (source_root / m.name).read_bytes()
                    row['sha256'] = hashlib.sha256(body).hexdigest()
                    tar_rows.append({k: v for k, v in row.items() if k != 'kind'})
                tar_inventory.append(row)
            if source.get('kind') != 'reify-composite-source-v1':
                assert snapshot.pax_headers['comment'] == receipt['source_commit']
        assert {r['path'] for r in tar_rows} == {r['path'] for r in source_rows}
        for key, name in [('manifest_sha256', 'Cargo.toml'), ('lock_sha256', 'Cargo.lock'),
                          ('cli_manifest_sha256', 'crates/reify-cli/Cargo.toml'),
                          ('cli_src_sha256', 'crates/reify-cli/src/main.rs')]:
            assert sha(source_root / name) == source[key]
        if source.get('kind') == 'reify-composite-source-v1':
            sidecar = read(Path(source['sidecar_path']))
            assert sha(Path(source['sidecar_path'])) == source['sidecar_sha256'] == sha(comp / 'candidate-source.json')
            assert source_rows == tar_rows == sidecar['members']
            assert tar_inventory == sidecar['tar_members']
            assert tree_hash == sidecar['source_tree_sha256'] == frozen['candidate_source_tree_sha256']
            assert all(sha(Path(layer['patch_path'])) == layer['patch_sha256'] for layer in sidecar['layers'])
            for value in [sidecar['base_archive'], sidecar['preserved_input']]:
                assert sha(Path(value['path'])) == value['sha256']
            profile = tomllib.loads((source_root / 'Cargo.toml').read_text())['profile']['release']
            assert profile == {'opt-level': 3, 'lto': 'fat', 'codegen-units': 1, 'panic': 'abort', 'strip': True}
        evidence_path = Path(receipt['build_evidence_path'])
        evidence = read(evidence_path)
        assert sha(evidence_path) == receipt['build_evidence_sha256']
        assert evidence['source_before'] == evidence['source_after'] == source and evidence['cargo_exit'] == 0
        assert evidence['artifact_sha256'] == sha(binary) and evidence['tools_before'] == evidence['tools_after']
        assert sha(Path(evidence['cargo_log_path'])) == evidence['cargo_log_sha256']
        log = [json.loads(line) for line in Path(evidence['cargo_log_path']).read_text().splitlines() if line.startswith('{')]
        assert evidence['cargo_artifact'] in log
        assert evidence['cargo_artifact']['profile']['opt_level'] == '3'
        assert not evidence['cargo_artifact']['profile']['test']
        assert all(flag in receipt['build_command'] for flag in ['--release', '--locked', '--offline', 'CARGO_BUILD_JOBS=2'])
        assert hashlib.sha256(encoded({'source': source, 'binary_sha256': sha(binary),
                                      'build_evidence_sha256': sha(evidence_path)})).hexdigest() == receipt['immutable_snapshot_sha256']
        identities.append({'receipt_path': str(receipt_path), 'receipt_sha256': sha(receipt_path),
                           'binary_sha256': sha(binary), 'source_tree_sha256': tree_hash,
                           'source_archive_sha256': sha(archive), 'source_files': len(source_rows),
                           'tar_members': len(tar_inventory), 'cargo_artifact_fresh': evidence['cargo_artifact']['fresh'],
                           'immutable_snapshot_sha256': receipt['immutable_snapshot_sha256']})
    sessions, integrity = [], []
    for directory in ['candidate-preflight-02', 'release-v028-measure-04', 'release-v029-measure-04']:
        run = p / directory
        metadata, sealed = read(run / 'metadata.json'), read(run / 'integrity-final.json')
        assert sealed['before'] == sealed['after'] and sealed['verified']
        assert sha(static['runner']) == sealed['before']['runner_sha256'] == metadata['script_sha256']
        for arm, receipt in metadata['build_receipts'].items():
            expected = next(i for i in identities if i['binary_sha256'] == metadata['binaries'][arm]['sha256'])
            assert receipt == read(Path(expected['receipt_path']))
            assert expected['receipt_sha256'] == sealed['before']['receipt_sha256'][arm]
            assert expected['binary_sha256'] == sealed['before']['binaries'][arm]
            assert expected['immutable_snapshot_sha256'] == sealed['before']['immutable_snapshots'][arm]
        integrity.append({'run': directory, 'sha256': sha(run / 'integrity-final.json'), 'verified_independently': True})
        for session in sorted(run.glob('pair*')):
            lifecycle, controls = read(session / 'lifecycle.json'), read(session / 'controls.json')
            assert lifecycle['cleanup_ok'] and lifecycle['synthetic_token_file_removed']
            assert len(lifecycle['cleanup']) == 2 and all(not r['alive'] and not r['process_group_alive'] for r in lifecycle['cleanup'])
            assert not lifecycle['gateway_descendants_after_discovery']
            assert len(controls['useful_checks']) == 16 and len(controls['first_use']) == 16 and controls['auth_policy_refusals'] == 6
            sessions.append({'path': str(session), 'lifecycle_sha256': sha(session / 'lifecycle.json'),
                             'controls_sha256': sha(session / 'controls.json'), 'cleanup_ok': True})
    before_profiles = read(p / 'temp-profiles-before-service-04.json')['paths']
    profiles = {}
    for name in ['temp-profiles-after-preflight-service-04.json', 'temp-profiles-after-v028-service-04.json',
                 'temp-profiles-after-service-04.json', 'temp-profiles-at-exit-service-04.json']:
        profiles[name] = read(p / name)['paths'] == before_profiles
    assert all(profiles.values())
    release, held, acquire, probe = [read(p / ('measurement-service-04-' + n + '.json'))
                                     for n in ['resource-release', 'resource-held', 'resource-acquire', 'post-release-probe']]
    assert acquire['pid'] == held['pid'] == release['pid'] == service['service_pid']
    assert acquire['lock_inode'] == held['lock_inode'] == 351 and held['lock_identity_verified']
    assert sha(p / 'measurement-service-04-grant-02.json') == acquire['grant_sha256'] == held['grant_sha256'] == service['grant_sha256']
    assert sha(p / 'measurement-service-04-resource-held.json') == release['held_receipt_sha256'] == service['held_receipt_sha256']
    assert sha(p / 'measurement-service-04-resource-release.json') == probe['release_sha256']
    assert sha(p / 'measurement-service-04-post-release-probe.json') == service['post_release_probe_sha256']
    assert sha(p / 'temp-profiles-after-service-04.json') == release['profile_after_sha256']
    pre_release = {k: v for k, v in service.items() if k not in ['post_release_probe_exit', 'post_release_probe_free', 'post_release_probe_sha256']}
    assert hashlib.sha256((json.dumps(pre_release, indent=2, sort_keys=True) + '\n').encode()).hexdigest() == release['result_sha256_before_release']
    assert release['state'] == 'RELEASED' and release['input_integrity'] and probe['free'] and probe['exit_code'] == 0
    candidate_rows = read(comp / 'candidate-source.json')['members']
    root_differences = [{'path': r['path'], 'candidate_sha256': r['sha256'], 'root_sha256': sha(root / r['path'])}
                        for r in candidate_rows if sha(root / r['path']) != r['sha256']]
    mode_differences = [{'path': r['path'], 'candidate_mode': r['mode'], 'root_mode': (root / r['path']).stat().st_mode & 0o777}
                        for r in candidate_rows if (root / r['path']).stat().st_mode & 0o777 != r['mode']]
    assert {r['path'] for r in root_differences} == {'scripts/benchmark-production-mixed.py', 'scripts/test-benchmark-production-mixed.py'}
    return {'static_input_count': len(static), 'static_input_hashes_match_recorded_before_grant_and_freeze': True,
            'static_inputs': {k: {'path': str(v), 'sha256': actual_static[k]} for k, v in static.items()},
            'build_tree_rows_checked': len(frozen['build_tree']), 'preflight_tree_rows_checked': len(frozen['preflight_tree']),
            'execution_files_checked': len(frozen['execution_files']), 'sealed_identities': identities,
            'preserved_partial_files_checked': len(partials['files']),
            'preserved_partial_directories_checked': len(partials['directories']),
            'historical_input_files_checked': len(historical),
            'run_integrity': integrity, 'sessions': sessions, 'profiles_match': profiles,
            'historical_profiles_missing_at_service04_start_and_exit': [r['path'] for r in before_profiles if not r['exists']],
            'release_chain_verified': True, 'release_result_hash_reproduced_by_removing_three_post_probe_fields': True,
            'root_content_differences': root_differences, 'root_mode_differences': mode_differences,
            'limits': ['Intermediate patch checkpoints were not reconstructed or re-executed in this audit.',
                       'Cleanup and lock checks describe retained execution-time receipts, not current live process or lock state.']}


def audit():
    result = read(EVIDENCE / 'measurement-service-04-result.json')
    cells, groups, manifest, healthy_c1 = [], {}, {}, []
    service_records = {(r['comparison'], r['pair'], r['arm'], r['concurrency']): r
                       for r in result['completed_cell_records']}
    for label, directory in [('preflight', 'candidate-preflight-02'),
                             ('v0.2.8', 'release-v028-measure-04'),
                             ('v0.2.9', 'release-v029-measure-04')]:
        root = EVIDENCE / directory
        summary = read(root / 'summary.json')
        expected = {(p, a, c) for p in (range(1, 2) if label == 'preflight' else range(1, 6))
                    for a in (['candidate'] if label == 'preflight' else ['baseline', 'candidate'])
                    for c in (1, 8, 32)}
        actual = {(r['pair'], r['arm'], r['concurrency']) for r in summary['batches']}
        assert actual == expected and len(summary['batches']) == len(expected)
        expected_strata = {'api_small_miss_json': 60, 'api_large_nostore_sse': 40,
                          'api_large_projected_nostore_json': 60, 'api_small_hit_sse': 60,
                          'api_expired_json': 40, 'document_small_nostore_json': 60,
                          'document_large_nostore_sse': 40, 'document_large_hit_json': 40}
        assert {Path(r['path']) for r in summary['batches']} == set(root.glob('pair*/batch-c*.json'))
        for row in summary['batches']:
            file = Path(row['path'])
            raw = read(file)
            samples = raw['samples']
            assert len(samples) == 400 and {s['index'] for s in samples} == set(range(400))
            counts = {key: sum(bool(s.get(key)) for s in samples)
                      for key in ['offered', 'dispatched', 'completed', 'useful']}
            counts.update(errors=counts['offered'] - counts['useful'],
                          transport_errors=counts['offered'] - counts['completed'],
                          refusals=sum(bool(s.get('refused')) for s in samples),
                          tool_errors=sum(bool(s.get('tool_error')) for s in samples),
                          not_offered=400 - counts['offered'])
            for key, value in counts.items():
                assert value == row[key] == raw['summary'][key], (file, key)
            assert all(not s['useful'] or (s['offered'] and s['dispatched'] and s['completed']
                                          and s.get('body_sha256') and not s.get('error')) for s in samples)
            assert Counter(s['tenant'] for s in samples) == {'a': 200, 'b': 200}
            assert Counter(s['stratum'] for s in samples) == expected_strata
            for name, reported in row['strata'].items():
                selected = [s for s in samples if s['stratum'] == name]
                for key in ['offered', 'completed', 'useful']:
                    assert sum(bool(s[key]) for s in selected) == reported[key]
                assert sum(s['offered'] and not s['useful'] for s in selected) == reported['errors']
            pair, arm, concurrency = row['pair'], row['arm'], row['concurrency']
            nonce_pair = pair - 1
            want = Counter(t for s in samples if (t := target(s, nonce_pair, concurrency)))
            observed = Counter(r['target'] for r in raw['origin_ledger'])
            errors = Counter(s.get('error') for s in samples if not s['useful'])
            failed_messages = Counter(block['text'] for s in samples if not s['useful']
                                      for block in s.get('failed_response', {}).get('result', {}).get('content', []))
            expected_contract = counts['useful'] == 400 and not raw['summary']['count_errors']
            assert row['contract_ok'] == raw['contract_ok'] == expected_contract
            assert sum(want.values()) == 300 and not (observed - want)
            assert sum((want - observed).values()) == counts['errors']
            assert len(raw['untimed_expiry_seed']) == len(raw['untimed_expiry_seed_origin_ledger']) == 40
            assert not any(r.get('violation') for r in raw['origin_ledger'])
            if label != 'preflight':
                record = service_records[label, pair, arm, concurrency]
                assert record['useful'] == counts['useful'] and record['errors'] == counts['errors']
                assert record['status'] == ('complete' if expected_contract else 'failed_contract')
                receipt = EVIDENCE / 'release-service-04-cell-receipts' / f'{label}-pair{pair}-{arm}-c{concurrency}-complete.json'
                assert read(receipt)['record'] == record
                manifest[str(receipt)] = sha(receipt)
            resources = {}
            for role in ['gateway', 'client', 'origin']:
                observations = [r[role] for r in raw['resource_samples'] if r.get(role)]
                cpu = observations[-1]['cpu_seconds'] - observations[0]['cpu_seconds']
                peak = max(r['rss_bytes'] for r in observations)
                reported = row['resources'][role]
                assert abs(cpu - reported['cpu_seconds']) < 1e-9
                assert peak == reported['observed_peak_rss_bytes']
                resources[role] = {'cpu_seconds': cpu, 'observed_peak_rss_bytes': peak}
            item = {'comparison': label, 'pair': pair, 'arm': arm, 'concurrency': concurrency,
                    'batch_path': str(file), 'batch_sha256': sha(file), **counts,
                    'contract_ok': expected_contract, 'count_errors': raw['summary']['count_errors'],
                    'origin_requests': len(raw['origin_ledger']),
                    'origin_missing_count': sum((want - observed).values()),
                    'origin_extra_count': sum((observed - want).values()),
                    'origin_authority_violations': sum(bool(r.get('violation')) for r in raw['origin_ledger']),
                    'failed_sample_errors': dict(errors), 'failed_rpc_messages': dict(failed_messages),
                    'resources': resources}
            cells.append(item)
            group = groups.setdefault((label, arm, concurrency), Counter())
            group.update({key: value for key, value in counts.items()})
            manifest[str(file)] = item['batch_sha256']
        for file in [root / 'summary.json', root / 'metadata.json', root / 'integrity-final.json']:
            manifest[str(file)] = sha(file)
        if label != 'preflight':
            outcome = next(r for r in result['comparisons'] if r['comparison'] == label)
            for arm in ['candidate', 'baseline']:
                assert outcome[arm + '_errors'] == sum(c['errors'] for c in cells if c['comparison'] == label and c['arm'] == arm)
            pooled = {}
            for arm in ['candidate', 'baseline']:
                values = sorted(s['latency_ms'] for row in summary['batches'] if row['arm'] == arm and row['concurrency'] == 1
                                for s in read(Path(row['path']))['samples'] if s['useful'])
                pooled[arm] = values[int((len(values) - 1) * .5 + .5)]
                assert pooled[arm] == summary['aggregate']['concurrency']['1']['pooled_arms'][arm]['latency']['p50_ms']
            pairs = summary['aggregate']['concurrency']['1']['paired_mixed_batch_p50']
            assert not summary['aggregate']['concurrency']['1']['scoped_improvement_eligible']
            healthy_c1.append({'comparison': label, 'pooled_p50_ms': pooled,
                               'candidate_gain_ms_by_pair': [r['candidate_gain_ms'] for r in pairs],
                               'scoped_improvement_eligible': False})
    assert len(service_records) == 60
    wal = [json.loads(line) for line in (EVIDENCE / 'release-service-04-cell.wal').read_text().splitlines()]
    assert len(wal) == 120
    for kind in ['cell-write-ahead', 'cell-complete']:
        rows = [r for r in wal if r['kind'] == kind]
        assert len(rows) == 60
        if kind == 'cell-write-ahead':
            assert {(r['comparison'], r['pair'], r['arm'], r['concurrency']) for r in rows} == set(service_records)
        else:
            assert all(r['record'] == service_records[r['record']['comparison'], r['record']['pair'],
                                                       r['record']['arm'], r['record']['concurrency']] for r in rows)
    output = {'schema_version': 1, 'method': 'Independent Python stdlib reads of saved receipts. No product execution.',
              'evidence_root': str(EVIDENCE), 'matrix_cells_audited': 60, 'preflight_cells_audited': 3,
              'matrix_samples_audited': 24000, 'preflight_samples_audited': 1200,
              'count_summary_service_cell_and_wal_checks': 'passed',
              'useful_semantics_limit': 'Counts recomputed from retained per-request useful flags and digest presence. Successful timed response bodies are not retained, so their full oracle cannot be independently replayed.',
              'groups': [{'comparison': k[0], 'arm': k[1], 'concurrency': k[2], **v}
                         for k, v in sorted(groups.items())],
              'healthy_c1': healthy_c1, 'cells': cells, 'manifest': manifest,
              'identity_and_cleanup': identity_and_cleanup(), 'problems': []}
    OUTPUT.write_text(json.dumps(output, indent=2, sort_keys=True) + '\n')
    print(json.dumps({'groups': output['groups'], 'cells': len(cells), 'output': str(OUTPUT)}, indent=2))


if __name__ == '__main__':
    audit()
