# terrarium

**同じアプリを異なる条件で動かし、失敗したときに何が残るかを調べる**ための、Rust 製 Linux コンテナランタイムです。コマンド名は `terra` です。

たとえば、同じ 128 KiB のファイルを、空き容量が十分な領域と 64 KiB の領域にコピーします。終了値だけでなく、元のファイルが壊れていないか、余分なファイルが残っていないかも検査できます。

[使い方一覧](docs/README.md) · [動作検証](docs/testing.md) · [実装済みの範囲](docs/milestones.md) · [開発状況](ROADMAP.md)

## まず試す

### 1. 実行計画を見る（macOS / Linux）

Rust と Cargo があれば、リポジトリ直下で次の例を実行できます。管理者権限、Linux VM、実際の `rootfs` は不要です。

旧コマンド `tera` を使っている場合は、呼び出しを `terra` に変更してください。`TERA_MANAGED` などの環境変数や保存済みの記録形式は変わりません。

```sh
cargo build --locked
./target/debug/terra --help
./target/debug/terra explain ./rootfs -- /bin/busybox ps
./target/debug/terra scenario check examples/scratch.json
./target/debug/terra scenario check examples/termination.json
```

`explain` は、どの名前空間を分離し、どこをルートにするかを理由付きで表示します。`plan` に置き換えると JSON になります。どちらもアプリを起動しません。`scenario check` はシナリオの設定と期待値の組み合わせを検査します。`runtime_checked: false` は、実行環境の検査をまだ行っていないという意味です。

### 2. 容量不足を再現する

**実行には、破棄できる Linux VM と信頼できるプログラムを使ってください。** 通常の `run` は既定で実行ユーザーの権限とネットワークを共有し、`rootfs` への変更も残ります。未信頼コードを安全に実行する保証はありません。

- **Apple Silicon Mac**：[実験環境](docs/testing.md#実験環境)を準備し、`python3 -B tests/vm.py faults` を実行します。使い捨て VM 内で正常時と容量不足時を比較し、通信・メモリ・期限の障害も試します。
- **手元の Linux VM**：[コピーの実験手順](docs/runtime.md#容量不足を比較する)に沿って [サンプル JSON](examples/scratch.json) を実行します。各ケースの `audit: true` により、起動直前に実際の容量と期限を確認し、判定根拠をレポートに残せます。

### 3. 結果を比較する

1 回の実行を調べるには `terra inspect REPORT`、同じイベントを 1 行ずつ取り出すには `terra export REPORT --format jsonl` を使います。[実行記録の読み方と終了値](docs/execution-records.md)を参照してください。

| 調べたいこと | コマンド |
|---|---|
| 実行中に親の制約などで CPU・メモリ・PID の上限が要求値と異なっていなかったか | [terra scenario limits REPORT](docs/scenarios.md#実行中の実効上限を検査するm26) |
| 同じ実行で、正常系と障害系の結果はどう違ったか | `terra scenario diff REPORT 0001 0002` |
| 変更前後で、どの試行の結果が変わったか | `terra scenario compare BEFORE AFTER` |
| 以前は合格した試行が新たに失敗したか | `terra scenario compare --regressions-only BEFORE AFTER` |
| 同じ条件で何を試みたか、拒否が継続していないか | [`terra scenario compare --behavior BEFORE AFTER`](docs/behavior.md#保存した振る舞いを比較する) |

`compare` は macOS でも利用できます。アプリを再実行せず、完成したレポートを読み取ります。名前付きのケースは並べ替えても同じ名前と反復番号で比較します。実効上限が変わったときは `environment_changed`、監査で確認できない項目が生じたときは `audit_unknown` とし、アプリの回帰と区別します。[判定・終了値と CI での使い方](docs/scenarios.md#m16--実行前後のレポートを比較する)

アプリだけを差し替えて検査するときは `terra scenario compare --regressions-only --same-inputs BEFORE AFTER` を使います。初期入力・ランタイム・環境が変わった場合や旧版で確認できない場合は終了2になります。

## 目的別の入口

| 目的 | ガイド |
|---|---|
| 初回設定後に `terra run -- …` で検証用コンテナを起動・回収する | [Linux VM 内での管理実行](docs/managed.md) |
| 小型モデルの推論・中断・再起動と更新比較を試す | [Linux VM の `offline-llm`](docs/offline-llm.md) |
| 実 Mac で現在の権限による観測範囲を確かめる | [macOS 専用の合成対照](docs/native.md) |
| 対象と子孫の通信・ファイル操作、終了後差分、CPU・メモリを調べる | [`--behavior` と `terra behavior`](docs/behavior.md) |
| 保存した記録の検査を選び直す、外部検査や違反報告を使う | [検査と外部記録](docs/checks.md) |
| 起動・資源制限・権限を確認する | [実行と監査](docs/runtime.md) / [入力と出力の分離](docs/access.md) |
| 通常系と障害系を並べて試す | [シナリオと期待値](docs/scenarios.md) / [Python・Node.js・Rust の実例](docs/apps.md) |
| OOM と強制終了を区別して CPU・メモリ・I/O を測る | [障害設定](docs/scenarios.md#メモリ不足と強制終了m22) / [測定項目](docs/scenarios.md#実行中の測定m24) |
| 実行中の VM を分岐する | [`terra vm-branch` の使い方](docs/checkpoint.md#vm-全体の一時分岐) / [SQLite の未確定トランザクション](docs/sqlite.md) / [速度とメモリの計測](docs/vm-bench.md) |
| 応答待ちの同じ TCP 接続で通信条件を変える | [`terra vm-http` で 200・503・応答前の切断を比較](docs/vm-http.md) |
| 同じ保存点で書き込み障害を比較する | [`terra vm-faults` で正常・容量不足・読み取り専用を照合](docs/vm-faults.md) |
| 通信応答を記録してオフラインで再生する | [`terra wire` の固定 HTTP・DNS・バイナリ TCP 試験](docs/wire.md) |
| VM 停止後に受注集計を再開する | [協調型アプリの保存と復元](docs/checkpoint.md#永続チェックポイントm25) |
| 失敗した処理の入力を再生する | [保存操作](docs/replay.md) / [ファイル読み取り](docs/stream.md) |
| 同じ状態から複数の処理を試す | [ファイルだけを分岐](docs/branches.md) / [実行途中のメモリも復元](docs/checkpoint.md) |
| コードの修正候補を比較する | [模擬試行](docs/trials.md) / [実モデルでの並列修正](docs/agents.md) / [Git と VM 分岐による評価](docs/git-trials.md) |
| 使い捨て VM で実行する | [隔離境界と制約](docs/isolation.md) |
| containerd から呼び出す | [OCI Bundle](docs/oci.md) / [対応状況と試験結果](docs/oci-tests.md) |

`terra` の再生とメモリ復元は対応アプリに限ります。`terra vm-branch` による VM 全体の分岐は、読み取り専用の起動イメージと行単位の入出力を使う実験です。OCI 対応は一部で、イメージの取得・展開は行いません。詳細は各ガイドの制約を参照してください。
