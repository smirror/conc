# Linux VM 内での管理実行（M48）

初回に信頼するプログラムと入力を用意すると、`terra run -- …` が毎回、新しい OverlayFS、Linux 名前空間、資源制限、起動監査、観測、記録、回収を管理する。既存の `terra run ROOTFS …` は従来どおり。Mac からの VM 自動起動や、任意のホストコマンドの取り込みは行わない。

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

`network` の両方の真偽値を必ず指定する。ここで外部とは**対象のネットワーク名前空間の外**であり、VM の外ではない。どの組み合わせでもホストの経路を引き継がず、VM に外部 NIC やデフォルト経路は作らない。

- `external:true` は veth で別の使い捨てネットワーク名前空間へ接続する。対象側 `192.0.2.1/30` から合成 HTTP 応答 `192.0.2.2:9001` への接続だけを追加する。外部ネットワークやプロキシへの転送はない。`false` はリンク自体を作らない。Linux の veth、ネットワーク名前空間作成権限、ワーカー用の PID 枠が必要。作成や制約適用後の応答確認に失敗したら、対象を実行しない。
- `loopback:true` は `config.service` に例として `{"port":9000}` を指定し、専用ループバックのその TCP サービスを有効にする。`false` では `service` を指定せず、ループバックは起動しない。`config.access.synthetic_peer` は内部記録用で、管理設定に直接指定できない。
- 両方 `false` ならどちらにも接続できず、片方だけ `true` ならその宛先だけ、両方 `true` なら両方に接続できる。TCP の許可ポートは Landlock、経路は専用名前空間で制限する。対象自身への待受許可やホストへの公開ではない。

**今回の Linux 構成では SRT 併用は非対応**。`--with-srt` は対象を起動する前に、設定されたベース内の `/usr/bin/srt` に `/etc/tera-srt.json` と固定の確認用コマンドだけを渡す。未導入なら開始前に拒否。実行できた場合も、この記録は `subject:srt_preflight` であり対象の実行ではない。保存先にはプローブ専用の名前を使う。`probe_events` や、そのレポートを `inspect` したときの対象は SRT 自身。外部検査などの指定とは併用できない。失敗は `probe_failed`、未完了は `probe_incomplete`。将来プローブが 0 を返しても適用証拠なしでは `enforcement_unconfirmed` とし、対象は起動しない。

### 再現試験

通常は `python3 -B tests/vm.py managed managed-recovery checker`。実 SRT は別途、Apple Silicon 上の VM テスト環境で `python3 -B tests/vm.py --srt-root "$FIXTURE" managed-srt` を実行する。`FIXTURE` はアプリや利用者データを含まない、配布元とハッシュを確認した専用 Linux arm64 パッケージ群の絶対パス。`bin`、`usr`、`lib`、`opt` のみ、リンクは実体化し 160 MiB 以内。VM 起動時に読み取り専用 ISO に同梱し、ゲストは外部に通信しない。自動インストールはしない。

検証時は Alpine 3.23 aarch64 の musl、Node 24.24.0、bash、rg、bubblewrap、socat と共有ライブラリ、`/opt/srt/node_modules` に npm の `@anthropic-ai/sandbox-runtime` 0.0.84 と実行依存を配置した。`/usr/bin/srt` は `/bin/sh` から `exec /usr/bin/node /opt/srt/node_modules/@anthropic-ai/sandbox-runtime/dist/cli.js "$@"` を呼ぶ。テストが BusyBox と専用設定を追加する。

ゲスト内で各ツールの起動と SRT のヘルプ表示は成功した。一方、既存の `nodev` マウント上では `/dev/null` のオープンと、SRT が依存確認に使う Node の `spawnSync('which', …)` が `EACCES` になった。実 SRT の確認コマンドは依存確認で終了 1。対象の未起動と回収を確認した。隔離を弱めた再試行は行わず、SRT による制約適用成功には数えない。外部から取得済みの違反報告はこの可否に関係なく取り込める。
