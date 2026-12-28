#!/bin/sh
set -eu
conc=$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/root
mkdir -p "$root/bin" "$root/proc" "$root/input" "$root/out" "$root/private"
chmod 755 "$work"
cp "$2" "$root/bin/busybox"
echo source > "$root/input/file"
echo hidden > "$root/private/file"
run() {
    su "$owner" -s /bin/sh -c "exec $conc run $root --config $work/config -- /bin/busybox sh /bin/test"
}
metadata() {
    stat -c '%d:%i:%u:%g:%a:%s:%h:%x:%y:%z' "$root/input/file" "$root/input" "$root/bin/busybox"
}
cat > "$root/bin/test" <<'SH'
set -eu
[ "$(busybox cat /input/file)" = source ]
if busybox cat /private/file; then exit 1; fi
if (echo bad > /input/file); then exit 1; fi
if busybox chmod 777 /input/file; then exit 1; fi
if busybox chmod 777 /input; then exit 1; fi
if busybox chmod 777 /bin/busybox; then exit 1; fi
if busybox chmod 777 /out/link; then exit 1; fi
if busybox touch /input/file; then exit 1; fi
if busybox mv -f /input/file /input/moved; then exit 1; fi
if busybox rm -f /input/file; then exit 1; fi
if (echo bad > /private/other); then exit 1; fi
echo result > /out/file
busybox chmod 600 /out/file
if busybox wget -O - http://127.0.0.1:8080/; then exit 1; fi
SH
# Each workload owns the inputs and can change them outside the runtime.
for uid in 0 65534; do
    chown -R "$uid:$uid" "$root"
    if [ "$uid" = 0 ]; then owner=root; rootless=false; else owner=nobody; rootless=true; fi
    profile='"access":{"rootless":'"$rootless"',"read":["/input"],"write":["/out"],"execute":["/bin"]}'
    su "$owner" -s /bin/sh -c "chmod 600 $root/input/file"
    [ "$(stat -c %u:%a "$root/input/file")" = "$uid:600" ]
    su "$owner" -s /bin/sh -c "chmod 640 $root/input/file"
    [ "$(stat -c %u:%a "$root/input/file")" = "$uid:640" ]
    echo "outside: UID $uid can chmod input to 600 then 640"
    ln -s /input/file "$root/out/link"
    ln -s . "$root/out/loop"
    touch -t 200001010000 "$root/input/file" "$root/input" "$root/bin/busybox"
    metadata > "$work/before"
    echo "{$profile}" > "$work/config"
    run
    metadata > "$work/after"
    cmp "$work/before" "$work/after"
    [ "$(cat "$root/input/file")" = source ]
    [ "$(cat "$root/out/file")" = result ]
    [ "$(stat -c %u:%a "$root/out/file")" = "$uid:600" ]
    echo "inside (host UID $uid): input write/chmod/touch/rename/unlink denied; content, mode 640 and metadata preserved; executable unchanged; output written and chmod 600"
    rm "$root/out/link" "$root/out/loop" "$root/out/file"
done
mkdir "$work/reports"
chown 65534:65534 "$work/reports"
for mode in 0555 0444; do
    chmod "$mode" "$root/input"
    audit=$work/reports/read-$mode
    direct=0; audited=0
    su nobody -s /bin/sh -c "exec $conc run $root --config $work/config -- /bin/busybox cat /input/file" > "$work/direct" 2> "$work/direct-err" || direct=$?
    su nobody -s /bin/sh -c "exec $conc run $root --config $work/config --audit $audit -- /bin/busybox sh -ec 'echo started; busybox cat /input/file'" > "$work/audited" 2> "$work/err" || audited=$?
    if [ "$mode" = 0555 ]; then
        [ "$direct" = 0 ] && [ "$audited" = 0 ] || { cat "$work/err"; exit 1; }
        grep -q '"verified":true' "$audit"
        grep -qx source "$work/direct"
        grep -qx source "$work/audited"
    else
        [ "$direct" != 0 ] && [ "$audited" = 125 ] && [ ! -s "$work/audited" ] || exit 1
        grep -q 'Permission denied' "$work/direct-err"
        grep -q '"verified":false' "$audit"
        grep -q 'input directory read/search: Permission denied' "$audit"
    fi
    echo "rootless read $mode: direct=$direct audited=$audited"
done
chmod 755 "$root/input"
echo "{$profile,\"service\":{\"port\":8080}}" > "$work/config"
cat > "$root/bin/test" <<'SH'
set -eu
[ "$(busybox wget -O - -q http://127.0.0.1:8080/)" = ok ]
if busybox wget -O - http://127.0.0.1:8081/; then exit 1; fi
SH
run 2> "$work/denied" || { cat "$work/denied"; exit 1; }
grep -i 'permission denied' "$work/denied"
echo 'echo must-not-run > /out/bad' > "$root/bin/test"
reject() {
    code=0
    run 2> "$work/error" || code=$?
    cat "$work/error"
    [ "$code" = 125 ] && [ ! -e "$root/out/bad" ] || exit 1
    grep -Fq "$1" "$work/error"
}
echo "{$profile}" > "$work/config"
mkdir "$root/out/nested" "$root/input/sub"
ln "$root/input/file" "$root/out/nested/alias"
reject 'hard link in writable grant'
rm "$root/out/nested/alias"
for grants in '"read":["/input"],"write":["/input/sub","/out"]' \
              '"read":["/out/nested"],"write":["/out"]' \
              '"write":["/bin","/out"]'; do
    echo "{\"access\":{\"rootless\":true,\"execute\":[\"/bin\"],$grants}}" > "$work/config"
    reject 'overlapping writable and read-only grants'
done
echo '{"access":{"rootless":true,"read":["/missing"],"write":["/out"],"execute":["/bin"]}}' > "$work/config"
reject '/missing'
echo 'rootless grants, private TCP and unsupported grant rejection: OK'
