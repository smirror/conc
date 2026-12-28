# M10 — ファイルの読み取り結果を記録・再生する

`tera stream` は、入力ファイルがなくなった後でも、同じプログラムをもう一度起動して集計結果を検証する。[`/bin/count`](../fixtures/stream/count.c) は、ファイルごとに改行数、空白で区切った単語数、バイト数、パスを出力する。通常実行も記録・再生も同じバイナリを使う。[保存テスト](replay.md)と異なり、時刻や乱数の指定値ではなく、実際に読み取ったバイト列やエラーを記録する。

## 試す

Apple Silicon Mac では `python3 tests/vm.py stream` を実行する。[準備スクリプト](../tests/stream-assets.py)は、ホストで Alpine 3.22 の `musl` と `musl-dev`（1.2.5-r13）の SHA-256 を確認し、Clang と `rust-lld` で Linux arm64 用にビルドする。別途 ISO に組み込む場合は `python3 tests/stream-assets.py ISO_ROOT` で `ISO_ROOT/stream` を新規作成する。以降は外部通信のない、破棄できる Linux VM 内で実行する。

```sh
set -eu
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
cp -a /stream "$d/root"
chmod u+w "$d/root" "$d/root/data"
printf 'A B\nC' >"$d/root/data/a"
/tera run "$d/root" -- /bin/count /data/a
/tera stream record "$d/root" "$d/trace.json" -- /bin/count /data/a
rm "$d/root/data/a"
/tera stream replay "$d/root" "$d/trace.json"
echo changed >"$d/root/data/a"
/tera stream replay "$d/root" "$d/trace.json"
```

上の例では、どちらの再生でも次の JSON を出力する。`events` は `openat`、5 バイトの `read`、EOF の `read`、`close` の計 4 件。記録時は `replay_match` が `null` になる。

```json
{"code":0,"events":4,"replay_match":true,"stdout":"1 3 5 /data/a\n"}
```

## 記録するものと照合の順序

1. `tera stream record ROOTFS TRACE -- /bin/count /data/NAME ...` はプログラム、アダプター、musl ローダーの SHA-256 と引数列を保存する。`TRACE` は rootfs 外の新しいファイルに限定する。**`tera.stream.v1` の JSON は読み取ったデータそのものを含む**。権限は最大 `0600`。秘密情報を入力しないこと。
2. 子だけに `LD_PRELOAD` で渡す[アダプター](../fixtures/stream/adapter.c)が、動的リンクされた `open`、`read`、`close` に対して `openat(AT_FDCWD, path, O_RDONLY)`、`read`、`close` を実行する。`events` に要求と実際の返り値を順に残す。失敗は負の errno。`read` は要求長と返されたバイト列も保存し、短い読み取りと EOF を区別する。
3. `tera stream replay ROOTFS TRACE` はハッシュを照合し、記録した引数で再実行する。元の入力ファイルを開いたり復元したりしない。次の操作と要求（パス・フラグ、fd・要求長、または fd）が一致した場合だけ、記録した結果をアプリに渡す。fd はアダプター内だけで通用する。失敗は `-1` と `errno` に戻す。
4. イベントの過不足と内容、子の終了値、実際の標準出力を照合する。標準エラーは比較しない。一致時は子と同じ終了値（成功 0、ファイル処理失敗 1）を返す。最初の差異は `first discrepancy:` とともに標準エラーに出して 4 を返す。引数の誤りは 2、記録形式の不備、上限超過、起動失敗などは 125。

## 範囲と検証

- `/data/NAME` を 1〜4 個指定する。`NAME` は ASCII 英数字で始まる 1〜64 文字の英数字・`_`・`.`・`-`。記録時は実ディレクトリ直下の通常ファイルか存在しないパスのみ。リンクや FIFO は拒否する。再生時は `/data` 自体がなくてもよい。
- 1 回の読み取り要求は 256 バイト。全体で最大 64 イベント（1 ファイルなら最大 15,616 バイト）、記録は最大 128 KiB、子の制限時間は 5 秒。専用の書き込み可能な rootfs で `/.tera-stream` を空けておく。作業ディレクトリは排他的に作成し、起動失敗や不一致でも削除する。記録はアダプターの完了を確認してから作成する。
- 対象は信頼できる上記の単一プロセス・単一スレッド版のみ。静的リンク、直接のシステムコール、別の I/O API、通信、並行処理は対象外。ホストのプロセスには接続しない。記録の真正性や、実行中に第三者が変更する rootfs への安全性は保証しない。

[VM テスト](../tests/stream.sh)は 2 ファイルの通常実行と 9 イベントの記録を照合し、片方を削除して他方を変更した状態と、`/data` 全体を取り除いた状態で再生する。記録時に存在しなかったファイルを作成しても `ENOENT` が再現することも検査する。要求やイベント数を変えると該当イベントで、読み取った空白を別の文字に変えると再集計した標準出力で差異を検出する。上限ちょうどと 1 バイト超過、無効な入力、起動途中の失敗、既存ファイルの保全も検査する。
