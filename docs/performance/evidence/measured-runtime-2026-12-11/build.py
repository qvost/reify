from pathlib import Path
import argparse,hashlib,json,os,subprocess,shutil,time

def sha(path):return hashlib.sha256(Path(path).read_bytes()).hexdigest()
def inventory(root):return {p.relative_to(root).as_posix():sha(p) for p in sorted(root.rglob('*')) if p.is_file()}
p=argparse.ArgumentParser();p.add_argument('arm');args=p.parse_args()
base=Path(__file__).resolve().parent;out=base/args.arm;src=out/'source'
identity=inventory(src)
env={k:v for k,v in os.environ.items() if not k.startswith(('CARGO_PROFILE_','REIFY_')) and k not in ('RUSTFLAGS','CARGO_ENCODED_RUSTFLAGS','CARGO_INCREMENTAL')}
env.update(CARGO_TARGET_DIR='/tmp/reify-measured-runtime-20261211-target',CARGO_BUILD_JOBS='2')
cmd=['cargo','build','--manifest-path',str(src/'Cargo.toml'),'--package','reify-cli','--bin','reify','--release','--locked','--offline','--message-format=json-render-diagnostics']
start=time.time()
with (out/'cargo.jsonl').open('w') as log,(out/'cargo.stderr.log').open('w') as err:
 r=subprocess.run(cmd,env=env,stdout=log,stderr=err)
artifacts=[json.loads(l) for l in (out/'cargo.jsonl').read_text().splitlines() if l.startswith('{')]
artifacts=[a for a in artifacts if a.get('reason')=='compiler-artifact' and a.get('target',{}).get('name')=='reify' and a.get('executable')]
result={'command':cmd,'exit_code':r.returncode,'elapsed_seconds':time.time()-start,'source_before':identity,'source_after':inventory(src),'build_environment':{k:env[k] for k in ('CARGO_TARGET_DIR','CARGO_BUILD_JOBS')},'rustc':subprocess.check_output(['rustc','-Vv'],text=True),'cargo':subprocess.check_output(['cargo','-V'],text=True),'artifact':artifacts,'cargo_log_sha256':sha(out/'cargo.jsonl'),'stderr_sha256':sha(out/'cargo.stderr.log')}
if r.returncode==0:
 assert identity==result['source_after'] and len(artifacts)==1
 binary=out/'reify';shutil.copy2(artifacts[0]['executable'],binary);binary.chmod(0o555)
 result.update(binary=str(binary),binary_sha256=sha(binary),version=subprocess.check_output([str(binary),'--version'],text=True).strip())
(out/'build.json').write_text(json.dumps(result,indent=2)+'\n')
print(json.dumps({k:result[k] for k in ('exit_code','elapsed_seconds','binary_sha256') if k in result}),flush=True)
raise SystemExit(r.returncode)
