// PID 1 for the full-system x86_64 appliance. The bootstrap execs dockerd
// so the power button can stop Docker before any of its container processes.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <linux/input.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/signalfd.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void poweroff(void) {
    sync();
    if (mount(NULL, "/", NULL, MS_REMOUNT | MS_RDONLY, NULL) < 0)
        perror("conjet: remount root");
    reboot(RB_POWER_OFF);
    for (;;) pause();
}

static void mount_fs(const char *name, const char *path, unsigned long flags, const char *data) {
    if ((mkdir(path, 0755) && errno != EEXIST) || mount(name, path, name, flags, data)) {
        perror(path);
        poweroff();
    }
}

static int power_button(void) {
    // Only listen to the ACPI power button, never a keyboard device.
    for (int i = 0; i < 32; i++) {
        char path[48];
        snprintf(path, sizeof(path), "/dev/input/event%d", i);
        int fd = open(path, O_RDONLY | O_CLOEXEC | O_NONBLOCK);
        if (fd < 0) continue;
        struct input_id id;
        unsigned char keys[KEY_MAX / 8 + 1] = {0};
        if (ioctl(fd, EVIOCGID, &id) == 0 && id.bustype == BUS_HOST &&
            ioctl(fd, EVIOCGBIT(EV_KEY, sizeof(keys)), keys) > 0 &&
            (keys[KEY_POWER / 8] & (1 << (KEY_POWER % 8)))) return fd;
        close(fd);
    }
    return -1;
}

static long milliseconds(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

// Lima increases the backing device to the profile size. Resize through
// the mounted ext4 filesystem, without opening its block device for writes.
static void grow_root(void) {
    struct stat device, root;
    struct statfs fs;
    unsigned long long bytes;
    int dev = open("/dev/vda", O_RDONLY | O_CLOEXEC);
    int dir = open("/", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (dev < 0 || dir < 0 || fstat(dev, &device) || fstat(dir, &root) ||
        device.st_rdev != root.st_dev || fstatfs(dir, &fs) || fs.f_type != 0xef53 ||
        ioctl(dev, BLKGETSIZE64, &bytes) || bytes < 1ULL << 29) {
        fprintf(stderr, "conjet: invalid root volume\n");
        poweroff();
    }
    unsigned long long blocks = bytes / fs.f_bsize;
    // EXT4_IOC_RESIZE_FS is missing from older distributions' UAPI headers.
    if (ioctl(dir, _IOW('f', 16, unsigned long long), &blocks)) {
        perror("conjet: grow ext4");
        poweroff();
    }
    close(dev);
    close(dir);
}

int main(void) {
    if (getpid() != 1) return 64;
    const unsigned long safe = MS_NODEV | MS_NOSUID | MS_NOEXEC;
    mount_fs("proc", "/proc", safe, NULL);
    mount_fs("sysfs", "/sys", safe, NULL);
    mount_fs("cgroup2", "/sys/fs/cgroup", safe, NULL);
    mount_fs("devpts", "/dev/pts", MS_NOSUID | MS_NOEXEC, "gid=5,mode=620,ptmxmode=0666");
    mount_fs("tmpfs", "/dev/shm", safe, "mode=1777");
    mount_fs("tmpfs", "/run", MS_NOSUID | MS_NODEV, "mode=0755");
    mount_fs("tmpfs", "/tmp", MS_NOSUID | MS_NODEV, "mode=1777");
    if (sethostname("conjet", 6)) poweroff();
    grow_root();
    sigset_t signals;
    sigemptyset(&signals);
    sigaddset(&signals, SIGTERM);
    sigaddset(&signals, SIGINT);
    sigaddset(&signals, SIGCHLD);
    sigprocmask(SIG_BLOCK, &signals, NULL);
    struct pollfd events[] = {
        { .fd = signalfd(-1, &signals, SFD_CLOEXEC), .events = POLLIN },
        { .fd = power_button(), .events = POLLIN },
    };
    if (events[0].fd < 0 || events[1].fd < 0) {
        fprintf(stderr, "conjet: missing power control\n");
        poweroff();
    }
    pid_t docker = fork();
    if (docker == 0) {
        sigprocmask(SIG_UNBLOCK, &signals, NULL);
        execl("/usr/local/sbin/conjet-boot", "conjet-boot", NULL);
        perror("conjet-boot");
        _exit(127);
    }
    if (docker < 0) poweroff();
    long deadline = 0;
    for (;;) {
        long left = deadline ? deadline - milliseconds() : -1;
        if (deadline && left <= 0) break;
        int n = poll(events, 2, (int)left);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) break;
        int stop = 0;
        if (events[1].revents & POLLIN) {
            struct input_event event;
            if (read(events[1].fd, &event, sizeof(event)) == sizeof(event))
                stop = event.type == EV_KEY && event.code == KEY_POWER && event.value == 1;
        }
        if (events[0].revents & POLLIN) {
            struct signalfd_siginfo sig;
            if (read(events[0].fd, &sig, sizeof(sig)) == sizeof(sig))
                stop |= sig.ssi_signo != SIGCHLD;
        }
        pid_t child;
        while ((child = waitpid(-1, NULL, WNOHANG)) > 0)
            if (child == docker) docker = 0;
        if (!docker) break;
        if (stop && !deadline) {
            kill(docker, SIGTERM);
            deadline = milliseconds() + 14000;
        }
    }
    if (docker) fprintf(stderr, "conjet: Docker shutdown deadline expired\n");
    kill(-1, SIGTERM);
    for (int i = 0; i < 40; i++) {
        if (waitpid(-1, NULL, WNOHANG) < 0 && errno == ECHILD) break;
        usleep(10000);
    }
    kill(-1, SIGKILL);
    poweroff();
}
