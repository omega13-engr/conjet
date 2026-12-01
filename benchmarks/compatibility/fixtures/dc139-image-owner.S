/* Linux AArch64 fixture. A health probe writes the marker that releases PID 1. */
.text
.globl _start
.type _start, %function
_start:
    ldr x0, [sp]
    cmp x0, #1
    b.ne .Lcheck
    mov x20, #500
.Lwait:
    mov x0, #-100    /* AT_FDCWD */
    adr x1, .Lmarker
    mov x2, #0
    mov x8, #56      /* openat */
    svc #0
    cmp x0, #0
    b.ge .Lsuccess

    adr x0, .Ldelay
    mov x1, #0
    mov x8, #101     /* nanosleep */
    svc #0
    subs x20, x20, #1
    b.ne .Lwait
    mov x0, #2
    b .Lexit

.Lcheck:
    mov x0, #-100    /* AT_FDCWD */
    adr x1, .Lmarker
    mov x2, #65      /* O_CREAT | O_WRONLY */
    mov x3, #0600
    mov x8, #56      /* openat */
    svc #0
    cmp x0, #0
    cset x0, lt
    b .Lexit
.Lsuccess:
    mov x0, #0
.Lexit:
    mov x8, #93      /* exit */
    svc #0
.size _start, . - _start

.section .rodata
.Lmarker:
    .asciz "/image-conflict-check"
.p2align 3
.Ldelay:
    .quad 0, 10000000
