import argparse,hashlib,io,json,runpy,sys,tarfile,time
from pathlib import Path
from types import SimpleNamespace
repo=Path.cwd();sys.path.insert(0,str(repo/'benchmarks'))
from compatibility import native_cold
from compatibility.run import remaining_case_timeout
launch=runpy.run_path(str(repo/'build-support/run-conjet-speedup.py'))
q=Path('/Volumes/ExternalSSD/dev_workspace/tmp/conjet-capacity-qa')
profile='PATCH-IMAGE-CAPACITY'

def tar(files):
 out=io.BytesIO()
 with tarfile.open(fileobj=out,mode='w') as archive:
  for name,data in files.items():
   info=tarfile.TarInfo(name);info.size=len(data);info.mode=0o644;archive.addfile(info,io.BytesIO(data))
 return out.getvalue()

def lane(profile,connection,executable,identity,**kwargs):
 started=time.monotonic()
 def request(method,path,payload=None):
  peer=connection.peer(timeout=remaining_case_timeout(3))
  try:
   peer.request(method,path,payload,{'Content-Type':'application/x-tar'} if payload else {})
   response=peer.getresponse();body=response.read(1024*1024)
   assert response.status==200,(response.status,body[:500])
   return body
  finally:peer.close()
 layer=tar({'proof':b'capacity regression'})
 diff='sha256:'+hashlib.sha256(layer).hexdigest();ids=[]
 for batch in range(3):
  files={'layer.tar':layer};manifest=[]
  for n in range(batch*8,(batch+1)*8):
   config=json.dumps({'architecture':'arm64','os':'linux','config':{'Cmd':['/probe',str(n)]},'rootfs':{'type':'layers','diff_ids':[diff]}},sort_keys=True).encode()
   cid=hashlib.sha256(config).hexdigest();files[cid+'.json']=config;ids.append('sha256:'+cid)
   manifest.append({'Config':cid+'.json','RepoTags':[f'capacity-test:{n}'],'Layers':['layer.tar']})
  files['manifest.json']=json.dumps(manifest).encode()
  result=request('POST','/v1.44/images/load',tar(files))
  for row in result.splitlines():assert not json.loads(row).get('error'),row
 observed={row['Id'] for row in json.loads(request('GET','/v1.44/images/json?all=1'))}
 assert set(ids)<=observed,(len(ids),len(observed))
 connection=kwargs['restart_engine']();restarted=connection.capture(executable)
 assert restarted['version']==identity['version']
 observed={row['Id'] for row in json.loads(request('GET','/v1.44/images/json?all=1'))}
 assert set(ids)<=observed
 return {'endpoint_verified_after':connection.capture(executable)==restarted,'cases':{profile:{'passed':True,'elapsed_seconds':time.monotonic()-started,'imported_images':len(ids),'verified_after_vm_restart':True}}}

args=SimpleNamespace(app=q/'stage/Conjet.app',evidence=q/'live-capacity.json',compatibility_profile=profile,docker=Path('/opt/homebrew/bin/docker').resolve(),buildx=Path('/opt/homebrew/lib/docker/cli-plugins/docker-buildx').resolve(),compose=Path('/opt/homebrew/lib/docker/cli-plugins/docker-compose').resolve())
native_cold.record_lane=lane
native_cold.RESTART_CASES.add(profile)
raise SystemExit(native_cold.run_case(args,launch,launch['production']))
