// Count newlines, whitespace-delimited words and bytes in each named file.
#include <ctype.h>
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>

static int count(const char *path) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        perror(path);
        return 1;
    }
    unsigned long lines = 0, words = 0, bytes = 0;
    int in_word = 0;
    unsigned char buf[256];
    ssize_t n;
    while ((n = read(fd, buf, sizeof buf)) > 0) {
        bytes += n;
        for (ssize_t i = 0; i < n; ++i) {
            lines += buf[i] == '\n';
            if (isspace(buf[i])) in_word = 0;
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
    if (argc < 2) {
        fprintf(stderr, "usage: count FILE ...\n");
        return 1;
    }
    int failed = 0;
    for (int i = 1; i < argc; ++i) failed |= count(argv[i]);
    return failed || fflush(stdout) != 0;
}
