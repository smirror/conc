# OCI ライフサイクルの対応範囲

[Terrarium](https://github.com/smirror/terrarium) の CLI `terra` から Linux バックエンドを `create` と `start` に分けて呼び出す。`runc`、`crun` などの実行ファイルには委譲しない。containerd では `io.containerd.runc.v2` は **shim の名前**であり、低レベルランタイムに `terra` を指定する。

**破棄できる Linux VM で信頼できる Bundle だけを使う。** root 権限、`clone3`、pidfd、`close_range` の `CLOSE_RANGE_CLOEXEC`（Linux 5.11 以降）、ホストの `/proc` が必要。ユーザー Namespace は共有し、下の最小例ではネットワーク・cgroup も共有する。Capabilities を省略するとコンテナの root にホスト側の強い権限が残る。任意のイメージを安全に実行する環境ではない。

## Bundle と操作例

静的リンク版 BusyBox を `rootfs/bin/busybox` に置き、`rootfs/proc` を実ディレクトリとして作る。次を Bundle 直下の `config.json` に保存する。独自シナリオは不要。

```json
{
  "ociVersion": "1.0.2",
  "root": {"path": "rootfs"},
  "process": {
    "user": {"uid": 0, "gid": 0},
    "args": ["/bin/busybox", "sleep", "60"],
    "env": ["PATH=/bin"],
    "cwd": "/"
  },
  "linux": {"namespaces": [
    {"type": "pid"}, {"type": "mount"}, {"type": "ipc"}, {"type": "uts"}
  ]}
}
```

```sh
# Bundle 直下で root として実行。/terra は実際のバイナリのパスに置き換える。
/terra create --bundle . --pid-file init.pid demo
/terra state demo     # created
/terra start demo
/terra state demo     # running
/terra kill demo KILL
# kill は非同期。state が stopped になるのを確認してから削除する。
/terra state demo
/terra delete demo
rm init.pid
```

- `create` は `root.path`、`process.args` を通常の `Run` に変換する。Namespace の作成、`pivot_root`、`/proc` のマウント、作業ディレクトリなどの準備を済ませ、アプリを実行する前に待機する。`--pid-file` にはホスト PID を書く。既存のファイルは上書きしない。削除は呼び出し側が行う。
- `start` は待機中の PID 1 に Unix ソケットで一度だけ実行を許可する。`execve` の失敗は `start` に返す。標準入出力は `start` ではなく `create` のものを引き継ぐ。出力を捕捉する場合は `create` にファイルを渡すか、パイプを継続して読み出す。
- init の親である `terra create` が終了すると、shim などの subreaper（なければホストの PID 1）が init を引き取り、終了を回収する。`start` の終了コードは起動操作の結果で、アプリの終了コードではない。アプリの終了コードは shim または単体の `terra run` で確認する。
- `state` は Bundle の絶対パス、ID、バージョン、annotations、状態、ホスト PID（停止後は 0）を JSON で出力する。起動時の boot ID と `/proc/PID/stat` の開始時刻を照合し、pidfd で終了を判定する。`running` は起動手続きが完了し init がまだ終了していない状態で、アプリの準備完了や応答可能性を保証しない。一時停止中も `stopped`（終了済み）とは区別する。準備完了はアプリ固有の方法で別途確認する。実行途中の `config.json` の変更は取り込まない。
- `kill` は pidfd 経由で init にシグナルを送る。番号または `TERM`（既定）、`KILL`、`INT`、`QUIT`、`HUP`、`USR1/2`、`STOP`、`CONT` に対応し、`SIG` 接頭辞も使える。PID 1 が無視するシグナルもある。`--all` は PID Namespace 全体を終了させる `KILL` のみ。`delete` は停止済み、または `created` の init を終了させて削除する。実行中は `--force` が必要。

状態の保存先は `--root`（既定 `/run/conc`）。root 所有でグループや他ユーザーが書き込めない専用ディレクトリを使い、全操作で同じパスを指定する。`--log FILE --log-format json` は shim 向けにエラーを追記する。init が通知した準備エラーは `create`、`execve` のエラーは `start` のログに残る。アプリの標準エラー出力はログに転送しない。`-v` / `--version` は `terra` 自身の版、`features` はこの限定プロファイルを示す。OCI バージョンの表示は全面適合の宣言ではない。

## 制約と検証

- 対象は UTF-8 の設定、`ociVersion` 1.0.0～1.0.2、1.1.0、1.2.0～1.2.1、1.3.0～1.3.1。`root.path` は Bundle 相対または絶対。書き込み可能な rootfs、絶対パスの既存の `cwd`、非端末、UID/GID 0、追加グループなしに限定する。`env` は指定した `名前=値` だけを渡す。実行ファイルは絶対パス、または `/` を含まない名前。後者は `env` に一つだけ指定した `PATH` を新しいルート内で検索し、`argv[0]` は変更しない。シェルへのフォールバックはない。`hostname`、`noNewPrivileges`、文字列の `annotations` に対応する。
- `process.user.umask` は `0`～`511`（8 進数の `0777`）の JSON 整数。例：`"user":{"uid":0,"gid":0,"umask":23}` は `0027` に相当し、既定 ACL がない場所で `0666` を要求したファイルは `0640` になる。省略時は `create` のマスクを継承し、明示した `0` はマスクを解除する。範囲外の値を切り詰めず、文字列、小数、`null`、重複指定も `create` で拒否する。マウントの準備後、seccomp 適用前に init だけに設定する。既存ファイルの権限は変更せず、アプリによる再設定を禁止するものではない。
- 新規の PID・Mount・IPC・UTS Namespace を各 1 個指定する。Network Namespace は省略時に呼び出し元と共有し、新規作成時はカーネルの初期状態のままにする。ループバック `lo` は存在するが `DOWN`（`IFF_UP` なし）で、ローカル通信も自動的には有効にならない。`/proc` は常に `nosuid,nodev,noexec` でマウントする。追加マウントは [対応表](../src/oci/mounts.rs) の `/dev`（tmpfs と標準デバイス）、`/dev/pts`（独立した devpts）、`/dev/shm`、`/dev/mqueue`、読み取り専用 `/sys` に限定する。`/dev` と `/dev/pts` はこの順で両方を指定する。
- `process.capabilities` を指定するときは `bounding` が必須。通常ファイルの実行時に UID 0 の権限が復活しないよう、`effective`・`permitted` と `bounding` は同じ集合に限定する。`inheritable` はその部分集合、`ambient` はさらに `inheritable` の部分集合とする。集合を空にするには `{"bounding":[]}` を指定する。[対応する14種](../src/oci/capabilities.rs) 以外や適用できない指定は拒否する。
- `process.rlimits` は `RLIMIT_NOFILE`（ファイル記述子数）、`RLIMIT_CORE`（コアファイル）、`RLIMIT_FSIZE`（ファイルサイズ）、`RLIMIT_MEMLOCK`（ロック可能なメモリ）を各 1 件まで併用できる。例：`[{"type":"RLIMIT_CORE","soft":0,"hard":0},{"type":"RLIMIT_FSIZE","soft":32768,"hard":65536}]`。後の 3 種はバイト単位。ファイル記述子数を含む全 4 種で、継承した `soft`・`hard` をそれぞれ超えない値に限る。未指定の上限は変更しない。未知の種類、重複、負数、`soft > hard`、`start` の接続に必要な記述子を確保できない設定は `create` で拒否する。
- `linux.resources.devices` は `[{"allow":false,"access":"rwm"}]` のみ。指定がなければ init は `create` の cgroup を継承する。指定時も資源上限を維持するため、その直下の専用 cgroup v2 にデバイス操作を拒否する BPF を設定し、待機中の init を移してから作成を確定する。統合階層で所属を確認できない場合や子の作成・制約の適用ができない場合は起動しない。継承済みの標準入出力はそのまま使える。削除時と作成失敗時に専用 cgroup を回収する。`delete` は別の cgroup からも実行できるが、同じ階層を参照できることが必要。回収失敗時は原因を取り除いて `delete --force` で再試行する。保存した識別情報と一致しないディレクトリや、状態ディレクトリ内の未知のファイルは削除しない。
- `linux.seccomp` は little-endian arm64 上で `SCMP_ARCH_AARCH64`（`SCMP_ARCH_ARM` の併記可）、既定 `SCMP_ACT_ERRNO`（EPERM）、[対応するシステムコール](../src/oci/syscalls.rs) の `SCMP_ACT_ALLOW` に限定する。各規則は無条件か、引数 1 個の `SCMP_CMP_EQ` または `SCMP_CMP_MASKED_EQ`。起動手続きに必要な呼び出しを許可しない設定は拒否し、暗黙の許可を追加しない。
- 読み取り専用 rootfs、他のマウント、既存 Namespace への参加、UID/GID マッピング、LSM、他のリソース制限、デバイスの追加、hooks は `create` で拒否する。TTY、rootless、`exec`、チェックポイント、イメージ取得にも未対応。作成中にランタイム自体が強制終了した場合の状態復旧は保証しない。
- [単体試験](../tests/oci.sh) はゲストで `sh /tests/oci.sh /terra` を実行する。開始前の待機、状態遷移、シグナル、設定の拒否、起動失敗、削除を検査する。[shim 経由の試験](../tests/containerd.sh) は同じ BusyBox 処理で出力、終了コード、削除後の状態を比較する。
- [上流の既定設定と BusyBox 用入力での検証結果](oci-tests.md) は分けて記録する。4スイートの通過は全面適合を意味しない。
