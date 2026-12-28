# M6 — 保存テストの入力を記録・再生する

対象は破棄できるオフラインの Linux arm64 VM と、[保存プログラム](../fixtures/replay/save.c)だけ。単一プロセス・単一スレッドで動く、Alpine musl の動的リンク版を使う。通常実行でも記録・再生でも同じ `/bin/save` を起動する。プログラムに注入用の分岐はない。信頼できるテストデータと記録だけを使うこと。

## 試す

Apple Silicon Mac の [VM ハーネス](../tests/vm.py)では `python3 tests/vm.py replay` を使う。[準備スクリプト](../tests/replay-assets.py)は、ホストで Alpine 3.22 の `musl` と `musl-dev`（1.2.5-r13）の SHA-256 を確認し、Clang と Rust の `rust-lld` でビルドする。別の ISO 作成手順に組み込む場合は `python3 tests/replay-assets.py ISO_ROOT` で `ISO_ROOT/replay/` を新規作成する。ゲストにはコンパイラや Python は不要。

ゲストでは `sh /tests/replay.sh /conc` が[一連の検査](../tests/replay.sh)を行う。次は個別に確認する例。実行ごとに書き込み可能な新品のコピーを使い、記録先には rootfs の外の新しいファイルを指定する。

```sh
set -eu
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
for name in normal failure again miss; do cp -a /replay "$d/$name"; done
/conc record "$d/normal" "$d/ok.json" --time 1700000000 --random 42
/conc record "$d/failure" "$d/fail.json" --time 1700000000 --random 42 --enospc 2 || test "$?" = 28
/conc replay "$d/again" "$d/fail.json" || test "$?" = 28
/conc inject "$d/miss" --time 1700000000 --random 42 --enospc 3 || test "$?" = 3
```

`--time` は Unix 秒（符号なし 32 ビット、ナノ秒は 0）、`--random` は 0–255 のテスト用の値。いずれも明示する。`--enospc N` は `/data/value.tmp` とデバイス番号・inode が一致するファイルへの `write` のうち、N 回目だけを `ENOSPC` で失敗させる（1 起算、符号なし 32 ビット）。`inject` はこの指定が必須で、記録ファイルを作らない。

`/bin/save` は時刻とサンプル番号を `/data/attempt` に残し、一時ファイルへ 2 回書き込んでから `/data/value` に rename する。最初の `/data/attempt` への書き込みは数えない。次の表は上の例の期待値。

|条件|`injection`|子の `code`|`preserved`（元の内容と一致）|CLI 終了値|
|---|---|---:|---|---:|
|通常|`disabled`|0|false|0|
|2 回目で失敗、またはその再生が一致|`fired`|28|true|28|
|3 回目まで到達せず|`not-fired`|0|false|3|

標準出力は JSON 1 行。`trace` が記録本体で、注入の有無と元ファイルの保持は別に判定する。`replay_match` は再生が一致したときだけ `true`、比較していない場合は `null`。不一致なら標準エラーに `first discrepancy:` と最初の差異を出し、4 で終了する。不一致までに発生した書き込みは取り消さない。記録時にアダプターが動作しなかった場合やログが完結しなかった場合は記録を作らない。

## 比較の範囲

1. `conc.save.v1` は実行前にプログラム、アダプター、musl ローダー、`/data/value` の SHA-256 と、`/data/attempt`・`/data/value.tmp` がないことを照合する。ファイル全体のバックアップや rootfs 全体の識別ではない。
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
