# M10 — ファイルの読み取り結果を記録・再生する

`terra stream` は、入力ファイルがなくなった後でも、同じプログラムをもう一度起動して集計結果を検証する。[`/bin/count`](../fixtures/stream/count.c) は、ファイルごとに改行数、空白で区切った単語数、バイト数、パスを出力する。通常実行も記録・再生も同じバイナリを使う。[保存テスト](replay.md)と異なり、時刻や乱数の指定値ではなく、実際に読み取ったバイト列やエラーを記録する。

## 試す

Apple Silicon Mac では `python3 tests/vm.py stream` を実行する。[準備スクリプト](../tests/stream-assets.py)は、ホストで Alpine 3.22 の `musl` と `musl-dev`（1.2.5-r14）の SHA-256 を確認し、Clang と `rust-lld` で Linux arm64 用にビルドする。別途 ISO に組み込む場合は `python3 tests/stream-assets.py ISO_ROOT` で `ISO_ROOT/stream` を新規作成する。以降は外部通信のない、破棄できる Linux VM 内で実行する。

```sh
set -eu
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
cp -a /stream "$d/root"
chmod u+w "$d/root" "$d/root/data"
printf 'A B\nC' >"$d/root/data/a"
/terra run "$d/root" -- /bin/count /data/a
/terra stream record "$d/root" "$d/trace.json" -- /bin/count /data/a
rm "$d/root/data/a"
/terra stream replay "$d/root" "$d/trace.json"
echo changed >"$d/root/data/a"
/terra stream replay "$d/root" "$d/trace.json"
```

上の例では、どちらの再生でも次の JSON を出力する。`events` は `openat`、5 バイトの `read`、EOF の `read`、`close` の計 4 件。記録時は `replay_match` が `null` になる。

```json
{"code":0,"events":4,"replay_match":true,"stdout":"1 3 5 /data/a\n"}
```

## 指定した位置から集計する

`/bin/count --offset N` は各ファイルの先頭から N バイトを飛ばし、残りを独立した入力として集計する。N は 1〜10 桁の十進数（0〜4294967295）。ファイル末尾以降なら各集計値は 0 になる。上の例と同じ `d` を使う場合、次の再生結果は `1 2 3 /data/a`（`B`、改行、`C` の 3 バイト）。

```sh
printf 'A B\nC' >"$d/root/data/a"
/terra stream record "$d/root" "$d/offset.json" -- /bin/count --offset 2 /data/a
rm "$d/root/data/a"
/terra stream replay "$d/root" "$d/offset.json"
```

`--offset` 指定時だけ `tera.stream.v2` を使う。`inputs` はオプションと値を含む引数列になる。`read` の代わりに `pread` を記録し、要求ごとに絶対位置 `offset` も照合する。次の位置は実際に返ったバイト数だけ進む。再生時に位置が違えば入力を渡さずに終了する。オプションなしでは従来どおり `tera.stream.v1` を読み書きする。以前の記録を再生するには記録時と同じバイナリとアダプターが必要。

## 2 か所に分けて読み取る（M29）

`/bin/count --readv` は 1 回の `readv` で、メモリ上の並びとは逆順に指定した 32 バイトと 224 バイトの領域へ読み込む。領域の境界で単語が途切れても、通常の `read` と同じ集計になる。`--offset` とは併用できない。

```sh
printf '%0300d\n' 0 >"$d/root/data/b"
/terra run "$d/root" -- /bin/count --readv /data/b
/terra stream record "$d/root" "$d/scatter.json" -- /bin/count --readv /data/b
rm "$d/root/data/b"
/terra stream replay "$d/root" "$d/scatter.json"
```

この例では `readv` が順に 256、45、0 バイトを返し、集計は `1 1 301 /data/b` になる。`--readv` 専用の `tera.stream.v3` は、アドレスではなく要求順の長さ `lengths:[32,224]` と、実際に返った分だけをつないだ `bytes` を保存する。再生時は fd と各領域の長さ・順序を照合してから、同じ順で書き戻す。長さは正の整数 2 個、合計 256 以下に限定し、合計が同じでも内訳が違えば要求の不一致とする。さらにイベント列を正規化した JSON の SHA-256（`events_sha256`）を最後に照合し、集計値が変わらないバイトの変更も検出する。記録自体の改ざんを防ぐ署名ではない。

## 記録するものと照合の順序

1. `terra stream record ROOTFS TRACE -- /bin/count [--offset N | --readv] /data/NAME ...` はプログラム、アダプター、musl ローダーの SHA-256 と引数列を保存する。`TRACE` は rootfs 外の新しいファイルに限定する。**どの形式の JSON も読み取ったデータそのものを含む**。権限は最大 `0600`。秘密情報を入力しないこと。
2. 子だけに `LD_PRELOAD` で渡す[アダプター](../fixtures/stream/adapter.c)が、動的リンクされた `open`、`read`・`pread`・`readv`、`close` に対して `openat(AT_FDCWD, path, O_RDONLY)`、`read`・`pread64`・`readv`、`close` を実行する。`events` に要求と実際の返り値を順に残す。失敗は負の errno。各読み取りは要求長と返されたバイト列も保存し、短い読み取りと EOF を区別する。
3. `terra stream replay ROOTFS TRACE` はハッシュを照合し、記録した引数で再実行する。元の入力ファイルを開いたり復元したりしない。次の操作と要求が一致した場合だけ、記録した結果をアプリに渡す。`openat` ではパスとフラグ、`read` では fd と要求長、`pread` ではさらに位置、`readv` では fd と各領域の長さ、`close` では fd を照合する。fd はアダプター内だけで通用する。失敗は `-1` と `errno` に戻す。
4. イベントの過不足と内容、子の終了値、実際の標準出力を照合する。標準エラーは比較しない。一致時は子と同じ終了値（成功 0、ファイル処理失敗 1）を返す。最初の差異は `first discrepancy:` とともに標準エラーに出して 4 を返す。引数の誤りは 2、記録形式の不備、上限超過、起動失敗などは 125。

## 範囲と検証

- `/data/NAME` を 1〜4 個指定する。`NAME` は ASCII 英数字で始まる 1〜64 文字の英数字・`_`・`.`・`-`。記録時は実ディレクトリ直下の通常ファイルか存在しないパスのみ。リンクや FIFO は拒否する。再生時は `/data` 自体がなくてもよい。
- 1 回の読み取り要求は 256 バイト。全体で最大 64 イベント（1 ファイルなら最大 15,616 バイト）、記録は最大 128 KiB、子の制限時間は 5 秒。専用の書き込み可能な rootfs で `/.tera-stream` を空けておく。作業ディレクトリは排他的に作成し、起動失敗や不一致でも削除する。記録はアダプターの完了を確認してから作成する。
- CLI が実行中から結果確定までに TERM・INT・HUP・QUIT を受けた場合は、CLI が監督プロセスと子の回収を行い、125 を返す。監督プロセスの停止・応答途絶にも[保存の記録・再生と同じ待ち時間の上限](replay.md)を設ける。記録は書き込み直後、再生は照合後の最終シグナル確認で確定する。中断した記録は残さず、再生元の記録と入力は変更しない。結果表示中など確定後のシグナルでは記録を巻き戻さない。今回作成した作業ファイルとディレクトリの回収後は同じ引数で再実行できる。例外として、子の終了を確認できない場合は失敗を報告し、作業ディレクトリを残す。SIGKILL や VM 停止からの復旧は対象外。
- 対象は信頼できる上記の単一プロセス・単一スレッド版のみ。静的リンク、直接のシステムコール、別の I/O API、通信、並行処理は対象外。ホストのプロセスには接続しない。記録の真正性や、実行中に第三者が変更する rootfs への安全性は保証しない。

[VM テスト](../tests/stream.sh)は 2 ファイルの通常実行と 9 イベントの記録を照合し、片方を削除して他方を変更した状態と、`/data` 全体を取り除いた状態で再生する。`pread` でも削除・変更後の再生、2 回目以降の位置の不一致、未消費のイベント、不正な記録を検査する。`readv` では通常実行との一致、両領域での短い読み取り、入力削除後の再生、領域や操作の順序違い、記録の過不足、集計が変わらない変更も検査する。記録時に存在しなかったファイルを作成しても `ENOENT` が再現することも検査する。要求やイベント数を変えると該当イベントで、読み取った空白を別の文字に変えると再集計した標準出力で差異を検出する。上限ちょうどと 1 バイト超過、無効な入力、起動途中の失敗、既存ファイルの保全も検査する。さらに終了を遅らせた試験用バイナリで集計結果が書かれた後、記録中に TERM、再生中に INT を CLI だけに送り、回収と同じ引数での再実行を検査する。
