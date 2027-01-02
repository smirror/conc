# Linux VM 内での管理実行（M48）

初回に信頼するプログラムと入力を用意すると、`terra run -- …` が毎回、新しい OverlayFS、Linux 名前空間、資源制限、起動監査、観測、記録、回収を管理する。既存の `terra run ROOTFS …` は従来どおり。Mac からの VM 自動起動や、任意のホストコマンドの取り込みは行わない。

実モデルを使う場合は [Linux でのオフライン推論（M53）](offline-llm.md) を参照。専用の実行物と検証済みモデルが必要で、下の合成サーバーの応答では代用できない。

## サーバーを検証する（M52）

`terra run --scenario offline-service --report "$work/reports/service" -- demo good` は、専用サーバーを起動し、準備確認、要求、応答の検査、待機、停止、回収を順に行う。任意の常駐コマンドの出力を成功扱いにはしない。最初は `python3 -B tests/vm.py service` で [合成サーバー](../fixtures/service_probe.rs) をビルドして試す。下の初回設定例から使う場合は、検証済みのゲスト用バイナリを読み取り専用ベースの `/bin/server` に置き、`demo` の参照先をこのファイルにする。明示的に信頼したファイル以外は登録しない。

- 外部・ループバックとも `false`、`config.service` なし、`access`、メモリ・PID・CPU の各上限、10 秒以内の全体期限を要求する。起動監査・観測・定期収集は有効。SRT の事前確認とは併用しない。`scenario test` の通常ケースでも `lifecycle:"offline-service"` と同じ必須条件を指定できる。
- サーバーの入出力は専用の標準入力パイプと非公開の標準出力ファイルだけを使う。検証側は準備完了を確認してから 1 回だけ要求し、正しい応答後 80 ms 以上待って停止を求める。起動準備、応答、停止は各 1 秒以内。検証側の処理は `client_role:test_client` とし、対象の通信には加算しない。サービス検証のために TCP の待受権限や既存ソケットを与えない。
- `service` の `ready`、`requested`、`response_valid`、`waited`、`stop_sent`、`stopped` を確認する。正常停止は応答・待機・停止確認と終了 0 が揃った場合だけ。単に終了しただけでは成功しない。起動・応答・待機・停止の失敗では要求パイプを閉じ、サービス専用の監督プロセスに停止を要求し、対象の終了と後片付けを確認する。通常の実行のシグナル転送は変更しない。
- `tests/service.sh` は起動失敗・準備遅延・応答遅延・応答不一致・早期終了・停止無視・中断と再実行を確認する。回収を妨げた合成対照だけで、後述の実体確認と明示回収を行う。`recovery_required` があれば自動再試行しない。プロトコルの原記録や対象の出力は公開しない。

別の [HTTP 保存点試験](vm-http.md) では、使い捨て VM の同じ保留中の接続から正常と障害を比較する。これは専用の検証用 HTTP サービスであり、管理実行のコンテナや任意のサーバー状態を復元する機能ではない。

## 初回設定

外部経路のない**破棄可能な Linux VM** 内で、信頼済みの合成入力だけを使う。OverlayFS、Landlock ABI 4 以上、cgroup v2 の cpu・memory・pids を有効にした専用ゲストで操作する。ハードリンク対応の書き込み先が必要。以下はゲストに `terra` と静的 `/bin/busybox` がある場合の例。ホスト上では実行しない。

```sh
umask 077
work=$(mktemp -d)
mkdir -p "$work/base/bin" "$work/base/proc" "$work/base/input" "$work/base/out" "$work/reports"
cp /bin/busybox "$work/base/bin/busybox"
printf '%s\n' example > "$work/base/input/value"
export TERA_MANAGED="$work/settings.json"
cat > "$TERA_MANAGED" <<JSON
{"format_version":1,"base":"$work/base","reports":"$work/reports",
 "programs":{"demo":"/bin/busybox"},
 "network":{"external":false,"loopback":false},
 "config":{"timeout_ms":3000,
   "limits":{"memory_bytes":67108864,"pids":32,"cpu_quota_us":50000},
   "access":{"read":["/input"],"write":["/out"],"execute":["/bin"]}}}
JSON
```

`TERA_MANAGED` は所有者が明示的に信頼した設定ファイルの絶対パス。設定と実行ファイルは実効ユーザー所有の通常ファイルでリンク不可。ベースと保存先は別の絶対パス、保存先は自分専用（0700）にする。設定は両方の外に置く。設定・ベース全体とその依存物は利用者が管理し、実行中に書き換えない。持ち込んだ作業ツリーをそのままベースや設定として使わない。例の BusyBox はシェルも起動できるので、引数を含め信頼した操作に限定する。未信頼コードの安全保証ではない。

## 環境を登録して版を選ぶ（#46 ⑥）

`terra run [OPTIONS] ENV PROGRAM [ARG ...]` では、環境とその中のプログラムを名前で指定する。単独の `--` は不要。`PROGRAM` 以後の UTF-8 引数は、空文字、空白、`--`、`--port` などもそのまま渡す。ホストの PATH は検索しない。下の例は上記と同じ専用 VM、ベース、保存先を使う。

1. 出所、版、利用・再配布条件と配布元のダイジェストを確認した実行物・依存物と、信頼できる入力だけを配置する。次のハッシュ計算は、確認済みの内容を固定するためのもの。取得元の確認を代替しない。
2. 環境ごとに新しい設定ファイルを作る。`pins` にはベース中の**全通常ファイル**の絶対ゲストパスと SHA-256 を登録する。ここでは実行物と入力の2件。読み取りは `/input`、書き込みは任意の `/out`、実行用ディレクトリは両者の外に限る。実行中は管理側でもベースと設定を変更しない。
3. 管理者が上限と採用する設定の SHA-256 を登録し、`TERA_ENVIRONMENTS` に登録簿の絶対パスを指定する。設定・登録簿はベースと保存先の外に置き、上記の所有者と信頼条件を適用する。作業ディレクトリから自動検出しない。

```sh
program=$(sha256sum "$work/base/bin/busybox" | cut -c1-64)
input=$(sha256sum "$work/base/input/value" | cut -c1-64)
cat > "$work/demo-v1.json" <<JSON
{"format_version":1,"base":"$work/base","reports":"$work/reports",
 "programs":{"demo":"/bin/busybox"},
 "pins":[{"path":"/bin/busybox","sha256":"$program"},{"path":"/input/value","sha256":"$input"}],
 "network":{"external":false,"loopback":false},
 "config":{"timeout_ms":3000,
   "limits":{"memory_bytes":67108864,"pids":32,"cpu_quota_us":50000},
   "access":{"read":["/input"],"write":["/out"],"execute":["/bin"]}}}
JSON
v1=$(sha256sum "$work/demo-v1.json" | cut -c1-64)
export TERA_ENVIRONMENTS="$work/environments.json"
cat > "$TERA_ENVIRONMENTS" <<JSON
{"format_version":1,
 "ceilings":{"cpu_quota_us":50000,"memory_bytes":67108864,"pids":32,"timeout_ms":5000,"scratch_bytes":1048576},
 "environments":[{"name":"example","current":true,"path":"$work/demo-v1.json","sha256":"$v1"}]}
JSON
terra run example demo cat /input/value
terra run --behavior "example@$v1" demo printf '%s\n' 'two words' '' -- --port
```

`example` は `current:true` の版、`example@` に続く小文字16進64桁は設定ファイルのバイト列を固定した版。更新時はベースと設定を別に用意し、同名の旧版は `current:false` として残し、新版のみ `true` にする。旧版は明示指定で使える。指定版がなければ最新版には切り替えない。結果 JSON の `environment_name` と `environment_sha256` で選択を確認する。名前は英数字で始まる ASCII 1〜64文字（以降は英数字、`.`、`_`、`-`）。同名同版の重複、同名の複数の現行版は不可。登録簿と各設定はそれぞれ最大64 KiB、登録数と各版のピンは各1〜64件、ベース探索は256項目、ファイル合計2 GiB まで。

未登録、設定やファイルの不一致、必須項目の欠落、管理上限超過は起動・レポート作成前に終了値2で拒否する。`scratch_bytes` は指定時に照合する。名前付き実行では `external`・従来の合成 `service`・SRT は使わない。待受は既定拒否で、対応するシナリオと明示した隔離内の1ポートだけを許可する。名前付き実行は終了後も作業層を保持する。単発の検査にするには `--rm` を付ける。

`terra run ROOTFS … -- /command` と `terra run [OPTIONS] -- PROGRAM …` は従来どおり。後者は引き続き `TERA_MANAGED` を使う。再現試験は `python3 -B tests/vm.py environment managed`。環境を切り替えた後も旧版を選び、両方の旧構文、引数、起動前拒否、作業層の回収を確認する。

## 停止してもファイルを残す（#46 ⑦）

上記の登録を済ませた同じ専用 VM で試す。OCI 用の `create` や `start` と区別するため、管理操作は `terra container` にまとめている。例の環境の期限は起動準備を含め3秒なので、次の例は続けて実行する。

```sh
terra container create --name demo1 example demo sh -c 'echo start >> /out/history; exec busybox sleep 2'
terra container status demo1
terra container start demo1
terra container status demo1
terra container stop demo1
terra container start demo1
terra container stop demo1
terra container rm demo1
```

- `create` は名前と初回の作業層を確保する。`start` は新しいプロセスを起動し、実行開始を確認してから戻る。アプリ固有の準備完了は意味しない。`stop` はその世代の監督に終了を要求し、回収の確認を待つ。実行中の二重起動や削除は拒否する。`status` の `generation` は起動のたびに増え、`exit` はアプリそのものではなく管理実行の終了値。明示停止はアプリの正常終了や検査 PASS を意味しない。
- 上の例では `/out/history` が残る。メモリ、プロセス、ソケット、一時マウントは復元しない。再起動は元の環境の固定版を再照合する。登録を外した版は起動しない。`--profile`、`--skip`、`--scenario` を保存し、プラグイン指定付き実行の自動再起動は拒否する。`create` に実行単位の `--report`、`--plugin`、`--rm`、`-d` は使えない。
- `terra run -d --name demo2 example demo sleep 2` は作成してバックグラウンドで起動する。期限は解除されない。終了後は `terra container rm demo2` で削除できる。`-d` なしなら手前で終了と検査を待つ。`--name` の省略時は自動生成し、結果の `container` に示す。名前の文字制限は環境と同じ。アプリの出力は端末に中継しない。
- `terra run --rm --report "$work/reports/once" example demo true` なら、正常に検査・回収まで終えたときだけ自動削除する。異常終了は保全し、停止と回収を確認できたものは明示的に削除できる。削除後も `terra check "$work/reports/once"` で保存した証拠を再検査できる。各再起動は別レポートで、以前のレポートを起動定義には使わない。

登録簿のパスに `.containers` を付けた専用ディレクトリを使う。設定・ベース・レポートから分離し、所有者以外に開放しない。起動定義には引数を保存するので秘密を渡さない。登録簿、定義、作業層を他から取り込んだり、実行中に書き換えたりしない。マウントが残る同じ VM 内での再利用に限り、VM の再作成や異なるマウント名前空間への移動は対象外。`recovery`、未確認の終了、未知のファイルやマウントでは、削除・再利用を強行せず、必要な記録を保全して専用 VM を破棄する。検証は `python3 -B tests/vm.py environment container`。テスト用の起動失敗例は回収不能状態の保全を確かめてから VM ごと回収する。

## 稼働中に別のコマンドを実行する（#46 ⑧）

`terra exec NAME PROGRAM [ARG ...]` は稼働中の世代に、登録済みの別名で非対話のコマンドを一つ追加する。上記の専用 VM と `example` を使い、次の操作を続けて実行する。

```sh
terra run -d --name live example demo sleep 2
terra exec live demo sh -c 'busybox cat /input/value > /out/copy'
terra exec live demo sh -c 'exit 42'  # この例の終了値は42
terra container status live
terra container stop live
terra container rm live
```

- 起動時に固定した設定の版、入力、実行物、作業層と稼働状態を再照合する。現行版を切り替えても実行中の版は変わらない。停止済み・停止要求後・同じ対象で別の `exec` が実行中のときは受け付けない。別名以降はアプリの引数。主実行の検査オプションを引き継いで別のプラグインを起動することはない。
- 同じ作業層と CPU・メモリ・PID の合計上限を使う。各実行には別の監督、期限、子孫の回収範囲、PID・マウント・IPC・UTS・隔離ネットワーク名前空間がある。端末接続、主プロセスのメモリやソケットへの接続、ホストへのポート公開ではない。資源の競合や共有ファイルの書き換えは主実行にも影響しうる。自動で元には戻さない。
- `exec` の中断はその追加実行だけを対象にする。主実行の終了や `container stop` は追加実行にも停止を要求し、回収を確認するまで再起動・削除しない。停止処理中は `stopping` が見えることがある。回収証拠の欠落や待機期限超過では `recovery` として保全する。
- 実行ごとに別の `run_id` とレポートを保存する。`command_exit` は追加実行の終了値（シグナルなら 128 + 番号）。非ゼロならその値で戻る。ゼロでも検査や監督が成功したとは限らないので、`status`・`complete`・各イベントも確認する。アプリの出力本文は端末に返さない。`report_name` が示すレポートを、削除後も `terra check` で再検査できる。
- `execution_role` と `generation` で区別する。ファイル差分はベースからの累積で、他の実行が書き込み中の可能性もある。`shared_layer_snapshot` は原子的なスナップショットではなく、個々の変更の実行者は不明（`change_attribution: unknown`）。プロセスごとの観測の完全性とは別に扱う。

通常の `scenario compare` では、監査で実際の親と一致したコンテナ専用 cgroup の生成名を比較用に揃える。元の監査と保存記録は変更しない。これは作業層の状態が同じという保証ではない。

再現は `python3 -B tests/vm.py environment container exec`。成功・終了42・中断・停止競合・主実行の自然終了、子孫と cgroup の回収、および停止後の拒否を確認する。最後の回収失敗試験は保全と再利用拒否を確認してから、専用 VM ごと回収する。

## 新規起動と稼働中の検証を選ぶ（#46 ⑨）

新しい作業層を比較の基準にするなら `--clean`、利用中のサービスに要求を送るなら `--live` を使う。どちらも外部経路のない専用 Linux VM が前提。従来の PID 検査 `terra verify` や `--scenario offline-http` の停止契約は変わらない。

例の `webenv` は上の登録手順で、[常駐実行](resident.md) のサーバーと入力を使う。`web` は `/bin/darkhttpd`。実行ディレクトリに `/bin` と `/lib`、読み取りに `/input`、書き込みに `/out` を指定し、実行物・ローダー・入力をすべて固定する。`network` は `external:false`、`loopback:true`、`config.access.listen` は `18082` のみ。`config.exchange` の `path` を `/probe.txt`、`response_sha256` を `/input/probe.txt` の SHA-256 にする。設定例と検証コマンドの全体は `tests/verification.sh`。主実行の期限はこの例で7秒（管理上限9秒）。起動後の手順は続けて実行する。

```sh
terra container verify --clean --report "$work/reports/clean" --scenario offline-http webenv web /input --addr 127.0.0.1 --port 18082 --no-listing
terra check "$work/reports/clean"

terra run -d --name web1 --scenario live-http webenv web /input --addr 127.0.0.1 --port 18082 --no-listing
terra container verify --live web1 --count 3 --timeout-ms 1500
terra container verify --live web1
terra container status web1
terra container stop web1
terra container rm web1
```

| 操作 | 検証側が所有するもの | 何を確認できるか |
| --- | --- | --- |
| `--clean` | 専用の新規層、対象、クライアント | 起動・監査から応答、停止、回収まで。失敗時も回収を試み、未確認なら保全する。 |
| `--live` | 検証クライアントとその接続だけ | 検証区間の応答と終了時点の主実行の生存。主実行の全期間の観測や停止は含まない。 |

- `live-http` は対象を起動するだけで、検証要求は自動送信しない。稼働中は登録版と起動世代を再照合し、保持した主プロセスのネットワーク名前空間内でのみ `127.0.0.1` に接続する。外部 URL・ホスト側の公開ポート・引数でのポート変更はない。`exec` は別の隔離ネットワークで、主の待受許可を受け取らない。
- `--count` は既定1、1〜8。同じ登録済み要求を順に送り、不一致・失敗時はそこで止める。POST は登録済みの準備確認を先に行う。送信を始めた要求の自動再送はしない。**要求による書き込みなどの副作用は戻らない**。繰り返してよい入力だけを指定する。
- `--timeout-ms` は通信全体の制限で、1〜2000かつ主実行の設定値以下。既定は1000と上限の小さい方。事前の設定・ファイル照合や結果保存の時間は別。検証側の中断・期限切れは主実行や並行する `exec` を停止しない。主実行の期限も延びない。利用者が全体を停止した場合は両方の終了を待つ。
- 1コンテナにつき同時に1件の `--live` と1件の `exec` を許す。検証クライアントは別プロセスを起動せず、専用スレッドを終了してから結果を返す。アプリの標準出力・標準エラーを転送せず、検証結果に要求・応答本文を載せない。
- `--live` の `report_name` は保存先の `live-…/live.json` を指す。`receipt` の `attempted`、`sent`、`accepted` は準備確認を除いた試行・送信完了・検査合格の件数。全件合格、接続終了、主実行の生存確認で `PASS`（終了0）。応答不一致は `FAIL`、通信期限・中断などによる証拠不足は `UNKNOWN`（ともに終了1）。引数不正・停止済み・同時検証の拒否は終了2、世代照合エラーなどの実行時障害は終了125。`PASS` は今回の要求に限った判定で、主実行の隔離・観測の最終判定ではない。終了後の主実行の記録は独立して検査する。

再現は `python3 -B tests/vm.py verification resident exec`。実サービスへの複数要求・応答不一致に加え、合成対照として専用 VM 内で主実行の cgroup だけを一時停止し、通信期限・検証中断後の応答継続と全体停止時の追加実行回収を確認する。

## 実行と再検査

```sh
terra run -- demo cat /input/value
terra run --report "$work/reports/v1" -- demo cat /input/value
terra inspect "$work/reports/v1"
terra export "$work/reports/v1" --format jsonl
terra check "$work/reports/v1" --profile lifecycle
```

- `programs` に登録した名前だけを解決する。設定、実行物、必須の制約が欠けた場合は拒否する。ホストの PATH 検索や自動取得に切り替えない。入力はベースに配置し、読み取り専用領域と書き込み先を分ける。対象の標準入力は空で、環境変数、ホーム、資格情報、ホストのソケットを自動で渡さない。
- `--report` は `reports` 直下の新しいディレクトリを指定する。省略時は出力 JSON の `report_name` が保存先直下の自動生成名。対象の生の標準出力・エラーを端末に転送せず、実行の事実、判定、観測の不足、回収を JSON で表示する。**従来のレポート本体には引数・生出力・内部パスが入るため非公開で保管する**。新しい表示や検査には許可した事実だけを使う。
- 期待終了値は 0。`--profile`、`--skip`、`--plugin` は [保存後の検査](checks.md) と同じ。`policy` は選択した検査結果であり、対象の失敗や回収失敗を検査の除外で成功に変えない。`complete` は記録の完結で、合格を意味しない。管理実行の終了値は成功 0、対象・検査・回収の失敗や未確認 1、設定・指定不正 2、保存先準備等のランタイムエラー 125。
- 終了・中断時は子孫と資源を回収する。回収未確認なら `recovery_required` の試行 ID と資源種別を確認する。`branch` は保存先の当該試行配下の `.branch` を指す。`resource` が `branch` でも `cgroup` が併記されていれば両方が対象。所有権と残留プロセスを確認せずに削除しない。検査側の `recovery_unconfirmed` はゲストの一時領域と cgroup に共通の生成名。回収を確認できなければゲストごと破棄する。

### 回収失敗の扱い

`recovery_required.cgroup` は生成名 `conc-数字` と、確保時に確認できたデバイス番号 `dev`・inode `ino`、失敗後の一致確認 `verified` を返す。保存できた場合は試行の非公開 `result.json` にも `cgroup_recovery` として残す。保存や封印に失敗した場合も、端末には保持した識別情報と `unverified_report` を返す。名前や過去の `verified:true` だけを根拠に削除しない。

`tests/managed-recovery.sh` では実行中にゲスト内で対象のディレクトリを開き、管理プロセスの保持する実体と照合する。試験専用の空の子を作って回収を妨げ、失敗後に `cgroup.events` の `populated 0`、保持した実体と現在の `stat -Lc '%d:%i'`、子の同一性を再確認し、試験で作成した子・親の順に空ディレクトリだけを明示的に回収する。同名で別の実体に置き換わった場合は `verified:false` となり、自動削除しない。実体の未確認・入れ替わり・`children_unconfirmed` の場合は、名前から削除操作やシグナル送信をせず、専用ゲストごと破棄する。

## 通信と SRT

通常の `busybox httpd` を対象にする場合は [オフライン HTTP サーバーの検証](offline-http.md)、別のサーバーの登録方法は [常駐実行の契約](resident.md) を参照。以下の接続先を設定する方式とは異なり、`offline-http` では `config.service` の代わりに `config.access.listen` で対象の待受ポートを明示し、対象からの発信は許可しない。

`network` の両方の真偽値を必ず指定する。ここで外部とは**対象のネットワーク名前空間の外**であり、VM の外ではない。どの組み合わせでもホストの経路を引き継がず、VM に外部 NIC やデフォルト経路は作らない。

- `external:true` は veth で別の使い捨てネットワーク名前空間へ接続する。対象側 `192.0.2.1/30` から合成 HTTP 応答 `192.0.2.2:9001` への接続だけを追加する。外部ネットワークやプロキシへの転送はない。`false` はリンク自体を作らない。Linux の veth、ネットワーク名前空間作成権限、ワーカー用の PID 枠が必要。作成や制約適用後の応答確認に失敗したら、対象を実行しない。
- `loopback:true` は `config.service` に例として `{"port":9000}` を指定し、専用ループバックのその TCP サービスを有効にする。`false` では `service` を指定せず、ループバックは起動しない。`config.access.synthetic_peer` は内部記録用で、管理設定に直接指定できない。
- 両方 `false` ならどちらにも接続できず、片方だけ `true` ならその宛先だけ、両方 `true` なら両方に接続できる。TCP の許可ポートは Landlock、経路は専用名前空間で制限する。対象自身への待受許可やホストへの公開ではない。

**今回の Linux 構成では SRT 併用は非対応**。`--with-srt` は対象を起動する前に、設定されたベース内の `/usr/bin/srt` に `/etc/tera-srt.json` と固定の確認用コマンドだけを渡す。未導入なら開始前に拒否。実行できた場合も、この記録は `subject:srt_preflight` であり対象の実行ではない。保存先にはプローブ専用の名前を使う。`probe_events` や、そのレポートを `inspect` したときの対象は SRT 自身。外部検査などの指定とは併用できない。失敗は `probe_failed`、未完了は `probe_incomplete`。将来プローブが 0 を返しても適用証拠なしでは `enforcement_unconfirmed` とし、対象は起動しない。

### 再現試験

通常は `python3 -B tests/vm.py managed managed-recovery checker`。実 SRT は別途、Apple Silicon 上の VM テスト環境で `python3 -B tests/vm.py --srt-root "$FIXTURE" managed-srt` を実行する。`FIXTURE` はアプリや利用者データを含まない、配布元とハッシュを確認した専用 Linux arm64 パッケージ群の絶対パス。`bin`、`usr`、`lib`、`opt` のみ、リンクは実体化し 160 MiB 以内。VM 起動時に読み取り専用 ISO に同梱し、ゲストは外部に通信しない。自動インストールはしない。

検証時は Alpine 3.23 aarch64 の musl、Node 24.24.0、bash、rg、bubblewrap、socat と共有ライブラリ、`/opt/srt/node_modules` に npm の `@anthropic-ai/sandbox-runtime` 0.0.84 と実行依存を配置した。`/usr/bin/srt` は `/bin/sh` から `exec /usr/bin/node /opt/srt/node_modules/@anthropic-ai/sandbox-runtime/dist/cli.js "$@"` を呼ぶ。テストが BusyBox と専用設定を追加する。

ゲスト内で各ツールの起動と SRT のヘルプ表示は成功した。一方、既存の `nodev` マウント上では `/dev/null` のオープンと、SRT が依存確認に使う Node の `spawnSync('which', …)` が `EACCES` になった。実 SRT の確認コマンドは依存確認で終了 1。対象の未起動と回収を確認した。隔離を弱めた再試行は行わず、SRT による制約適用成功には数えない。外部から取得済みの違反報告はこの可否に関係なく取り込める。
