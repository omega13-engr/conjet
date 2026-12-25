#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
// Arguments follow the generated AArch64 wrappers in translate.c. The last
// three outputs are NZCV and the two lazy flag registers (parity, auxiliary).
typedef uint64_t U;
typedef U Op(U, U, const void *, U *);
extern Op pop0, pop1, pop2, pop3, pop4, pop5, pop6, pop7, pop8;
int main(void) {
    Op *ops[] = {pop0, pop1, pop2, pop3, pop4, pop5, pop6, pop7, pop8};
    const U special[] = {
        0, 1, 2, 3, 0x8000, 0x80000000, 1ULL << 63, ~0ULL, ~0xffffULL, ~0xffffffffULL, 0xAAAAAAAA55555555ULL};
    U state = 314159, checks = 0;
    const int samples = sizeof(special) / sizeof(*special);
    for (int k = 0; k < 9; k++) {
        int width = 16 << (k / 3);
        U mask = ~0ULL >> (64 - width);
        for (int i = 0; i < 131072; i++) {
            state = state * 6364136223846793005ULL + 1;
            U src = state;
            if (i < samples)
                src = special[i];
            else if (i - samples < 65536)
                src = (state & ~65535ULL) | (i - samples);
            U dst = k % 3 == 1 ? src : 0xabcdef0123456789ULL;
            U out[3] = {0};
            unsigned char buf[10];
            memcpy(buf + 1, &src, 8);
            U result = ops[k](dst, src, buf + 1, out);
            U expected = __builtin_popcountll(src & mask);
            if (width == 16)
                expected |= dst & ~mask;
            assert(result == expected);
            // C is inverted. Only Z follows the source. Odd parity encodes PF=0.
            assert((out[0] >> 28) == ((src & mask) ? 2 : 6));
            assert(__builtin_parity(out[1] & 255));
            assert(!((out[2] ^ out[1]) & 16));
            ++checks;
        }
    }
    printf("PASS POPCNT %llu values and flags\n", (unsigned long long)checks);
}
