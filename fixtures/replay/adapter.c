// Only for the disposable musl /bin/save fixture. Single thread, no forks.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

static int log_fd = -1;
static const char *target_path;
static unsigned writes, nth, remaining;
static int fault_errno; // Zero selects short writes when remaining > 0.
static char *tape;

static void log_event(const char *format, ...) {
    char buf[160];
    va_list ap;
    va_start(ap, format);
    int n = vsnprintf(buf, sizeof buf, format, ap);
    va_end(ap);
    // Never recurse through write(), or continue with an incomplete trace.
    if (n < 0 || (size_t)n >= sizeof buf || syscall(SYS_write, log_fd, buf, n) != n)
        _Exit(124);
}

__attribute__((constructor)) static void start(void) {
    log_fd = open("/data/.conc-events", O_WRONLY | O_APPEND | O_NOFOLLOW | O_CLOEXEC);
    target_path = getenv("CONC_TARGET");
    if (log_fd < 0 || !target_path || !getenv("CONC_NTH") || !getenv("CONC_COUNT") ||
        !getenv("CONC_ERRNO")) _Exit(124);
    if (strcmp(target_path, "/data/value.tmp") && strcmp(target_path, "/data/attempt") &&
        strcmp(target_path, "/data/value")) _Exit(124);
    nth = strtoul(getenv("CONC_NTH"), NULL, 10);
    remaining = strtoul(getenv("CONC_COUNT"), NULL, 10);
    fault_errno = strtoul(getenv("CONC_ERRNO"), NULL, 10);
    if (fault_errno && fault_errno != ENOSPC && fault_errno != EIO) _Exit(124);
    tape = getenv("CONC_TAPE");
}

__attribute__((destructor)) static void finish(void) {
    log_event("done\n");
}

// Rust encodes typed recorded events as T<seconds>,R<byte>,W<size>,...
// Check the next request *before* returning an input or issuing a write.
static unsigned long next(char op, size_t size, const char *source) {
    if (!tape) {
        if (!source) return size;
        const char *value = getenv(source);
        if (!value) _Exit(124);
        return strtoul(value, NULL, 10);
    }
    if (*tape == op) {
        char *end;
        unsigned long value = strtoul(tape + 1, &end, 10);
        if (*end == ',' && (op != 'W' || value == size)) {
            tape = end + 1;
            return value;
        }
    }
    log_event("{\"op\":\"unexpected\",\"request\":\"%c\",\"size\":%zu}\n", op, size);
    _Exit(124);
}

int clock_gettime(clockid_t id, struct timespec *out) {
    if (id != CLOCK_REALTIME) return syscall(SYS_clock_gettime, id, out);
    out->tv_sec = next('T', 0, "CONC_TIME");
    out->tv_nsec = 0;
    log_event("{\"op\":\"clock\",\"seconds\":%ld}\n", out->tv_sec);
    return 0;
}

int rand(void) {
    int byte = next('R', 0, "CONC_RANDOM");
    log_event("{\"op\":\"rand\",\"byte\":%d}\n", byte);
    return byte;
}

ssize_t write(int fd, const void *buf, size_t size) {
    struct stat target, file;
    int saved = errno;
    int selected = !lstat(target_path, &target) && S_ISREG(target.st_mode) &&
                   !fstat(fd, &file) && target.st_dev == file.st_dev && target.st_ino == file.st_ino;
    errno = saved;
    if (!selected) return syscall(SYS_write, fd, buf, size);

    // Retry only our deliberate short writes, not ordinary partial I/O.
    // Each attempt consumes its own tape entry and writes real bytes.
    size_t done = 0;
    for (;;) {
        size_t left = size - done;
        next('W', left, NULL);
        int fire = ++writes >= nth && remaining && (fault_errno || left > 1);
        if (fire) --remaining;
        int fail = fire && fault_errno;
        ssize_t result = fail ? -1 : syscall(SYS_write, fd, (const char *)buf + done, fire ? 1 : left);
        if (fire && !fail && result != 1) _Exit(124);
        if (result < 0) saved = fail ? fault_errno : errno;
        log_event("{\"op\":\"write\",\"size\":%zu,\"result\":%ld,\"injected\":%s}\n",
                  left, result < 0 ? -saved : result, fire ? "true" : "false");
        errno = saved;
        if (result < 0) return done ? (ssize_t)done : -1;
        done += result;
        if (!fire) return done;
    }
}
