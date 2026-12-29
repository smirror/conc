// Only for the dynamically linked, single-threaded count utility.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

#define DIR "/.tera-stream/"
#define MAX_EVENTS 64
#define CHUNK 256

static FILE *log_file, *tape;
static const char *inputs;
static int current = -1, exhausted;
static unsigned events;

__attribute__((constructor)) static void start(void) {
    inputs = getenv("TERA_INPUTS");
    log_file = fopen(DIR "events", "wx");
    if (!inputs || !log_file || !freopen(DIR "stdout", "wx", stdout)) _Exit(124);
    if (getenv("TERA_REPLAY")) {
        tape = fopen(DIR "tape", "r");
        if (!tape) _Exit(124);
    }
}

static void finish(const char *marker) {
    if (fputs(marker, log_file) < 0 || fclose(log_file)) _Exit(124);
}

static _Noreturn void stop(const char *why) {
    finish(why);
    _Exit(124);
}

__attribute__((destructor)) static void done(void) {
    if (*inputs || current != -1 || fflush(stdout) || ferror(stdout)) _Exit(124);
    finish("done\n");
}

// Rust re-serializes typed, bounded events in field order, one per line.
// Match the entire request before returning a result. No fall-through to
// the real input on mismatch, including when the tape is too short.
static char line[CHUNK * 4 + 256], *cursor; // At most "255," per byte.
static int replay(const char *request) {
    size_t n = strlen(request);
    if (!fgets(line, sizeof line, tape) || strncmp(line, request, n)) stop("mismatch\n");
    return strtol(line + n, &cursor, 10);
}

static void begin(void) {
    if (++events > MAX_EVENTS) stop(tape ? "mismatch\n" : "limit\n");
}

// syscall() returns -1 with errno set. Keep negative errno on the tape.
static int actual(long result) {
    return result < 0 ? -errno : result;
}

static int deliver(int result, int saved) {
    if (ferror(log_file)) _Exit(124);
    errno = result < 0 ? -result : saved;
    return result < 0 ? -1 : result;
}

int open(const char *path, int flags, ...) {
    int saved = errno;
    begin();
    // Only the next explicit CLI input, restricted to safe ASCII by Rust.
    size_t n = strlen(path);
    if (flags != O_RDONLY || current != -1 || n > 70 || strncmp(path, inputs, n) || inputs[n] != ':')
        stop("unsupported\n");
    inputs += n + 1;
    char request[160];
    snprintf(request, sizeof request, "{\"op\":\"openat\",\"path\":\"%s\",\"flags\":%d,\"result\":", path, flags);
    int result = tape ? replay(request) : actual(syscall(SYS_openat, AT_FDCWD, path, flags, 0));
    fprintf(log_file, "%s%d}\n", request, result);
    if (result >= 0) current = result;
    exhausted = 0;
    return deliver(result, saved);
}

static ssize_t read_chunk(int fd, void *buf, size_t size, int positioned, off_t offset) {
    int saved = errno;
    begin();
    if (current < 0 || fd != current || exhausted || size != CHUNK) stop("unsupported\n");
    char request[128];
    if (positioned)
        snprintf(request, sizeof request, "{\"op\":\"pread\",\"fd\":%d,\"size\":%zu,\"offset\":%lld,\"result\":",
                 fd, size, (long long)offset);
    else
        snprintf(request, sizeof request, "{\"op\":\"read\",\"fd\":%d,\"size\":%zu,\"result\":", fd, size);
    int result;
    if (tape) result = replay(request);
    else if (positioned) result = actual(syscall(SYS_pread64, fd, buf, size, offset));
    else result = actual(syscall(SYS_read, fd, buf, size));
    if (result > (int)size) stop("unsupported\n");
    unsigned char *bytes = buf;
    if (tape) {
        const char prefix[] = ",\"bytes\":[";
        if (strncmp(cursor, prefix, sizeof prefix - 1)) stop("mismatch\n");
        cursor += sizeof prefix - 1;
        for (int i = 0; i < result; ++i) {
            if (i && *cursor++ != ',') stop("mismatch\n");
            bytes[i] = strtol(cursor, &cursor, 10);
        }
        if (strcmp(cursor, "]}\n")) stop("mismatch\n");
    }
    fprintf(log_file, "%s%d,\"bytes\":[", request, result);
    for (int i = 0; i < result; ++i)
        fprintf(log_file, "%s%u", i ? "," : "", (unsigned)bytes[i]);
    fputs("]}\n", log_file);
    exhausted = result <= 0;
    return deliver(result, saved);
}

ssize_t read(int fd, void *buf, size_t size) {
    return read_chunk(fd, buf, size, 0, 0);
}

ssize_t pread(int fd, void *buf, size_t size, off_t offset) {
    return read_chunk(fd, buf, size, 1, offset);
}

int close(int fd) {
    int saved = errno;
    begin();
    if (current < 0 || fd != current || !exhausted) stop("unsupported\n");
    char request[80];
    snprintf(request, sizeof request, "{\"op\":\"close\",\"fd\":%d,\"result\":", fd);
    int result = tape ? replay(request) : actual(syscall(SYS_close, fd));
    fprintf(log_file, "%s%d}\n", request, result);
    current = -1;
    return deliver(result, saved);
}
