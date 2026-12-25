/* Diskless x86_64 Linux PID 1 for the Conjet Hybrid smoke tests. */
#define _GNU_SOURCE
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static unsigned queens(unsigned cols, unsigned left, unsigned right)
{
    const unsigned mask = (1u << 14) - 1;
    unsigned choices = mask & ~(cols | left | right);
    unsigned count = 0;

    if (cols == mask) return 1;
    while (choices) {
        unsigned bit = choices & -choices;
        choices -= bit;
        count += queens(cols | bit, (left | bit) << 1, (right | bit) >> 1);
    }
    return count;
}

static void *worker(void *result)
{
    *(unsigned *)result = queens(0, 0, 0);
    return NULL;
}

static int search(int parallel)
{
    pthread_t thread;
    unsigned other = 0;
    dprintf(1, "CPU_START\n");
    if (parallel && pthread_create(&thread, NULL, worker, &other)) return 1;
    unsigned first = queens(0, 0, 0);
    if (parallel && pthread_join(thread, NULL)) return 1;
    dprintf(1, "CPU_END %u\n", first + other);
    return first != 365596 || (parallel && other != 365596);
}

/* The host sends system_powerdown between CPU_START and CPU_END. Sample
 * the x86 timestamp counter on both sides of the engine transition. */
static int powerdown(void)
{
    uint64_t start = __builtin_ia32_rdtsc();
    int failed = search(1);
    uint64_t ticks = __builtin_ia32_rdtsc() - start;
    dprintf(1, "POWERDOWN_TICKS %llu\n", (unsigned long long)ticks);
    return failed;
}

static int configure(const char *path, const char *initial, const char *target)
{
    int fd = open(path, O_RDWR);
    char value[16];
    if (fd < 0) return 1;
    ssize_t before = strlen(initial), after = strlen(target);
    int failed = read(fd, value, sizeof(value)) != before || memcmp(value, initial, before);
    if (!failed && strcmp(initial, target)) {
        failed = lseek(fd, 0, SEEK_SET) || write(fd, target, after) != after ||
                 lseek(fd, 0, SEEK_SET) || read(fd, value, sizeof(value)) != after ||
                 memcmp(value, target, after);
    }
    close(fd);
    return failed;
}

// Load the driver before checking the default reporting order on every boot.
static int prepare_guest(const char *mode)
{
    int module = open("/balloon.ko", O_RDONLY);
    if (module < 0 || syscall(SYS_finit_module, module, "", 0)) return 1;
    close(module);
    mkdir("/proc", 0755);
    if (mount("proc", "/proc", "proc", 0, NULL)) return 1;
    if (mode && strcmp(mode, "lists") && strcmp(mode, "hybrid")) return 1;
    const char *fraction = mode ? "256\n" : "0\n";
    const char *order = mode && !strcmp(mode, "hybrid") ? "5\n" : "9\n";
    if (configure("/proc/sys/vm/percpu_pagelist_high_fraction", "0\n", fraction) ||
        configure("/sys/module/page_reporting/parameters/page_reporting_order", "9\n", order)) return 1;
    dprintf(1, "PCP %sORDER %s", fraction, order);
    return 0;
}

static int memory(int heavy)
{
    const size_t bytes = 384UL << 20;
    const size_t live_bytes = 48UL << 20;
    volatile unsigned char *live = NULL;
    usleep(400000);
    if (access("/sys/bus/virtio/drivers/virtio_balloon/virtio0", F_OK)) return 1;
    if (heavy) {
        live = mmap(NULL, live_bytes, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (live == MAP_FAILED) return 1;
        for (size_t i = 0; i < live_bytes; i += 4096) live[i] = i / 4096 % 251 + 1;
    }
    dprintf(1, "MEM_READY\n");
    for (int pass = 0; pass < 2; pass++) {
        const int pattern = pass + heavy;
        volatile unsigned char *p = mmap(NULL, bytes, PROT_READ | PROT_WRITE,
                                         MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p == MAP_FAILED) return 1;
        for (size_t i = 0; i < bytes; i += 4096) {
            if ((heavy || pass) && p[i] != 0) return 1;
            p[i] = (i / 4096 + pattern) % 251 + 1;
        }
        usleep(heavy ? 200000 : 250000);
        for (size_t i = 0; i < bytes; i += 4096) {
            if (p[i] != (i / 4096 + pattern) % 251 + 1) return 1;
        }
        if (munmap((void *)p, bytes)) return 1;
        if (!pass || heavy) {
            dprintf(1, "MEM_RELEASED%s\n", pass ? "_2" : "");
            usleep(4500000);
            if (heavy) {
                for (size_t i = 0; i < live_bytes; i += 4096) {
                    if (live[i] != i / 4096 % 251 + 1) return 1;
                }
                dprintf(1, "MEM_LIVE_OK %d\n", pass + 1);
            }
            dprintf(1, "MEM_IDLE%s\n", pass ? "_2" : "");
        }
    }
    dprintf(1, "MEM_REUSED\n");
    return 0;
}

int main(int argc, char **argv)
{
    if (getpid() != 1 || (argc != 2 && argc != 3)) return 1;
    mount("devtmpfs", "/dev", "devtmpfs", 0, NULL);
    int console = open("/dev/console", O_WRONLY);
    if (console >= 0) dup2(console, STDOUT_FILENO);
    mkdir("/sys", 0755);
    if (mount("sysfs", "/sys", "sysfs", 0, NULL)) return 1;
    int online = open("/sys/devices/system/cpu/online", O_RDONLY);
    char cpus[16] = {0};
    if (online < 0 || read(online, cpus, sizeof(cpus) - 1) < 1) return 1;
    close(online);
    dprintf(1, "ONLINE %s", cpus);
    int failed = 1;
    if (!strcmp(cpus, "0-1\n") && !prepare_guest(argc == 3 ? argv[2] : NULL)) {
        if (!strcmp(argv[1], "memory")) failed = memory(0);
        if (!strcmp(argv[1], "heavy")) failed = memory(1);
        if (!strcmp(argv[1], "one")) failed = search(0);
        if (!strcmp(argv[1], "two")) failed = search(1);
        if (!strcmp(argv[1], "powerdown")) failed = powerdown();
    }
    dprintf(1, "%s\n", failed ? "GUEST_FAIL" : "GUEST_OK");
    reboot(RB_POWER_OFF);
    return 1;
}
