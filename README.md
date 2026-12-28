# terrarium — Rust で自作するコンテナランタイム

リポジトリと Cargo パッケージは `terrarium`、実行コマンドは `tera`。`cargo build --locked` で `target/debug/tera` が生成される。

Rust で Linux 向けの低レベルコンテナランタイムを自作し、**アプリケーションを変更せずに、テストしたい実行条件を作り、失敗を再現できる環境**を目指す。隔離やリソース制限の仕組みを理解するところから始め、[OCI Runtime Specification](https://github.com/opencontainers/runtime-spec) に沿って containerd からも呼び出せるようにする。

例えば、保存処理の途中でディスクが満杯になったら、元のデータは残るか。同じ初期状態から通常実行と障害を注入した実行に分け、どの操作でエラーが発生し、ファイルに何が残ったかを比較できるようにしたい。

指定したルートファイルシステム（`rootfs`）内でコマンドを直接実行し、容量不足や通信障害などをテストできる。イメージの取得・展開はランタイムの外側で行う。

## 実行方法

**破棄できる Linux VM で、信頼できるプログラムだけを使うこと。** 既定では実行ユーザーの権限とネットワークをホストと共有し、`rootfs` への書き込みも残る。未信頼コードを安全に実行するための環境ではない。

Linux 5.9 以降で `clone3`、`close_range`、各 Namespace とマウント操作が利用できる環境を用意する。以下は静的リンク版 BusyBox が `/bin/busybox` にある場合の例。ビルドは一般ユーザーで行う。

```sh
cargo build --locked
cargo test --locked
sudo sh tests/busybox.sh target/debug/tera /bin/busybox
```

手元で用意した `rootfs` を使う場合は、直下に実ディレクトリ `proc/` を用意する。コマンドはコンテナ内の絶対パスで指定する。シェルを経由しないため、`/bin/sh` がない場合でも実行ファイルと必要なライブラリがあれば起動できる。

```sh
sudo target/debug/tera run ./rootfs -- /bin/busybox ps
sudo target/debug/tera run ./rootfs -- /bin/sh
```

環境変数は `PATH` のみを渡す。通常終了時はコマンドの終了コード、シグナル終了時は `128 + シグナル番号` を返す。ランタイムの準備失敗は `125`、実行不可は `126`、実行ファイルやインタープリターが存在しない場合は `127`。PID 1 は一部のシグナルを既定で無視するため、`SIGTERM` で終了するにはアプリ側のハンドラーが必要になる場合がある。

## 計画と検証

`limits.json` の例。`parent` には CPU・メモリ・PID の各コントローラーを委譲した cgroup v2 ディレクトリを指定する。`tera` は既存の親を変更せず、専用の子を作り、`CLONE_INTO_CGROUP` で起動時から制限を適用する。

```json
{"limits":{"parent":"/sys/fs/cgroup/lab","cpu_quota_us":50000,"memory_bytes":536870912,"pids":8}}
```

```sh
tera plan ./rootfs --config limits.json -- /bin/sh
tera explain ./rootfs --config limits.json -- /bin/sh
tera run ./rootfs --config limits.json -- /bin/sh
# 別端末から、コンテナの PID 1 に対応するホスト PID を指定
tera verify ./rootfs --config limits.json --pid "$HOST_PID" --json
```

`plan` は JSON、`explain` は理由付きのテキストを出す。どちらもコンテナや cgroup を作成しない。`verify` は検証元との Namespace の違い、ルートの同一性、`/proc`、要求した上限を観測する。`--json` を外すとテキスト表示。全項目一致は終了 0、差異 (`different`) や確認不能 (`unknown`) があれば 1。CPU は 100 ms 当たりの µs に換算し、見えている祖先を含めた最小の上限を示す。空き容量や性能の保証ではない。

`verify` は `/proc/PID/root/scratch` に対する `statvfs` とマウント情報から tmpfs 容量を調べ、`/proc/PID/net/tcp` から TCP 待ち受け先を確認する。待ち受けと接続許可は別の条件。既存プロセスの Landlock 許可先や監督側の期限は `/proc` から復元できないため `unknown` とする。

これらも確認するには `tera run ./rootfs --config policy.json --audit ./new-report.json -- /bin/app` を使う。`execve` 前にカーネルが受理した許可内容と制約適用後の子によるディレクトリ・TCP 検査を親へ渡し、観測結果と監督側の期限を照合する。記録先は `rootfs` 外の新規ファイルに限る。[`access` による入力と出力の分離](docs/access.md) では、子の Mount Namespace でルートを再帰的に読み取り専用にし、出力先だけを別マウントで書き込み可能に保つ。入力の所有者でも `chmod` できない。読み取り・実行先と出力先の重複、出力先のハードリンクは拒否する。実行中に外部から変更されない信頼済みのツリーを使うこと。

`access.read` の検査では、権限を落とした子が入力ツリー内の各ディレクトリの一覧・検索権限を確認し、通常ファイルを読み取り専用で開く。内容は記録せず、リンクや特殊ファイルは確認不能として拒否する。対象は `execve` 直前の状態に限る。書き込み許可の検査には無名一時ファイル (`O_TMPFILE`) が必要。`access` 付きの `--audit` は制約適用後の子から専用サービスに HTTP リクエストを送り、正常応答と切断を区別する。遅延・DNS はこの検査では保証しない。外部からの `verify` では応答を試さず、既定の正常応答を要求した場合も含め `service.behavior` を `unknown` とする。差異や確認不能がある場合、`--audit` はアプリを起動しない。

## 実行環境に障害を起こす

`--config FILE` で次の設定を組み合わせられる。すべて任意。`python3 tests/vm.py faults` で正常系と障害系を比較する。

```json
{"scratch_bytes":65536,"timeout_ms":3000,"service":{"port":8080,"delay_ms":200,"disconnect":false,"dns":true}}
```

- `scratch_bytes`: 既存の `/scratch` ディレクトリに容量制限付きの一時 tmpfs をマウントする。容量はページ単位。終了時に消えるため、テスト中に保存結果を確認する。
- `timeout_ms`: `clone3` 直前を起点に、子の初期化・起動前監査・アプリ実行全体に適用する単一の期限。監査の応答待ちも残り時間に制限し、許可送信前と子の `execve` 直前にも再確認する。超過すると PID 1 を停止・回収して 124 を返す。アプリ自身の終了 124 とは標準エラーの `deadline exceeded` で区別する。
- `service`: 新しい Network Namespace にループバックだけを用意する。`127.0.0.1` の指定ポートで HTTP リクエストに `ok` を返す。応答遅延または応答前の切断を選択できる。`dns` は `127.0.0.1:53` で `conc.test` の A レコードだけを返す。外部サービスへの転送やホストのネットワーク設定変更は行わない。

## 明示した権限だけで実行する

`access` を指定すると、空の許可リストから始める。例は rootless で `/input` を読み、`/out` に結果を書き、`/bin` 以下を実行できる設定。動的リンクの場合はローダーのディレクトリも `execute` に追加する。`write` と `execute` は読み取りを含む。対象は既存の実ディレクトリで、シンボリックリンクや `/`、`/proc` は指定できない。

```json
{"access":{"rootless":true,"read":["/input"],"write":["/out"],"execute":["/bin"]}}
```

非特権ユーザーからの実行は User Namespace で呼び出し元の UID/GID だけを 0 にマップする。ディレクトリを検査する前に Linux Capabilities の上限・実効・許可・継承・アンビエントの各集合を空にし、`no_new_privs`、Landlock ABI 4 以上、seccomp を適用する。通信は専用 Network Namespace 内に限り、`service` がある場合だけ指定したループバックの TCP サービスへの接続を許す。このモードで UDP DNS は非対応。制約を強制できない場合は起動しない。継承した標準入出力は対象外で、ファイルのメタデータも隠さない。`python3 tests/vm.py access` で権限の付与・拒否を試せる。

## 同じ初期状態から分岐する

`tera branch create BASE WORKSPACE` で `WORKSPACE/merged` に独立した OverlayFS の実行環境を作る。`tera branch diff WORKSPACE` で追加・変更・削除を確認し、`tera branch discard WORKSPACE` で破棄する。下層の `BASE` は使用中に変更しない。[並列実行と全コピーの比較](docs/branches.md) に手順と計測結果を記載している。

## 特定の書き込みの失敗と再生

[記録・再生の手順](docs/replay.md) では、同じ動的リンク版 `/bin/save` に合成時刻とテスト用の乱数を渡し、指定した一時ファイルへの2回目の `write` だけを失敗させる。注入の発火、終了コード、元データ保全を別々に確認し、対象を初期状態に戻して `replay` する。`python3 tests/vm.py replay` で10回の再生と入力を変えた対照実験を行う。これは単一スレッドの保存テスト専用で、静的バイナリや任意のプログラム全体の再生ではない。

`tera record ROOTFS TRACE --time 1700000000 --random 42 --scenario rule.json` の `rule.json` では、対象・何回目の書き込みからか・障害・注入回数の上限を指定できる。

```json
{"target":"/data/value.tmp","nth_write":2,"fault":"short_write","count":2}
```

対象は保存テスト内の `/data/attempt`・`/data/value.tmp`・`/data/value`。`ENOSPC`・`EIO` はエラーを返し、`short_write` は実際に1バイトずつ書き込んで残りをアダプター内で再試行する。アプリ自身のリトライを試す機能ではない。`fired_count` で実際の発火回数を確認する。

## AI Agent の試行を模擬する

`tera trials BASE REPORT_DIR` は、信頼できる保存プログラムと BusyBox を含む同じ初期ツリーから、保存成功・保存失敗・タイムアウトの3試行を順に分岐する。各試行で `execve` の直前に親から子の実効状態を検査し、確認できない場合は実行を拒否する。失敗した保存は別の新しい分岐で再生する。`REPORT_DIR/review/data/value` に成功した変更だけを出力し、元のツリーには適用しない。[準備とレポートの読み方](docs/trials.md) を参照。任意のエージェントを実行するものではない。

## シナリオ、記録、復元を使い分ける

| 目的 | 入口と条件 |
|---|---|
| 実行条件と期待値を JSON で指定して比較する | [M8 シナリオ](docs/scenarios.md) — `tera scenario test BASE suite.json REPORT`。ケースごとにファイルツリーを分岐。`diff REPORT 0001 0002` で比較し、保存アプリの記録は `replay BASE REPORT 0002 NEW_REPORT` で再生する。 |
| 障害後に余分なファイルが残っていないか検査する | [M15 ファイル差分の期待値](docs/scenarios.md#m15--障害後のファイル差分を検査する) — `expect.changes` に変更の全リストを指定する。`[]` は変更なし。作成・変更ファイルは SHA-256 も照合できる。 |
| 変更前後の結果を比較する | [M16 レポート比較](docs/scenarios.md#m16--実行前後のレポートを比較する) — `tera scenario compare BEFORE AFTER`。Linux・macOS でアプリを再実行せずに比較できる。通常は一致で終了0、差異は1、不完全なレポートは2。`compare --regressions-only BEFORE AFTER` は同一条件の新しい失敗だけを終了1とし、比較条件が違う場合は終了2。 |
| 実アプリの故障時の挙動を確認する | [M9 実例](docs/apps.md) — Python の展開時に容量不足、Node.js の取得中に切断、Rust のスレッド作成時に PID 不足を発生させる。 |
| 読み取ったデータを再生する | [M10 ファイル入力](docs/stream.md) — `tera stream record ROOTFS TRACE -- /bin/count /data/a` と `tera stream replay ROOTFS TRACE`。トレースには入力内容が入る。 |
| 実行途中から分岐する | [M11 チェックポイント](docs/checkpoint.md) — `tera checkpoint BASE OUT -- /absolute/program`。受注集計の途中から追加注文と返品を比較する例など、協調する単一スレッドのアプリに限定。保持プロセスが必要で、VM 再起動後は復元できない。 |
| 実モデルで修正案を比較する | [M12 ローカルエージェント](docs/agents.md) — 同一の Go 関数を2件並列で修正。各候補を個別の VM でテストして合格した1件だけを取り出す。元には適用しない。 |
| M14 使い捨て VM で実行する | [オフライン VM](docs/isolation.md) — `python3 -B tools/isolate.py APP`。Apple Silicon ホストから Linux/arm64 の静的実行ファイルを渡す。ホスト共有や NIC は設けない。未信頼コードに対する安全性保証ではない。 |

## OCI・containerd との連携（M13）

[対応している OCI Bundle と5操作](docs/oci.md) を使えば、シナリオを用意せずに `create`・`start`・`state`・`kill`・`delete` を実行できる。[実機テスト](docs/oci-tests.md) では containerd の `io.containerd.runc.v2` shim に `/tera` を指定する。対応は非端末・UID/GID 0 などに限定され、**汎用の runc 互換実装ではない**。Capabilities などの指定を適用し、BusyBox 用の入力に加え、上流の既定入力でも対象4スイート13件の合格を確認した。seccomp の対応はリトルエンディアンの arm64 のみ。

## BusyBox で確認すること

[統合テスト](tests/busybox.sh) は一時的な `rootfs` を作り、シェルなしでの直接実行と、`/bin/sh` を追加した後の次の挙動を確認する。

- `ps`：シェルはコンテナ内では PID 1、ホスト側では別の PID で見える。コンテナ内からホストのプロセスは見えない。
- `hostname`：コンテナ内でホスト名を変えても、ホスト側の名前は変わらない。
- `ls /`：コンテナ内では、指定した `rootfs` の中身が `/` として見える。
- `exit`：シェルを終了すると、ランタイムが子プロセスを回収し、終了ステータスを呼び出し元に返す。

## 7つの開発テーマ（目標）

| テーマ | 実現したいこと | 工程 |
|---|---|---|
| Linux カーネル機能の現代化 | `clone3`、`pidfd`、cgroup v2 などを前提にプロセスとリソースを管理する | M1–M2 |
| 実行過程の説明 | 設定からどのカーネル操作を選び、何が変化したかを示す | M2 |
| 実行環境の検証 | 要求した制約と、ホストの制限を含む実効状態を比較する | M2 |
| 決定性・再現性 | 障害や時刻・乱数を制御し、記録した入力で失敗を再現する | M3・M6 |
| Capability-based Runtime | 作業ごとに必要なファイルや通信先への権限だけを明示的に渡す | M4 |
| 高速な複製・分岐 | 同じ初期状態から独立した試行を作り、変更の比較・破棄を可能にする | M5 |
| AI Agent 向けランタイム | 権限と予算を制限した複数の試行から、採用する変更だけを取り出す | M7 |

[ロードマップ](ROADMAP.md) に工程ごとの完了条件と検証範囲を記載している。各機能は学習・テスト用の限定実装であり、実運用向けの互換性や隔離強度は保証しない。

## 実験環境

macOS では `cargo test` で CLI を確認できる。`tera run` は Linux 以外ではコマンドを起動せずに終了する。

Apple Silicon では Swift、Python 3、Rust の `aarch64-unknown-linux-musl` ターゲットと Docker Desktop 同梱の Linux カーネルを使って `python3 tests/vm.py busybox preflight` を実行できる。`--kernel PATH` でカーネルを指定できる。ホストで SHA-256 照合付きの静的 BusyBox を取得し、ネットワーク・共有ディレクトリのない一時 VM でテストする。Docker デーモンは起動しない。

### 全工程の検証

上記に加えて Clang と Go 1.25 以降を用意する。ゲスト用の BusyBox・musl と Go モジュールの取得にはホストのネットワークが必要。通常のテストは OCI の BusyBox 用入力を使う。上流の既定入力は [別のコマンドと結果](docs/oci-tests.md) を参照。

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --target aarch64-unknown-linux-musl --all-targets -- -D warnings
cargo test --locked
python3 tests/vm.py busybox preflight limits constraints policy faults access branches replay trials oci containerd
python3 tests/vm.py scenario apps stream checkpoint
python3 tests/vm.py --upstream-defaults containerd
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --locked --target aarch64-unknown-linux-musl --bin tera
python3 -B tests/isolate_vm.py
# Python 3.11+ と llama-completion が必要。既存のモデルを使う場合は TERA_MODEL で指定。
# 未指定ならホストで固定版の GGUF（約491 MB）を一時取得し、検証後に片付ける。
python3 -B tests/agent_trials.py NEW_AGENT_REPORT
```

## 参考資料

- [namespaces(7)](https://man7.org/linux/man-pages/man7/namespaces.7.html) / [pivot_root(2)](https://man7.org/linux/man-pages/man2/pivot_root.2.html)
- [Control Group v2](https://docs.kernel.org/admin-guide/cgroup-v2.html) / [capabilities(7)](https://man7.org/linux/man-pages/man7/capabilities.7.html)
- [youki（Rust）](https://github.com/youki-dev/youki) / [runc（Go）](https://github.com/opencontainers/runc) / [crun（C）](https://github.com/containers/crun)
