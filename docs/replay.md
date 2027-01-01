# M3・M6 — 保存テストに障害を注入し、入力を記録・再生する

対象は破棄できるオフラインの Linux arm64 VM と、[保存プログラム](../fixtures/replay/save.c)だけ。単一プロセス・単一スレッドで動く、Alpine musl の動的リンク版を使う。通常実行でも記録・再生でも同じ `/bin/save` を起動する。プログラムに注入用の分岐はない。信頼できるテストデータと記録だけを使うこと。

## 試す

Apple Silicon Mac の [VM ハーネス](../tests/vm.py)では `python3 tests/vm.py replay trials` で障害注入・記録再生と M7 の呼び出しを検査する。[準備スクリプト](../tests/replay-assets.py)は、ホストで Alpine 3.22 の `musl` と `musl-dev`（1.2.5-r14）の SHA-256 を確認し、Clang と Rust の `rust-lld` でビルドする。別の ISO 作成手順に組み込む場合は `python3 tests/replay-assets.py ISO_ROOT` で `ISO_ROOT/replay/` を新規作成する。ゲストにはコンパイラや Python は不要。

ゲストでは `sh /tests/replay.sh /terra` が[一連の検査](../tests/replay.sh)を行う。次は個別に確認する例。実行ごとに書き込み可能な新品のコピーを使い、記録先には rootfs の外の新しいファイルを指定する。

```sh
set -eu
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
for name in normal failure again miss short repeat; do
    cp -a /replay "$d/$name"
    chmod u+w "$d/$name" "$d/$name/data"
done
/terra record "$d/normal" "$d/ok.json" --time 1700000000 --random 42
/terra record "$d/failure" "$d/fail.json" --time 1700000000 --random 42 --enospc 2 || test "$?" = 28
/terra replay "$d/again" "$d/fail.json" || test "$?" = 28
/terra inject "$d/miss" --time 1700000000 --random 42 --enospc 3 || test "$?" = 3
echo '{"target":"/data/value.tmp","nth_write":2,"fault":"short_write","count":2}' >"$d/rule.json"
/terra record "$d/short" "$d/short.json" --time 1700000000 --random 42 --scenario "$d/rule.json"
/terra replay "$d/repeat" "$d/short.json" --scenario "$d/rule.json"
```

`inject` と `record` には `--time`（Unix 秒、符号なし 32 ビット、ナノ秒は 0）と `--random`（0–255）を明示する。`inject` は末尾に `--scenario FILE` または `--enospc N` のどちらかを指定し、記録ファイルを作らない。`record` はどちらも省略すると障害を注入しない。`replay ROOTFS TRACE` は記録したシナリオを使う。末尾に `--scenario FILE` を指定すると、実行前に記録との一致も検査する。上書きはしない。

`record` と `replay` は `ROOTFS` と `TRACE` の間に `[--config FILE] [--audit NEW_FILE]` を指定できる。監査先は rootfs の外に置く。監査時は相対指定の rootfs も起動前に絶対パスに解決する。`service.dns_expect` を設定して `--audit` を省略すると、作業ファイルを作る前に終了値 2 で拒否する。

## 記録・再生の中断

専用の rootfs を使い、実行中はほかのプロセスから変更しない。`/data/.conc-events` と復元用の `/data/.conc-original` は空けておく。CLI は元の `value` を読み取り専用で開いたままにする。実行中はバックアップの名前を作らず、リンク数も変えない。既存の作業ファイルや記録・監査の出力先は上書きしない。

実行期限は明示した値を使い、指定がなければ 5 秒とする。CLI は監督プロセスを待つ間も TERM・INT・HUP・QUIT と停止通知を確認する。監督プロセスが応答しない場合も、起動処理と通常の回収のための余裕 2 秒を実行期限に加えた時間で待ちを打ち切る。中断・停止・待ち時間超過時は、CLI が監督プロセスと引き取った子を終了させ、別枠で最長 1 秒回収を待つ。回収を確認できなければ失敗を診断し、書き込み中のデータと競合しないよう、以降の復元・作業領域の削除を行わない。その場合は実行環境を確認してから手動で復旧する。Linux の子孫プロセス引き取り機能と `/proc/thread-self/children` が必要。

出力のハッシュ計算や記録・報告用 JSON の生成中も元の `value` を開いたままにし、監査結果は一時ディレクトリに置く。公開直前に中断を再確認する。この最終確認を過ぎて届いたシグナルでは、保存結果や監査・記録の公開を取り消さない。監査と記録の公開は一括ではない。

最終確認までに中断を検出した場合は 125 を返す。子の終了を確認できたら、今回作成した `attempt`・`value.tmp` と作業ファイルを回収する。保存プログラムが `rename` する前なら `value` はそのまま残す。置換後なら `.conc-original` を排他的に作成し、元の内容・所有者・グループ・モード・更新時刻を復元してから `value` に `rename` する。復元にはコピー用の空き容量と属性を設定する権限が必要で、inode 番号や拡張属性は復元しない。中断した記録や監査結果は公開しない。後始末が成功すれば同じ引数、同じ rootfs で再実行できる。SIGKILL や VM 停止からの復旧は対象外。

[ゲスト試験](../tests/replay.sh)では `/data` に書き込みを許可し、既存のハードリンクがあると起動を拒否することを確認する。相対パスで rootfs を指定し、保存後に終了を遅らせた試験用バイナリで、記録中に TERM、再生中に INT を CLI だけに送る。元データと既存の記録、作業ファイルの有無を検査してから、同じ監査先で再実行する。別の単体試験では JSON 生成後の最終確認で中断を模擬し、元データの復元と記録・監査の未公開を確認する。

## シナリオと結果

シナリオは通常ファイルに保存した JSON オブジェクト。次の 4 項目だけを、各 1 回指定する。

- `target`：`/data/attempt`、`/data/value.tmp`、`/data/value` のいずれか。ゲスト内で対象の通常ファイルとデバイス番号・inode が一致する `write` だけを数える。シンボリックリンクは不可。
- `nth_write`：何回目から注入するか。1 起算で、下記の再試行も 1 回と数える。
- `fault`：`ENOSPC` または `EIO` は書き込まずに該当する errno で失敗させる。`short_write` は残りが 2 バイト以上のとき、実際に 1 バイトだけ書き、アダプターが残りを再試行する。アプリ自身の再試行を検査するものではない。
- `count`：条件を満たす書き込みに続けて注入する回数の上限。`nth_write`、`count`、`nth_write + count - 1` はいずれも 1–4294967295。`save` は最初のエラーで終了するため、上限まで発火するとは限らない。

`--enospc N` は `target` が `/data/value.tmp`、`nth_write` が N、`fault` が `ENOSPC`、`count` が 1 の短縮形。`/bin/save` は時刻とサンプル番号を `/data/attempt` に残し、一時ファイルへ 2 回書き込んでから `/data/value` に rename する。`/data/value` 自体への `write` はない。

|条件|`injection`|子の `code`|`preserved`（元の内容と一致）|CLI 終了値|
|---|---|---:|---|---:|
|通常|`disabled`|0|false|0|
|`--enospc 2` で失敗、またはその再生が一致|`fired`|28|true|28|
|3 回目まで到達せず、または `/data/value` が対象|`not-fired`|0|false|3|
|`/data/attempt` の初回に `EIO`|`fired`|1|true|1|
|上の `short_write` の例|`fired`|0|false|0|

標準出力は JSON 1 行。`trace` が記録本体で、`fired_count` は実際の発火回数。注入の有無と元ファイルの保持は別に判定する。上の `short_write` の例では対象への書き込み結果は 6/6、1/21、1/20、19/19 バイトの順で、`fired_count` は 2。テストでは保存結果と対象外の `/data/attempt` の両方を通常時の内容と照合する。

`replay_match` は再生が一致したときだけ `true`、比較していない場合は `null`。不一致なら標準エラーに `first discrepancy:` と最初の差異を出し、4 で終了する。不一致までに発生した書き込みは取り消さない。記録時にアダプターが動作しなかった場合やログが完結しなかった場合は記録を作らない。

## 比較の範囲

1. `conc.save.v2` は `scenario` に注入条件（通常時は `null`）、`target` に観測対象（通常時は `/data/value.tmp`）を保存する。旧形式の記録は作り直す。実行前にプログラム、アダプター、musl ローダー、`/data/value` の SHA-256 と、`/data/attempt`・`/data/value.tmp` がないことを照合する。ファイル全体のバックアップや rootfs 全体の識別ではない。
2. `record` は明示値と、対象の書き込みの長さ・結果（失敗は負の errno）・発火の有無を `events` に実行順で保存する。環境変数、ファイル内容、実際の乱数は保存しない。`replay` は記録から入力列を組み立て、次の要求の種類と書き込み長が一致する場合だけ入力を渡すか書き込む。発火条件は再度評価する。イベントの過不足と結果も 1 件目から比較する。
3. 終了値と、上の `/data` の 3 ファイルの SHA-256（存在しなければ `null`）を比較する。失敗を 10 回再生するテストではこの比較に加え、ゲスト側でもハッシュと実ファイルを検査する。対照実験では初期状態、イベントの種類・長さ、乱数入力、期待終了値をそれぞれ変える。同じ桁数で乱数入力を変えると、保存に失敗して元ファイルが残っても `/data/attempt` の差異が分かる。

[アダプター](../fixtures/replay/adapter.c)はこの子にだけ `LD_PRELOAD` で渡す。対象は動的リンクされた `clock_gettime(CLOCK_REALTIME)`、非暗号用途の `rand()`、上記の `write()`。直接のシステムコール、vDSO の直接呼び出し、他の時刻・乱数 API、暗号用乱数、他の書き込み経路、静的リンク、通信、並行実行、実ディスクの容量制限や耐障害性は対象外。外部プロセスには接続しない。記録は認証された証跡ではない。

## M7 からの呼び出し

`Run` の `rootfs` に `/replay` から分けた未実行の分岐、`command` に `/bin/save` を指定する。`args` と `env` は空にする。`/data` は書き込み可能にし、`/data/.conc-events` はアダプター専用に空けておく。試行の設定と制限は呼び出し側が `Run` に設定する。これらは記録に含まれないため、再生時も呼び出し側で用意する。

```rust
// どちらも std::io::Result<u8>。分岐の外に trace を保存する。
let code = crate::replay::record(request, &trace, 1700000000, 42, Some(2))?;
let repeated = crate::replay::replay(fresh_request, &trace)?;
```

`record` の末尾 3 引数は `u32`, `u8`, `Option<u32>`（通常は `None`）。記録先の型は `&Path`。両関数とも上記の CLI と同じ JSON と終了値を返す。タイムアウトや強制終了からの再開には使えない。
