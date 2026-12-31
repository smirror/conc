#!/bin/sh
set -eu
conc=$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
base=$work/base
cp -a /replay "$base"
chmod u+w "$base" "$base/data" "$base/bin"
cp "$2" "$base/bin/busybox"
cp "$base/data/value" "$work/original"
echo '+pids +cpu +memory' > /sys/fs/cgroup/cgroup.subtree_control
cat > "$work/suite" <<'JSON'
{"count":2,"parallel":2,"cases":[
 {"command":["/bin/save"],"config":{"timeout_ms":3000,"limits":{"pids":8,"memory_bytes":67108864}},"record":{"seconds":1700000000,"byte":42},"expect":{"exit":0,"fired_count":0}},
 {"command":["/bin/save"],"config":{"timeout_ms":3000,"limits":{"pids":8,"cpu_quota_us":50000}},"record":{"seconds":1700000000,"byte":42},"fault":{"target":"/data/value.tmp","nth_write":2,"fault":"ENOSPC","count":1},"expect":{"exit":28,"fired_count":1,"changes":[{"path":"data/attempt","kind":"added"}]}},
 {"command":["/bin/busybox","sh","-ec","echo normal; echo put > /data/added"],"config":{"timeout_ms":3000},"expect":{"exit":0,"stdout":"normal\n"}}
]}
JSON
out=$work/out
run() { "$conc" scenario "$@"; }
expect() {
    code=0
    run "$@" > "$work/result" 2> "$work/err" || code=$?
    [ "$code" -ne 0 ] || exit 1
}
run test "$base" "$work/suite" "$out" || { find "$out" -name stderr -exec cat {} \;; exit 1; }
grep -q '"matched":true' "$out/summary.json"
[ "$(find "$out" -name result.json | wc -l)" -eq 6 ]
# First pair must actually overlap, not just claim parallelism.
start=$(sed -n 's/.*"id":"0002","matched":true,"origin":{[^}]*},"start_us":\([0-9]*\).*/\1/p' "$out/summary.json")
end=$(sed -n 's/^[^[]*\[{"end_us":\([0-9]*\),"id":"0001".*/\1/p' "$out/summary.json")
[ "$start" -lt "$end" ]
run diff "$out" 0001 0002 | grep -q '"equal":false'
run diff "$out" 0001 0004 | grep -q '"equal":true'
grep -q '"data/added":"added"' "$out/0003/result.json"
run replay "$base" "$out" 0002 "$work/replayed" > "$work/result"
grep -q '"exit":28' "$work/result"
grep -q '"replay_match":true' "$work/replayed/stdout"
grep -Fq '"change_mismatches":[]' "$work/replayed/result.json"
# One immutable BASE across two repetitions, two save cases and busybox.
# Different commands exclude different files from the input digest.
run compare --regressions-only --same-inputs "$out" "$out" | grep -q '"equal":true'
old=$work/old-recording
cp -a "$out" "$old"
sed -i 's/"format_version":3/"format_version":2/;s/"origin":{[^}]*},//g' "$old/summary.json"
run compare "$old" "$old" | grep -Fq '"fields":["unknown"]'
expect compare --regressions-only --same-inputs "$old" "$old"
[ "$code" = 2 ]
run replay "$base" "$old" 0004 "$work/old-replayed" >/dev/null
grep -q '"replay_match":true' "$work/old-replayed/stdout"
echo 'base controls: mixed commands and repeated cases OK; legacy unknown, strict=2, replay OK'
hash=$(printf different | sha256sum | cut -d' ' -f1)
change_initial() (
    # Keep the embedded trace and both artifact digests in sync.
    for file in trace.json stdout; do
        sed -i "s|\(\"initial\":{[^}]*\"$3\":\"\)[a-f0-9]*|\1$hash|" "$2/$file"
        if cmp -s "$1/$file" "$2/$file"; then exit 1; fi
        digest=$(sha256sum "$2/$file" | cut -d' ' -f1)
        sed -i "s/\"${file%.json}_sha256\":\"[a-f0-9]*\"/\"${file%.json}_sha256\":\"$digest\"/" "$2/result.json"
    done
)
invalid=0
for field in adapter loader value old_adapter inputs_sha256 application_sha256 record_app unknown_app missing_origin runtime runtime_sha256 kernel architecture os other_case common_file duplicate_inputs; do
    source=$out; id=0004
    if [ "$field" = old_adapter ]; then source=$old; fi
    altered=$work/base-$field
    cp -a "$source" "$altered"
    case "$field" in
        duplicate_inputs)
            # Distinct regular commands cannot exclude the same base entry.
            sed -i "s/\"inputs_sha256\":\"[a-f0-9]*\"/\"inputs_sha256\":\"$hash\"/g" "$altered/summary.json" ;;
        common_file)
            # The two application hashes now agree with each other, but
            # contradict the same path in every save trace.
            for n in 0003 0006; do
                sed -i 's|/bin/busybox|/lib/conc-test.so|' "$altered/$n/case.json"
            done ;;
        adapter|old_adapter|loader|value)
            path=/lib/conc-test.so
            if [ "$field" = loader ]; then path=/lib/ld-musl-aarch64.so.1; id=0002; fi
            if [ "$field" = value ]; then path=/data/value; fi
            change_initial "$source/$id" "$altered/$id" "$path" ;;
        *)
            key=$field; replacement=\"$hash\"
            case "$field" in
                application_sha256) id=0006 ;;
                record_app) key=application_sha256 ;;
                unknown_app) id=0006; key=application_sha256; replacement=null ;;
                other_case) id=0002; key=inputs_sha256 ;;
                runtime|runtime_sha256|kernel|architecture|os) id='000[36]' ;;
            esac
            if [ "$field" = missing_origin ]; then
                edit="s/\(\"id\":\"$id\",\"matched\":true,\)\"origin\":{[^}]*},/\1/"
            else
                edit="s/\(\"id\":\"$id\"[^}]*\"$key\":\)\"[^\"]*\"/\1$replacement/g"
            fi
            sed -i "$edit" "$altered/summary.json"
            if cmp -s "$source/summary.json" "$altered/summary.json"; then exit 1; fi ;;
    esac
    comparison=0; strict=0; replay=0; created=no
    run compare "$altered" "$altered" >/dev/null 2>"$work/err" || comparison=$?
    run compare --regressions-only --same-inputs "$altered" "$altered" >/dev/null 2>"$work/err" || strict=$?
    # Reject the altered trial and even an intact sibling before execution.
    if [ "$field" = adapter ]; then
        expect replay "$base" "$altered" "$id" "$work/direct-$field"
        direct=no
        if [ -e "$work/direct-$field" ]; then direct=yes; fi
        echo "altered trial replay=$code output=$direct"
        if [ "$code/$direct" != 2/no ]; then invalid=1; fi
    fi
    run replay "$base" "$altered" 0001 "$work/from-$field" >/dev/null 2>"$work/err" || replay=$?
    if [ -e "$work/from-$field" ]; then created=yes; fi
    echo "base mismatch $field: compare=$comparison strict=$strict replay=$replay output=$created"
    case "$field" in
        adapter|old_adapter|loader|value) reason='inconsistent recording' ;;
        common_file) reason='inconsistent recording and application origin' ;;
        duplicate_inputs) reason='inconsistent input identities' ;;
        missing_origin) reason='missing or invalid origin' ;;
        *) reason='inconsistent origin within report' ;;
    esac
    if [ "$comparison/$strict/$replay/$created" != 2/2/2/no ] || ! grep -q "$reason" "$work/err"; then
        cat "$work/err"
        invalid=1
    fi
done
[ "$invalid" = 0 ] || exit 1
# Across reports, an unchanged input digest commits to all known files
# except that command's own executable. Exercise all three compare modes.
cat > "$work/single" <<'JSON'
{"count":1,"parallel":1,"cases":[{"command":["/bin/save"],"config":{"timeout_ms":3000},"record":{"seconds":7,"byte":1},"expect":{"exit":0,"fired_count":0}}]}
JSON
single=$work/one
run test "$base" "$work/single" "$single" >/dev/null
invalid=0
for field in same adapter loader value application input legacy sibling; do
    left=$single; right=$work/pair-$field; want=2/2/2; label=''
    case "$field" in
        same) right=$left; want=0/0/0 ;;
        application|input|legacy)
            tree=$work/tree-$field
            cp -a "$base" "$tree"
            if [ "$field" = application ]; then
                # A real new executable digest with unchanged behavior.
                chmod u+w "$tree/bin/save"
                printf x >> "$tree/bin/save"
                want=1/0/0; label=application
            else
                printf x > "$tree/data/value"
                want=1/0/2; label=inputs
            fi
            run test "$tree" "$work/single" "$right" >/dev/null
            if [ "$field" = legacy ]; then
                sed -i 's/"format_version":3/"format_version":2/;s/"origin":{[^}]*},//' "$right/summary.json"
                label=unknown
            fi ;;
        sibling)
            # A single executable can change, but it is still an input
            # for every other command (including /bin/save) in this BASE.
            left=$out; cp -a "$left" "$right"
            sed -i "s/\(\"id\":\"000[36]\"[^}]*\"application_sha256\":\"\)[a-f0-9]*/\1$hash/g" "$right/summary.json" ;;
        adapter|loader|value)
            cp -a "$left" "$right"
            case "$field" in
                adapter) path=/lib/conc-test.so ;;
                loader) path=/lib/ld-musl-aarch64.so.1 ;;
                value) path=/data/value ;;
            esac
            change_initial "$left/0001" "$right/0001" "$path" ;;
    esac
    # Each side is internally consistent; only the pair has both claims.
    run compare "$right" "$right" | grep -q '"equal":true'
    for direction in forward reverse; do
        normal=0; gate=0; strict=0
        run compare "$left" "$right" >"$work/result" 2>"$work/err" || normal=$?
        run compare --regressions-only "$left" "$right" >/dev/null 2>&1 || gate=$?
        run compare --regressions-only --same-inputs "$left" "$right" >/dev/null 2>&1 || strict=$?
        echo "input pair $field $direction: $normal/$gate/$strict"
        if [ "$normal/$gate/$strict" != "$want" ]; then invalid=1; fi
        if [ "$want" = 2/2/2 ]; then grep -q 'inconsistent file evidence for identical inputs' "$work/err" || invalid=1; fi
        if [ -n "$label" ]; then grep -Fq "\"fields\":[\"$label\"]" "$work/result" || invalid=1; fi
        swap=$left; left=$right; right=$swap
    done
done
[ "$invalid" = 0 ] || exit 1
# Require the same pre-exec checks at capture and at replay.
parent=/sys/fs/cgroup/record-audit
mkdir "$parent"
echo +memory > "$parent/cgroup.subtree_control"
cp -a "$base" "$work/restricted-base"
fixture=$work/restricted-base
mkdir "$fixture/input"
echo readable > "$fixture/input/file"
chown -R 0:0 "$fixture/data" "$fixture/input"
chmod 700 "$fixture/data"
policy='"audit":true,"config":{"timeout_ms":3000,"access":{"read":["/input"],"write":["/data"],"execute":["/bin","/lib"]},"limits":{"parent":"/sys/fs/cgroup/record-audit","memory_bytes":67108864}}'
cat > "$work/audited" <<JSON
{"count":1,"parallel":2,"cases":[
 {"command":["/bin/save"],$policy,"record":{"seconds":1700000000,"byte":42},"expect":{"exit":0,"fired_count":0,"changes":[{"path":"data/attempt","kind":"added"},{"path":"data/value","kind":"modified"}]}},
 {"command":["/bin/save"],$policy,"record":{"seconds":1700000000,"byte":42},"fault":{"target":"/data/value.tmp","nth_write":2,"fault":"ENOSPC","count":1},"expect":{"exit":28,"fired_count":1}}
]}
JSON
run test "$fixture" "$work/audited" "$work/capture" > /dev/null || { find "$work/capture" -name stderr -exec cat {} \;; exit 1; }
for id in 0001 0002; do
    run replay "$fixture" "$work/capture" "$id" "$work/verified-$id" > /dev/null
    grep -q '"verified":true' "$work/verified-$id/audit.json"
    grep -q '"matched":true' "$work/verified-$id/result.json"
    grep -q '"replay_match":true' "$work/verified-$id/stdout"
done
# Real adapter controls: a retry counts as an attempt, errors can stop
# before count, and a one-byte tail cannot consume a short-write injection.
cat > "$work/rules" <<JSON
{"count":1,"parallel":2,"cases":[
 {"command":["/bin/save"],$policy,"record":{"seconds":1700000000,"byte":42},"fault":{"target":"/data/value.tmp","nth_write":2,"fault":"short_write","count":2},"expect":{"exit":0,"fired_count":2}},
 {"command":["/bin/save"],$policy,"record":{"seconds":0,"byte":0},"fault":{"target":"/data/attempt","nth_write":1,"fault":"EIO","count":2},"expect":{"exit":1,"fired_count":1}},
 {"command":["/bin/save"],$policy,"record":{"seconds":7,"byte":255},"fault":{"target":"/data/value","nth_write":1,"fault":"EIO","count":1},"expect":{"exit":0,"fired_count":0}},
 {"command":["/bin/save"],$policy,"record":{"seconds":7,"byte":0},"fault":{"target":"/data/value.tmp","nth_write":1,"fault":"short_write","count":6},"expect":{"exit":0,"fired_count":6}}
]}
JSON
run test "$fixture" "$work/rules" "$work/events" >/dev/null
run compare "$work/events" "$work/events" | grep -q '"equal":true'
for id in 0001 0002 0003 0004; do
    run replay "$fixture" "$work/events" "$id" "$work/event-$id" >/dev/null
    grep -q '"replay_match":true' "$work/event-$id/stdout"
done
echo 'write controls: retries, early EIO, unselected value, one-byte tail: compare and replay OK'
run compare "$work/capture" "$work/capture" | grep -q '"equal":true'
invalid=0
for field in seconds byte fault rule missing_rule extra_rule both_rules injection preserved contents missing_hash change_kind origin timeout memory no_limit access \
             errno unknown_errno wrong_eio early late over_budget skipped short_result retry_size no_retry too_large wrong_size order dirty missing_loader changed_sample no_match attempt_bytes \
             premature_temp wrong_prefix extra_path touched_value; do
    source=$work/capture
    id=0001
    files=case.json
    error='inconsistent recording'
    case "$field" in
        # Keep the trace in stdout and both digests consistent. For rule
        # changes, also update the case and the rule passed to the recorder.
        no_match) files=stdout; edit='s/"replay_match":null,//' ;;
        premature_temp|wrong_prefix)
            # Sync output, branch diff, stdout and both digests. Only the
            # program point contradicts this otherwise consistent new file.
            id=0002; files='result.json trace.json stdout'
            if [ "$field" = premature_temp ]; then source=$work/events; fi
            empty=$(printf '' | sha256sum | cut -d' ' -f1)
            edit="
                s|\(\"output\":{[^}]*\"/data/value\.tmp\":\)null|\1\"$empty\"|
                s|\(\"files\":{[^}]*\"/data/value\.tmp\":\)null|\1\"$empty\"|
                s|\"changes\":{|\"changes\":{\"data/value.tmp\":\"added\",|
                s|\"contents\":{|\"contents\":{\"data/value.tmp\":\"$empty\",|
            " ;;
        extra_path|touched_value)
            source=$work/events; id=0002; files=result.json
            path=data/other; kind=added
            if [ "$field" = touched_value ]; then path=data/value; kind=modified; fi
            hash=$(sha256sum "$fixture/data/value" | cut -d' ' -f1)
            edit="
                s|\"changes\":{|\"changes\":{\"$path\":\"$kind\",|
                s|\"contents\":{|\"contents\":{\"$path\":\"$hash\",|
            " ;;
        attempt_bytes)
            # EIO on the first attempt cannot leave a nonempty file.
            source=$work/events; id=0002; files='result.json trace.json stdout'
            empty=$(printf '' | sha256sum | cut -d' ' -f1)
            other=$(printf x | sha256sum | cut -d' ' -f1)
            edit="s/\(data\/attempt\":\"\)$empty/\1$other/g" ;;
        errno|unknown_errno|wrong_eio|early|late|over_budget|skipped|short_result|retry_size|no_retry|too_large|wrong_size|order|dirty|missing_loader|changed_sample)
            files='trace.json stdout'
            case "$field" in
                errno) id=0002; edit='s/"result":-28/"result":-5/' ;;
                unknown_errno) id=0002; edit='s/"result":-28/"result":-9999/' ;;
                wrong_eio) source=$work/events; id=0002; edit='s/"result":-5/"result":-28/' ;;
                early) id=0002; files="$files rule.json case.json"; edit='s/"nth_write":2/"nth_write":3/' ;;
                late) id=0002; files="$files rule.json case.json"; edit='s/"nth_write":2/"nth_write":1/' ;;
                over_budget) source=$work/events; files="$files rule.json case.json"; edit='s/"count":2/"count":1/' ;;
                skipped) source=$work/events; files="$files rule.json case.json"; edit='s/"count":2/"count":3/' ;;
                short_result) source=$work/events; edit='s/"result":1,/"result":2,/' ;;
                retry_size) source=$work/events; edit='s/"size":20/"size":18/' ;;
                no_retry) source=$work/events; edit='s/,{[^}]*"size":19[^}]*}//' ;;
                dirty) edit='s|"/data/attempt":null|"/data/attempt":"bad"|' ;;
                missing_loader) edit='s|,"/lib/ld-musl-aarch64.so.1":"[a-f0-9]*"||' ;;
                changed_sample) files="$files case.json"; edit='s/"byte":42/"byte":43/' ;;
                too_large) edit='s/"result":6/"result":7/' ;;
                wrong_size) edit='s/"size":6/"size":7/' ;;
                order) edit='s/\("events":\[\)\({[^}]*}\),\({[^}]*}\)/\1\3,\2/' ;;
            esac ;;
        seconds) edit='s/1700000000/1700000001/' ;;
        byte) edit='s/"byte":42/"byte":43/' ;;
        fault) id=0002; edit='s/ENOSPC/EIO/' ;;
        rule) id=0002; files=rule.json; edit='s/ENOSPC/EIO/' ;;
        missing_rule) id=0002; files='' ;;
        extra_rule) files='' ;;
        both_rules) id=0002; files='rule.json case.json'; edit='s/ENOSPC/EIO/' ;;
        injection) id=0002; files=stdout; edit='s/"injection":"fired"/"injection":"disabled"/' ;;
        preserved) id=0002; files=stdout; edit='s/"preserved":true/"preserved":false/' ;;
        contents) files=result.json; edit='s|"data/value":"[a-f0-9]\{64\}"|"data/value":"0000000000000000000000000000000000000000000000000000000000000000"|' ;;
        missing_hash) files=result.json; edit='s|,"data/value":"[a-f0-9]\{64\}"||' ;;
        change_kind) files=result.json; edit='s|"data/value":"modified"|"data/value":"added"|' ;;
        # Change both cases together to isolate the trace/origin check.
        origin) files=../summary.json; edit='s/"application_sha256":"[a-f0-9]\{64\}"/"application_sha256":"0000000000000000000000000000000000000000000000000000000000000000"/g' ;;
        *)
            # Keep case.config == config.json to isolate the receipt check.
            files='case.json config.json'
            error='inconsistent audit request'
            case "$field" in
                timeout) edit='s/"timeout_ms":3000/"timeout_ms":4000/' ;;
                memory) edit='s/67108864/33554432/' ;;
                no_limit) edit='s/"memory_bytes":67108864/"memory_bytes":null/' ;;
                access) edit='s|"/input"|"/other"|' ;;
            esac ;;
    esac
    altered="$work/altered-$field"
    cp -a "$source" "$altered"
    case "$field" in
        missing_rule) mv "$altered/$id/rule.json" "$work/removed-rule" ;;
        extra_rule) cp "$altered/0002/rule.json" "$altered/$id/rule.json" ;;
    esac
    for file in $files; do
        sed -i "$edit" "$altered/$id/$file"
        if cmp -s "$altered/$id/$file" "$source/$id/$file"; then exit 1; fi
        case "$file" in
            stdout|trace.json)
                hash=$(sha256sum "$altered/$id/$file" | cut -d' ' -f1)
                sed -i "s/\"${file%.json}_sha256\":\"[a-f0-9]*\"/\"${file%.json}_sha256\":\"$hash\"/" "$altered/$id/result.json" ;;
        esac
    done
    comparison=0; replay=0
    run compare "$altered" "$altered" > /dev/null 2> "$work/cmp-err" || comparison=$?
    run replay "$fixture" "$altered" "$id" "$work/replay-$field" > /dev/null 2> "$work/replay-err" || replay=$?
    created=no
    if [ -e "$work/replay-$field" ]; then created=yes; fi
    echo "record mismatch $field: compare=$comparison replay=$replay output=$created"
    if [ "$comparison" != 2 ] || [ "$replay" != 2 ] || [ -e "$work/replay-$field" ] ||
       ! grep -q "$error" "$work/cmp-err" || ! grep -q "$error" "$work/replay-err"; then
        cat "$work/cmp-err" "$work/replay-err"
        invalid=1
    fi
done
# Reverse the two expectations on the blocked side only.
sed 's/\("changes":\[\)\({[^}]*}\),\({[^}]*}\)/\1\3,\2/' "$work/audited" > "$work/reordered"
if cmp -s "$work/audited" "$work/reordered"; then exit 1; fi
for denial in different unknown; do
    if [ "$denial" = different ]; then echo 33554432 > "$parent/memory.max"; else echo max > "$parent/memory.max"; chmod 000 "$fixture/input/file"; fi
    expect test "$fixture" "$work/reordered" "$work/blocked-$denial"
    [ "$code" = 1 ]
    expect replay "$fixture" "$work/capture" 0002 "$work/refused-$denial"
    [ "$code" = 1 ]
    for trial in "$work/blocked-$denial/0001" "$work/blocked-$denial/0002" "$work/refused-$denial"; do
        grep -Fq "\"outcome\":\"$denial\"" "$trial/result.json"
        grep -Fq '"changes":{}' "$trial/result.json"
        [ ! -s "$trial/stdout" ] && [ ! -e "$trial/trace.json" ] || exit 1
    done
    expect compare "$work/capture" "$work/blocked-$denial"
    [ "$code" = 1 ]
    kind=environment_changed
    if [ "$denial" = unknown ]; then kind=audit_unknown; fi
    echo "reordered assertions $denial: exit=$code $(grep -o '"kind":"[a-z_]*"' "$work/result" | tr '\n' ' ')"
    if [ "$(grep -o "\"kind\":\"$kind\"" "$work/result" | wc -l)" -ne 2 ]; then invalid=1; fi
    # The rule is written even when the audit prevents execution.
    cp -a "$work/blocked-$denial" "$work/no-rule-$denial"
    mv "$work/no-rule-$denial/0002/rule.json" "$work/rule-$denial"
    expect compare "$work/capture" "$work/no-rule-$denial"
    [ "$code" = 2 ] && grep -q 'inconsistent recording rule' "$work/err" || exit 1
    echo "blocked $denial missing rule: compare=$code"
    # A refusal still needs a receipt for the requested configuration.
    sed -i 's/"timeout_ms":3000/"timeout_ms":4000/' "$work/blocked-$denial/0001/case.json" "$work/blocked-$denial/0001/config.json"
    expect compare "$work/capture" "$work/blocked-$denial"
    [ "$code" = 2 ] && grep -q 'inconsistent audit request' "$work/err" || exit 1
    echo "blocked $denial changed request: compare=$code"
done
[ "$invalid" = 0 ]
chmod 644 "$fixture/input/file"
printf x >> "$work/capture/0002/audit.json"
expect replay "$fixture" "$work/capture" 0002 "$work/corrupt-audit"
[ "$code" = 2 ] && [ ! -e "$work/corrupt-audit" ] || exit 1
rmdir "$parent"
echo 'audited capture/replay: success and ENOSPC, blocked parent and unreadable input, changed audit refused: OK'
# The same exit and stdout must not mask a corrupted or unexpected file.
sha=$(printf 'paid\n' | sha256sum | cut -d' ' -f1)
change_case() {
    printf '{"count":1,"parallel":1,"cases":[{"command":["/bin/busybox","sh","-ec","%s"],"config":{"timeout_ms":2000},"expect":{"exit":0,"changes":%s}}]}\n' "$1" "$2" > "$work/files"
}
change_case true '[]'
run test "$base" "$work/files" "$work/clean" > /dev/null
change_case 'echo paid > /data/value; echo receipt > /data/new' "[{\"path\":\"data/value\",\"kind\":\"modified\",\"sha256\":\"$sha\"},{\"path\":\"data/new\",\"kind\":\"added\"}]"
run test "$base" "$work/files" "$work/paid" > /dev/null
change_case 'busybox rm /data/value' '[{"path":"data/value","kind":"deleted"}]'
run test "$base" "$work/files" "$work/deleted" > /dev/null
for issue in extra missing wrong-kind wrong-hash link; do
    case $issue in
        extra) change_case 'echo junk > /data/tmp' '[]';;
        missing) change_case true '[{"path":"data/new","kind":"added"}]';;
        wrong-kind) change_case 'echo paid > /data/value' '[{"path":"data/value","kind":"deleted"}]';;
        wrong-hash) change_case 'echo lost > /data/value' "[{\"path\":\"data/value\",\"kind\":\"modified\",\"sha256\":\"$sha\"}]";;
        link) change_case 'busybox ln -s /data/value /data/new' "[{\"path\":\"data/new\",\"kind\":\"added\",\"sha256\":\"$sha\"}]";;
    esac
    expect test "$base" "$work/files" "$work/$issue"
    [ "$code" = 1 ]
    grep -Fq '"change_mismatches":[{' "$work/$issue/0001/result.json"
    grep -Fq '"matched":false' "$work/$issue/summary.json"
done
for spec in 'null' '[{"path":"/tmp/file","kind":"added"}]' '[{"path":"../x","kind":"added"}]' \
    '[{"path":"x","kind":"lost"}]' '[{"path":"x","kind":"added"},{"path":"x","kind":"deleted"}]' \
    '[{"path":"x","kind":"modified","sha256":null}]' '[{"path":"x","kind":"modified","sha256":"bad"}]' \
    "[{\"path\":\"x\",\"kind\":\"deleted\",\"sha256\":\"$sha\"}]"; do
    change_case true "$spec"
    expect test "$base" "$work/files" "$work/invalid-files"
    [ "$code" = 2 ] && [ ! -e "$work/invalid-files" ] || exit 1
done
echo 'file expectations: exact changes and SHA-256, replay, 5 mismatch and 8 invalid controls: OK'
expect replay "$base" "$out" 0003 "$work/unrecorded"
expect diff "$out" ../1 0002
expect test "$base" "$work/suite" "$out"
expect test "$base" "$work/suite" "$base/overlap"
for rule in 's/"parallel":2/"parallel":0/' 's/"pids":8/"pids":0/' 's/"nth_write":2/"nth_write":0/' 's|/data/value.tmp|/etc/hosts|' 's/"count":2/"oops":2/'; do
    sed "$rule" "$work/suite" > "$work/invalid"
    expect test "$base" "$work/invalid" "$work/bad"
    [ "$code" = 2 ] && [ ! -e "$work/bad" ] || exit 1
done
# Named cases are keyed by (name, repetition), never by storage path.
a='{"name":"../literal","command":["/bin/busybox","true"],"config":{"timeout_ms":2000},"expect":{"exit":0}}'
b='{"name":"check","command":["/bin/busybox","false"],"config":{"timeout_ms":2000},"expect":{"exit":1}}'
named() { printf '{"count":2,"parallel":2,"cases":[%s]}\n' "$1" > "$work/names"; }
named "$a,$b"
run test "$base" "$work/names" "$work/ab" >/dev/null
named "$b,$a"
run test "$base" "$work/names" "$work/ba" >/dev/null
run compare --regressions-only "$work/ab" "$work/ba" | grep -Fq '"equal":true'
[ ! -e "$work/literal" ]
# A settings change follows the same name to a different directory in each round.
sed 's/"timeout_ms":2000/"timeout_ms":2100/' "$work/names" > "$work/changed-names"
run test "$base" "$work/changed-names" "$work/changed-ba" >/dev/null
expect compare "$work/ab" "$work/changed-ba"
[ "$code" = 1 ]
grep -Fq '"after_id":"0003","before_id":"0004","fields":["config"],"id":"0004","kind":"case_changed","name":"check","repetition":2' "$work/result"
expect compare --regressions-only "$work/ab" "$work/changed-ba"
[ "$code" = 2 ]
named "$a"
run test "$base" "$work/names" "$work/a" >/dev/null
expect compare "$work/a" "$work/ba"
[ "$code" = 1 ] && grep -q '"kind":"added","name":"check","repetition":2' "$work/result" || exit 1
expect compare --regressions-only "$work/ab" "$work/a"
[ "$code" = 2 ]
expect compare --regressions-only "$work/ab" "$work/clean"
[ "$code" = 2 ]
for other in "$a" '{"command":["/app"],"config":{"timeout_ms":1},"expect":{"exit":0}}'; do
    named "$a,$other"
    expect check "$work/names"
    [ "$code" = 2 ] && grep -Fq 'cases[1].name' "$work/err" || exit 1
done
sed -i 's/"format_version":3/"format_version":99/' "$work/ba/summary.json"
expect compare "$work/ab" "$work/ba"
[ "$code" = 2 ]
cp -a "$work/clean" "$work/legacy"
sed -i 's/"case_count":1,"format_version":3,//;s/"origin":{[^}]*},//' "$work/legacy/summary.json"
! grep -q format_version "$work/legacy/summary.json" || exit 1
run compare "$work/legacy" "$work/clean" > "$work/result"
grep -Fq '"equal":true' "$work/result"
grep -Fq '"fields":["unknown"]' "$work/result"
expect compare --regressions-only --same-inputs "$work/legacy" "$work/clean"
[ "$code" = 2 ]
cp -a "$base" "$work/app-only"
printf '\000' >> "$work/app-only/bin/busybox"
change_case true '[]'
run test "$work/app-only" "$work/files" "$work/new-app" >/dev/null
run compare --regressions-only --same-inputs "$work/clean" "$work/new-app" | grep -Fq '"fields":["application"]'
echo 'identity: reordered repetitions, additions, duplicate/mixed names, unknown version and legacy: OK'
# Compare independently executed reports, not only two IDs in the same suite.
# The suite includes recordings and file expectations. Durations are not results.
run test "$base" "$work/suite" "$work/rerun" > /dev/null
run compare "$out" "$work/rerun" | grep -Fq '"equal":true'
cat > "$work/regression" <<'JSON'
{"count":1,"parallel":1,"cases":[
 {"command":["/bin/busybox","sh","-ec","busybox cat /data/input > /data/output"],"config":{"timeout_ms":2000},"expect":{"exit":0}},
 {"command":["/bin/busybox","sh","-ec","busybox cat /data/input; echo status >&2; busybox grep -qx good /data/input"],"config":{"timeout_ms":2000},"expect":{"exit":0}}
]}
JSON
cp -a "$base" "$work/version"
echo good > "$work/version/data/input"
run test "$work/version" "$work/regression" "$work/before" > /dev/null
echo bad > "$work/version/data/input"
expect test "$work/version" "$work/regression" "$work/after"
[ "$code" = 1 ]
expect compare "$work/before" "$work/after"
[ "$code" = 1 ]
grep -Fq '"kind":"changed","paths":["data/output"]' "$work/result"
grep -Fq '"kind":"regression"' "$work/result"
grep -Fq '"stdout_sha256"' "$work/result"
grep -Fq '"fields":["inputs"]' "$work/result"
if grep -Eq 'good|bad' "$work/result"; then exit 1; fi
expect compare --regressions-only --same-inputs "$work/before" "$work/after"
[ "$code" = 2 ]
run compare --regressions-only --same-inputs "$work/before" "$work/before" | grep -Fq '"equal":true'
echo 'origin: same inputs, input change, application-only change and missing legacy origin: OK'
expect compare "$work/after" "$work/before"
[ "$code" = 1 ]
grep -Fq '"kind":"fixed"' "$work/result"
expect compare "$work/before" "$work/clean"
[ "$code" = 1 ]
grep -Fq '"kind":"case_changed"' "$work/result"
grep -Fq '"kind":"removed"' "$work/result"
expect compare "$work/clean" "$work/before"
grep -Fq '"kind":"added"' "$work/result"
# CI: a pass-to-fail transition fails the gate; improvements and changed
# output still appear in the report but do not reject the build.
expect compare --regressions-only "$work/before" "$work/after"
[ "$code" = 1 ]
grep -Fq '"regressions":1' "$work/result"
run compare --regressions-only "$work/after" "$work/before" > "$work/result"
grep -Fq '"kind":"fixed"' "$work/result"
grep -Fq '"regressions":0' "$work/result"
run compare --regressions-only "$work/after" "$work/after" | grep -Fq '"equal":true'
expect compare --regressions-only "$work/before" "$work/clean"
[ "$code" = 2 ] && [ ! -s "$work/result" ] || exit 1
expect compare --regressions-only "$work/clean" "$work/paid"
[ "$code" = 2 ] && grep -Fq 'case definitions' "$work/err" || exit 1
# Incomplete reports and modified captured bytes are errors, not regressions.
expect compare "$work/before" "$work/replayed"
[ "$code" = 2 ] && [ ! -s "$work/result" ] || exit 1
printf x >> "$work/after/0001/stderr"
expect compare "$work/before" "$work/after"
[ "$code" = 2 ] && grep -q 'stderr digest mismatch' "$work/err" || exit 1
printf x >> "$out/0002/trace.json"
expect compare "$out" "$work/rerun"
[ "$code" = 2 ] && grep -q 'inconsistent recording' "$work/err" || exit 1
echo 'compare: repeated reports, same-path byte change, regression/fix, case change, added/removed, incomplete and corrupt artifacts: OK'
echo 'CI gate: regression=1, fixed=0, unchanged failure=0, incomparable trials=2: OK'
expect replay "$base" "$out" 0002 "$work/corrupt"
[ ! -e "$work/corrupt" ]
echo '{"count":1,"parallel":1,"cases":[{"command":["/bin/busybox","true"],"config":{"timeout_ms":500},"expect":{"exit":1}}]}' > "$work/mismatch"
expect test "$base" "$work/mismatch" "$work/missed"
[ "$code" = 1 ]
grep -q '"matched":false' "$work/missed/summary.json"
[ -z "$(find "$work" -name .branch)" ]
[ ! -e "$base/data/added" ]
cmp "$base/data/value" "$work/original"
echo 'scenarios: 6 isolated trials, overlap, same/different IDs, ENOSPC replay, invalid specs and mismatch controls: OK'

# Reject null before creating a report, even in a later case. Empty stdout
# is an assertion on bytes (a single newline fails); omission is not.
cat > "$work/stdout-suite" <<'JSON'
{"count":1,"parallel":1,"cases":[
 {"command":["/bin/busybox","true"],"config":{"timeout_ms":3000},"expect":{"exit":0,"stdout":""}},
 {"command":["/bin/busybox","echo"],"config":{"timeout_ms":3000},"expect":{"exit":0,"stdout":""}},
 {"command":["/bin/busybox","echo"],"config":{"timeout_ms":3000},"expect":{"exit":0}}
]}
JSON
for field in stdout fired_count changes; do
    sed "s/\"exit\":0}/\"exit\":0,\"$field\":null}/" "$work/stdout-suite" > "$work/null-suite"
    expect test "$base" "$work/null-suite" "$work/null-report"
    [ "$code" = 2 ] && [ ! -e "$work/null-report" ] || exit 1
    grep -Fq "cases[2].expect.$field" "$work/err"
done
bytes=$work/stdout-report
expect test "$base" "$work/stdout-suite" "$bytes"
[ "$code" = 1 ]
[ ! -s "$bytes/0001/stdout" ]
printf '\n' | cmp - "$bytes/0002/stdout"
cmp "$bytes/0002/stdout" "$bytes/0003/stdout"
grep -Fq '"matched":true' "$bytes/0001/result.json"
grep -Fq '"matched":false' "$bytes/0002/result.json"
grep -Fq '"matched":true' "$bytes/0003/result.json"
run compare "$bytes" "$bytes" > "$work/result"
grep -Fq '"equal":true' "$work/result"
echo 'stdout: omitted, empty, newline mismatch, and null rejection before setup: OK'

# Old record cases always carried stdout:null. Replay reads case.json again
# after report validation, so cover both readers with the same legacy file.
legacy=$work/legacy-null
cp -a "$old" "$legacy"
sed -i 's/"expect":{/"expect":{"stdout":null,/' "$legacy/0004/case.json"
grep -Fq '"stdout":null' "$legacy/0004/case.json"
run replay "$base" "$legacy" 0004 "$work/legacy-null-replay" > "$work/result"
grep -Fq '"replay_match":true' "$work/legacy-null-replay/stdout"

# A stored command run outside the isolated trial would leave a host marker.
marker=$work/tera-journal-canary-46
cat > "$work/journal-suite" <<JSON
{"count":1,"parallel":1,"cases":[
 {"command":["/bin/busybox","sh","-ec","if [ -d '$work' ]; then echo ran > '$marker'; fi; echo tera-journal-canary-46; echo tera-journal-canary-46 >&2"],"config":{"timeout_ms":3000},"expect":{"exit":0,"stdout":"tera-journal-canary-46\\n"}}
]}
JSON
# A comma is legal in the report name but cannot be part of the overlay
# mount options. Exercise a real pre-launch Environment failure, not a mock.
failed=$work/prepare,failed
code=0; run test "$base" "$work/journal-suite" "$failed" >/dev/null 2> "$work/prepare-err" || code=$?
[ "$code" = 125 ] && [ ! -e "$failed/summary.json" ] && [ ! -e "$failed/0001/stdout" ] && [ ! -e "$failed/0001/.branch" ] || exit 1
code=0; "$conc" inspect "$failed" > "$work/prepare-view" || code=$?
[ "$code" = 1 ] && grep -Fq '"complete":false' "$work/prepare-view" || exit 1
code=0; "$conc" export "$failed" --format jsonl > "$work/prepare-events" || code=$?
[ "$code" = 1 ]
grep -q '"stage":"prepare".*"outcome":"error".*"missing":"preparation_failed"' "$work/prepare-events"
for stage in enforce observe execute stop check; do
    grep -q "\"stage\":\"$stage\".*\"outcome\":\"not_run\"" "$work/prepare-events"
done
grep -q '"stage":"cleanup".*"outcome":"ok"' "$work/prepare-events"
echo 'journal: overlay preparation failure, no target, rollback confirmed: OK'
journal=$work/journal
run test "$base" "$work/journal-suite" "$journal" >/dev/null
run test "$base" "$work/journal-suite" "$work/journal-again" >/dev/null
journal_id() {
    sed -n 's/.*"run_id":"\([0-9a-f]\{32\}\)".*/\1/p' "$1/run.json"
}
run_id=$(journal_id "$journal")
again=$(journal_id "$work/journal-again")
[ -n "$run_id" ] && [ -n "$again" ] && [ "$run_id" != "$again" ] || exit 1
grep -Fq '"format_version":1' "$journal/run.json"
grep -Fq '"trial_count":1' "$journal/run.json"
[ -s "$journal/run-end.json" ]
[ -s "$journal/0001/events.json" ]
grep -Fxq tera-journal-canary-46 "$journal/0001/stderr"
[ ! -e "$marker" ]
journal_hashes() (
    cd "$journal"
    sha256sum *.json 0001/*.json 0001/stdout 0001/stderr
)
journal_hashes > "$work/journal-before"
"$conc" inspect "$journal" > "$work/view" 2> "$work/view-err"
jsonl=$work/journal.jsonl
"$conc" export "$journal" --format jsonl > "$jsonl" 2> "$work/export-err"
[ ! -s "$work/view-err" ] && [ ! -s "$work/export-err" ] || exit 1
if grep -Fq tera-journal-canary-46 "$work/view" "$jsonl"; then exit 1; fi
[ "$(wc -l < "$work/view")" -eq 1 ]
grep -Fq '"format_version":1' "$work/view"
sed 's/"events":\[.*\]//g' "$work/view" | grep -Fq "\"run_id\":\"$run_id\""
grep -Fq '"complete":true' "$work/view"
[ "$(wc -l < "$jsonl")" -eq 8 ]
seq=0; events=''
for stage in prepare enforce observe execute stop check record cleanup; do
    seq=$((seq + 1))
    event=$(sed -n "${seq}p" "$jsonl")
    echo "$event" | grep -Eq "\"seq\":$seq[,}]"
    echo "$event" | grep -Fq "\"stage\":\"$stage\""
    echo "$event" | grep -Fq '"trial_id":"0001"'
    echo "$event" | grep -Fq "\"run_id\":\"$run_id\""
    events=${events}${events:+,}$event
done
grep -Fq "\"events\":[$events]" "$work/view"
journal_hashes | cmp - "$work/journal-before"
# Mismatch is a completed run, not a reader error.
"$conc" inspect "$work/missed" >/dev/null
"$conc" export "$work/missed" --format jsonl >/dev/null
broken=$work/journal-broken
cp -a "$journal" "$broken"
for damage in swapped corrupt missing; do
    case "$damage" in
        swapped)
            cp "$work/journal-again/summary.json" "$broken/summary.json"
            # Timing usually differs; ensure a distinct but valid serialization.
            printf '\n' >> "$broken/summary.json" ;;
        corrupt)
            cp "$journal/summary.json" "$broken/summary.json"
            printf x >> "$broken/0001/events.json" ;;
        missing) rm "$broken/0001/events.json" ;;
    esac
    for action in inspect export; do
        set -- "$action" "$broken"
        if [ "$action" = export ]; then set -- "$@" --format jsonl; fi
        code=0
        "$conc" "$@" > "$work/result" 2> "$work/err" || code=$?
        [ "$code" = 2 ] && [ ! -s "$work/result" ] && [ -s "$work/err" ] || exit 1
        if grep -Eq '/|\.json|journal-broken|tera-journal-canary-46' "$work/err"; then exit 1; fi
    done
done
[ ! -e "$marker" ]
