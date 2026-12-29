#!/bin/sh
set -eu
cd /tmp
[ ! -e /tmp/history ]
mkdir saved
tar xf /checkpoint.tar -C saved
snapshot() { sha256sum saved/manifest.json saved/snapshot/progress saved/snapshot/state; }
snapshot > before
printf 'apple\t2\t110\nplum\t7\t45\n' > a
printf 'berry\t-2\t30\n' > b
for name in a b; do
    /tera checkpoint restore saved "out-$name" -- /invoice "/tmp/$name"
    result=out-$name/restored
    cmp saved/snapshot/progress "$result/progress"
    echo "RESTORED $name $(cat /proc/sys/kernel/random/boot_id) $(cut -f2 "$result/continued") $(cut -f1 "$result/continued") $(sha256sum "$result/invoice.tsv" | cut -d' ' -f1)"
    cat "$result/invoice.tsv"
done
# Invalid artifacts, incompatible program and an application error must not
# produce a usable output or write back into the checkpoint.
for fault in corrupt missing version program bad_input; do
    cp -a saved "$fault"
    app=/invoice
    next=/tmp/a
    case "$fault" in
        corrupt) printf x >> "$fault/snapshot/state";;
        missing) rm "$fault/snapshot/progress";;
        version) sed -i 's/tera.cooperative.v1/tera.cooperative.v9/' "$fault/manifest.json";;
        program) app=/bin/busybox;;
        bad_input) next=/tmp/missing;;
    esac
    code=0
    /tera checkpoint restore "$fault" rejected -- "$app" "$next" 2> err || code=$?
    [ "$code" != 0 ] && [ ! -e rejected ] || exit 1
    case "$fault" in
        corrupt|missing) grep -q 'inventory mismatch' err;;
        version|program) grep -q 'incompatible checkpoint' err;;
        bad_input) grep -q 'checkpoint restore:' err;;
    esac
    echo "REJECTED $fault exit=$code"
done
snapshot > after
cmp before after
cmp saved/snapshot/state bad_input/snapshot/state
cmp saved/snapshot/progress bad_input/snapshot/progress
cmp saved/manifest.json bad_input/manifest.json
echo 'checkpoint original preserved; failed output removed'
