#!/bin/sh
set -eu
result=$(/unit --ignored --exact linux::execution::tests::coexistence --test-threads=1 --nocapture 2>&1)
echo "$result"
echo "$result" | grep -q "1 passed"
echo "evidence: ownership test passed"
