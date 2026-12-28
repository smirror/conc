# M8 — シナリオから試行を比較する

信頼済みの変更されない `BASE` と、外部の新しいレポート先を破棄可能な Linux VM に用意する。[分岐](branches.md)と同じ OverlayFS の要件がある。

```sh
tera scenario test BASE suite.json REPORT
tera scenario diff REPORT 0001 0002
tera scenario replay BASE REPORT 0002 REPLAY_REPORT
```

`tests/scenario.sh` と同じ保存アプリを使う最小例。`count` はケース一覧の反復回数、`parallel` は一度に起動する最大件数。ID は開始順でなく定義順で、反復ごとに `0001` からの連番を続ける。

```json
{
  "count": 2, "parallel": 2,
  "cases": [
    {"command":["/bin/save"],"config":{"timeout_ms":3000,"limits":{"pids":8}},
     "record":{"seconds":1700000000,"byte":42},"expect":{"exit":0,"fired_count":0}},
    {"command":["/bin/save"],"config":{"timeout_ms":3000,"limits":{"pids":8}},
     "record":{"seconds":1700000000,"byte":42},
     "fault":{"target":"/data/value.tmp","nth_write":2,"fault":"ENOSPC","count":1},
     "expect":{"exit":28,"fired_count":1}}
  ]
}
```

- 一般コマンドは `{"command":["/bin/busybox","echo","ok"],"config":{"timeout_ms":500},"expect":{"exit":0,"stdout":"ok\n"}}` のように指定する。シェル展開はしない。`config` は `run` と同じで、期限は必須。`stdout` は任意の完全一致。125〜127 は起動エラー用に予約。通常のコマンドには `record` を付けない。
- `record` と `fault` は [保存アダプター](replay.md) の対象専用。`expect.exit` はアプリの値、`fired_count` は実発火回数で、規則が発火しない対照も指定できる。`diff` は結果と差分パス・変更ファイルのハッシュなどを比較する。`replay` は記録済み ID のみ対象とし、記録のダイジェスト、イベント、初期・終了状態を照合する。ダイジェストは署名ではない。レポートは信頼できる場所で保持する。
- 合計 1〜256 試行、並列度 1〜16。`summary.json` に単調時計での開始終了時刻と成否、各 ID に設定、標準出力・エラー、`result.json`、記録時は `trace.json` を残す。`test` と `replay` は期待一致なら 0、不一致なら 1。不正な設定は起動前に拒否。障害や割り込み時も実行中のバッチを回収し、診断用の部分ログは残す。出力容量に余裕のある VM を使い、未信頼のプログラム・入力は与えない。

検証: `python3 tests/vm.py scenario`。正常、障害、同じ・異なる結果、記録改変、期待外れ、不正設定、分岐破棄と元ファイルの保持を確認する。
