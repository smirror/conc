# 開発ロードマップ

[初めて使う](README.md) · [目的別ガイド](docs/README.md) · [工程ごとの検証範囲](docs/milestones.md) · [テスト手順](docs/testing.md)

## 次の目標：使い続けるコンテナを、止めずに検証する

**実行環境は利用者が用意し、terra はコンテナを管理する。検証を終えるために、利用者のサービスを停止する必要はない。** 同じ環境定義から、更新比較用の使い捨てコンテナも作れるようにする。

### 現在地（統合済み）

[Issue #46](https://github.com/smirror/terrarium/issues/46) の M43〜M54（12/12）と追加工程①〜④（4/4）は `main` に統合済み。設定済みの Linux VM で、[管理実行](docs/managed.md)、[保存後の再検査](docs/checks.md)、[振る舞いの比較](docs/behavior.md)ができる。追加工程では次を確認した。

- ① [#63](https://github.com/smirror/terrarium/pull/63)：必須の観測が欠けた試行を実行時にも保存後にも合格にせず、確定した違反を保持する。
- ② [#64](https://github.com/smirror/terrarium/pull/64)・③ [#65](https://github.com/smirror/terrarium/pull/65)：[隔離内の HTTP](docs/offline-http.md) と[常駐実行の共通契約](docs/resident.md)を無改造の BusyBox httpd と darkhttpd で検証した。
- ④ [#66](https://github.com/smirror/terrarium/pull/66)：[無改造の llama-server と小型 GGUF](docs/gguf.md) で実推論と更新比較を確認した。検証側が起動し、隔離内で要求を1回送り、停止・回収する。稼働中のサービスに後から参加する方式ではない。

### 何を誰が管理するか（設計案）

| 単位 | 責務 | 残すもの |
|---|---|---|
| Environment（環境定義） | 利用者が rootfs・実行物・依存・入力・許可範囲を用意する。terra は管理上限と照合し、実行に使う版を固定する | 読み取り専用のベースと設定。更新は別の版として登録する |
| Container（コンテナ） | terra が隔離境界と書き込み先を管理する。利用者が作成・起動・停止・削除を選ぶ | 停止後もファイルの変更を保持する。再起動は新しいプロセスで、メモリの復元ではない |
| Execution（個々の実行） | 主プロセス・追加コマンド・検証を別々に識別し、それぞれの子孫・期限・回収結果を追う | 確定した記録は作業層の外に保存し、コンテナ削除後も再検査できる |

### ⑤〜⑩の実装順と完了条件（未実装）

| 工程 | 完了を判断する試験 |
|---|---|
| ⑤ コンテナと実行を分離 | 検証の失敗・中断・期限切れで補助プロセスとその子孫だけを回収し、主プロセスの応答継続を確認する。回収不能を成功にしない |
| ⑥ 環境を登録・選択 | 環境名を明示し、アプリの引数をそのまま渡す。未登録・内容不一致・管理上限超過は起動前に拒否し、既存の環境を黙って差し替えない |
| ⑦ 停止後も再利用 | 作成・起動・停止・再起動・削除を検証する。保持する場合と `--rm` の場合で作業層の有無と記録の残存を照合する |
| ⑧ 稼働中に追加実行 | `exec` の終了・失敗を主プロセスと区別する。停止と競合しても、残留や別の実行の誤回収を起こさない |
| ⑨ 検証方法を選択 | 新規環境では起動から停止まで検証する。稼働中は同じサービスに複数回要求し、検証終了後も利用を続けられることを確認する |
| ⑩ 比較できる範囲を示す | 環境の版、作業層の変更履歴、観測区間と欠落を区別する。条件差を回帰と断定せず、観測不足で既知の違反を消さない |

### 操作例（将来案・現行コマンドではない）

```sh
# llm は利用者が用意した環境名。my-llm はそこから作るコンテナ名。
terra run -d --name my-llm llm llama-server -m model.gguf --port 8080
terra exec my-llm ls /models
terra stop my-llm
terra start my-llm

# 同じ環境定義から、別の作業層で1回だけ実行する
terra run --rm llm llama-server --version
```

新形式 `terra run [OPTIONS] ENV COMMAND [ARGS...]` は保持を既定とし、`--rm` のときだけ終了後に自動削除する案。既存の `terra run ROOTFS … -- /command` と `terra run [OPTIONS] -- 登録名 …` の意味・既定値は変えない。`--port` はアプリの引数であり、待受許可やホストへの公開を意味しない。

稼働中の検証でも要求による状態変更は起こり得る。検証終了時にそれを巻き戻せるとは限らない。比較の基準には新しい作業層を使う。検証用の CLI 名、対話入出力、利用者からの接続経路は別途決める。SRT 併用、全プラグインの外部化、GPU 対応は⑤〜⑩の前提にしない。

## M35〜M42：同じ途中状態から分岐して比べる

| 工程 | 実装と検証 | 入口 |
|---|---|---|
| M35〜M37 | 起動・保存・復元・常駐メモリを測定。TCG と HVF、従来方式と書き込み時コピーで同じゲストを比較 | [計測と結果の解釈](docs/vm-bench.md) |
| M38 | 無改造の SQLite で未確定の取引を保存し、確定と取り消しを別々に実行 | [連続実行との照合](docs/sqlite.md) |
| M39 | 固定の通信要求と受信データを記録し、サービス停止後も再生 | [HTTP・DNS・TCP](docs/wire.md) |
| M40 | 保存処理と応答待ちの通信をそれぞれ同じ状態から3分岐し、障害の発火と処理結果を照合 | [保存の失敗](docs/vm-faults.md) / [HTTP 応答・切断](docs/vm-http.md) |
| M41〜M42 | 同じコミットで2件の修正を試し、同じ保存点からテスト。合格した候補だけをレビュー用に出力 | [ローカルモデルと Git](docs/git-trials.md) |

いずれも信頼済みの合成課題を対象とする。任意プロセスだけの移植や一般の通信の透過的な記録、任意コードを安全に実行できる環境を提供するものではない。

## M26〜M34：当初の7テーマと追跡先

[当初の7テーマ](https://github.com/smirror/terrarium/blob/c71b79c9814281777b5fb3459d0ceb382f2c5edf/README.md)のうち、Linux カーネル機能の活用・実行過程の説明・実行環境の検証は M26〜M28、決定性と再現性は M28〜M29、高速な複製と分岐は M30〜M31、明示的な権限は M32、AI Agent の試行環境は M34 で進める。OCI・containerd は独立した互換性の工程。以下は受け入れ条件の要約であり、実装済みの範囲や未実施の試験は各 Issue を参照する。

| 工程 | 今回確認すること | 試験 |
|---|---|---|
| [M26・M27 #35](https://github.com/smirror/terrarium/issues/35) | 動作中の実効上限と起動前の HTTP 最小遅延を区別 | `monitor`・`audit` |
| [M28 #36](https://github.com/smirror/terrarium/issues/36) | 隔離 DNS の応答・不一致・不明、HTTP 障害の発火 | VM 内蔵サービスの対照 |
| [M29 #37](https://github.com/smirror/terrarium/issues/37) | `read`・`pread` 以外の入力経路と旧記録の再生 | `stream` |
| [M30 #38](https://github.com/smirror/terrarium/issues/38) | `awk` 以外のアプリを改造せず途中保存・再開 | 連続実行との照合 |
| [M31 #39](https://github.com/smirror/terrarium/issues/39) | CLI から VM を分岐し、一致・差異・未完了を判定 | QEMU で分岐と回収 |
| [M32 #40](https://github.com/smirror/terrarium/issues/40) | 使い捨て VM での権限・資源制約を追加 | 許可・拒否・適用不能と再起動 |
| [M33 #41](https://github.com/smirror/terrarium/issues/41) | OCI 対応範囲を広げ、未対応設定は拒否 | 単体・実 shim・上流既定入力 |
| [M34 #42](https://github.com/smirror/terrarium/issues/42) | 制約付き並列試行で合格した修正だけを取り出す | 実ローカルモデル、全失敗・中断対照 |

## M26〜M27：起動時に確認した条件と実行中の制約を区別する

| 工程 | 実装内容 | 確認方法 |
|---|---|---|
| M26 | [実行中の CPU・メモリ・PID 上限](docs/scenarios.md#実行中の実効上限を検査するm26)を親階層込みで測定し、`terra scenario limits` で要求との差を検査 | `python3 -B tests/vm.py monitor` |
| M27 | [隔離した HTTP サービスの最小遅延](docs/scenarios.md#http-の最小遅延を監査するm27)を提供側・利用側の両方で実測し、比較時にも検証 | `python3 -B tests/vm.py audit constraints` |

## M20.1〜M25：条件をそろえ、失敗を区別して途中から再開する

| 工程 | 実装内容 | 確認方法 |
|---|---|---|
| M20.1 | 保存済みの判定を再検査し、ファイル検査の指定順を無視 | `cargo test --locked` |
| M21 | [実行元と初期入力を識別](docs/scenarios.md#判定の再検査と実行条件m201m21)し、厳密な比較を選択可能にする | `python3 -B tests/vm.py scenario` |
| M22 | [メモリ不足と強制終了](docs/scenarios.md#メモリ不足と強制終了m22)の発火を確認 | `python3 -B tests/vm.py termination` |
| M23 | [保存操作の記録と再生をそれぞれ監査](docs/scenarios.md#記録再生時の監査m23) | `python3 -B tests/vm.py scenario audit` |
| M24 | [実行中の CPU・メモリ・論理 I/O 測定](docs/scenarios.md#実行中の測定m24) | `python3 -B tests/vm.py monitor` |
| M25 | [協調型アプリの途中状態とファイルを永続化](docs/checkpoint.md#永続チェックポイントm25) | `python3 -B tests/persistent.py` |

## M17〜M20：シナリオを継続して比較する

M16 までのレポート比較では、試行の並べ替えと条件変更を区別できず、要求した制約が実際に適用されたかも別途調べる必要があった。この版では、実行前・起動直前・実行後に確認する内容を分けている。

| 工程 | この版の変更 | 確認方法 |
|---|---|---|
| M17 | [CI](.github/workflows/rust.yml) を依存定義・テスト・ガイドの変更にも対応させ、自動修正の push を廃止 | [ローカル検査](docs/testing.md) と GitHub Actions の対象イベント・実行結果を別々に確認 |
| M18 | [scenario check](docs/scenarios.md#実行前の検査m18) でケース定義と期待値を事前検査 | `cargo test --locked`。Linux 固有の環境判定は含めない |
| M19 | [ケース名と反復番号](docs/scenarios.md#ケース名で比較するm19) で比較。版なしの旧レポートは従来の連番で読む | `python3 -B tests/vm.py scenario` |
| M20 | [監査付き試行](docs/scenarios.md#実効制約とアプリの失敗を区別するm20) で実効上限・権限とアプリの結果を分離 | `python3 -B tests/vm.py audit` |

## 既存のシナリオから移行する場合

1. `terra scenario check SUITE.json` で形式を確認する。既存の無名ケースは変更せずに使える。
2. 並べ替えが必要なら全ケースに一意の `name` を指定する。制約の実測が必要なケースには `audit: true` を付ける。例は [scratch.json](examples/scratch.json) を参照。
3. 名前や監査条件を変更した場合は、変更前と変更後のアプリに同じ新しい定義を適用して両方のレポートを取り直す。古いレポートの番号を名前に読み替えない。
4. `terra scenario compare --regressions-only BEFORE AFTER` で判定する。終了2なら通常の `compare` と `audit.json` を確認し、比較条件の違い・監査失敗・成果物の欠損を切り分ける。

## 残る制約

- 形式3のレポートから `--regressions-only --same-inputs` を使える。入力のハッシュは更新時刻や所有者、ネットワークなど外部入力の同一性を保証しない。
- 監査は起動直前の検査。実行中の上限は離散的な測定であり、測定間の変化や移動先 cgroup は保証しない。DNS の監査、実行中のすべての通信の遅延検証は対象外。
- 永続化できるのは、協調型アプリが明示的に書き出す状態とファイル。任意プロセスの透過的な復元、汎用のマルチスレッド再生、OCI 全仕様への適合、未信頼コードに対する隔離保証は別途設計が必要。
