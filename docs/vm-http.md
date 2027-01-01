# 応答待ちの HTTP 接続を同じ保存点から分岐する

`terra vm-http KERNEL ISO` は、ゲスト内で HTTP GET を1回だけ送り、サーバーが要求を受け取ってから応答するまでの間に [VM 全体を保存する](checkpoint.md#vm-全体の一時分岐)。同じ保存点から3台を復元し、成功応答、サービス停止応答、応答前の切断でクライアントの更新結果がどう変わるかを比較する。復元後に GET を送り直す試験ではない。

## 実行

Apple Silicon Mac、Python 3.11 以降、QEMU 11 の `qemu-system-aarch64`、ISO を作れる `tar`、ホスト用と Linux/arm64 用の `terra` を使う。[統合試験](../tests/vm_http.py)は手元の固定版 BusyBox APK の SHA-256 を[照合](../tools/console_image.py)し、Linux 版を `/bin/terra` に収めた一時 ISO を作ってホスト版の CLI を呼ぶ。APK を指定しなければ取得せずに中止する。

```sh
cargo build --locked --offline --bin terra
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --locked --offline --target aarch64-unknown-linux-musl --bin terra
export TERA_BUSYBOX_APK=/path/to/busybox-static-1.37.0-r24.apk
python3 -B tests/vm_http.py --terra target/debug/terra \
  --guest target/aarch64-unknown-linux-musl/debug/terra
```

既定のカーネルは Docker Desktop 付属の LinuxKit カーネル。変更する場合は `--kernel PATH` を加える。実行中にカーネルや ISO を変更しない。

## 通信経路と保存点

ゲストの起動スクリプトは `/bin/busybox ip link set lo up` でループバックを有効にし、`/bin/terra wire pending` を実行する。クライアントとサーバーは同じゲスト内の TCP 接続で通信する。ホストはシリアル回線で分岐を指示し、観測結果を読むだけで、HTTP の相手にはならない。NIC、ホスト共有、書き込み可能ディスクは使わない。外部サーバーの接続や状態を復元する機能ではない。

コンソールの各項目は LF 終端の1行。以下の順で照合する。

1. ゲストが `READY` と Linux の起動 ID を出力する。ホストから `prepare` を受けた `wire pending` は実際に GET を送り、サーバーが受信した後に `pending=<トークン>`、`SPLIT` を出力する。ホストはこの時点で接続の両端を含む VM を保存する。
2. ホストは各復元先に表の `case` を1行送る。ゲストは `connection=<トークン>`、`observed=<観測値>`、`result=<更新結果>` を出力する。トークンは小文字の16進数64桁で、分岐前の `pending` と一致する必要がある。
3. 起動スクリプトが `status=<wire pending の終了値>`、再度読み取った起動 ID、`DONE` を出力する。ホストは分岐前と同じ起動 ID であることを確認する。

信頼できる合成ゲストだけをオフラインで使う。VM のメモリも複製するため、秘密情報や実データは持ち込まない。接続トークンはクライアントとサーバーの両ソケットの inode 番号とポート番号から計算し、保存時と復元時に照合する。起動 ID と接続トークンはゲストの報告を照合するための値で、改ざんを検出したり実行環境を証明したりするものではない。

## 判定

各分岐の期待値は次のとおり。`eof` は HTTP 応答を受け取る前に接続が閉じたことを示す。503 と切断では更新せず、以前の値を保持する。

| `case` | `observed`（文字列） | `result` | ゲストの `status`（整数） |
|---|---|---|---:|
| `ok` | `200` | `updated` | 0 |
| `unavailable` | `503` | `retained` | 7 |
| `disconnect` | `eof` | `retained` | 8 |

ホストの標準出力は JSON 1件。比較が成立すると全体の `status`、共通の `boot_id` と `connection`、表の順の `branches` を返す。各分岐には表の4項目と `verdict` が入る。

- 終了0：全分岐が期待どおり。全体の `status` と各 `verdict` は `pass`。
- 終了1：観測値、更新結果、ゲストの終了値のいずれかが期待と異なる。該当分岐の `verdict` と全体の `status` は `fail`。
- 終了125：形式不正、行の欠落、接続トークンや起動 ID の不一致、途中停止など。`{"status":"incomplete"}` だけを返し、部分的な比較結果は採用しない。

試験では通常の実行に加え、ゲストの標準入力で `unavailable` だけを `ok` に置き換える。実際に成功応答が返り、出力を書き換えなくてもホストが障害の不発を検出することを確認する。さらに報告項目を個別に変えた場合、証拠が欠けた場合、完了前に電源を切った場合の判定と、各実行後の一時保存領域の削除を検査する。
