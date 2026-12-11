"""Investigate the two original guard signals without rescoring the mixed run."""
from collections import Counter
import importlib.util
import json
from pathlib import Path
import sys
import threading
import time

ROOT = Path('$WORKSPACE')
BASE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('admission_current', ROOT / 'scripts/benchmark-admission-current.py')
CURRENT = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = CURRENT
spec.loader.exec_module(CURRENT)
M = CURRENT.MIXED
STRATA = ('api_small_miss_json', 'document_large_nostore_sse')
COUNT, RATE, PAIRS = 200, 12, 5
BROWSER = Path('$HOME/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome')

def run():
    output = BASE / 'paced-control-01'
    output.mkdir(exist_ok=False)
    identity = {'script': M.sha(__file__), 'runner': M.sha(CURRENT.__file__),
                'fixture': M.sha(M.__file__), 'browser': M.sha(BROWSER),
                'builds': {arm: CURRENT.verify_build(BASE, arm) for arm in ('baseline', 'candidate')}}
    M.write_json(output / 'protocol.json', {
        'identities': identity, 'pairs': PAIRS, 'calls_per_arm_and_pair': COUNT,
        'strata': STRATA, 'rate_rps': RATE, 'concurrency': 1,
        'purpose': 'Resolve two pooled mixed c1 median guard signals. Original scores remain intact.',
        'acceptance': 'All full-output/origin/telemetry contracts; no pooled stratum median increase both >10% and >1ms; paired differences retained.',
        'limits': 'Two synthetic strata only; no capacity claim; p99 withheld below 1000 observations.'})
    results, failure = [], None
    try:
        with CURRENT.collector(output):
            for pair in range(PAIRS):
                order = ('baseline', 'candidate') if pair % 2 == 0 else ('candidate', 'baseline')
                for arm in order:
                    directory = output / f'pair{pair+1}-{arm}'
                    with M.session(BASE / arm / 'reify', BROWSER, directory) as state:
                        M.write_json(directory / 'controls.json', M.controls(state))
                        clients = {tenant: M.Rpc(state['port'], tenant) for tenant in ('a', 'b')}
                        samples, replies, expected = [], [], Counter()
                        before = CURRENT.metrics(state)
                        (directory / 'metrics-before.txt').write_text(before)
                        ledger_before = M.origin_ledger(state['origin_port'])
                        start = time.monotonic() + .25
                        event = threading.Event()
                        try:
                            for index in range(COUNT):
                                scheduled = start + index / RATE
                                event.wait(max(0, scheduled-time.monotonic()))
                                tenant = 'a' if (index//2) % 2 == 0 else 'b'
                                stratum = STRATA[index % 2]
                                params, mount = M.request_spec(state, stratum, tenant, f'p{pair}-c1-i{index}')
                                expected[M.expected_origin_target(stratum, pair, 1, index)] += 1
                                began = time.monotonic()
                                value, headers = clients[tenant].call('tools/call', params, f'paced-{index}', mount,
                                    stratum.endswith('sse'), absolute_deadline=start+M.CONFIG['batch_deadline_seconds'])
                                elapsed = (time.monotonic()-began)*1000
                                replies.append({'index': index, 'tenant': tenant, 'response': value, 'headers': headers})
                                M.useful(value, stratum)
                                M.require(headers.get('x-reify-cache') == 'MISS', 'paced control cache contract')
                                samples.append({'index': index, 'tenant': tenant, 'stratum': stratum,
                                    'latency_ms': elapsed, 'schedule_lag_ms': max(0, began-scheduled)*1000})
                        finally:
                            for client in clients.values():
                                client.close()
                            M.write_json(directory / 'replies.json', replies)
                            M.write_json(directory / 'samples.json', samples)
                        after = CURRENT.metrics(state)
                        (directory / 'metrics-after.txt').write_text(after)
                        old, new = CURRENT.metric_values(before), CURRENT.metric_values(after)
                        delta = {key: value-old.get(key, 0) for key,value in new.items()}
                        admissions = {k:v for k,v in delta.items() if k.startswith('reify_upstream_admission_total{')}
                        dispatches = sum(v for k,v in delta.items() if k.startswith('reify_dispatch_duration_seconds_count{'))
                        M.require(sum(admissions.values()) == dispatches == COUNT and
                            all('outcome="admitted"' in k or v == 0 for k,v in admissions.items()), 'paced telemetry contract')
                        ledger_after = M.origin_ledger(state['origin_port'])
                        M.write_json(directory / 'origin-before.json', ledger_before)
                        M.write_json(directory / 'origin-after.json', ledger_after)
                        exchanges = ledger_after[len(ledger_before):]
                        M.require(Counter(row['target'] for row in exchanges) == expected and
                            all(row.get('status') == 200 and not row.get('violation') for row in exchanges), 'paced origin contract')
                        result = {'arm': arm, 'pair': pair+1, 'useful': len(samples), 'errors': 0,
                            'telemetry_delta': delta,
                            'strata': {s:M.quantiles([x['latency_ms'] for x in samples if x['stratum']==s]) for s in STRATA}}
                        M.write_json(directory / 'result.json', result)
                        results.append(result)
                        print(json.dumps({k:result[k] for k in ('arm', 'pair', 'useful', 'strata')}), flush=True)
                    lifecycle = json.loads((directory / 'lifecycle.json').read_text())
                    M.require(lifecycle['cleanup_ok'] and lifecycle['synthetic_token_file_removed'], 'paced cleanup')
    except BaseException as exc:
        failure = {'type': type(exc).__name__, 'message': str(exc)}
        raise
    finally:
        M.write_json(output / 'summary.json', {'status':'failed' if failure else 'complete', 'failure':failure, 'results':results})
        unchanged = identity['script'] == M.sha(__file__) and identity['runner'] == M.sha(CURRENT.__file__) and \
            identity['fixture'] == M.sha(M.__file__) and identity['browser'] == M.sha(BROWSER) and all(
                CURRENT.verify_build(BASE, arm) == receipt for arm, receipt in identity['builds'].items())
        M.write_json(output / 'integrity-final.json', {'unchanged':unchanged})
        M.require(unchanged, 'paced control inputs changed')

if __name__ == '__main__':
    run()
