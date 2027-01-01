# OCI ライフサイクルと containerd の検証

**破棄できる aarch64 Linux VM 専用。** ゲストの root で信頼できる BusyBox だけを実行する。ホストで起動するのはビルド用のツールで、ホストの containerd や Docker は使わない。レジストリ、イメージ、ゲストのネットワーク、`runc` 本体やその代替ラッパーは不要。

## 実行方法

Apple Silicon の macOS で、[VM ランナー](../tests/vm.py) の前提に加えて Go 1.25 以降を用意する。

```sh
python3 tests/vm.py --upstream-defaults containerd
python3 tests/vm.py oci containerd
```

別に ISO を作る場合は、次の順に実行する。最初のコマンドは **ISO 化する前のディレクトリ** に `/tests/oci/` と `/tests/containerd.sh` を追加するだけで、VM を起動しない。

```sh
# macOS
python3 tests/oci-assets.py PATH_TO_FRESH_ISO_ROOT

# 作成した読み取り専用 ISO から起動したゲスト内
sh /tests/containerd.sh /terra
```

[ビルドスクリプト](../tests/oci-assets.py) は [containerd v2.2.10](https://github.com/containerd/containerd/tree/v2.2.10) と [opencontainers/runtime-tools bd3b0bd00f44](https://github.com/opencontainers/runtime-tools/tree/bd3b0bd00f44/validation) の Go モジュールの版と `h1:` チェックサムを固定する。依存関係には各モジュールの `go.mod` と `go.sum` を使う。初回はホストからダウンロードし、以後は通常の Go キャッシュを再利用する。キャッシュだけでの再ビルドは `GOPROXY=off` を付けて確認できる。`CGO_ENABLED=0` の Linux/arm64 向けで、CRI、devmapper、ZFS、トレーシングをビルドから外す。Go 1.27.5 で追加分は約 74 MiB。

ゲストには `/terra`、静的リンク版 `/bin/busybox`、実行可能な `/tmp` と書き込み可能な `/run`・`/var`（tmpfs）、`/dev`（devtmpfs、`/dev/null` を含む）、`/proc`、`/sys`、`/sys/fs/cgroup`（v2）が必要。`clone3`、pidfd、Namespace、`pivot_root` を利用できること。上流の既定設定と `oci` の試験には、さらに cgroup v2 の子の作成、デバイス用 BPF プログラムのロードとアタッチ、seccomp フィルター、devpts・mqueue・sysfs が必要。BusyBox は `sh`、`[`、`awk`、`cat`、`cmp`、`cp`、`grep`、`gzip`、`kill`、`ln`、`ls`、`mkdir`、`mktemp`、`rm`、`sed`、`stat`（`-c %a`）、`sleep`（小数秒）、`tar`（`-czf` と `-xf` での gzip 自動判別）、`timeout`、`true` を用意し、アプレットのリンクを `PATH` に入れる。`tar` は runtime-tools が直接呼び出す。`oci` も実行する場合は cgroup v2 の pids・memory コントローラーと `hostname`、`mv`、`readlink`、`rmdir`、`wc` も必要。

`oci` の `process.user.umask` 試験では、`create` のマスクを `0027`、`start` を `0077` に固定する。実行後に新規ファイルとディレクトリのモードを `stat` で照合する。省略時は `0640/0750`、十進数の `0`、`63`、`511` では順に `0666/0777`、`0600/0700`、`0000/0000` を期待する。さらに `umask` システムコールを許可しない seccomp 設定でも、`23` を指定して `mkdirat` が許可されたときに `0750` になることを検査する。`512`、負数、`null`、文字列、小数、重複指定は PID ファイルも状態ディレクトリも残さず拒否することを確認する。

`oci` の `process.rlimits` 試験では、継承元の `RLIMIT_FSIZE` は soft 32768・hard 65536 バイト以上、`RLIMIT_MEMLOCK` は soft 4096・hard 8192 バイト以上が必要。実行後に `ulimit` と `/proc/1/limits` で 4 種の上限を照合し、BusyBox 自身のコピーが 32768 バイトで止まることを検査する。重複や不正値のほか、サブシェルで下げた `RLIMIT_CORE` を引き上げる指定も拒否対象とする。

## 実測結果（Linux 7.0.14-linuxkit / arm64）

- `python3 tests/vm.py oci containerd`：5操作と拒否ケース、下記の入力限定13件、実際の containerd 2.2.10 + shim での比較が通過。単体・shim とも PID 1 を確認し、TERM 後の標準出力が一致、終了値は37、削除後はタスク・コンテナ・ID の残留なし。
- `python3 tests/vm.py --upstream-defaults containerd`：入力生成も判定も変更しない上流版で4スイート、13件が通過。`90fae83` では `process.capabilities` の拒否で全4スイートが失敗した。旧ログの TAP は `ok` 7件、`not ok` 5件、作成後の ID 確認1件は未到達。`ok` にも意図した条件に達する前のエラーが含まれるため、旧版で7件の仕様を満たしていたという意味ではない。
- `oci` は独立に、実行後の5種類の Capability、NOFILE、Network Namespace、追加マウントを照合する。同じ `/dev/null` を開く操作と同じ `mkdir` を許可・拒否の両条件で実行し、拒否時の `EPERM` を確認する。未対応設定や作成途中の失敗で ID・PID ファイル・専用 cgroup が残らないことも検査する。
- `oci` ではさらに、デバイス制約の有無にかかわらず init が呼び出し元の有限の PID・メモリ上限の下にあることと両者の使用量、専用 cgroup を作成できない場合の拒否と再試行、別の所属からの削除、回収失敗後の再試行と無関係なファイルの保護を確認する。`create` と `start` の子側エラーのログ、アプリ準備完了前・一時停止中の `running`、ネットワーク共有時の Namespace の一致、新規作成時の分離と `lo` の `IFF_UP` が未設定であることも照合する。

## 判定する範囲

[ゲストスクリプト](../tests/containerd.sh) は次の二つを検証する。どちらか一方でも失敗すると終了コードは非ゼロになる。ビルドの成功や片方の `OK` だけでは合格にならない。

### runtime-tools：上流の既定設定と BusyBox 用入力

`RUNTIME=/terra` で上流の `validation` 実行ファイルを呼ぶ。ゲストで `rootfs-arm64.tar.gz` を作り、上流の `PrepareBundle` に展開させる。各テストは `root.path` を `.` に変更し、テストごとに引数を指定する。

| 上流のテスト | 期待する TAP 件数 | 主な対象 |
| --- | ---: | --- |
| `create` | 4 | ID なし、作成、state の ID、重複 ID |
| `state` | 3 | ID なし、存在しない ID、作成後の状態取得 |
| `kill` | 5 | ID なし、存在しない ID、created・stopped・running への KILL |
| `kill_no_effect` | 1 | `start` 後に停止したプロセスへの KILL で状態が変化しないこと、`delete` |

上流の Linux 既定値は Network Namespace、追加マウント、Capabilities、rlimit、デバイス制限、seccomp なども要求する。既定の **BusyBox subset** では一時展開した `generate/generate.go` の入力生成だけを変更する。`New("linux")` には `NewFromFile` で後述の shim 試験の基になる OCI 設定を読み込ませ、`SetProcessArgs` では相対コマンドを `/bin/` からの絶対パスにする。`validation` のコード・判定・ランタイム呼び出しは変更しない。未対応の要求をランタイムに無視させる試験ではない。

**上流の既定設定とは別の結果として扱う。** 無変更の上流版を試すには、新しい ISO ルートに `python3 tests/oci-assets.py --upstream-defaults PATH_TO_FRESH_ISO_ROOT` で準備し、同じゲストコマンドを使う。プロファイル名をゲストに表示し、未対応設定による失敗もそのまま報告する。全適合性試験、独立した `validation/start`・`validation/delete`、権限やリソース制限の適合はこの 13 件からは判断できない。

TAP は終了コードだけでなく、予定件数、連番、全件の `ok` を確認する。スキップ、診断用標準エラー、タイムアウト、途中終了も合格扱いしない。失敗時は TAP と標準エラーを出力し、shim 比較も試す。

### containerd：単体実行との比較

専用のソケットと状態ディレクトリで containerd を起動する。`ctr run --rm --config ... --runtime io.containerd.runc.v2 --runc-binary=/terra` で実際の `containerd-shim-runc-v2` に渡す。OCI 1.0.2 の入力は書き込み可能な絶対パスの rootfs、uid/gid 0、非端末、`cwd=/`、PID・Mount・UTS・IPC Namespace と `/proc`。スナップショットや `ctr run --rootfs` の既定設定は検証しない。

上流 4 スイートの終了後にだけ、shim 用の入力を別ファイルに生成する。`process.user.umask` が `512` の場合は `ctr` の失敗だけでなく、`terra` の範囲エラー、PID ファイル・準備完了ファイル・ランタイム状態が残らないことを要求する。同じ ID で `23`（`0027`）に変更し、`/ready` のモードが単体の `0644`（マスク `0022`）に対して `0640` になることを検査する。`ctr` での JSON 再符号化を経るため、型や重複の拒否は単体で検査する。これらの追加検査は上記の実測件数には含めない。

単体の `/terra run` と同じ `/bin/sh /probe` を使う。ゲスト側の PID と rootfs を照合し、shim 側では `ctr tasks list`、PID ファイル、`terra state` の実行中 PID も照合する。準備完了後に単体では監督プロセスに、shim 側では `ctr tasks kill` で TERM を送る。標準出力は `pid=1` と `stopped` の 2 行、終了コードは 37。両方で子 PID とマウントが残らず、`--rm` 後はタスク・コンテナ一覧が空で、ランタイムの ID が消え、`state` が不存在を返すことを確認する。

shim が使う CLI は次の形。`create` は標準入出力を init に引き継ぎ、ゲストから見た init の PID を改行なしの十進数で保存して戻る。`start` 前にはアプリを実行せず、終了時は shim が直接 init を回収できること。`--root` には `--runc-root` に containerd の名前空間 `conc` を追加したパスが渡る。

```text
/terra --root DIR/conc --log BUNDLE/log.json --log-format json COMMAND ...
  create --bundle BUNDLE --pid-file BUNDLE/init.pid probe
  start probe
  kill probe 15
  delete probe
```

異常終了時には `kill [--all] probe 9` や `delete --force probe` もあり得る。runtime-tools はグローバルオプションや PID ファイルなしの `create --bundle BUNDLE ID`、`state ID`、`kill ID KILL`、`delete [--force] ID` も使う。
