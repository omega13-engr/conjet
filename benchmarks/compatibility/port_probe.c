/* A small Linux ARM64 datagram canary for an owned container and port. */
typedef unsigned char byte;
typedef unsigned int u32;

struct sockaddr_v4 {
    unsigned short family;
    unsigned short port;
    u32 address;
    byte padding[8];
};

static long syscall6(long number, long a, long b, long c, long d, long e, long f) {
    register long x8 __asm__("x8") = number;
    register long x0 __asm__("x0") = a;
    register long x1 __asm__("x1") = b;
    register long x2 __asm__("x2") = c;
    register long x3 __asm__("x3") = d;
    register long x4 __asm__("x4") = e;
    register long x5 __asm__("x5") = f;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2),
                     "r"(x3), "r"(x4), "r"(x5) : "memory", "cc");
    return x0;
}

enum {
    SYS_EXIT = 93,
    SYS_SOCKET = 198,
    SYS_BIND = 200,
    SYS_SENDTO = 206,
    SYS_RECVFROM = 207,
    IPV4 = 2,
    DATAGRAM = 2,
    PORT_NETWORK_ORDER = 0xa046, /* 18080 = 0x46a0 */
    BUFFER_CAPACITY = 96,
    DATAGRAM_LIMIT = 8,
};

static const struct sockaddr_v4 address = {
    .family = IPV4,
    .port = PORT_NETWORK_ORDER,
};

static int echo(void) {
    const long socket = syscall6(SYS_SOCKET, IPV4, DATAGRAM, 0, 0, 0, 0);
    if (socket < 0 || syscall6(SYS_BIND, socket, (long)&address, sizeof(address), 0, 0, 0) < 0)
        return 71;

    for (int exchange = 0; exchange < DATAGRAM_LIMIT; ++exchange) {
        struct sockaddr_v4 peer;
        u32 peer_size = sizeof(peer);
        byte response[BUFFER_CAPACITY + 1];
        const long length = syscall6(SYS_RECVFROM, socket, (long)&response[1],
                                     BUFFER_CAPACITY, 0, (long)&peer, (long)&peer_size);
        if (length <= 0 || peer_size != sizeof(peer) || peer.family != IPV4)
            return 72;
        response[0] = '=';
        if (syscall6(SYS_SENDTO, socket, (long)response, length + 1, 0,
                     (long)&peer, peer_size) != length + 1)
            return 73;
    }
    return 0;
}

__attribute__((noreturn)) void _start(void) {
    syscall6(SYS_EXIT, echo(), 0, 0, 0, 0, 0);
    __builtin_unreachable();
}
