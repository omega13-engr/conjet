// Read the public identity from the fixture's own forwarded SSH agent.
// No signing request or remote connection is made.
.equ SYS_READ, 63
.equ SYS_WRITE, 64
.equ SYS_EXIT, 93
.equ SYS_SOCKET, 198
.equ SYS_CONNECT, 203

.text
.global _start
_start:
    ldr x0, [sp]
    cmp x0, #2
    b.ne fail
    ldr x3, [sp, #16]
    adr x20, address
    add x4, x20, #2
    mov w5, #1
    strh w5, [x20]
    mov x6, #108
copy_path:
    ldrb w5, [x3], #1
    strb w5, [x4], #1
    cbz w5, path_copied
    subs x6, x6, #1
    b.ne copy_path
    b fail

path_copied:
    mov x0, #1
    mov x1, #1
    mov x2, #0
    mov x8, #SYS_SOCKET
    svc #0
    tbnz x0, #63, fail
    mov x19, x0

    mov x1, x20
    mov x2, #110
    mov x8, #SYS_CONNECT
    svc #0
    cbnz x0, fail

    mov x0, x19
    adr x1, request
    mov x2, #5
    mov x8, #SYS_WRITE
    svc #0
    cmp x0, #5
    b.ne fail

    adr x21, response
    mov x1, x21
    mov x2, #4
    bl read_exact
    ldr w22, [x21]
    rev w22, w22
    cmp w22, #13
    b.lo fail
    cmp w22, #4096
    b.hi fail
    mov x1, x21
    mov x2, x22
    bl read_exact

    ldrb w0, [x21]
    cmp w0, #12
    b.ne fail
    ldur w0, [x21, #1]
    rev w0, w0
    cmp w0, #1
    b.ne fail
    ldur w23, [x21, #5]
    rev w23, w23
    cbz w23, fail
    add x1, x23, #13
    cmp x1, x22
    b.hi fail
    add x3, x21, x23
    ldur w2, [x3, #9]
    rev w2, w2
    add x1, x1, x2
    cmp x1, x22
    b.ne fail

    mov x0, #1
    add x1, x21, #9
    mov x2, x23
    mov x8, #SYS_WRITE
    svc #0
    cmp x0, x23
    b.ne fail
    mov x0, #0
    b finish
read_exact:
    mov x0, x19
    mov x8, #SYS_READ
    svc #0
    cmp x0, #0
    b.le fail
    add x1, x1, x0
    subs x2, x2, x0
    b.ne read_exact
    ret
fail:
    mov x0, #1
finish:
    mov x8, #SYS_EXIT
    svc #0

request: .byte 0, 0, 0, 1, 11
.bss
.balign 8
address: .skip 112
response: .skip 4096
