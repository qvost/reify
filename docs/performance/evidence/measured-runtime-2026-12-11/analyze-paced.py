from pathlib import Path
import json
import statistics

base = Path(__file__).resolve().parent
run = base / 'paced-control-01'
summary = json.loads((run / 'summary.json').read_text())
assert summary['status'] == 'complete'
assert json.loads((run / 'integrity-final.json').read_text())['unchanged']
assert len(summary['results']) == 10
strata = ('api_small_miss_json', 'document_large_nostore_sse')
samples = {arm: [] for arm in ('baseline', 'candidate')}
waits = {arm: [] for arm in samples}
for result in summary['results']:
    assert result['useful'] == 200 and result['errors'] == 0
    directory = run / f"pair{result['pair']}-{result['arm']}"
    lifecycle = json.loads((directory / 'lifecycle.json').read_text())
    assert lifecycle['cleanup_ok'] and lifecycle['synthetic_token_file_removed']
    assert len(json.loads((directory / 'replies.json').read_text())) == 200
    samples[result['arm']].extend(json.loads((directory / 'samples.json').read_text()))
    waits[result['arm']].append(sum(v for k,v in result['telemetry_delta'].items()
        if k.startswith('reify_upstream_admission_wait_seconds_sum{')))

def quantiles(values):
    ordered = sorted(values)
    return {'n':len(ordered), **{key:ordered[int((len(ordered)-1)*fraction+.5)]
        for key,fraction in (('p50_ms',.5),('p95_ms',.95))}, 'p99_ms':None}

result = {'useful':2000, 'errors':0, 'strata':{}, 'admission_wait_seconds_per_200_calls':waits}
for stratum in strata:
    arms = {arm:quantiles([s['latency_ms'] for s in values if s['stratum'] == stratum])
            for arm,values in samples.items()}
    pairs = []
    for pair in range(1,6):
        medians = {row['arm']:row['strata'][stratum]['p50_ms']
                   for row in summary['results'] if row['pair'] == pair}
        pairs.append({'pair':pair, **medians, 'candidate_increase_ms':medians['candidate']-medians['baseline']})
    b,c = arms['baseline'],arms['candidate']
    result['strata'][stratum] = {'pooled':arms, 'pairs':pairs,
        'pooled_median_regression_over_both_10_percent_and_1_ms':c['p50_ms']>b['p50_ms']*1.1 and c['p50_ms']-b['p50_ms']>1,
        'pooled_p95_regression_over_both_15_percent_and_1_ms':c['p95_ms']>b['p95_ms']*1.15 and c['p95_ms']-b['p95_ms']>1}
assert all(not row['pooled_median_regression_over_both_10_percent_and_1_ms'] and
           not row['pooled_p95_regression_over_both_15_percent_and_1_ms'] for row in result['strata'].values())
(base / 'paced-analysis.json').write_text(json.dumps(result,indent=2)+'\n')
print(json.dumps(result,indent=2))
