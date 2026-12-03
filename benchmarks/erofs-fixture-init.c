/* PID 1 for a disposable, network-free EROFS unit VM. Never installed. */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static _Noreturn void finish(int status) {
    printf("\nCONJET_EROFS_CASE_EXIT=%d\n", status);
    fflush(stdout);
    sync();
    reboot(RB_POWER_OFF);
    _exit(status);
}

static void directory(const char *path) {
    if (mkdir(path, 0755) && errno != EEXIST) {
        perror(path);
        finish(120);
    }
}

int main(void) {
    if (getpid() != 1) {
        fputs("requires disposable VM PID 1\n", stderr);
        return 120;
    }
    for (const char **p = (const char *[]){"/proc", "/sys", "/dev", "/run", "/tmp", "/qa", "/qa/erofs", NULL}; *p; ++p)
        directory(*p);
    if (mount("proc", "/proc", "proc", 0, NULL) ||
        mount("sysfs", "/sys", "sysfs", 0, NULL) ||
        mount("devtmpfs", "/dev", "devtmpfs", 0, NULL) ||
        mount("/dev/vda", "/qa/erofs", "ext4", 0, NULL)) {
        perror("fixture mount");
        finish(121);
    }
    FILE *input = fopen("/case", "r");
    char name[256];
    if (!input || !fgets(name, sizeof(name), input)) finish(122);
    fclose(input);
    name[strcspn(name, "\r\n")] = 0;
    const char prefix[] = "layer_store::erofs_tests::";
    if (strncmp(name, prefix, sizeof(prefix) - 1)) finish(123);
    setenv("CONJET_EROFS_QA", "/qa/erofs", 1);
    setenv("TMPDIR", "/qa/erofs", 1);
    pid_t child = fork();
    if (child < 0) finish(124);
    if (!child) {
        execl("/tests", "/tests", "--exact", name, "--ignored", "--nocapture", (char *)NULL);
        _exit(125);
    }
    int status;
    while (waitpid(child, &status, 0) < 0) {
        if (errno != EINTR) finish(126);
    }
    if (umount("/qa/erofs")) {
        perror("fixture disk still pinned");
        finish(127);
    }
    finish(WIFEXITED(status) ? WEXITSTATUS(status) : 128);
    return 128;
}
