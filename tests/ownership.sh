#!/bin/sh
set -eu

validate() {
    out="$1"
    for CASE in success failure cancel deadline; do
        echo "$out" | grep -Fx "[coexistence] case=${CASE} OK" > /dev/null || return 1
    done
    echo "$out" | grep -Fx "[coexistence] cleanup OK" > /dev/null || return 1
    echo "$out" | grep -F "test result: ok. 1 passed; 0 failed;" > /dev/null || return 1
}

result=$(/unit --ignored --exact linux::execution::tests::coexistence --test-threads=1 --nocapture 2>&1) || { echo "$result"; exit 1; }
echo "$result"


validate "$result"

for TOKEN in case=success case=failure case=cancel case=deadline cleanup 'test result:'; do
    stripped=$(echo "$result" | grep -Fv "$TOKEN")
    validate "$stripped" && { echo "ERROR: validator passed after removing $TOKEN"; exit 1; }
done

echo "[coexistence] ownership tests verified"
