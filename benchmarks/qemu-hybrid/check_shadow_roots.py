"""Compile the pinned monitor's root update and retirement paths with a small, native shadow pool."""

import argparse
import subprocess
import tempfile
from pathlib import Path


def harness(monitor):
    # Keep the upstream entry selection and list removal. Hardware invalidation
    # and the contents of a child table are outside this ownership check.
    start = monitor.index("static void zap_table(u32 idx) {")
    retire = monitor[start : monitor.index('    __asm__ volatile("dsb ishst");', start)] + "}\n"
    start = monitor.index(
        "            u64 *r = (i < 256)", monitor.index("static void pt_slot_changed_impl(")
    )
    update = monitor[start : monitor.index("                zap_why = KILL_PT_LEAF;", start)]
    return (
        r"""
#include <stdint.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
typedef uint64_t u64;
typedef uint32_t u32;
#define PRIV_VA 0xF00000000000ULL
#define RAM_ALIAS_VA 0xF10000000000ULL
#define LOCK_REQUIRED() ((void)0)
typedef struct { u64 guest_table, va_base; u32 level, next_mirror; } ShadowDesc;
static ShadowDesc desc[3];
static u64 pages[3][512];
static u32 mirror_head[2], pool_free_head, pool_free_count;
static struct { u64 ram_size; } context = {8192}, *c = &context;
static u64 *pool_page(u32 idx) { return pages[idx]; }
static void zap_table(u32 idx);
static void zap_entry(u64 *slot, const ShadowDesc *d) {
    if (d->level != 3 || *slot != 2) abort(); // never descend into a private alias
    *slot = 0;
    zap_table(2);
}
"""
        + retire
        + r"""
static void guest_write(u32 i) {
    struct { u64 *root0, *root1; } view = {pages[0], pages[1]}, *v = &view;
    enum { KILL_PT_TABLE };
    u32 zap_why;
    for (ShadowDesc *d = desc; d != desc + 2; d++) {
"""
        + update
        + r"""
            }
    }
    (void)zap_why;
}
int main(void) {
    int failures = 0;
    for (u32 i = 479; i <= 483; i++) {
        for (int retire = 0; retire <= 1; retire++) {
            pool_free_count = pool_free_head = 0;
            desc[0] = (ShadowDesc){0, 0, 3, 0};
            desc[1] = (ShadowDesc){0, 0xFFFF000000000000ULL, 3, 1};
            desc[2] = (ShadowDesc){4096, 0, 2, 0};
            mirror_head[0] = 2;
            mirror_head[1] = 3;
            pages[0][480] = pages[0][482] = 99;
            pages[1][i] = 2;
            if (!retire) guest_write(i);
            if (mirror_head[1] != (retire ? 3u : 0u)) {
                fprintf(stderr, "slot %u failed guest write\n", i);
                failures++;
            }
            zap_table(0);
            zap_table(1);
            if (mirror_head[0] || mirror_head[1] || pool_free_count != 3) {
                fprintf(stderr, "slot %u left a child after retirement\n", i);
                failures++;
            }
            for (u32 j = 0; j < 3; j++)
                for (u32 k = 0; k < 512; k++) pages[j][k] = 0;
        }
    }
    return failures != 0;
}
"""
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("monitor", type=Path, help="path to the patched Monitor/monitor.c")
    args = parser.parse_args()
    source = harness(args.monitor.read_text())
    with tempfile.TemporaryDirectory() as temp:
        binary = Path(temp) / "roots"
        subprocess.run(
            ["cc", "-std=c11", "-Wall", "-Wextra", "-Werror", "-x", "c", "-", "-o", binary],
            input=source,
            text=True,
            check=True,
        )
        subprocess.run([binary], check=True)


if __name__ == "__main__":
    main()
