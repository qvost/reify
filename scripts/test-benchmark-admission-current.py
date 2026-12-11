#!/usr/bin/env python3
"""Focused checks for admission measurement and retained complete replies."""
import importlib.util
from pathlib import Path
import tempfile
import unittest

SOURCE = Path(__file__).with_name('benchmark-admission-current.py')
SPEC = importlib.util.spec_from_file_location('admission_campaign', SOURCE)
CAMPAIGN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CAMPAIGN)


class AdmissionCampaignContracts(unittest.TestCase):
    def test_metric_parser_preserves_outcomes_and_histogram_buckets(self):
        text = '# TYPE ignored counter\nreify_upstream_admission_total{outcome="admitted"} 300\n' \
            'reify_upstream_admission_wait_seconds_bucket{outcome="admitted",le="+Inf"} 300\n' \
            'reify_upstream_admission_wait_seconds_sum{outcome="admitted"} 12.5\n'
        values = CAMPAIGN.metric_values(text)
        self.assertEqual(len(values), 3)
        self.assertEqual(values['reify_upstream_admission_total{outcome="admitted"}'], 300)
        self.assertEqual(values['reify_upstream_admission_wait_seconds_sum{outcome="admitted"}'], 12.5)

    def test_cold_and_expired_preparation_finishes_before_boundary(self):
        bench = CAMPAIGN.MIXED
        from unittest.mock import patch
        from collections import Counter
        events = []
        class Client:
            def __init__(self, *_):
                pass
            def close(self):
                pass
            def call(self, *_a, **_kw):
                events.append('seed')
                return {}, {'x-reify-cache': 'MISS'}
        calls = 0
        def ledger(_):
            nonlocal calls
            calls += 1
            if calls == 1:
                return []
            jobs = [name for name, weight in bench.WEIGHTS.items() for _ in range(weight)]
            bench.random.Random(bench.CONFIG['seed'] + 1).shuffle(jobs)
            return [{'target': bench.expected_origin_target(name, 0, 1, i), 'status': 200,
                     'conditional': False, 'violation': False,
                     'body_sha256': bench.hashlib.sha256(bench.encoded(bench.api_body('expired'))).hexdigest()}
                    for i, name in enumerate(jobs) if name == 'api_expired_json']
        def boundary():
            self.assertEqual(Counter(events), {'seed': 10})
            events.append('boundary')
            raise RuntimeError('stop at timed boundary')
        with tempfile.TemporaryDirectory() as temporary, \
             patch.object(bench, 'Rpc', Client), patch.object(bench, 'useful'), \
             patch.object(bench, 'request_spec', return_value=({}, 'mount')), \
             patch.object(bench, 'origin_ledger', side_effect=ledger):
            with self.assertRaisesRegex(RuntimeError, 'stop at timed boundary'):
                bench.batch({'port': 1, 'origin_port': 2, 'directory': Path(temporary)},
                            1, 0, 100, before_measurement=boundary)
        self.assertEqual(events[-1], 'boundary')


if __name__ == '__main__':
    unittest.main()
