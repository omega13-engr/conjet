import os,signal,subprocess,sys,time,json
start=time.monotonic();p=subprocess.Popen(sys.argv[1:],start_new_session=True)
timeout=False
try: code=p.wait(timeout=13)
except subprocess.TimeoutExpired:
 timeout=True;os.killpg(p.pid,signal.SIGKILL);code=p.wait(timeout=1)
elapsed=time.monotonic()-start
print(json.dumps({'elapsed_seconds':elapsed,'timeout':timeout,'exit_code':code,'child_reaped':p.poll() is not None}),flush=True)
sys.exit(code if not timeout and elapsed<=15 else 124)
