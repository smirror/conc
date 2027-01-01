#!/bin/sh
set -eu
cd /tmp
[ ! -e /tmp/history ]
mkdir saved
tar xf /checkpoint.tar -C saved
# Compare the whole input tree, including names and modes, even for broken copies.
unchanged() {
    tar cf after -C "$1" .
    cmp "$2" after
}
tar cf original -C saved .
printf 'apple\t2\t110\nplum\t7\t45\n' > a
printf 'berry\t-2\t30\n' > b
for name in a b; do
    /terra checkpoint restore saved "out-$name" -- /invoice "/tmp/$name"
    unchanged saved original
    result=out-$name/restored
    cmp saved/snapshot/progress "$result/progress"
    /invoice "/tmp/$name" > extra-only
    if cmp -s extra-only "$result/invoice.tsv"; then exit 1; fi
    echo "RESTORED $name $(cat /proc/sys/kernel/random/boot_id) $(cut -f2 "$result/continued") $(cut -f1 "$result/continued") $(sha256sum "$result/invoice.tsv" | cut -d' ' -f1)"
    cat "$result/invoice.tsv"
done
# Change one condition at a time. An application failure is not a compatibility refusal.
for fault in version architecture program manifest snapshot state empty missing corrupt mode bad_input; do
    cp -a saved "$fault"
    app=/invoice
    next=/tmp/a
    case "$fault" in
        version) sed -i 's/tera\.cooperative\.v1/tera.cooperative.v9/' "$fault/manifest.json";;
        architecture) sed -i 's/"aarch64"/"x86_64"/' "$fault/manifest.json";;
        program) app=/bin/busybox;;
        manifest) rm "$fault/manifest.json";;
        snapshot) mv "$fault/snapshot" removed-snapshot;;
        state) rm "$fault/snapshot/state";;
        empty) : > "$fault/snapshot/state";;
        missing) rm "$fault/snapshot/progress";;
        corrupt) printf x >> "$fault/snapshot/state";;
        mode) chmod 400 "$fault/snapshot/state";;
        bad_input) next=/tmp/absent.tsv;;
    esac
    tar cf before -C "$fault" .
    code=0
    /terra checkpoint restore "$fault" rejected -- "$app" "$next" 2> err || code=$?
    [ "$code" = 125 ]
    [ ! -e rejected ] && [ ! -L rejected ] || exit 1
    case "$fault" in
        version|architecture|program) grep -q 'incompatible checkpoint or program' err;;
        manifest|snapshot|state) grep -q '^terra: No such file or directory' err;;
        empty) grep -q 'empty application state' err;;
        missing|corrupt|mode) grep -q 'checkpoint inventory mismatch' err;;
        bad_input) grep -q 'checkpoint restore: exit status: 1' err;;
    esac
    unchanged "$fault" before
    echo "REJECTED $fault exit=$code"
done
unchanged saved original
echo 'checkpoint original preserved; failed output removed'
