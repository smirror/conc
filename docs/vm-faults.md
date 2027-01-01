# M40 — 同じ保存点から正常時と書き込み障害時を比較する

`terra vm-faults KERNEL ISO` は、信頼できる Linux/arm64 ゲストで合成データの保存処理を比較する。元 VM でファイルを一度用意し、[VM 全体の一時分岐](checkpoint.md#vm-全体の一時分岐)で同じ保存点から3台を並行して復元する。障害を起こすのはゲスト内の専用 tmpfs だけ。ホストや実運用のアプリには適用しない。任意の ISO を自動で試験する機能ではない。

## 実行

Apple Silicon Mac で、信頼できる Python 3.11 以降、QEMU 11 の `qemu-system-aarch64`、ISO を作れる `tar` を用意する。[試験](../tests/vm_faults.py)はローカルの [固定版 BusyBox APK](../tests/vm.py) の SHA-256 を照合し、試験ごとに一時 ISO を作って CLI を呼ぶ。APK を指定しなければ取得せずに中止する。既定のカーネルは `/Applications/Docker.app/Contents/Resources/linuxkit/kernel`。別のものを使う場合は `--kernel PATH` を加える。

```sh
cargo build --locked --offline --bin terra
export TERA_BUSYBOX_APK=/path/to/busybox-static-1.37.0-r24.apk
python3 -B tests/vm_faults.py --terra target/debug/terra
```

実行中はローカルのカーネルと ISO を変更しない。NIC、ホスト共有、書き込み可能ディスクは使わず、外部の保存物やコマンド、障害プランは受け取らない。ゲストのメモリも複製するため、秘密情報や実データは持ち込まない。ゲストの報告を信頼する実験であり、起動 ID の照合は改ざんの検出や実行環境の証明にはならない。

## 何を比較するか

分岐前に 256 KiB の tmpfs に `original` を保存する。復元後は設定名だけで判断せず、別ファイルへの試し書きと、保存アプリの書き込みの両方で BusyBox `cp` の診断を観測する。アプリは全分岐で同一。`updated` を一時ファイルにコピーし、成功した場合だけ元のファイルと置き換える。失敗した場合は元のファイルを読み出して表示する。表の文字列は末尾の改行を除いた1行を示す。

| 分岐 | ゲストの操作 | 試し書きの終了値 | 両方の診断 | アプリの標準出力・終了値 | 保存後の内容 |
|---|---|---:|---|---|---|
| `normal` | 変更なし | 0 | なし | `saved`・0 | `updated` |
| `full` | `dd` で容量を使い切る | 1 | `ENOSPC` | `original`・7 | `original` |
| `readonly` | 読み取り専用で再マウント | 1 | `EROFS` | `original`・7 | `original` |

## コンソールと結果

[判定処理](../tools/vm_faults.py)はエコーなしのシリアル回線で次の行を順に扱う。入力も各1行で LF 終端。ゲストは `READY` と `SPLIT` の直後に入力を待つ。

1. ゲストが `READY` を出し、ホストが `prepare` を送る。ゲストは `/proc/sys/kernel/random/boot_id` の値、`initial=original`、`SPLIT` を返す。ホストはこの時点の VM を保存する。
2. 各復元先に `normal`、`full`、`readonly` のいずれかを送る。応答は `case=分岐名`、`before=保存前の内容`、`probe=終了値:診断`、`stdout=アプリの標準出力`、`status=アプリの終了値`、`stderr=アプリの診断`、`after=保存後の内容`、起動 ID、`DONE` の順。前後の内容はアプリとは別に `cat` で読む。
3. 成功時は診断を空にする。失敗時は `cp: ` で始まる1行の末尾 `: No space left on device` または `: Read-only file system` を照合する。`errno` はこの固定版の診断から判定した名前で、システムコールを直接追跡した値ではない。

標準出力は JSON 1件。`boot_id` と `initial` が共通状態、`branches` は表の順に `case`、`boot_id`、`expected_errno`、`probe`（`status`、`errno`）、`app`（`stdout`、`status`、`errno`）、`before`、`after`、`verdict` を持つ。診断なしは `null`。

- 終了0：全分岐の保存前が `original` で表の期待値と一致。各 `verdict` と全体の `status` は `pass`。
- 終了1：比較できたが期待と異なる。該当する `verdict` と全体の `status` は `fail`。
- 終了125：未知の分岐や診断、行の欠落・余分な行、起動 ID の不一致、途中停止、通信期限超過など。`{"status":"incomplete"}` だけを返し、一部の成功は採用しない。

負の対照も実際の CLI と VM を使う。容量不足の代わりに読み取り専用にした場合、アプリの終了値・出力・保存結果だけを変えた場合、未知の診断や分岐名、終了値の欠落、別の起動 ID、完了前の電源断を検査する。各実行後に一時保存領域が残っていないことも確認する。
