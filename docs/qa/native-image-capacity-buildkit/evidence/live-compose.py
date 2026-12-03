import json,os,runpy,signal,subprocess,sys,time
from pathlib import Path
from types import SimpleNamespace
repo=Path.cwd();sys.path.insert(0,str(repo/'benchmarks'))
from compatibility import native_cold
from compatibility.run import remaining_case_timeout
launch=runpy.run_path(str(repo/'build-support/run-conjet-speedup.py'))
q=Path('/Volumes/ExternalSSD/dev_workspace/tmp/conjet-capacity-qa');profile='PATCH-COMPOSE-BUILD'

def lane(profile,connection,executable,identity,**kwargs):
 start=time.monotonic();root=connection.root;context=root/'context';context.mkdir()
 (context/'Dockerfile').write_text('FROM scratch\nCOPY proof /proof\n')
 (context/'proof').write_text('patched native build pipeline\n')
 compose=root/'compose.yml';compose.write_text('services:\n  worker:\n    build: ./context\n    image: patch-capacity-worker:latest\n')
 env={'PATH':'/opt/homebrew/bin:/usr/bin:/bin','HOME':str(root/'h'),'DOCKER_CONFIG':str(root/'docker'),'DOCKER_HOST':'unix://'+str(connection.endpoint),'TMPDIR':str(root/'tmp')}
 args=['/opt/homebrew/bin/docker','--config',str(root/'docker'),'--host',env['DOCKER_HOST'],'compose','--progress','plain','--project-name','patch-capacity','--file',str(compose),'build']
 runs=[]
 for n in range(2):
  begin=time.monotonic()
  with (q/f'compose-build-{n}.log').open('w') as log:
   p=subprocess.Popen(args,env=env,stdout=log,stderr=subprocess.STDOUT,start_new_session=True)
   try:code=p.wait(timeout=remaining_case_timeout(9))
   finally:
    if p.poll() is None:
     os.killpg(p.pid,signal.SIGKILL);p.wait(timeout=remaining_case_timeout(1))
  assert code==0,f'compose build {n} failed: {code}'
  runs.append(time.monotonic()-begin)
 peer=connection.peer(timeout=remaining_case_timeout(1))
 try:
  peer.request('GET','/v1.44/images/patch-capacity-worker:latest/json');response=peer.getresponse();body=response.read();assert response.status==200,body
 finally:peer.close()
 return {'endpoint_verified_after':connection.capture(executable)==identity,'cases':{profile:{'passed':True,'elapsed_seconds':time.monotonic()-start,'compose_build_seconds':runs,'image_import_verified':True}}}
args=SimpleNamespace(app=q/'stage/Conjet.app',evidence=q/'live-compose.json',compatibility_profile=profile,docker=Path('/opt/homebrew/bin/docker').resolve(),buildx=Path('/opt/homebrew/lib/docker/cli-plugins/docker-buildx').resolve(),compose=Path('/opt/homebrew/lib/docker/cli-plugins/docker-compose').resolve())
native_cold.record_lane=lane
raise SystemExit(native_cold.run_case(args,launch,launch['production']))
