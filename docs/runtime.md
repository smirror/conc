# 実行・障害の設定・監査

[使い方一覧](README.md) · [シナリオ仕様](scenarios.md) · [テスト環境](testing.md)

`plan` と `explain` は起動前の計画、`run` は単発実行、`scenario test` は条件を変えた独立試行に使う。実行計画は制限が実際に適用された証拠ではない。実行中の確認には `verify`、起動前に確認できなければ停止したい場合には `run --audit` を使う。

## Linux VM の準備

**破棄可能なオフライン Linux VM で、信頼済みの入力だけを使う。** 通常の `run` は呼び出し元の権限とネットワークを既定で共有し、`rootfs` への変更は残る。イメージの取得・展開は別途行う。

- 基本の起動には Linux 5.9 以降で `clone3`、`close_range`、各 Namespace、マウント操作が必要。カーネルの版だけでなく実際に許可されているかも確認する。
- 分岐の例には OverlayFS と `CAP_SYS_ADMIN`、`/proc`、静的リンク版 `/bin/busybox` が必要。`access` など追加条件がある機能は各ガイドを参照。
- 以下の例はリポジトリ直下で使う。ビルドは一般ユーザーで行い、`sudo` を使うのは VM 内だけ。既に root なら `sudo` は省く。

```sh
cargo build --locked
cargo test --locked
sudo sh tests/busybox.sh target/debug/terra /bin/busybox
```

[BusyBox の統合試験](../tests/busybox.sh) は一時的な `rootfs` を用意し、シェルなしの直接起動、PID 1、ホスト名とルートの分離、終了ステータスと子の回収を確認する。

## 容量不足を比較する

[examples/scratch.json](../examples/scratch.json) は **同じ入力・同じコマンド**を使い、`/scratch` の容量だけを変える。レポート先は初期ツリーの外に置く。以下の各ブロックは同じシェルで実行する。

```sh
demo=$(mktemp -d)
mkdir -p "$demo/base/bin" "$demo/base/proc" "$demo/base/scratch"
cp /bin/busybox "$demo/base/bin/busybox"
dd if=/dev/zero of="$demo/base/input" bs=1024 count=128
terra=./target/debug/terra
sudo "$terra" scenario test "$demo/base" examples/scratch.json "$demo/report"
sudo "$terra" scenario diff "$demo/report" 0001 0002
sudo grep 'No space left on device' "$demo/report/0002/stderr"
```

| 試行 | `/scratch` の容量 | `cp` の期待終了値 | 期待する分岐の差分 |
|---|---:|---:|---|
| `0001` | 1 MiB | 0 | なし |
| `0002` | 64 KiB | 1 | なし |

`0002` では失敗を期待しているため、両試行が期待どおりなら **`scenario test` 自体は 0** を返す。`cp` の終了1だけでは原因を特定できないため、上の例では標準エラーも確認する。`/scratch` は子の終了時に消える tmpfs なので、`changes: []` で検査できるのはその外に残る変更だけ。保存先の内容そのものを検査したい場合は [ファイル差分検査](scenarios.md#m15--障害後のファイル差分を検査する) を参照。

```sh
# 同じ条件でもう一度実行し、実行間の差分がないことを確認する。
sudo "$terra" scenario test "$demo/base" examples/scratch.json "$demo/repeat"
sudo "$terra" scenario compare "$demo/report" "$demo/repeat"
```

レポートは実行したユーザーだけが読める。確認が済んだら実験用 VM ごと破棄する。詳細は [レポートの比較](scenarios.md#m16--実行前後のレポートを比較する) を参照。

## 単発で実行する

`rootfs` 直下に `proc/` を実ディレクトリとして作る。`--` 以降はコンテナ内の絶対パスと引数。シェルを補わないため、必要なライブラリがあれば `/bin/sh` のない環境でも起動できる。

```sh
sudo ./target/debug/terra run ./rootfs -- /bin/busybox ps
```

通常の `run` で渡す環境変数は `PATH` のみ。通常終了ならコマンドの終了コード、シグナル終了なら `128 + シグナル番号` を返す。PID 1 は一部のシグナルを既定で無視するため、`SIGTERM` で終了させるにはアプリ側のハンドラーが必要な場合がある。

| 終了値 | ランタイム側の意味 |
|---:|---|
| 2 | 引数・設定の誤り。指定した設定ファイルを読めない場合も含む。 |
| 124 | 期限超過。アプリ自身の同じ終了値とは標準エラーの `deadline exceeded` で区別する。 |
| 125 | 起動準備・監査など実行基盤の失敗、または CLI の結果の書き出し失敗（パイプの読み手が先に終了した場合など） |
| 126 | コマンドを実行できない |
| 127 | コマンドまたはインタープリターがない |

`run` の終了値だけでは、アプリ自身が返した同じ値と区別できない。`test` の一般コマンドでは、監督側が Linux の `/proc/PID/stat` と起動用ソケットの両方で exec への移行を確認し、子の回収後に終了の記録を残す。確認できなければ実行中の障害注入を成功扱いにしない。[試行結果の扱い](scenarios.md)も参照。

起動準備中に監督側が `TERM`・`INT` を受けて取り消した場合は子を回収し、それぞれ 143・130 を返す。準備失敗と取消通知が同時に届いたときは、実行開始を確認できなければ取消を優先する。起動を確認した後は通常のシグナル転送に切り替える。起動済みと、アプリが要求に応答できる状態は別である。

起動失敗時と実行中の強制終了時には、実行期限とは別に最長 1 秒の回収待ちを設ける。待ち時間を過ぎても終了を確認できない場合は回収済みとせず、標準エラーに子の PID と回収失敗を残す。起動時の取消・期限超過の終了値や元の診断は、回収や監査記録の無効化に失敗しても維持する。無効化に失敗した監査記録は実行の証拠に使わない。

## 資源制限と障害の設定

`--config FILE` は JSON を受け付ける。`limits.json` の例では、`parent` に CPU・メモリ・PID の各コントローラーを委譲した cgroup v2 ディレクトリを指定する。`terra` は親を変更せずに子を作り、`CLONE_INTO_CGROUP` で起動時から制限する。上限を指定するときは、実際のマウントと呼び出し元の所属を照合し、作成したグループが呼び出し元の階層内にあると確認できない場合は起動しない。統合 cgroup v2 が必要で、マウント情報でパスがエスケープされる構成は対象外。

```json
{"limits":{"parent":"/sys/fs/cgroup/lab","cpu_quota_us":50000,"memory_bytes":536870912,"pids":8}}
```

```sh
./target/debug/terra plan ./rootfs --config limits.json -- /bin/sh
./target/debug/terra explain ./rootfs --config limits.json -- /bin/sh
sudo ./target/debug/terra run ./rootfs --config limits.json -- /bin/sh
```

次は障害試験向けの設定例。単発の `run` では各項目を省略できるが、`scenario test` の各ケースには `timeout_ms` が必要。

```json
{"scratch_bytes":65536,"timeout_ms":3000,"service":{"port":8080,"delay_ms":200,"disconnect":false,"dns":true}}
```

- `scratch_bytes`：既存の `/scratch` にページ単位の容量制限付き tmpfs をマウントする。
- `timeout_ms`：`clone3` 直前から初期化、起動前監査、実行までを通算する。監査の応答待ちも残り時間に制限し、許可送信前と子の `execve` 直前にも確認する。期限切れなら子を回収する。
- `service`：専用 Network Namespace のループバックで、指定ポートの HTTP リクエストに `ok` を返す。遅延または応答前の切断も選べる。`dns` は `127.0.0.1:53` で `conc.test` の A レコードだけを返す。外部転送やホストのネットワーク設定変更はしない。

## 制限が有効か確かめる

**実行中のプロセス**は別端末から調べる。`HOST_PID` は VM 側から見たコンテナの PID 1 のプロセス番号。`--json` なしではテキストで表示する。

```sh
sudo ./target/debug/terra verify ./rootfs --config limits.json --pid "$HOST_PID" --json
```

全項目 `match` なら終了0。`different`（差異）または `unknown`（確認不能）があれば1。Namespace、ルート、`/proc`、要求した上限を調べる。CPU は 100 ms 当たりの µs に換算し、見えている祖先を含めた最小の上限を示す。空き資源や性能を保証する値ではない。

**起動前の監査**では、`rootfs` の外に新規の記録先を指定する。子がカーネルに設定した許可と、権限を落とした後の検査結果を親が照合する。差異・確認不能があればアプリを起動しない。

```sh
sudo ./target/debug/terra run ./rootfs --config policy.json --audit ./new-report.json -- /bin/app
```

| 観測項目 | `verify` | `run --audit` |
|---|---|---|
| tmpfs 容量 | マウント情報と `/proc/PID/root/scratch` の `statvfs` | 同左 |
| TCP 待受 | `/proc/PID/net/tcp` | 同左 |
| 実際のサービス応答 | 接続せず、既定応答も `unknown` | `access` 付きで通常応答・切断と[最小遅延](scenarios.md#http-の最小遅延を監査するm27)を検査 |
| `service.dns` | 問い合わせず `unknown` | `dns_expect` 指定時に限り、制限前の起動処理で固定の A 応答を照合 |
| Landlock の許可先・監督側の期限 | `/proc` からは復元できず `unknown` | 受理された規則・子の検査結果と監督側の期限を照合 |

`policy.json` の例と読み取り専用の境界は [アクセス制御](access.md) を参照。`--audit` は `execve` 直前の検査で、実行成功やその後の状態までは保証しない。

### 内蔵 DNS の応答を監査する（M28）

`run --audit` またはシナリオの `audit:true` で、次のように指定する。

```json
{"timeout_ms":2000,"access":{"execute":["/bin"]},"service":{"port":9000,"disconnect":true,"delay_ms":25,"dns":true,"dns_expect":"127.0.0.1"}}
```

`dns_expect` は期待する IPv4 アドレスで、問い合わせ先や内蔵サービスの設定は変えない。`dns:true`、`access`、起動前監査がすべて必要。`access` 付きで `dns:true` だけを指定すると従来どおり拒否する。`access` なしの従来の DNS 利用には指定しない。

起動処理は新しいネットワーク名前空間で内蔵サービスを開始し、`127.0.0.1:53` に `conc.test` の A レコードだけを問い合わせる。上限は 1 秒と起動期限の残りの短い方。応答の識別子・質問・回答形式を確認し、ソケットを閉じてからアプリ用の制限を適用する。アプリには UDP を許可しない。HTTP の応答・切断と最小遅延は制限後に別々に検査する。

`audit.json` の `service.dns` は期待値 `requested` と実測値 `observed` を記録する。例えば期待値を `192.0.2.1` に変えると、実測値は `127.0.0.1` のまま `different` になる。HTTP の応答と最小遅延がともに `match` でも、有効な DNS 応答やその検査記録がなければ `service.dns` は `unknown`（`observed:null`）になる。どちらもアプリを起動しない。実行全体の期限が監査中に切れた場合は監査未完了となる。オフライン比較では再問い合わせしない。
