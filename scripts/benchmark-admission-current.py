#!/usr/bin/env python3
"""Measure sealed current builds with the existing complete-call mixed fixture."""
import argparse
from contextlib import contextmanager
import hashlib
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
import multiprocessing
import os
from pathlib import Path
import shutil
import threading
import time
import tomllib

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location('mixed', ROOT / 'scripts/benchmark-production-mixed.py')
MIXED = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MIXED)


def snapshot(root):
    return {p.relative_to(root).as_posix(): MIXED.sha(p)
            for p in sorted(root.rglob('*')) if p.is_file()}


def verify_build(base, arm):
    directory = base / arm
    receipt = json.loads((directory / 'build.json').read_text())
    binary = directory / 'reify'
    MIXED.require(receipt['exit_code'] == 0 and receipt['source_before'] ==
                  receipt['source_after'] == snapshot(directory / 'source'), 'source/build mismatch')
    MIXED.require(receipt['binary_sha256'] == MIXED.sha(binary), 'binary changed')
    MIXED.require(receipt['cargo_log_sha256'] == MIXED.sha(directory / 'cargo.jsonl'), 'build log changed')
    MIXED.require(binary.stat().st_mode & 0o222 == 0, 'binary must be read-only')
    return receipt


def metrics(state):
    connection = HTTPConnection('127.0.0.1', state['port'], timeout=5)
    try:
        connection.request('GET', '/metrics', headers={
            'Authorization': 'Bearer fixture-tenant-a-local-only', 'x-reify-tenant': 'a'})
        response = connection.getresponse()
        body = response.read(2 * MIXED.MIB).decode()
        MIXED.require(response.status == 200 and response.getheader('Cache-Control') == 'no-store',
                      'enabled authenticated metrics unavailable')
        return body
    finally:
        connection.close()


def metric_values(text):
    result = {}
    for line in text.splitlines():
        if line and not line.startswith('#'):
            key, value = line.rsplit(' ', 1)
            result[key] = float(value)
    return result


def cached_documents(state, pair):
    """Complete cached calls isolate measured text work without changing the mix."""
    clients = {tenant: MIXED.Rpc(state['port'], tenant) for tenant in ('a', 'b')}
    before_metrics = metric_values(metrics(state))
    before_ledger = MIXED.origin_ledger(state['origin_port'])
    samples, resources, replies = [], [], []
    finished = threading.Event()
    def monitor():
        while not finished.wait(.05):
            resources.append(MIXED.resource_sample(state['gateway'], state['origin']))
    watcher = threading.Thread(target=monitor, daemon=True)
    resources.append(MIXED.resource_sample(state['gateway'], state['origin']))
    watcher.start()
    started = time.monotonic()
    try:
        for index in range(2000):
            tenant = 'a' if index % 2 == 0 else 'b'
            sse = index % 4 < 2
            params, mount = MIXED.request_spec(state, 'document_large_hit_json', tenant, 'stable')
            before = time.monotonic()
            value, headers = clients[tenant].call('tools/call', params, f'cached-{index}', mount, sse,
                                                  absolute_deadline=started + MIXED.CONFIG['batch_deadline_seconds'])
            elapsed = (time.monotonic() - before) * 1000
            replies.append({'id': index, 'tenant': tenant, 'sse': sse, 'response': value, 'headers': headers})
            MIXED.useful(value, 'document_large_hit_json')
            MIXED.require(headers.get('x-reify-cache') == 'HIT', 'cached call missed')
            samples.append({'index': index, 'tenant': tenant, 'sse': sse, 'latency_ms': elapsed})
    finally:
        elapsed = time.monotonic() - started
        resources.append(MIXED.resource_sample(state['gateway'], state['origin']))
        finished.set()
        watcher.join(timeout=2)
        for client in clients.values():
            client.close()
        MIXED.write_json(state['directory'] / 'cached-replies.json', replies)
        MIXED.write_json(state['directory'] / 'cached-samples.json', samples)
    MIXED.require(not watcher.is_alive(), 'cached monitor cleanup failed')
    after = metric_values(metrics(state))
    delta = {key: value - before_metrics.get(key, 0) for key, value in after.items()}
    MIXED.require(MIXED.origin_ledger(state['origin_port']) == before_ledger, 'cached calls repeated origin work')
    MIXED.require(all(value == 0 for key, value in delta.items()
                      if key.startswith(('reify_upstream_admission_total{',
                                         'reify_dispatch_duration_seconds_count{'))),
                  'cached calls admitted upstream work')
    result = {'pair': pair + 1, 'useful': len(samples), 'errors': 0, 'elapsed_seconds': elapsed,
              'latency': MIXED.quantiles([s['latency_ms'] for s in samples]),
              'json_latency': MIXED.quantiles([s['latency_ms'] for s in samples if not s['sse']]),
              'sse_latency': MIXED.quantiles([s['latency_ms'] for s in samples if s['sse']]),
              'telemetry_delta': delta, 'resource_samples': resources, 'resources': {}}
    for role in ('gateway', 'origin', 'client'):
        observed = [sample[role] for sample in resources if sample[role]]
        result['resources'][role] = {
            'cpu_ms_per_useful_request': (observed[-1]['cpu_seconds'] - observed[0]['cpu_seconds']) * 1000 / len(samples),
            'observed_peak_rss_bytes': max(sample['rss_bytes'] for sample in observed)}
    MIXED.write_json(state['directory'] / 'cached.json', result)
    return result


def serve_collector(directory, ready, stop):
    exports = []
    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            self.connection.settimeout(5)
            length = int(self.headers.get('Content-Length', 0))
            MIXED.require(0 <= length <= 8 * MIXED.MIB, 'OTLP payload exceeds bound')
            body = self.rfile.read(length)
            exports.append({'path': self.path, 'bytes': length,
                            'sha256': hashlib.sha256(body).hexdigest()})
            self.send_response(200)
            self.send_header('Content-Length', '0')
            self.end_headers()
        def log_message(self, *_):
            pass
    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    server.timeout = .1
    ready.send(server.server_port)
    ready.close()
    try:
        while not stop.is_set():
            server.handle_request()
    finally:
        server.server_close()
        MIXED.write_json(directory / 'otlp-exports.json', exports)


@contextmanager
def collector(directory):
    context = multiprocessing.get_context('spawn')
    ready, publish = context.Pipe(duplex=False)
    stop = context.Event()
    worker = context.Process(target=serve_collector, args=(directory, publish, stop))
    worker.start()
    publish.close()
    old = {key: os.environ.get(key) for key in ('OTEL_EXPORTER_OTLP_ENDPOINT', 'RUST_LOG')}
    try:
        MIXED.require(ready.poll(10), 'collector readiness deadline exceeded')
        port = ready.recv()
        ready.close()
        os.environ['OTEL_EXPORTER_OTLP_ENDPOINT'] = f'http://127.0.0.1:{port}'
        os.environ['RUST_LOG'] = 'info'
        yield
    finally:
        ready.close()
        for key, value in old.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value
        stop.set()
        worker.join(timeout=10)
        if worker.is_alive():
            worker.terminate()
            worker.join(timeout=2)
        MIXED.write_json(directory / 'collector-cleanup.json', {
            'pid': worker.pid, 'exitcode': worker.exitcode, 'alive': worker.is_alive()})
        MIXED.require(not worker.is_alive() and worker.exitcode == 0, 'collector cleanup failed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('mode', choices=('diagnosis', 'measure'))
    parser.add_argument('--builds', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--chromium', type=Path, required=True)
    args = parser.parse_args()
    base, output = args.builds.resolve(), args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    shutil.copy2(__file__, output / 'runner.py')
    shutil.copy2(MIXED.__file__, output / 'fixture.py')
    arms = ('baseline',) if args.mode == 'diagnosis' else ('baseline', 'candidate')
    receipts = {arm: verify_build(base, arm) for arm in arms}
    baseline = receipts['baseline']
    for arm, receipt in receipts.items():
        MIXED.require(all(receipt[key] == baseline[key] for key in ('rustc', 'cargo', 'build_environment')),
                      'build settings differ between arms')
        MIXED.require(receipt['source_before']['Cargo.lock'] == baseline['source_before']['Cargo.lock'],
                      'dependency lock differs between arms')
        profile = tomllib.loads((base / arm / 'source/Cargo.toml').read_text())['profile']['release']
        MIXED.require(profile == {'opt-level': 3, 'lto': 'fat', 'codegen-units': 1,
                                 'panic': 'abort', 'strip': True}, 'production release profile changed')
    identities = {'runner': MIXED.sha(__file__), 'fixture': MIXED.sha(MIXED.__file__),
                  'browser': MIXED.sha(args.chromium), 'builds': receipts}
    MIXED.write_json(output / 'frozen.json', {'identities': identities, 'config': MIXED.CONFIG,
        'mode': args.mode, 'telemetry': 'same enabled OTLP and authenticated Prometheus in both arms',
        'cpu_profile': 'proc CPU ticks, thread wait channels, admission and dispatch stage histograms',
        'limitations': 'shared workstation, synthetic weights, closed loop is not capacity'})
    original_rpc, replies = MIXED.Rpc, []
    class RecordingRpc(original_rpc):
        def call(self, method, params, request_id, *a, **kw):
            result = super().call(method, params, request_id, *a, **kw)
            if str(request_id).startswith('sample-'):
                replies.append({'tenant': self.tenant, 'id': request_id,
                                'response': result[0], 'headers': result[1]})
            return result
    MIXED.Rpc = RecordingRpc
    batches, cached, failure = [], [], None
    try:
        with collector(output):
            for pair in range(1 if args.mode == 'diagnosis' else 5):
                order = arms if pair % 2 == 0 else tuple(reversed(arms))
                for arm in order:
                    directory = output / f'pair{pair + 1}-{arm}'
                    with MIXED.session(base / arm / 'reify', args.chromium, directory) as state:
                        MIXED.write_json(directory / 'controls.json', MIXED.controls(state))
                        for concurrency in (1, 8, 32):
                            replies.clear()
                            stage_boundary = {}
                            def before_measurement():
                                stage_boundary['metrics'] = metrics(state)
                            try:
                                result = MIXED.batch(state, concurrency, pair, 400, args.mode == 'diagnosis',
                                                     before_measurement=before_measurement)
                            finally:
                                MIXED.write_json(directory / f'replies-c{concurrency}.json', replies)
                            path = directory / f'batch-c{concurrency}.json'
                            MIXED.write_json(path, result)
                            before = stage_boundary['metrics']
                            (directory / f'metrics-c{concurrency}-before.txt').write_text(before)
                            after = metrics(state)
                            (directory / f'metrics-c{concurrency}-after.txt').write_text(after)
                            old, new = metric_values(before), metric_values(after)
                            result['telemetry_delta'] = {key: value - old.get(key, 0) for key, value in new.items()}
                            delta = result['telemetry_delta']
                            admissions = {key: value for key, value in delta.items()
                                          if key.startswith('reify_upstream_admission_total{')}
                            dispatches = sum(value for key, value in delta.items()
                                             if key.startswith('reify_dispatch_duration_seconds_count{'))
                            expected = sum(result['summary']['origin_counts'].values())
                            result['telemetry_contract_ok'] = sum(admissions.values()) == expected == dispatches and \
                                all('outcome="admitted"' in key or value == 0 for key, value in admissions.items())
                            result['scoring'] = args.mode == 'measure'
                            result['contract_ok'] = result['summary']['errors'] == 0 and \
                                result['summary']['useful'] == 400 and not result['summary']['count_errors'] and \
                                result['telemetry_contract_ok']
                            result['summary']['contract_ok'] = result['contract_ok']
                            MIXED.write_json(path, result)
                            summary = result['summary']
                            batches.append({'arm': arm, 'pair': pair + 1, 'concurrency': concurrency,
                                            'path': str(path), **summary})
                            print(json.dumps({'arm': arm, 'pair': pair + 1, 'c': concurrency,
                                'useful': summary['useful'], 'errors': summary['errors'],
                                'elapsed_s': summary['elapsed_seconds'], 'p50_ms': summary['latency']['p50_ms'],
                                'strata_ms': {k:v['latency']['p50_ms'] for k,v in summary['strata'].items()}}), flush=True)
                            MIXED.require(result['contract_ok'], 'complete useful-output or origin-work contract failed')
                        if args.mode == 'measure':
                            result = cached_documents(state, pair)
                            cached.append({'arm': arm, **result})
                            print(json.dumps({'arm': arm, 'pair': pair + 1, 'cached': result['useful'],
                                'p50_ms': result['latency']['p50_ms'],
                                'gateway_cpu_ms': result['resources']['gateway']['cpu_ms_per_useful_request']}), flush=True)
                    lifecycle = json.loads((directory / 'lifecycle.json').read_text())
                    MIXED.require(lifecycle['cleanup_ok'] and lifecycle['synthetic_token_file_removed'], 'cleanup failed')
        if args.mode == 'measure':
            MIXED.aggregate(output, batches)
    except BaseException as exc:
        failure = {'type': type(exc).__name__, 'message': str(exc)}
        raise
    finally:
        MIXED.Rpc = original_rpc
        MIXED.write_json(output / 'summary.json', {'batches': batches, 'cached': cached,
            'status': 'failed' if failure else 'complete', 'failure': failure})
        unchanged = all(verify_build(base, arm) == receipts[arm] for arm in arms)
        unchanged = unchanged and identities['runner'] == MIXED.sha(__file__) and \
            identities['fixture'] == MIXED.sha(MIXED.__file__) and identities['browser'] == MIXED.sha(args.chromium)
        MIXED.write_json(output / 'integrity-final.json', {'unchanged': unchanged})
        MIXED.require(unchanged, 'measurement inputs changed')


if __name__ == '__main__':
    main()
