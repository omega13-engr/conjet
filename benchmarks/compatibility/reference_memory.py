"""Measure the host process running the private Lima VZ reference guest."""

import os
from pathlib import Path
import socket
import stat
import subprocess


def resident_bytes(lima, lima_home, launcher):
    instance = lima_home / 'r'
    pidfile, endpoint = (instance / name for name in ('ha.pid', 'ha.sock'))
    for path, predicate in ((pidfile, stat.S_ISREG), (endpoint, stat.S_ISSOCK)):
        info = path.lstat()
        if (path.resolve(strict=True) != path or info.st_uid != os.geteuid()
                or not predicate(info.st_mode)):
            raise RuntimeError('the reference hostagent witness is outside the owned instance')
    pid_text = pidfile.read_text().strip()
    if not pid_text.isdecimal() or int(pid_text) <= 1:
        raise RuntimeError('missing reference hostagent PID')
    pid = int(pid_text)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as channel:
        channel.settimeout(3)
        channel.connect(str(endpoint))
        if channel.getsockopt(0, 2) != pid:
            raise RuntimeError('the reference hostagent control socket does not match its PID')
    result = subprocess.run(['/bin/ps', '-p', str(pid), '-o', 'ppid=,rss=,comm='],
                            capture_output=True, text=True, timeout=5, check=True)
    ppid, rss, executable = result.stdout.strip().split(None, 2)
    if (pid != launcher.pid and int(ppid) != launcher.pid
            or launcher.poll() is not None
            or Path(executable).resolve(strict=True) != lima.resolve(strict=True)
            or int(rss) <= 0):
        raise RuntimeError('the measured process is not the private Lima VZ owner')
    return int(rss) * 1024
