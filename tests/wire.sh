#!/bin/sh
# Only in the disposable offline Linux guest. Never change its initial netns.
set -eu
terra=${1:-/terra}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
trace=$tmp/wire.json

live() {
    unshare -n sh -ec 'ip link set lo up; exec "$@"' sh "$terra" wire "$@"
}
offline() {
    unshare -n "$terra" wire "$@"
}

printf '%s\n' '{"http_body":"ok","dns_a":"127.0.0.1","raw_hex":"ff008021"}' >"$tmp/expected"
live direct >"$tmp/direct"
cmp "$tmp/expected" "$tmp/direct"
live record "$trace" >"$tmp/record"
cmp "$tmp/direct" "$tmp/record"
[ "$(stat -c %a "$trace")" = 600 ]
grep -Fq '"format":"tera.wire.v1"' "$trace"
grep -Fq '"kind":"http","request":[71,69,84,32,' "$trace"
grep -Fq '"kind":"dns","request":[84,65,1,0,' "$trace"
grep -Fq '"kind":"raw","request":[0,255,63],"received":[255,0,128,33]' "$trace"
cp "$trace" "$tmp/original"
if live record "$trace" >/dev/null 2>&1; then exit 1; fi

# The original netns is gone. A new one with lo down cannot run the live client.
status=0
offline direct >"$tmp/log" 2>&1 || status=$?
[ "$status" = 125 ]
offline replay "$trace" >"$tmp/replay"
cmp "$tmp/direct" "$tmp/replay"
cmp "$tmp/original" "$trace"

reject() {
    status=0
    offline replay "$tmp/bad" >"$tmp/out" 2>"$tmp/log" || status=$?
    if [ "$status" != "$1" ] || [ -s "$tmp/out" ] || ! grep -Fq "$2" "$tmp/log"; then
        cat "$tmp/out" "$tmp/log" >&2
        echo "expected wire rejection $1: $2, got $status" >&2
        exit 1
    fi
}

# Well-framed changes must reach the parser and change the observed result.
sed 's/13,10,111,107]/13,10,110,111]/' "$trace" >"$tmp/bad"
reject 4 'wire observation mismatch: {"http_body":"no"'
sed 's/127,0,0,1]/127,0,0,2]/' "$trace" >"$tmp/bad"
reject 4 '"dns_a":"127.0.0.2"'
sed 's/255,0,128,33/255,0,128,34/' "$trace" >"$tmp/bad"
reject 4 '"raw_hex":"ff008022"'

sed 's/0,255,63/0,255,64/' "$trace" >"$tmp/bad"
reject 125 'wire request mismatch'
sed 's/\({"kind":"http"[^}]*}\),\({"kind":"dns"[^}]*}\)/\2,\1/' "$trace" >"$tmp/bad"
reject 125 'wire order mismatch'
sed 's/,{"kind":"raw"[^}]*}//' "$trace" >"$tmp/bad"
reject 125 'missing wire event'
sed 's/{"kind":"raw"[^}]*}/&,&/' "$trace" >"$tmp/bad"
reject 125 'leftover wire event'
sed 's/^{"format":"tera.wire.v1","events":/["tera.wire.v1",/;s/}$/]/' "$trace" >"$tmp/bad"
reject 125 'expected wire objects'
sed 's/{"kind":"http","request":\(\[[^]]*\]\),"received":\(\[[^]]*\]\)}/["http",\1,\2]/' "$trace" >"$tmp/bad"
reject 125 'expected wire objects'
sed 's/"kind":"http"/"kind":{"http":null}/' "$trace" >"$tmp/bad"
reject 125 'expected wire objects'
sed 's/tera.wire.v1/tera.wire.v2/' "$trace" >"$tmp/bad"
reject 125 'unsupported wire format'
sed 's/"events":/"extra":0,"events":/' "$trace" >"$tmp/bad"
reject 125 'unknown field'
sed 's/255,0,128,33/255,0,128/' "$trace" >"$tmp/bad"
reject 125 'invalid raw response'
long=$(printf '%0128d' 0 | sed 's/0/0,/g')
sed "s/255,0,128,33/${long}0/" "$trace" >"$tmp/bad"
reject 125 'oversized wire response'
printf '%4097s' '' >"$tmp/bad"
reject 125 'oversized wire trace'
echo 'wire: HTTP, DNS and binary TCP match direct with loopback down; altered, missing and extra inputs rejected'
