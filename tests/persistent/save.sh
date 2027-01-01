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
/terra checkpoint save /tmp/base /tmp/saved -- /invoice /tmp/history
cd /tmp/saved
# Only the two aggregate balances and progress, never the three input rows.
nonce=$(cut -f2 snapshot/progress)
printf '3\t%s\n' "$nonce" | cmp - snapshot/progress
printf 'invoice.v1\t%s\napple\t1\t120\nberry\t2\t65\n' "$nonce" | cmp - snapshot/state
find snapshot | sort > /tmp/files
printf 'snapshot\nsnapshot/progress\nsnapshot/state\n' | cmp - /tmp/files
grep -Fq '"format":"tera.cooperative.v1"' manifest.json
grep -Fq '"architecture":"aarch64"' manifest.json
hash=$(sha256sum /invoice | cut -d' ' -f1)
grep -Fq "\"program_sha256\":\"$hash\"" manifest.json
echo "SAVED $(cat /proc/sys/kernel/random/boot_id) $nonce"
# The host treats the archive as opaque data; it never extracts guest paths.
echo BEGIN-CHECKPOINT
tar cf - manifest.json snapshot | base64
echo END-CHECKPOINT
