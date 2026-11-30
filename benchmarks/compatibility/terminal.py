"""Exercise a stock Docker CLI through an owned macOS pseudo-terminal."""

from contextlib import contextmanager
import errno
import fcntl
import os
import pty
import select
import signal
import struct
import subprocess
import termios
import time

if __package__:
    from .run import remaining_case_timeout
else:
    from run import remaining_case_timeout


class Terminal:
    def __init__(self, fd, process):
        self.fd = fd
        self.process = process
        self.output = bytearray()

    def read_until(self, marker):
        deadline = time.monotonic() + remaining_case_timeout(8)
        while marker not in self.output:
            if len(self.output) >= 8192:
                raise AssertionError('terminal output exceeded 8192 bytes')
            left = deadline - time.monotonic()
            if left <= 0 or not select.select([self.fd], [], [], left)[0]:
                raise AssertionError(f'waiting for {marker!r}, got {bytes(self.output)!r}')
            try:
                data = os.read(self.fd, 1024)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                data = b''
            if not data:
                status = self.process.wait(timeout=remaining_case_timeout(3))
                raise AssertionError(f'terminal exited {status} before {marker!r}, got {bytes(self.output)!r}')
            self.output.extend(data)


def resize(fd, rows, columns):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', rows, columns, 0, 0))


def kill_group(process):
    if process.poll() is None:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except (PermissionError, ProcessLookupError):
            if process.poll() is None:
                raise
    return process.wait(timeout=remaining_case_timeout(3))


@contextmanager
def terminal(args, env, root):
    master, slave = pty.openpty()
    try:
        try:
            resize(slave, 24, 80)
            process = subprocess.Popen(args, cwd=root, env=env, stdin=slave, stdout=slave,
                                       stderr=slave, start_new_session=True)
        finally:
            os.close(slave)
        try:
            yield Terminal(master, process)
        finally:
            kill_group(process)
    finally:
        os.close(master)
