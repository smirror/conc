// Ordinary single-threaded save. No test APIs, environment or fault switches.
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>

int main(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_REALTIME, &now)) return 1;
    char line[64];
    // Non-secret sample label, also kept on a failed save.
    int n = snprintf(line, sizeof line, "%ld sample=%02x\n", now.tv_sec, rand() % 256);
    int audit = open("/data/attempt", O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (audit < 0 || write(audit, line, n) != n || close(audit)) return 1;

    int fd = open("/data/value.tmp", O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (fd < 0) return 1;
    if (write(fd, "saved ", 6) != 6 || write(fd, line, n) != n) {
        int error = errno;
        close(fd);
        unlink("/data/value.tmp");
        return error == ENOSPC ? 28 : 1;
    }
    if (close(fd) || rename("/data/value.tmp", "/data/value")) return 1;
    return 0;
}
