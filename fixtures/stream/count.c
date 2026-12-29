// Count newlines, whitespace-delimited words and bytes in each named file.
#include <ctype.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/uio.h>
#include <unistd.h>

static int count(const char *path, off_t offset, int scatter) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        perror(path);
        return 1;
    }
    unsigned long lines = 0, words = 0, bytes = 0;
    int in_word = 0;
    unsigned char buf[256];
    // Reverse memory order so a flat copy cannot masquerade as scatter I/O.
    enum { HEAD = 32, TAIL = sizeof buf - HEAD };
    struct iovec parts[] = {{buf + TAIL, HEAD}, {buf, TAIL}};
    ssize_t n;
    for (;;) {
        if (scatter) n = readv(fd, parts, 2);
        else if (offset >= 0) n = pread(fd, buf, sizeof buf, offset);
        else n = read(fd, buf, sizeof buf);
        if (n <= 0) break;
        if (offset >= 0) offset += n;
        bytes += n;
        for (ssize_t i = 0; i < n; ++i) {
            unsigned char c = scatter ? buf[i < HEAD ? TAIL + i : i - HEAD] : buf[i];
            lines += c == '\n';
            if (isspace(c)) in_word = 0;
            else if (!in_word) {
                ++words;
                in_word = 1;
            }
        }
    }
    if (n < 0) perror(path);
    if (close(fd)) {
        perror(path);
        return 1;
    }
    if (n < 0) return 1;
    return printf("%lu %lu %lu %s\n", lines, words, bytes, path) < 0;
}

int main(int argc, char **argv) {
    int first = 1, scatter = 0;
    off_t offset = -1;
    if (argc >= 2 && !strcmp(argv[1], "--offset")) {
        if (argc < 4) return 1;
        size_t len = strlen(argv[2]);
        if (!len || len > 10 || strspn(argv[2], "0123456789") != len) return 1;
        unsigned long start = strtoul(argv[2], NULL, 10);
        if (start > UINT32_MAX) return 1;
        offset = start;
        first = 3;
    } else if (argc >= 2 && !strcmp(argv[1], "--readv")) {
        scatter = 1;
        first = 2;
    }
    if (argc <= first) {
        fprintf(stderr, "usage: count [--offset N | --readv] FILE ...\n");
        return 1;
    }
    int failed = 0;
    for (int i = first; i < argc; ++i) failed |= count(argv[i], offset, scatter);
    return failed || fflush(stdout) != 0;
}
