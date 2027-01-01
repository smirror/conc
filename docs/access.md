# アクセス制御と rootless 実行（M4）

[実行と監査](runtime.md) · [使い捨て VM の信頼境界](isolation.md)

## 許可リストを指定する

`access` を指定すると空の許可リストから始める。次の `policy.json` では、非特権ユーザーが `/input` を読み、`/out` に結果を書き、`/bin` 以下を実行できる。VM 内の一般ユーザーで実行し、`rootfs` と各ディレクトリの所有者・モードも合わせる。

```json
{"access":{"rootless":true,"read":["/input"],"write":["/out"],"execute":["/bin"]}}
```

```sh
./target/debug/terra run ./rootfs --config policy.json --audit ./new-report.json -- /bin/busybox cat /input/file
```

- `write` と `execute` は読み取りを含む。動的リンクの場合はローダーのディレクトリも `execute` に含める。いずれも既存の実ディレクトリを指定し、シンボリックリンクや `/`、`/proc` は使わない。
- `rootless` では User Namespace で呼び出し元の UID/GID だけを 0 にマップする。`access` は検査前に Capability の上限・実効・許可・継承・アンビエントの5集合を空にし、`no_new_privs`、Landlock ABI 4 以上、seccomp を適用する。強制できなければ起動しない。
- 通信は専用 Network Namespace 内に限り、`service` 指定時だけ指定したループバックの TCP サービスへの接続を許す。UDP DNS は非対応。ファイルのメタデータを隠す仕組みではない。

## 読み取り専用の境界

`access` を指定した場合、Landlock に加え、子の Mount Namespace で `pivot_root` 後の `/` 以下を再帰的に読み取り専用にする。`write` の対象だけは事前に `open_tree` で複製し、`mount_setattr` の後に `move_mount` で元の位置に取り付ける。元のマウント制約やファイルの権限は緩めない。`read` と `execute` の対象は所有者でも `chmod` や時刻の変更ができない。

- `write` と `read` または `execute` に同じパスや親子関係にあるパスを指定すると、起動を拒否する。
- 読み取り専用のファイルに出力側の別名から書き込めないよう、起動前に出力ツリーを検査する。シンボリックリンクの先はたどらない。ディレクトリ以外でリンク数が 1 でないものは、別名が出力内にしかない場合も拒否する。検査やマウント操作に失敗した場合もアプリを実行しない。
- 準備開始から終了まで、ホスト側から `rootfs` を変更しないこと。この制約はホスト側のマウントや継承した標準入出力には及ばない。

## 監査と検証

`--audit` では権限を落とした子が `read` ツリーの各ディレクトリの一覧・検索権限を調べ、通常ファイルを読み取り専用で開く。内容は記録しない。リンクや特殊ファイルは確認不能として拒否する。`write` の検査には無名一時ファイル (`O_TMPFILE`) が必要。差異または確認不能があるとアプリを起動しない。

`python3 tests/vm.py access policy constraints trials` で検証する。`access` ではホスト UID 0 と 65534（rootless）について、同じ所有者が実行環境の外で変更できるファイルを使う。実行環境内での変更拒否、実行前後の内容・モード・時刻などの一致、出力先での書き込みと `chmod` の成功を確認する。`trials` は [M7](trials.md) の `/data` への保存と再生も検査する。
