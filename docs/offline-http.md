# オフラインのゲストで HTTP サーバーを検証する（#46 ②）

`offline-http` は、通常の `busybox httpd` をフォアグラウンドで起動し、隔離したループバックで静的ファイルを 1 回取得してからサーバーを停止する。対象に専用の起動・停止プロトコルを実装する必要はない。任意の URL を検査したり、ホストからサーバーを利用したりする機能ではない。

## 実行物とゲストの準備

VM 試験の指定は `python3 -B tests/vm.py http`。ゲスト起動前に [tests/vm.py の stage_http](../tests/vm.py) が Debian trixie arm64 の `busybox-static_1.37.0-6+b9_arm64.deb` を取得する。ゲスト用の Alpine 版 BusyBox には `httpd` がないため、対象には Debian の静的バイナリを改変せずに使う。

- パッケージの SHA-256 は [Debian 公式の配布情報](https://packages.debian.org/trixie/arm64/busybox-static/download) と照合済みの `c833be48abfa16bc19c4966ec93e289ff1ce5d2f1476cad3a57bd105378cd15c` に固定する。
- パッケージをインストールせず、`data.tar.xz` から `./usr/bin/busybox` と同梱の `copyright` だけを取り出す。実行物の SHA-256 も `7d93682be37cf6ed46699f6fff546b80bf133cf8ec342c2d04bc23387f78bc34` と照合し、ゲストに `/http-busybox` と `/http-copyright` を置く。同梱の著作権表示によるライセンスは GPL-2。ここではパッケージも実行物も再配布しない。

以下は [tests/http.sh](../tests/http.sh) の正常例を手動で試す手順。**ホストでは実行しない**。外部 NIC・外部経路がなく、`/tmp` が tmpfs の使い捨て Linux ゲストで、`/terra`、上記の実行物、OverlayFS、Landlock ABI 4 以上、専用の cgroup v2 を用意する。設定・ベース・入力・引数は信頼できるものに限る。BusyBox はシェルも実行できる。未信頼コードの安全性を保証するものではなく、実データや資格情報は持ち込まない。

```sh
set -eu
umask 077
work=$(mktemp -d /tmp/http.XXXXXX)
base=$work/base
reports=$work/reports
mkdir -m 700 "$reports"
mkdir -p "$base/bin" "$base/proc" "$base/input" "$base/out"
cp /http-busybox "$base/bin/busybox"
chmod 555 "$base/bin/busybox"
ln -s busybox "$base/bin/sleep"
printf 'ok\n' > "$base/input/index.html"
chmod 444 "$base/input/index.html"
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control
export TERA_MANAGED=$work/settings
cat > "$TERA_MANAGED" <<JSON
{"format_version":1,"base":"$base","reports":"$reports","programs":{"demo":"/bin/busybox"},
 "config":{"timeout_ms":2500,"limits":{"memory_bytes":67108864,"pids":12,"cpu_quota_us":100000},
 "access":{"read":["/input"],"write":["/out"],"execute":["/bin"],"listen":18080}},
 "network":{"external":false,"loopback":true}}
JSON
chmod 600 "$TERA_MANAGED"
/terra run --scenario offline-http --report "$reports/good" -- demo httpd -f -p 127.0.0.1:18080 -h /input
/terra check "$reports/good"
```

読み取り専用のベースと入力は実行中に変更しない。対象の書き込み先は `/out`、実行許可は `/bin` に限定する。全体期限は 2,500 ms、メモリは 64 MiB、PID 数は 12、CPU クォータは 100,000 µs。レポートは毎回新しい名前でゲストの非公開領域に保存し、生出力や内部記録を公開しない。

## 誰が接続するか

管理者が承認した TCP 待受ポートを `config.access.listen` に明記する。`-p` から権限を推定しない。通常の管理実行で対象に接続先を与える `config.service` は指定しない。`loopback:true` でも対象からの発信は許可せず、ホストへのポート公開もない。起動監査の `access.listen` と、対象の `127.0.0.1:18080` への `bind` を区別して確認する。別ポート `18081` への `bind` は拒否される。

[起動監督プロセス内の検証クライアント](../src/linux/http.rs) が対象のネットワーク名前空間に入り、接続できたら同じ接続で `GET /index.html HTTP/1.0` を送る。接続は `client_role:test_client` の操作で、対象の `connect` として記録しない。対象にクライアントのソケットや応答を引き継がせない。

応答は接続終了までヘッダー込みで最大 4,096 バイト。`HTTP/1.0 200 OK` または `HTTP/1.1 200 OK`、`Content-Length: 3` が一つ、`Transfer-Encoding` なし、本文が改行を含む `ok\n` の 3 バイトであることを要求する。

## 停止・判定・回収

正しい応答後に 80 ms 以上待ち、停止前に `cgroup.procs` が対象本体だけかを確認する。`service` の `ready`、`requested`、`response_valid`、`waited`、`stop_sent`、`stopped` が順に成立し、`descendants:false` であることが必要。応答が正しくても、バックグラウンドの `sleep 8` などの子孫がこの時点で残れば合格しない。

**対象の実際の終了値は 137 のまま**。監督側が意図して SIGKILL（シグナル 9）で停止するためで、終了 0 に書き換えない。[保存後の再検査](../src/scenario/service.rs) では `result.json` の記録と `execution.json` の監督側の記録を照合し、実際のシグナル、タイムアウト・障害注入なし、OOM kill なしも確認する。137 だけでは合格しない。シナリオと通常の検査が `PASS` で管理コマンドが 0 を返す場合でも、`/terra check "$reports/good" --profile strict` の `exit-zero` は満たさず、合格しない。

`tests/http.sh` は権限不足、誤ったポート・応答、準備のタイムアウト、中断、子孫の残留も切り分ける。失敗・中断時も子孫を含めて回収し、対象プロセス、作業用マウント、`.branch`、`conc-*` cgroup が残っていないことを確認してから再実行する。回収を確認できない場合は自動で再試行したり、名前だけで資源を削除したりせず、ゲストごと破棄する。
