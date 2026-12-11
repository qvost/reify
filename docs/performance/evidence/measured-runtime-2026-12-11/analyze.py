from pathlib import Path
import json,statistics,hashlib
base=Path(__file__).resolve().parent
run=base/'measure-pairs-01'
summary=json.loads((run/'summary.json').read_text())
assert summary['status']=='complete'
aggregate=json.loads((run/'aggregate.json').read_text())
rows=[]
for pair in range(1,6):
 row={'pair':pair}
 for arm in ('baseline','candidate'):
  cached=json.loads((run/f'pair{pair}-{arm}/cached.json').read_text())
  lifecycle=json.loads((run/f'pair{pair}-{arm}/lifecycle.json').read_text())
  assert cached['useful']==2000 and cached['errors']==0 and lifecycle['cleanup_ok']
  replies=json.loads((run/f'pair{pair}-{arm}/cached-replies.json').read_text())
  assert len(replies)==2000
  row[arm]={'cpu_ms':cached['resources']['gateway']['cpu_ms_per_useful_request'],
            'p50_ms':cached['latency']['p50_ms'],'p95_ms':cached['latency']['p95_ms'],
            'p99_ms':cached['latency']['p99_ms'],'client_cpu_ms':cached['resources']['client']['cpu_ms_per_useful_request'],
            'rss_bytes':cached['resources']['gateway']['observed_peak_rss_bytes'],
            'json_p50_ms':cached['json_latency']['p50_ms'],'sse_p50_ms':cached['sse_latency']['p50_ms']}
  for c in (1,8,32):
   mixed=json.loads((run/f'pair{pair}-{arm}/batch-c{c}.json').read_text())
   assert mixed['contract_ok'] and mixed['telemetry_contract_ok'] and mixed['summary']['useful']==400
   assert len(json.loads((run/f'pair{pair}-{arm}/replies-c{c}.json').read_text()))==400
 row['cpu_gain_ms']=row['baseline']['cpu_ms']-row['candidate']['cpu_ms']
 row['p50_gain_ms']=row['baseline']['p50_ms']-row['candidate']['p50_ms']
 rows.append(row)
result={'paired_cached':rows,'cached_arms':{},'mixed':{},'total_useful':32000,'errors':0}
for arm in ('baseline','candidate'):
 result['cached_arms'][arm]={}
 for field in rows[0][arm]:
  values=[row[arm][field] for row in rows]
  result['cached_arms'][arm][field]={'median':statistics.median(values),'min':min(values),'max':max(values),'all':values}
b,c=(result['cached_arms'][arm] for arm in ('baseline','candidate'))
gains=[row['cpu_gain_ms'] for row in rows]
result['cpu_acceptance']={'all_pairs_lower':all(g>0 for g in gains),'median_gain_ms':statistics.median(gains),
 'paired_gain_range_ms':max(gains)-min(gains),'median_cpu_reduction_percent':(b['cpu_ms']['median']-c['cpu_ms']['median'])*100/b['cpu_ms']['median']}
result['cpu_acceptance']['meets_declared_gain']=(result['cpu_acceptance']['all_pairs_lower'] and result['cpu_acceptance']['median_gain_ms']>result['cpu_acceptance']['paired_gain_range_ms'] and result['cpu_acceptance']['median_cpu_reduction_percent']>=5)
for concurrency,cell in aggregate['concurrency'].items():
 result['mixed'][concurrency]={'quality':cell['quality_gate'],'eligible_speedup':cell['scoped_improvement_eligible'],
  'per_stratum_regressions':cell['per_stratum_regressions'],'resources':cell['resource_regressions'],
  'tail_regressions':cell['tail_regressions'],'throughput_regression':cell['useful_throughput_regression_over_5_percent']}
 for arm in ('baseline','candidate'):
  trials=[row for row in summary['batches'] if row['arm']==arm and row['concurrency']==int(concurrency)]
  result['mixed'][concurrency][arm]={'useful':sum(row['useful'] for row in trials),'p50_ms':statistics.median(row['latency']['p50_ms'] for row in trials),'useful_rps_median':statistics.median(row['useful_rate'] for row in trials),'p50_range_ms':[min(row['latency']['p50_ms'] for row in trials),max(row['latency']['p50_ms'] for row in trials)],'gateway_cpu_ms_median':statistics.median(row['resources']['gateway']['cpu_ms_per_useful_request'] for row in trials)}
def quantiles(values):
 ordered=sorted(values)
 return {field:ordered[int((len(ordered)-1)*fraction+.5)] for field,fraction in [('p50_ms',.5),('p95_ms',.95),('p99_ms',.99)]}
result['cached_pooled']={}
for arm in ('baseline','candidate'):
 samples=[sample for pair in range(1,6) for sample in json.loads((run/f'pair{pair}-{arm}/cached-samples.json').read_text())]
 assert len(samples)==10000
 result['cached_pooled'][arm]={'all':quantiles([s['latency_ms'] for s in samples]),
  'json':quantiles([s['latency_ms'] for s in samples if not s['sse']]),
  'sse':quantiles([s['latency_ms'] for s in samples if s['sse']])}
bp,cp=(result['cached_pooled'][arm] for arm in ('baseline','candidate'))
latency_gains=[row['p50_gain_ms'] for row in rows]
result['cached_latency_acceptance']={'all_pairs_lower':all(g>0 for g in latency_gains),
 'median_p50_gain_ms':statistics.median(latency_gains),'paired_p50_gain_range_ms':max(latency_gains)-min(latency_gains),
 'pooled_p50_reduction_percent':(bp['all']['p50_ms']-cp['all']['p50_ms'])*100/bp['all']['p50_ms']}
result['cached_regression_guards']={
 'client_cpu_over_15_percent':c['client_cpu_ms']['median']>b['client_cpu_ms']['median']*1.15,
 'gateway_rss_over_both_15_percent_and_16_mib':c['rss_bytes']['max']>b['rss_bytes']['max']*1.15 and c['rss_bytes']['max']-b['rss_bytes']['max']>16*1024*1024,
 'complete_p50_over_both_10_percent_and_1_ms':cp['all']['p50_ms']>bp['all']['p50_ms']*1.1 and cp['all']['p50_ms']-bp['all']['p50_ms']>1,
 **{tail+'_over_both_15_percent_and_1_ms':cp['all'][tail]>bp['all'][tail]*1.15 and cp['all'][tail]-bp['all'][tail]>1 for tail in ('p95_ms','p99_ms')}}
(base/'result-analysis.json').write_text(json.dumps(result,indent=2)+'\n')
print(json.dumps({k:v for k,v in result.items() if k not in ('paired_cached','cached_arms')},indent=2))
