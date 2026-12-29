// Freestanding Linux/arm64. Keep total in a separate translation unit (no LTO).
int total(int units, int price, int shipping);

static long syscall3(long nr, long a, long b, long c) {
    register long x8 asm("x8") = nr;
    register long x0 asm("x0") = a;
    register long x1 asm("x1") = b;
    register long x2 asm("x2") = c;
    asm volatile("svc 0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2) : "memory", "cc");
    return x0;
}

static long now(void) {
    long ts[2];
    if (syscall3(113, 1, (long)ts, 0)) // clock_gettime(CLOCK_MONOTONIC)
        return -1;
    return ts[0] * 1000000000L + ts[1];
}

static int check(void) {
    static const int cases[][4] = {
        {3,7,2,23}, {1,100,0,100}, {0,6,2,2}, {17,4,15,83}, {9,0,7,7}, {-3,5,1,-14}
    };
    for (unsigned i = 0; i < sizeof cases / sizeof cases[0]; ++i) {
        const int *v = cases[i];
        if (total(v[0], v[1], v[2]) != v[3]) {
            syscall3(64, 1, (long)"FAIL\n", 5);
            return 1;
        }
    }
    long start = now();
    int sum = 0;
    for (int i = 0; i < 100000; ++i)
        sum += total(i & 15, 7, 2);
    long end = now();
    if (sum != 5450000 || start < 0 || end <= start)
        return 2;
    char buf[32], *p = buf + sizeof buf;
    *--p = '\n';
    for (long n = end - start; n; n /= 10)
        *--p = '0' + n % 10;
    *--p = ' '; *--p = 'S'; *--p = 'S'; *--p = 'A'; *--p = 'P';
    long len = buf + sizeof buf - p;
    return syscall3(64, 1, (long)p, len) == len ? 0 : 2;
}

void _start(void) {
    syscall3(93, check(), 0, 0);
    __builtin_unreachable();
}
