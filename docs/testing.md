# テストと検証の手順

[使い方一覧](README.md) · [工程ごとの完了条件](milestones.md) · [開発状況](../ROADMAP.md) · [実行記録の読み方と検証の境界](run-boundaries.md)

リポジトリ直下で実行する。手元の CLI、Linux での実動作、追加の VM・モデル試験を区別する。`cargo test` の合格だけでは Namespace や cgroup の動作は確認できない。

## 実験環境

| 実行場所 | 必要なもの | 確認できること |
|---|---|---|
| macOS / Linux | Rust 1.89.0 以上、Cargo、rustfmt、Clippy、Python 3.11 以上 | ビルド、CLI、計画表示、レポート比較 |
| Apple Silicon Mac → 一時 Linux VM | Swift、Python 3、Docker Desktop 同梱の Linux カーネル、Rust の `aarch64-unknown-linux-musl` ターゲット | [VM ハーネス](../tests/vm.py)での実行・障害・回収 |
| 追加試験 | Clang、Go 1.25 以降。実モデル試験のみ Python 3.11 以降、`llama-completion` と指定モデル | 記録再生、実アプリ、OCI、隔離、エージェント |

ホストで依存物を準備し、ゲストは NIC や共有ディレクトリを付けずに起動する。Docker デーモンの起動は不要。`tests/vm.py` のカーネルは `--kernel PATH` で変更できる。BusyBox、musl、Alpine パッケージ、Go モジュールなどはホストからの取得が必要。特権操作は破棄可能な VM でのみ行う。

最小 Rust 版は Linux の `File::lock` を使える 1.89.0。固定した依存で `cargo +1.89.0 test --locked` と `cargo +1.89.0 check --locked --all-targets --target aarch64-unknown-linux-musl` を確認した。Clippy の検証版は 0.1.101（rustc 1.101.0）。CI のランナーに入っている版は変わり得るため、最小版の確認と区別する。

## 1. ローカルの確認

Apple Silicon での[ネイティブ観測](native.md)は、専用の合成対象を明示的に起動する別試験。下のテストや `--full` では実行しない。

```sh
python3 -B -m unittest discover -s tests -p 'test_*.py' -v
python3 -B tools/check_docs.py
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

[Rust ワークフロー](../.github/workflows/rust.yml) は `main` 向け PR、`main` と検証用 `ci-check/**` への push のうち、依存定義・ソース・テスト・ガイドや例・検査自身の変更で起動する。バイナリに埋め込む `tools/vm_branch.py` と `tools/vm_faults.py` はそれぞれ単独の変更でも対象。Linux と macOS の双方で相対リンク・見出し・JSON と CLI を検査し、Linux で整形・Clippy も確認する。チェックアウトへの書き戻しや特権実行は行わない。Actions の実績は対象コミットのチェックで確認する。

この公開リポジトリの [標準ランナーは無料](https://docs.github.com/en/billing/concepts/product-billing/github-actions)。ワークフローの権限は `contents: read` のみで、管理者権限を使わない。[入れ子の仮想化は公式サポート外](https://docs.github.com/en/actions/concepts/runners/github-hosted-runners)であり、ホストでの成功をゲスト動作の証拠にしない。VM は以下の手順でローカル実行する。大型ランナー、有料枠、モデル推論、性能測定は CI で自動実行しない。

[判定の単体試験と結合試験の対応表](judgment-tests.md)も参照。保存記録、監査、VM 応答の判定には合成データを使う。[比較のホスト試験](../tests/cli/compare.rs)は `cargo test --locked --test cli compare_input_evidence` でも単独実行できる。合成レポート9組を双方向・3モードで実際の CLI に渡し、同一・アプリのみ変更・入力変更・旧版の由来不明・入力の矛盾を区別する。実際の記録と再生は引き続き `scenario` スイートで確認する。

[VM 準備のスモークテスト](../tests/test_vm.py)は Cargo の旧・新出力配置と全順序、通常バイナリ・単体テスト・統合テストの欠落を合成データで検査する。`unittest` は VM、ダウンロード、特権を必要としない。

Linux ターゲット導入済みなら、macOS で通常のビルド対象にならないコードも確認する。

```sh
cargo clippy --locked --target aarch64-unknown-linux-musl --all-targets -- -D warnings
```

### macOS ジョブがキャンセルされたとき

`cancelled` だけでは原因を断定できない。PR の現在の HEAD と Actions の対象 SHA を照合し、ジョブの実行ステップと注釈を確認する。以下の `RUN` は対象の Rust ワークフロー実行 ID、`JOB` は一覧の macOS ジョブ ID に置き換える。

```sh
gh api repos/{owner}/{repo}/actions/runs/RUN/jobs --jq '.jobs[] | [.id,.name,.head_sha,.run_attempt,.status,.conclusion,.runner_name,(.steps|length)]'
gh api repos/{owner}/{repo}/check-runs/JOB/annotations --jq '.[].message'
```

- 実行ステップがありテストが失敗した場合は、該当ステップのログで原因を調べて修正する。新しい push で置き換えられた旧 SHA や、手動で停止された実行は勝手に再開しない。
- ランナー未割当・実行ステップなしで、注釈にも `not acquired` や `capacity constraints` がある場合は、テスト未実施として扱う。[実例の初回](https://github.com/smirror/terrarium/actions/runs/52454855306/job/162269463032)はこの状態だった。
- 対象 SHA が変わらず、権限・利用枠がある場合に限り、担当者が `gh api --method POST repos/{owner}/{repo}/actions/jobs/JOB/rerun` で当該ジョブを指定する。依存ジョブも再実行され得る。完了後に上の一覧を再取得し、同じ SHA、増えた `run_attempt`、新しいジョブ ID と `success` を確認する。[実例の再実行](https://github.com/smirror/terrarium/actions/runs/52454855306/job/162279475122)は同じ `c4563cf` の試行2で成功した。
- 解消しなければ GitHub Status と利用枠を確認し、SHA・実行 URL・注釈・未実施項目を PR に残す。担当者に再開を引き継ぎ、容量回復後の成功まで保留する。自動再試行ループや保護設定の緩和で代替しない。

## 2. 必要な Linux 試験だけを選ぶ

最小の確認は `python3 -B tests/vm.py busybox preflight`。複数のスイートを並べると同じ VM で順に実行する。成功時は `VM-TEST-PASS` を出す。

| 変更した箇所 | `tests/vm.py` に渡すスイート | 見るべき結果 |
|---|---|---|
| 起動と診断 | `busybox preflight` | PID 1、ホスト名、ルート、シグナル、子の回収 |
| 資源・権限 | `limits constraints policy access` | 親 cgroup、監査時の期限、rootless、読み書きと通信の拒否 |
| 障害と実アプリ | `faults apps` | 正常時との比較、元データの保全 |
| 分岐と保存 | `branches replay trials` | 全コピーとの実測比較、10回の再生、成功差分だけの抽出 |
| シナリオと比較 | `scenario` | 期待外れ、破損、回帰・改善、名前と反復の対応、旧版互換 |
| 試行単位の監査 | `audit` | サンプル実行、親上限による拒否、HTTP 応答と切断の最小遅延、権限不明、アプリの失敗、割り込み後の回収 |
| 終了原因と資源測定 | `termination monitor` | OOM と指定時刻の強制終了、実行中の CPU・メモリ・論理 I/O、親の上限変更と厳密比較の拒否、異常時の回収 |
| 外部入力・途中からの復元 | `stream checkpoint` | 入力変更後の再生、履歴を再読せず受注集計を継続 |
| OCI と実 shim | `oci containerd` | 操作、未対応設定の拒否、終了値・削除の一致 |
| 外部検査・管理実行 | `checker managed managed-recovery activity service` | 外部検査の隔離、コンテナの自動起動、通信の4通り、停止と残留 cgroup の明示回収。実 SRT は専用の資材が必要なため [別試験](managed.md) |

### 個々の実行の回収範囲を確認する（#46 ⑤）

`python3 -B tests/vm.py ownership` は、使い捨て VM 内でのみ特権が必要な [共存試験](../src/linux/execution/tests.rs) を明示的に実行する。通常の単体試験で `ignored` になっただけではこの確認は済んでいない。

- `Execution` は1回の起動で得た PID と pidfd を対で持つ。停止信号はその pidfd に送り、未追跡の強制停止ではその直接の子だけを期限付きで待つ。トレース中は従来どおり専用の監督プロセスが子孫の停止も処理する。作業層や資源グループの削除は個々の実行の責任ではない。
- 合成の主サービスと補助を別々の PID 名前空間で同時に動かす。補助の子から準備通知を受け、正常終了（0）・失敗（42）・中断・期限切れを試す。補助と子が持つ通信路の閉鎖と、同じ主サービスが各試行の前後に応答することを確認する。既に回収した子への信号や二重の回収を成功としない。
- 成功時は `case=success`・`case=failure`・`case=cancel`・`case=deadline` がすべて `OK`、共存試験は `1 passed`、最後に `VM-TEST-PASS` とホスト終了 0 を確認する。これは監督処理の内部境界の試験であり、既存の `offline-http` は引き続き自分で起動した対象を停止する。稼働中コンテナへの参加を提供するものではない。

## 3. 全スイートを確認する

既存17スイートと `termination`・`monitor`、別起動での永続復元試験を実行し、OCI の上流既定入力は別途確認する。通常の `containerd` 試験は BusyBox 用に生成入力を変更するので、[上流既定入力の結果](oci-tests.md) と混同しない。

```sh
python3 -B tests/vm.py busybox preflight limits constraints policy faults access branches replay trials oci containerd
python3 -B tests/vm.py scenario apps stream checkpoint audit wire
python3 -B tests/vm.py ownership termination monitor checker managed managed-recovery activity service
python3 -B tests/persistent.py
python3 -B tests/vm.py --upstream-defaults containerd
```

`tests/persistent.py` は一時 VM を順番に2回起動する。実際の起動 ID とアプリの識別値、2通りの継続結果のハッシュ、失敗対照の終了値を確認する。テスト用保存物は終了時に破棄し、外部には送信しない。[保存・復元の契約](checkpoint.md#永続チェックポイントm25) も参照。

## 4. VM 隔離と実モデルの試験

`terra run --scenario offline-llm` は [M53 の専用 VM](offline-llm.md) で確認する。`python3 -B tests/vm.py llm --llm-models "$models"` を単独実行する。`--full` や下記の GGUF 試験の結果で代用しない。

次の2つは `tests/vm.py` のスイートとは別の入口。最初に Linux 用の `terra` をビルドする。

```sh
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --locked --target aarch64-unknown-linux-musl --bin terra
python3 -B tests/isolate_vm.py
```

[隔離試験](isolation.md)では非公開ファイル・ネットワーク・状態の持ち越し、タイムアウトや異常終了時の回収を確認する。これで未信頼コード全般の安全性が証明されるわけではない。

[実モデル試験](agents.md)はローカル推論が許可された環境でのみ実行する。`TERA_MODEL` に固定版 GGUF の絶対パスを指定する。[指定のモデルを事前に用意](agents.md)する。未指定なら起動せず、自動取得もしない。Python のアサーションを有効にする。出力には既存ディレクトリを指定しない。

```sh
python3 -B tests/agent_trials.py NEW_AGENT_REPORT
```

`comparison.json` で各試行の成否と候補選択を確認する。推論結果にはばらつきがあり、`selected.go` は合格した候補がある場合だけ生成される。ツール本体は候補なしを許すが、`tests/agent_trials.py` は選択まで確認できなければ不合格。

## 5. QEMU での VM 分岐試験

[VM 全体の一時分岐](checkpoint.md#vm-全体の一時分岐)は `python3 -B tests/vm_branch.py` で実行する。前提は Apple Silicon Mac、Docker Desktop の Linux カーネル、`bsdtar`（`tar`）、QEMU 11 の `qemu-system-aarch64`。ホストから検査用 BusyBox を取得してハッシュを照合する。ゲストはオフラインで、元 VM 終了後の3分岐と異常終了時の回収を検査する。QEMU がない環境では実 VM の分岐は未検証。制御プロトコルの単体試験だけは 1 のホスト検査に含まれる。

M35〜M42 の追加検証は次の順に実行できる。`--full` には [wire](wire.md) を含む Linux VM と QEMU の機能試験が入る。性能測定と実モデルは別に許可された場合だけ実行する。`TERA_BUSYBOX_APK` に [固定版](../tests/vm.py) を指定し、`TERA_MODEL` とリポジトリ外の非公開出力先 `REPORT` を準備する。HVF にはハイパーバイザーの利用が許可された QEMU が必要。

```sh
cargo build --locked --bin terra
python3 -B tests/vm_branch.py --terra target/debug/terra
python3 -B tests/vm_bench.py --rounds 3
python3 -B tests/vm_sqlite.py
python3 -B tests/vm_faults.py --terra target/debug/terra
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --locked --target aarch64-unknown-linux-musl --bin terra
python3 -B tests/vm_http.py --terra target/debug/terra --guest target/aarch64-unknown-linux-musl/debug/terra
python3 -B tests/git_trials.py "$REPORT"
```

[性能の測り方](vm-bench.md) · [SQLite の固定 APK とオフライン実行](sqlite.md) · [障害の検査](vm-faults.md) · [通信条件の分岐](vm-http.md) · [Git 試行と選択基準](git-trials.md)

## 結果を記録するとき

[検証の集約](../tools/verify.py)は **コミット済みの HEAD** を一時領域に展開して実行する。未コミットの差分は含まない。検査項目や判定がすり替わらないように、実行中の `tools/verify.py` が展開した版と異なる場合は検査を開始せず終了する。信頼できる版で、既存ファイルを上書きしない出力先を使う。

```sh
# Apple Silicon Mac。ホストと VM の機能試験。性能・モデルの未実施も記録する。
python3 -B tools/verify.py --full --logs target/private-full
# ホストのみ。Linux ターゲットと VM は未実施として記録する（正常に検査できても終了2）
python3 -B tools/verify.py --host-only --logs target/private-host
```

| JSON の `stage` | 対象 | 実行条件 |
|---|---|---|
| `host` | 単体試験、CLI、文書、整形、Clippy、設定例 | 常に実行 |
| `linux-vm` | Linux 向け Clippy・ビルド、通常・永続化・上流設定の VM、M14 の隔離 | `--full` と Apple Silicon Mac |
| `qemu` | M30 の分岐、M38 の SQLite、M40 の保存と HTTP | 上記に加え QEMU。保存と HTTP は `TERA_BUSYBOX_APK` 必須 |
| `performance` | 分岐と全コピーの比較、M35〜M37 の TCG/HVF 比較 | `--full --bench`。後者は QEMU と固定 APK、HVF 利用許可も必要 |
| `model` | エージェント試行、M41〜M42 の Git 試行 | `--full --models`、`TERA_MODEL`。Git 試行は QEMU と固定 APK も必要 |

集約時は `tests/vm.py --skip-branch-benchmark` で分岐の計測だけを省く。ゲスト用コピーの末尾に到達確認を追加し、`branches: benchmark skipped` と `branches: end of functional checks` の両方を確認する。途中で終了0を返しただけでは合格にしない。`tests/vm.py branches` を直接指定すると従来どおり計測も行う。

モデル推論と測定の両方を許可された環境でのみ `--full --bench --models` を使う。モデル試験の出力は一時領域に作って破棄する。結果を保管する場合は 4・5 の個別手順を使う。

標準出力の JSON には対象 SHA、ツール版、工程、検査名・コマンド、`status`、終了値 `exit` と成功以外の理由 `reason` を残す。各行は成功 `passed`、失敗 `failed`、取消 `cancelled`、未実施 `skipped`、非対応 `unsupported`。起動失敗は `failed`。起動しなければ `exit` は `null`。検査中に集約側が INT・TERM を受けたら実行中の工程を取り消し、残りは未実施とする。

- `executed` は実施分（プロセスが起動した検査）のみの判定。失敗、取消、成功の順で優先し、対象なしは `none`。
- `complete` は検査範囲の充足。未実施・非対応・取消・起動失敗や版の取得不能（`missing_versions`）があれば `false`。
- 全体の `status` は全範囲合格なら `passed`（終了0）、失敗を含めば `failed`（終了1）、それ以外は `incomplete`（終了2）。したがって `--full` 単独では実施分が全て成功しても性能・モデル未実施で終了2。JSON が完成しなければ合格ではない。

`--logs` は**新規の非公開ディレクトリ**。各 `<検査名>.log` にコマンドの生出力を残す。外部に共有できるのは内容を確認した集約 JSON のみ。ログ・ツールの標準エラー・入力・保存物は添付しない。公開用 JSON はログの文字列を伏せ字にするのではなく、決められた項目と数値の版だけから作る。[集約の対照試験](../tests/test_verify.py)は通常のホスト検査に含まれる。

検証したコミット ID、OS・カーネル・アーキテクチャ、コマンド、終了値、ログの場所を残す。速度比較は [同じ入力・並列度](branches.md#並列実行と全コピーの再測定) で行う。未実施や未対応を合格に含めない。レポートや記録は機密データを含み得るため、そのまま公開しない。

## 参考資料

- [namespaces(7)](https://man7.org/linux/man-pages/man7/namespaces.7.html) / [pivot_root(2)](https://man7.org/linux/man-pages/man2/pivot_root.2.html) / [capabilities(7)](https://man7.org/linux/man-pages/man7/capabilities.7.html)
- [Control Group v2](https://docs.kernel.org/admin-guide/cgroup-v2.html) / [OCI Runtime Specification](https://github.com/opencontainers/runtime-spec)
- [youki（Rust）](https://github.com/youki-dev/youki) / [runc（Go）](https://github.com/opencontainers/runc) / [crun（C）](https://github.com/containers/crun)
