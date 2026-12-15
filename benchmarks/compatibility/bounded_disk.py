"""Isolated bounded disk transitions for the disposable DC-014 engine fixture."""

from pathlib import Path
import os
import shutil
import stat
import subprocess

SIZE_MIB = 320
SIZE_BYTES = SIZE_MIB * 1024 * 1024
ENTER = 'enter-bounded-disk'
LEAVE = 'leave-bounded-disk'
E2FS = Path('/opt/homebrew/opt/e2fsprogs/sbin')


def identity(path, *, directory=False):
    item = path.lstat()
    kind = stat.S_ISDIR if directory else stat.S_ISREG
    if (not kind(item.st_mode) or path.resolve(strict=True) != path
            or item.st_uid != os.geteuid() or (directory and stat.S_IMODE(item.st_mode) != 0o700)):
        raise RuntimeError('invalid private storage path')
    return item.st_dev, item.st_ino, item.st_size


class NativeDisk:
    def __init__(self, home, report, *, remaining_timeout=None):
        self.remaining_timeout = remaining_timeout
        self.home = home
        self.state = home / 'run/native-data'
        self.original = self.state.with_name('.dc014-original')
        self.temporary = self.state.with_name('.dc014-bounded')
        self.report = report
        self.saved = None

    def disk_tool(self, tool, *args):
        timeout = self.remaining_timeout(15) if self.remaining_timeout else 15
        subprocess.run([E2FS / tool, *args], timeout=timeout, check=True, capture_output=True)

    def transition(self, mode):
        if mode == ENTER:
            self.enter()
        elif mode == LEAVE:
            self.leave()
        else:
            raise ValueError('unknown bounded disk transition')

    def enter(self):
        identity(self.home, directory=True)
        identity(self.state, directory=True)
        if self.saved is not None or self.original.exists() or self.temporary.exists():
            raise RuntimeError('another bounded disk transition is pending')
        saved = identity(self.state / 'volume.raw')
        self.temporary.mkdir(mode=0o700)
        disk = self.temporary / 'volume.raw'
        try:
            with disk.open('xb') as output:
                disk.chmod(0o600)
                output.truncate(SIZE_BYTES)
            self.disk_tool('mke2fs', '-q', '-F', '-t', 'ext4', '-L', 'CJ_NATIVE_VOL', '-m', '0', disk)
            self.disk_tool('e2fsck', '-fn', disk)
            bounded = identity(disk)
            if bounded[2] != SIZE_BYTES:
                raise RuntimeError('native bounded disk size differs')
            self.state.rename(self.original)
            try:
                self.temporary.rename(self.state)
            except OSError:
                self.original.rename(self.state)
                raise
        finally:
            if self.temporary.exists():
                shutil.rmtree(self.temporary)
        self.saved = saved, bounded
        self.report['bounded_data_disk'] = {'bytes': SIZE_BYTES, 'type': 'ext4',
                                           'reserved_root_percent': 0}

    def leave(self):
        identity(self.state, directory=True)
        if self.saved is None or identity(self.original / 'volume.raw') != self.saved[0]:
            raise RuntimeError('native standard disk identity changed')
        if identity(self.state / 'volume.raw') != self.saved[1] or self.temporary.exists():
            raise RuntimeError('native bounded disk identity changed')
        self.state.rename(self.temporary)
        try:
            self.original.rename(self.state)
        except OSError:
            self.temporary.rename(self.state)
            raise
        if identity(self.state / 'volume.raw') != self.saved[0]:
            raise RuntimeError('native standard disk was not restored')
        try:
            self.disk_tool('e2fsck', '-fn', self.temporary / 'volume.raw')
        finally:
            shutil.rmtree(self.temporary)
        self.saved = None
        self.report['bounded_data_disk']['standard_disk_restored'] = True
        self.report['bounded_data_disk']['bounded_disk_removed'] = not self.temporary.exists()


class ReferenceDisk:
    image = '/tmp/cf-ref/dc014-data.raw'
    target = '/var/lib/conjet-reference/docker'

    def __init__(self, guest, report):
        self.guest = guest
        self.report = report
        self.saved = None

    def target_id(self):
        return self.guest('sudo', '-n', 'stat', '-c', '%d:%i', self.target, timeout=8)

    def transition(self, mode):
        if mode == ENTER:
            self.enter()
        elif mode == LEAVE:
            self.leave()
        else:
            raise ValueError('unknown bounded disk transition')

    def enter(self):
        if self.saved is not None:
            raise RuntimeError('another reference bounded disk transition is pending')
        self.guest('test', '!', '-e', self.image, timeout=8)
        original = self.target_id()
        self.guest('truncate', '-s', str(SIZE_BYTES), self.image, timeout=8)
        mounted = False
        try:
            self.guest('sudo', '-n', 'mke2fs', '-q', '-F', '-t', 'ext4', '-m', '0', self.image, timeout=15)
            self.guest('sudo', '-n', 'mount', '-t', 'ext4', '-o', 'loop,nosuid,nodev',
                       self.image, self.target, timeout=10)
            mounted = True
            witness = self.guest('findmnt', '-n', '-o', 'FSTYPE,MAJ:MIN', '--mountpoint',
                                 self.target, timeout=8).split()
            bounded = self.target_id()
            if (len(witness) != 2 or witness[0] != 'ext4' or bounded == original
                    or self.guest('stat', '-c', '%s', self.image, timeout=8) != str(SIZE_BYTES)):
                raise RuntimeError('reference bounded disk did not replace the standard mount')
        except BaseException:
            if mounted:
                self.guest('sudo', '-n', 'umount', '--', self.target, timeout=10)
            self.guest('rm', '--', self.image, timeout=8)
            raise
        self.saved = original, bounded
        self.report['bounded_data_disk'] = {'bytes': SIZE_BYTES, 'type': 'ext4',
                                           'reserved_root_percent': 0, 'guest_block_device': witness[1]}

    def leave(self):
        if self.saved is None or self.target_id() != self.saved[1]:
            raise RuntimeError('reference bounded mount was not active')
        self.guest('sudo', '-n', 'umount', '--', self.target, timeout=10)
        if self.target_id() != self.saved[0]:
            raise RuntimeError('reference standard disk was not restored')
        try:
            self.guest('sudo', '-n', 'e2fsck', '-fn', self.image, timeout=15)
        finally:
            self.guest('rm', '--', self.image, timeout=8)
        self.guest('test', '!', '-e', self.image, timeout=8)
        self.saved = None
        self.report['bounded_data_disk']['standard_disk_restored'] = True
        self.report['bounded_data_disk']['bounded_disk_removed'] = True
