#!/bin/sh
# History and the uninterrupted controls exist only on this VM's RAM disk.
set -eu
mkdir /tmp/base
printf 'berry\t3\t30\napple\t1\t120\nberry\t-1\t25\n' > /tmp/history
printf 'apple\t2\t110\nplum\t7\t45\n' > /tmp/a
printf 'berry\t-2\t30\n' > /tmp/b
for name in a b; do
    /invoice /tmp/history "/tmp/$name" > /tmp/full
    echo "CONTROL $name $(sha256sum /tmp/full | cut -d' ' -f1)"
done
/tera checkpoint save /tmp/base /tmp/saved -- /invoice /tmp/history
cd /tmp/saved
[ "$(wc -l < snapshot/state)" = 3 ]
[ "$(cut -f1 snapshot/progress)" = 3 ]
echo "SAVED $(cat /proc/sys/kernel/random/boot_id) $(cut -f2 snapshot/progress)"
# The host treats the archive as opaque data; it never extracts guest paths.
echo BEGIN-CHECKPOINT
tar cf - manifest.json snapshot | base64
echo END-CHECKPOINT
