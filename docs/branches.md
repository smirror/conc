# M5 — 同じ初期ファイルから試行を分ける

破棄できる Linux VM で、信頼できるプログラムだけを root で実行する。OverlayFS、`CAP_SYS_ADMIN`、`/proc` が必要。分岐するのはファイルシステムだけで、プロセスやメモリの状態は複製しない。

## 作成・比較・破棄

`BASE` は既存の初期ツリー、`WORKSPACE` はまだ存在しないディレクトリを指定する。以下は静的リンク版の `/bin/busybox` を使う例。作成から破棄まで同じマウント名前空間で操作する。

```sh
set -eu
root=$(mktemp -d /tmp/conc-demo.XXXXXX)
mkdir -p "$root/base/bin" "$root/base/proc"
cp /bin/busybox "$root/base/bin/busybox"
echo old >"$root/base/state"
/terra branch create "$root/base" "$root/a"
/terra branch create "$root/base" "$root/b"
/terra run "$root/a/merged" -- /bin/busybox sh -c 'echo new > /state'
/terra run "$root/b/merged" -- /bin/busybox rm /state
/terra branch diff "$root/a"     # {"state":"modified"}
/terra branch diff "$root/b"     # {"state":"deleted"}
/terra branch discard "$root/a"
/terra branch discard "$root/b"
cat "$root/base/state"          # old
rm "$root/base/state" "$root/base/bin/busybox"
rmdir "$root/base/bin" "$root/base/proc" "$root/base" "$root"
```

- `terra branch create BASE WORKSPACE` は `BASE` を読み取り専用の下層として共有する。各分岐の `upper/` に変更を保存し、`work/` は OverlayFS が使う。実行に使うのは合成結果の `merged/` だけ。成功時の標準出力は絶対パス `merged` と準備時間 `prepare_ns` を含む JSON 1 行。マウント失敗時に別方式で続行しない。比較用に `create --copy BASE WORKSPACE` を明示した場合だけ `/bin/busybox cp -a` で `merged/` に全コピーする。
- `terra branch diff WORKSPACE` は元と合成結果を再帰的に比較し、相対パスをキー、`added`・`modified`・`deleted` を値とする JSON を返す。変更なしは `{}`。削除を表す OverlayFS の内部ファイルではなく、実際に見えるツリーを比べる。通常ファイルの内容、リンク先、種別・モード・所有者・デバイス番号が対象。リンクはたどらない。時刻、拡張属性、ハードリンクの関係は比較しない。差分の取得にはツリー全体の読み取りが必要で、準備時間には含めない。差分に含まれるファイル名が UTF-8 でない場合、文字を置き換えずにエラーを返す。
- `terra branch discard WORKSPACE` は分岐をアンマウントして専用領域を削除する。元への反映は行わない。管理情報、ディレクトリの識別子、マウントが一致しない場合や、未知のマウント・直下のファイルがある場合は破棄を拒否する。実行をすべて終了してから比較・破棄する。使用中などで失敗した場合はマウントを確認し、`merged/` を再帰削除しない。
- 既にアンマウントされている場合、`diff` は失敗する。`discard` は作成時に記録したマウント前の `merged/`、作業領域、`upper/`、`work/` の識別子が一致し、`merged/` が空で未知のエントリやマウントがない場合に限り、残った領域を削除する。マウント前の識別子がない旧形式ではこの回収はできない。

`scenario test` で差分のファイル名や、追加・変更されたシンボリックリンクのリンク先を UTF-8 で記録できない場合は、分岐の破棄を試みて終了値 125 を返す。試行の `result.json` に終了値 `exit`、`matched: false`、診断 `inspection_error`、破棄の成否 `cleanup_ok` を残す。破棄にも失敗した場合は `cleanup_error` を併記する。

`BASE` と作業先は別のツリーに置く。親は信頼できる既存ディレクトリを使い、bind mount による別名や入れ子のマウントは使わない。下層はホスト側から書き込み禁止になるわけではない。分岐中はホストから元や管理用ディレクトリを変更せず、同一分岐の管理操作を並行させない。パスは UTF-8 とし、`BASE`・`WORKSPACE` の絶対パスには ASCII 空白・制御文字、`,`、`:`、`\` を含めない。

## 並列実行と全コピーの再測定

`python3 tests/vm.py branches` で Linux arm64 VM の `/tmp` に 512 MiB の tmpfs を用意し、`/bin/busybox sh /tests/branches.sh /terra` を実行する。[テスト](../tests/branches.sh) の実測例（Linux 7.0.14-linuxkit、元データ 34,680,832 bytes、各20件）：

| 方式 | 準備時間中央値 (ns) | p95 (ns) | 2分岐の追加容量平均 (bytes) |
|---|---:|---:|---:|
| OverlayFS | 77,271 | 116,083 | 8,192 |
| 全コピー | 3,233,875 | 6,806,833 | 69,369,856 |

1. 同じパスに異なる値を書いた 2 プロセスを待ち合わせ、両方の変更と元の状態を確認する。一方は保存と削除に成功し、もう一方は通常ファイルを親ディレクトリに指定して保存に失敗する。差分、終了コード、片方の破棄後も残る分岐、元の内容を検査する。障害はテスト内で起こし、障害注入機能には依存しない。
2. 同じ初期ツリーにゼロ埋めの 32 MiB を加え、各方式で 2 分岐を並列に準備する。方式の順序を交互に変えて 10 回ずつ繰り返す。各 `create` の開始から `merged/` と管理情報が揃うまでを単調時計で計測する。CLI 自体の起動、試行プログラムの実行、容量集計、破棄は含まない。
3. 標準出力の JSON 1 行に、アーキテクチャ、カーネル、元の使用量、並列数、測定数と各方式の結果を記録する。`median_ns` は 20 件のうち昇順 10・11 番目の平均、`p95_ns` は 19 番目。`mean_pair_bytes` は準備直後の 2 分岐の追加使用量の平均。`du -sk` で両方の管理ファイルと、OverlayFS は `upper/`・`work/`、全コピーは `merged/` を集計してバイトに換算する。共有する下層は二重に数えない。`saved_pair_bytes` は全コピーから OverlayFS を引いた値。

試行の分離に失敗した場合、または中央値・p95・追加使用量のいずれかが全コピーより小さくなかった場合は非ゼロで終了する。数値は当該 VM の tmpfs 上での割り当てブロックと準備時間であり、物理ディスクの消費量や、書き込み後の容量を保証するものではない。
