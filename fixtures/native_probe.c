/* Trusted synthetic controls for tests/native.py, not an event observer. */
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static int denied(const char *name, int expected) {
    int fd = open(name, O_RDONLY);
    if (fd < 0)
        return errno == expected;
    close(fd);
    return 0;
}

static int files(void) {
    char data[2];
    int fd = open("known", O_RDONLY);
    if (fd < 0 || read(fd, data, sizeof(data)) != 1 || data[0] != 'K' || close(fd))
        return 0;
    if (!denied("restricted", EACCES) || !denied("missing", ENOENT))
        return 0;
    fd = open("transient", O_WRONLY | O_CREAT | O_EXCL, 0600);
    return fd >= 0 && close(fd) == 0 && unlink("transient") == 0;
}

static int loopback(void) {
    /* Keep the ephemeral listener open throughout connect. No application data. */
    struct sockaddr_in addr = {
        .sin_len = sizeof(addr),
        .sin_family = AF_INET,
        .sin_addr.s_addr = htonl(INADDR_LOOPBACK),
    };
    socklen_t len = sizeof(addr);
    int server = socket(AF_INET, SOCK_STREAM, 0);
    if (server < 0 || bind(server, (struct sockaddr *)&addr, len) ||
        listen(server, 1) || getsockname(server, (struct sockaddr *)&addr, &len) ||
        len != sizeof(addr) || addr.sin_family != AF_INET || !addr.sin_port ||
        addr.sin_addr.s_addr != htonl(INADDR_LOOPBACK))
        return 0;
    int client = socket(AF_INET, SOCK_STREAM, 0);
    return client >= 0 && connect(client, (struct sockaddr *)&addr, len) == 0 &&
           close(client) == 0 && close(server) == 0;
}

int main(int argc, char **argv) {
    alarm(2);
    if (argc != 2 || geteuid() == 0)
        return 1;
    if (strcmp(argv[1], "quiet") == 0)
        return puts("quiet") < 0 ? 1 : 0;
    if (strcmp(argv[1], "active") || !files() || !loopback())
        return 1;
    /* Deliberate nonzero exit after all positive and negative controls pass. */
    return puts("read EACCES ENOENT created_deleted connected") < 0 ? 1 : 7;
}
