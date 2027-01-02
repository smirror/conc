# M45–47 — 記録済みの試行を判定する

`terra check REPORT` は、レポートのジャーナルから検証済みの項目だけを読み、判定を JSON で返す。レポートは変更しない。判定基準や追加の検査プログラムは呼び出し側が指定し、レポートや作業ツリーからは読み込まない。

```sh
terra check report
terra check report --profile lifecycle
terra check report --profile strict --skip samples --skip exit-zero
```

## プロファイルと除外

全プロファイルで `complete`（記録の完結）、`execution`（`execute`）、`cleanup`（`cleanup`）は必須。括弧内の英字はジャーナルの `stage` を示す。

`--behavior`、ケースの `"behavior":true`、または `offline-*` シナリオで観測を要求した試行があれば、`behavior` も必須になる。`findings` に含めるのはその試行だけで、同じレポート内でも観測を要求していない試行は対象外。`standard`・`strict`・`lifecycle` のいずれでも、実行時と同じ[観測の合格条件](behavior.md#観測の合格条件)を適用し、`--skip behavior` は指定できない。

| `--profile` | 必須項目に加える検査 |
| --- | --- |
| `lifecycle` | なし |
| `standard`（既定） | `expectations`（`check`） |
| `strict` | `expectations` に加え、`audit`（`enforce`）、`samples`（`observe`）、`exit-zero`（`stop` の終了値が 0） |

`--skip` で除外できるのは、選んだプロファイルの追加項目だけ。`strict` の `samples` は従来どおり `observe` 段階の検査で、除外しても `behavior` の合格条件は変わらない。除外した項目は `excluded` と `checks` に残り、判定は `SKIPPED`、理由は `explicit_exclusion` になる。必須項目、対象外の名前、同じ名前の重複指定は受け付けない。

各段階の `findings` は試行 ID とイベント番号ごとに残る。`ok` は原則 `PASS`、`failed`・`blocked`・`timeout`・`killed` は `FAIL`。`error` は `ERROR` だが、後片付けでは `FAIL` とする。記録が未完なら `complete` は `UNKNOWN`。該当イベントがない場合や、`exit-zero` で終了値を確認できない場合も `UNKNOWN` になる。

総合判定は `FAIL` → `ERROR` → `UNKNOWN` → `PASS` の順に優先し、`SKIPPED` は集計しない。`check` の終了値は総合 `PASS` なら 0、それ以外の判定なら 1。オプションやレポートが不正なら 2。

## SRT の違反報告を取り込む

`terra import REPORT --srt FILE` は外部の違反報告だけを検証・要約する。組み込み検査にも加えるには `terra check REPORT --srt FILE` を使う（検査名 `srt-violations`）。

`FILE` は **SRT CLI の生出力ではない**。収集側で `SandboxViolationEvent` の `timestamp`（`Date`）を Unix エポックからのミリ秒（非負整数）に変換し、実行・試行にひも付けた次の形式の JSON を用意する。例の ID は対象の記録に合わせる。

```json
{
  "format_version": 1,
  "source": "srt",
  "run_id": "0123456789abcdef0123456789abcdef",
  "records": [{
    "ordinal": 1,
    "source": "srt",
    "run_id": "0123456789abcdef0123456789abcdef",
    "trial_id": "0001",
    "event": {"line": "denied", "timestamp": 1700000000000}
  }]
}
```

上限は 1 MiB、4,096 件。`ordinal` は配列順に 1 からの連番とし、各 `source` と `run_id` は外側と一致させる。`trial_id` は記録にあるものに限る。`line` は空白だけでは不可。`event` には任意で文字列の `command`、`encodedCommand` を付けられる。未知の項目は拒否する。

本文は解釈せず、コマンドも実行しない。各観測の出力は `ordinal`、`trial_id`、分類 `reported_violation` のみ。1 件以上なら `FAIL`、0 件なら `UNKNOWN`。報告の真正性、収集の網羅性、制限が実際に働いたかは確認できず、**無報告でも `PASS` にはならない**。

`import` の終了値 0 は入力を受理したことだけを示す。不正な入力では部分結果を出さずに 2 で終了する。`check` では取り込みエラーを `ERROR` として他の検査と集計する。

## Linux で追加の検査プログラムを隔離する

**使い捨ての Linux VM 内で、信頼できる合成テスト用のデータとプログラムに限って使う。** 未信頼コードを安全に実行できる保証はない。

```sh
terra check report --plugin "$spec"
```

`spec` には仕様ファイルの正規化済み絶対パスを指定する。仕様は 16 KiB 以下の JSON オブジェクトで、次の項目だけを使う。

| 項目 | 内容 |
| --- | --- |
| `version` | 検査側と合意した整数（1〜65535） |
| `program` | 静的リンクした ELF 実行ファイルの正規化済み絶対パス |
| `sha256` | `program` の SHA-256（小文字の 16 進数 64 桁） |
| `busybox_sha256` | スクリプトの場合だけ指定。同じディレクトリの静的リンク版 `busybox` の SHA-256。`program` の先頭行は `#!/bin/busybox sh`（LF 終端）に限る |

仕様と実行ファイルはレポート外に置く。実効ユーザー所有の通常ファイルとし、リンクやグループ・他ユーザーからの書き込みは不可。親ディレクトリも実効ユーザーか root の所有とし、共有書き込みには sticky bit が必要。実行ファイルは各 32 MiB 以下で所有者の実行権限が必要。隔離先にコピーした内容をハッシュと照合する。

検査プログラムは標準入力から `version`、`run_id`、`complete`、`events` を含む JSON を 1 行読む。各イベントは `seq`、`trial_id`、`stage`、`outcome` のみ。標準出力には次のような JSON オブジェクトを 1 個だけ書き、終了値 0 で終了する。

```json
{"version":7,"run_id":"0123456789abcdef0123456789abcdef","status":"UNKNOWN","evidence":[4]}
```

`version` と `run_id` は入力と一致させる。`status` は `PASS`、`FAIL`、`UNKNOWN` のいずれか。`evidence` には入力にある `seq` を重複なく 1〜256 件指定する。仕様と応答では未知の項目や重複キーを拒否する。判定結果にホストのパス、元の出力や診断文は含めない。

隔離先にはレポートやホストのディレクトリを渡さず、ネットワークと書き込みを制限する。cgroup v2 の `cpu`・`memory`・`pids` が必要で、上限は 1.5 秒、メモリ 64 MiB、8 タスク、応答 16 KiB。Linux 以外、隔離や監査の失敗、ハッシュ不一致、時間超過、異常終了、不正な応答は `plugin` の `ERROR` とし、隔離なしで再実行することはない。
