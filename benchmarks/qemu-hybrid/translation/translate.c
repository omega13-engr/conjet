// Test the built C engine and the monitor routines extracted by check_translation.py.
#include "tr_internal.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>

_Static_assert(HASH_ENTRIES == 32768, "unexpected view capacity");
_Static_assert(HASH_MASK + 1 == HASH_ENTRIES, "lookup stub mask");
_Static_assert((OFF_RSTACKS & ((2ULL << 20) - 1)) == 0, "unaligned return stacks");
_Static_assert(OFF_RSTACKS + MAX_VCPUS * MAX_VIEWS * RSTACK_SLOT <= PRIV_SIZE, "layout overflow");

static u8 *memory;
static u64 pages[5][512];
static EngineCtx context, *c = &context;

// Model the monitor's walk result, leaving the actual operand reads, descriptor
// checks, ZF update and lookup probes in the production routines.
typedef uint16_t u16;
typedef struct {
    bool ok, user;
    u64 gpa;
} Walk;
static u8 ram[8192];
static bool walk_any_tables, mmio, user, fault;
static Walk x86_walk(u64 cr3, u64 va, u32 access, bool mark) {
    assert(cr3 == 0 && walk_any_tables && !access && mark);
    return (Walk){va < sizeof(ram) && !fault, user, va};
}
#define is_ram(a) ((a) < sizeof(ram))
#define is_direct(a) (mmio)
#define RAM(a) (ram + (a))
#include "monitor.inc"

static void check_verw(void) {
    c->hybrid = 1;
    c->cr0 = 1;
    c->gdtr_base = 4096;
    c->gdtr_limit = 15;
    const u64 z = 1ULL << 30;
    // Only GDT slot 1 is within the limit and non-null.
    for (unsigned sel = 0; sel < 65536; sel++) {
        memcpy(ram, &sel, 2);
        for (unsigned access = 0; access < 256; access++) {
            u64 before = (access & 1) ? ~0ULL : 0;
            ram[4096 + 8 + 5] = access;
            c->spsr = before;
            bool done = kernel_verw(0);
            assert(!walk_any_tables && done == !(sel & 4));
            if (!done) {
                assert(c->spsr == before);
                continue;
            }
            bool ok = sel >= 8 && sel < 12 && (access & 16) && !(access & 8) && (access & 2) &&
                      (sel & 3) <= ((access >> 5) & 3);
            assert(c->spsr == ((before & ~z) | (ok ? z : 0)));
        }
    }
    u64 before = c->spsr;
    ram[0] = 8;
    ram[1] = 0;
    assert(!kernel_verw(4095));
    c->cpl = 3;
    assert(!kernel_verw(0));
    c->cpl = 0;
    c->compat = 1;
    assert(!kernel_verw(0));
    c->compat = 0;
    c->hybrid = 0;
    assert(!kernel_verw(0));
    c->hybrid = 1;
    c->cr0 = 0;
    assert(!kernel_verw(0));
    c->cr0 = 1;
    user = true;
    assert(!kernel_verw(0));
    user = false;
    fault = true;
    assert(!kernel_verw(0));
    fault = false;
    mmio = true;
    assert(!kernel_verw(0));
    mmio = false;
    c->gdtr_base = 4096 - 12;
    assert(!kernel_verw(0)); // selector fits, but its descriptor crosses a page
    c->gdtr_base = sizeof(ram) - 8;
    assert(!kernel_verw(0));
    c->gdtr_base = ~7ULL;
    assert(!kernel_verw(0));
    assert(!walk_any_tables && c->spsr == before);
}

static uint64_t last_slot_key(u64 first) {
    for (u64 rip = first; rip < 1000000; rip++) {
        u32 h;
        __asm__("crc32cx %w0, wzr, %x1" : "=r"(h) : "r"(rip));
        if ((h & HASH_MASK) == HASH_MASK)
            return rip;
    }
    assert(0);
}

static void check_views(void) {
    uint64_t first = (uint64_t)(memory + OFF_HASH), last = first + (MAX_VIEWS - 1) * HASH_BYTES;
    assert(last + HASH_BYTES == (uint64_t)(memory + OFF_RSTACKS));
    uint64_t rip = last_slot_key(2), collision = last_slot_key(rip + 1);
    c->x[R_HASH] = last;
    tr_hash_insert(MAX_VIEWS - 1, rip, 0x8888);
    assert(view_lookup(rip) == 0x8888);
    assert(((u64 *)last)[2 * HASH_MASK] == rip);
    // A collision at the end of the last table must wrap to slot zero
    // without writing into the return stack area.
    tr_hash_insert(MAX_VIEWS - 1, collision, 0x888c);
    assert(((u64 *)last)[0] == collision && view_lookup(collision) == 0x888c);
    tr_hash_insert(MAX_VIEWS - 1, rip, 0x4444);
    assert(view_lookup(rip) == 0x4444);
    const int cap = HASH_ENTRIES / 4 * 3;
    c->x[R_HASH] = first;
    assert(view_lookup(rip) == 0);
    for (int i = 0; i < cap; i++)
        tr_hash_insert(0, rip + i, (i + 1) * 4ULL);
    for (int i = 0; i < cap; i++)
        assert(view_lookup(rip + i) == (i + 1) * 4ULL);
    assert(tr_stats().hash_refills == 0);
    tr_hash_insert(0, rip + cap, 0x1234);
    assert(tr_stats().hash_refills == 1);
    for (int i = 0; i < cap; ++i)
        assert(!view_lookup(rip + i));
    assert(view_lookup(rip + cap) == 0x1234);
    tr_view_forget(0);
    assert(!view_lookup(rip + cap));
    c->x[R_HASH] = last;
    assert(view_lookup(rip) == 0x4444);
    assert(view_lookup(collision) == 0x888c);
    tr_view_drop(MAX_VIEWS - 1);
    assert(!view_lookup(rip) && !view_lookup(collision));
    c->x[R_HASH] = first;
    for (int i = 0; i < 2; i++) {
        tr_hash_insert(0, rip, 0x5554);
        assert(view_lookup(rip) == 0x5554);
        tr_flush_parked(i);
        assert(!view_lookup(rip));
    }
}

// Translate one x86 instruction at 0x4000. A declined instruction must stop
// before touching its operand. For supported POPCNT, assemble and execute
// the actual body, replacing only the link back into the monitor with ret.
static int translate(const u8 *bytes, size_t size, int ring, bool compat, int test) {
    memcpy(pages[4], bytes, size);
    TrResult r = tr_translate(0, 0, ring, compat, 0x4000, true);
    assert(r.arm && !r.fetch_fault_va && !r.unprotected);
    assert(r.arm >= PRIV_VA && r.arm - PRIV_VA < PRIV_SIZE);
    u32 *start = (u32 *)(memory + (r.arm - PRIV_VA));
    u32 *p = start;
    while (p < tr_cc && (*p & 0xffe0001fu) != 0xd4000001u)
        p++;
    assert(p < tr_cc);
    int svc = (*p >> 5) & 65535;
    if (svc == SVC_STOP)
        assert(p == start);
    if (svc == SVC_KERNEL_VERW) {
        // RIP + 7 - 2 must be the selector address in scratch x16.
        assert(p == start + 1 && *start == (0xd2800000u | (0x4005u << 5) | R_S0));
    }
    if (svc == SVC_DIRECT) {
        u64 next = 0;
        assert(p + 3 <= tr_cc);
        memcpy(&next, p + 1, 8);
        assert(next == 0x4000 + size);
    }
    if (test >= 0) {
        assert(svc == SVC_DIRECT);
        printf(".globl _pop%d\n_pop%d:\n", test, test);
        puts("stp x21,x22,[sp,#-48]!\nstp x23,x24,[sp,#16]\nstr x25,[sp,#32]\n"
             "mov x21,#0\nmov x25,#16\ncmp xzr,xzr");
        for (u32 *w = start; w < p; ++w)
            printf(".long 0x%08x\n", *w);
        puts("mrs x4,nzcv\nstp x4,x21,[x3]\nstr x25,[x3,#16]\n"
             "ldp x23,x24,[sp,#16]\nldr x25,[sp,#32]\nldp x21,x22,[sp],#48\nret");
    }
    return svc;
}

#define CHECK_INSN(str, cpl) translate((const u8 *)(str), sizeof(str) - 1, cpl, false, -1)
static void check_decode(bool popcnt, bool verw) {
    const char selector[] = "\x0f\x00\x2d\xfe\xff\xff\xff";
    assert(CHECK_INSN(selector, 0) == (verw ? SVC_KERNEL_VERW : SVC_STOP));
    assert(CHECK_INSN(selector, 3) == SVC_STOP);
    assert(translate((const u8 *)selector, sizeof(selector) - 1, 0, true, -1) == SVC_STOP);
    assert(CHECK_INSN("\x66\x0f\x00\x2d\x00\x00\x00\x00", 0) == SVC_STOP);
    assert(CHECK_INSN("\x0f\x00\x25\x00\x00\x00\x00", 0) == SVC_STOP);
    assert(CHECK_INSN("\x0f\x00\xe8", 0) == SVC_STOP); // VERW AX
    assert(CHECK_INSN("\xf0\xf3\x0f\xb8\x02", 0) == SVC_STOP);
    if (popcnt)
        puts(".text\n.p2align 2");
    for (int i = 0; i < 9; i++) {
        // 16, 32, 64 bits, each with distinct, aliased and memory sources.
        static const u8 modrm[] = {0xc1, 0xc0, 0x02};
        static const u8 widths[][5] = {
            {0xf3, 0x66, 0x0f, 0xb8}, {0xf3, 0x0f, 0xb8}, {0xf3, 0x48, 0x0f, 0xb8}};
        u8 bytes[5];
        size_t size = i / 3 == 1 ? 4 : 5;
        memcpy(bytes, widths[i / 3], size - 1);
        bytes[size - 1] = modrm[i % 3];
        int svc = translate(bytes, size, 3, false, popcnt ? i : -1);
        assert(svc == (popcnt ? SVC_DIRECT : SVC_STOP));
    }
}

static void check_constants(void) {
    // Enumerate every legal 32/64-bit logical immediate by element width,
    // run length and rotation, including runs that wrap across bit zero.
    u32 enc;
    for (unsigned sf = 0; sf <= 1; sf++) {
        for (unsigned width = 2; width <= (32u << sf); width *= 2) {
            for (unsigned ones = 1; ones < width; ones++) {
                u64 value = (1ULL << ones) - 1;
                for (unsigned step = width; step < 64; step *= 2)
                    value |= value << step;
                for (unsigned rotation = 0; rotation < width; rotation++) {
                    assert(logimm(sf ? value : (u32)value, sf, &enc));
                    unsigned imms = (-(width * 2) | (ones - 1)) & 63;
                    assert(enc == ((width == 64) << 22 | rotation << 16 | imms << 10));
                    value = value >> 1 | value << 63;
                }
            }
        }
        assert(!logimm(0, sf, &enc) && !logimm(~0ULL, sf, &enc));
        assert(!logimm(5, sf, &enc) && !logimm(0x6a6a6a6a6a6a6a6aULL, sf, &enc));
    }

    u32 *saved = tr_cc, words[4];
    for (unsigned i = 0; i <= 0xffff; i++) {
        tr_cc = words;
        movimm(3, 0xffff0000u | i);
        assert(tr_cc == words + 1 && words[0] == (0x12800003u | (0xffffu - i) << 5));
        if (i) {
            tr_cc = words;
            movimm(3, i);
            assert(tr_cc == words + 1 && words[0] == (0xd2800003u | i << 5));
        }
    }
    tr_cc = saved;
}

static void check_fetch_boundary(void) {
    // The following page is unmapped. Preserve both partial fetch length
    // and the output bytes after the last available instruction byte.
    u8 *last = (u8 *)pages[4] + 4096 - 15;
    for (int i = 0; i < 15; i++)
        last[i] = i + 1;
    for (int n = 0; n <= 15; n++) {
        u8 bytes[16] = {0};
        assert(tr_fetch(0x5000 - n, bytes, 15) == n);
        assert(!memcmp(bytes, last + 15 - n, n) && bytes[n] == 0);
    }
}

int main(int argc, char **argv) {
    assert(argc == 2);
    assert(argv[1][0] >= '0' && argv[1][0] <= '3' && !argv[1][1]);
    int mode = argv[1][0] - '0';
    memory = mmap(NULL, PRIV_SIZE, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
    assert(memory != MAP_FAILED);
    for (int i = 0; i < 5; ++i)
        memory[OFF_PAGEINFO + i] = PI_RAM;
    for (int i = 0; i < 3; ++i)
        pages[i][0] = ((i + 1) << 12) | 7;
    pages[3][4] = 0x4007;
    TrConfig conf = {.priv = memory,
                     .ram = (u8 *)pages,
                     .ram_size = sizeof(pages),
                     .hybrid = true,
                     .has_popcnt = mode & 1,
                     .kernel_verw = mode & 2,
                     .precise_flags = true,
                     .all_flags_live = true};
    tr_init(&conf);
    if (mode == 3) {
        check_views();
        check_verw();
    }
    check_decode(conf.has_popcnt, conf.kernel_verw);
    check_constants();
    check_fetch_boundary();
    assert(munmap(memory, PRIV_SIZE) == 0);
}
