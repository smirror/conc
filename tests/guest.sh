#!/bin/sh
# PID 1, invoked by vm.py on a read-only disk. All test state lives in RAM.
set -eu
trap '/bin/busybox poweroff -f' EXIT
for dir in /run /tmp /var; do /bin/busybox mount -t tmpfs -o size=512m tmpfs "$dir"; done
/bin/busybox mkdir /run/bin
/bin/busybox --install -s /run/bin
export PATH=/bin:/run/bin
chmod 1777 /tmp
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t cgroup2 cgroup2 /sys/fs/cgroup
mkdir -p /dev/pts /dev/shm /var/lib /var/log
mount -t devpts devpts /dev/pts
uname -sr
/unit --test-threads=1
/cli --test-threads=1
for suite in $SUITES; do
    echo "== $suite =="
    timeout -s KILL 90 sh "/tests/$suite.sh" /terra /bin/busybox
done
echo VM-TEST-PASS
