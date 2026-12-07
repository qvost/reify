"""Focused campaign contract tests. No products, namespaces or timing runs."""
import copy
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import bench_performance_campaign as campaign


class CampaignTests(unittest.TestCase):
    def test_arm_identity_requires_both_actual_toolchain_descriptions(self):
        identity = {'source_revision': 'a' * 40, 'source_tree_sha256': 'b' * 64,
                    'binary_sha256': 'c' * 64, 'profile': 'release',
                    'toolchain': {'rustc': 'rustc fixture identity', 'cargo': 'cargo fixture identity'},
                    'build_command': ['cargo', 'build', '--release']}
        with patch.object(campaign, 'read_json', return_value=identity), \
             patch.object(campaign.base, 'file_identity', return_value={'sha256': 'c' * 64}), \
             patch.object(campaign.base, 'read_regular', return_value=b'fixture'):
            campaign.arm_identity('binary', 'identity.json')
            for field in ('rustc', 'cargo'):
                for invalid in (None, '', '  ', {}, 12):
                    with self.subTest(field=field, invalid=invalid):
                        broken = copy.deepcopy(identity)
                        broken['toolchain'][field] = invalid
                        with patch.object(campaign, 'read_json', return_value=broken):
                            with self.assertRaises(campaign.base.Failure):
                                campaign.arm_identity('binary', 'identity.json')

    def test_renderer_identity_does_not_infer_missing_compiler(self):
        identity = {'base_commit': 'a' * 40, 'source_inventory_sha256': 'b' * 64,
                    'binary': {'sha256': 'c' * 64}, 'command': ['cargo', 'build', '--release'],
                    'cargo_vV': 'cargo fixture identity', 'rustc_vV': None}
        with patch.object(campaign, 'read_json', return_value=identity), \
             patch.object(campaign.base, 'file_identity', return_value={'sha256': 'c' * 64}):
            with self.assertRaises(campaign.base.Failure):
                campaign.arm_identity('binary', 'identity.json')

    def test_complete_alternating_blocks(self):
        for block in range(5):
            order = campaign.order(block)
            self.assertEqual(len(order), 8)
            self.assertEqual(set(order), {(w, a) for w in campaign.base.WORKLOADS for a in campaign.ARMS})
            for index in range(0, 8, 2):
                self.assertEqual(order[index][0], order[index + 1][0])
                self.assertNotEqual(order[index][1], order[index + 1][1])
        self.assertNotEqual(campaign.order(0)[-1][1], campaign.order(1)[-1][1])

    def test_raw_metadata_unchanged_and_supersession_explicit(self):
        raw = {'limits': list(campaign.base.LIMITS), 'overrides': {'renderer_browser': 'fresh per search execution'},
               'events': [{'response': {'result': {'content': 'complete output'}}}]}
        saved = copy.deepcopy(raw)
        candidate = campaign.corrected(raw, 'candidate')
        self.assertEqual(raw, saved)
        self.assertEqual(candidate['events'], raw['events'])
        self.assertEqual(candidate['renderer_lifetime']['runtime_attestation'], 'unverified')
        self.assertIn('pooled', candidate['overrides']['renderer_browser'])
        self.assertEqual(candidate['supersession']['raw_report'], 'report.json')

    def test_partial_outputs_or_missing_warm_calls_fail(self):
        phases = ['cold', 'warmup'] + [f'warm-{i:02}' for i in range(10)]
        report = {'workload': 'records', 'status': 'passed', 'cleanup': {'normal_cleanup': True},
                  'continuity': {'same_product_process': True, 'mounts': 1, 'driver_restarts': 0, 'driver_remounts': 0},
                  'calls': [{'phase': p, 'outcome': 'passed', 'answer': {'complete': True},
                             'request_check': {'authority_ok': True, 'fresh_work': True}} for p in phases]}
        self.assertTrue(campaign.acceptance(report, 10))
        report['calls'][3]['answer']['complete'] = False
        self.assertFalse(campaign.acceptance(report, 10))
        report['calls'][3]['answer']['complete'] = True
        report['calls'].pop()
        self.assertFalse(campaign.acceptance(report, 10))

    def test_negative_requires_real_execution_and_no_false_completion(self):
        report = {'workload': 'pending-search', 'status': 'passed', 'cleanup': {'normal_cleanup': True},
                  'calls': [{'phase': 'negative', 'outcome': 'expected_refusal'}],
                  'negative': {'execution_exercised': True, 'expected_refusal': True, 'false_completion': False}}
        self.assertTrue(campaign.acceptance(report, 1))
        report['negative']['execution_exercised'] = False
        self.assertFalse(campaign.acceptance(report, 1))

    def test_frozen_manifest_rejects_incomplete_acceptance_and_drift(self):
        contract = {'binary': 'fixed'}
        manifest = {'campaign_version': 1, 'accepted': True, 'contract': contract,
                    'validation': [{'arm': a, 'workload': w, 'accepted': True,
                                    'report_sha256': 'a', 'raw_report_sha256': 'b'}
                                   for a in campaign.ARMS for w in campaign.base.WORKLOADS]}
        campaign.validate_manifest(manifest, contract)
        with self.assertRaises(campaign.base.Failure):
            campaign.validate_manifest(manifest, {'binary': 'changed'})
        manifest['validation'].pop()
        with self.assertRaises(campaign.base.Failure):
            campaign.validate_manifest(manifest, contract)

    def test_manifest_cannot_overwrite(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'manifest.json'
            campaign.immutable(path, {'accepted': True})
            with self.assertRaises(FileExistsError):
                campaign.immutable(path, {'accepted': False})

    def test_control_regression_requires_complete_pairs(self):
        outcomes = [{'arm': arm, 'block': b, 'workload': w, 'accepted': True,
                     'warm_median_ns': 10_000_000 if arm == 'baseline' else 20_000_000}
                    for arm in campaign.ARMS for b in range(5) for w in ('document', 'records')]
        gates = campaign.regression_gates(outcomes, 5)
        self.assertTrue(all(v['status'] == 'failed' for v in gates.values()))
        outcomes[0]['accepted'] = False
        self.assertEqual(campaign.regression_gates(outcomes, 5)['document']['status'], 'inconclusive')


if __name__ == '__main__':
    unittest.main()
