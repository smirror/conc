# M38 — SQLite の同じトランザクションを確定する場合と取り消す場合を比較する

[実機試験](../tests/vm_sqlite.py)は、配布版の `sqlite3 :memory:` がトランザクションを開いている間に [VM 全体を一時保存](checkpoint.md#vm-全体の一時分岐)する。SQLite は改造せず、ホストからは SQL と終了指示だけを送る。データベースのファイル、ダンプ、アプリ側の保存・復元処理は使わない。

## 実行

Apple Silicon Mac、Python 3.11 以降、ISO を作れる `tar`（bsdtar）、`PATH` 上の QEMU 11 `qemu-system-aarch64`、Docker Desktop の Linux/arm64 カーネルが必要。別の対応カーネルは `--kernel PATH` で指定する。ビルドは不要。

```sh
python3 -B tests/vm_sqlite.py

# 手元の APK だけで実行する場合
TERA_BUSYBOX_APK=/path/to/busybox-static.apk \
  python3 -B tests/vm_sqlite.py --apk-dir /path/to/apks
```

既定ではホストの `curl` が [Alpine v3.22 main/aarch64](https://dl-cdn.alpinelinux.org/alpine/v3.22/main/aarch64/) から次の APK を HTTPS で取得する。`--apk-dir` は同名ファイルを置いた読み取り専用の入力先で、不足時もダウンロードしない。BusyBox だけは `TERA_BUSYBOX_APK` が優先される。

- `busybox-static-1.37.0-r24.apk`
- `sqlite-3.49.2-r2.apk`
- `musl-1.2.5-r13.apk`
- `readline-8.2.13-r1.apk`
- `libncursesw-6.5_p20250503-r0.apk`

取得元にかかわらず、[試験](../tests/vm_sqlite.py)と [BusyBox の定義](../tests/vm.py)に固定した SHA-256 を照合する。APK と取り出す通常ファイルは各 4 MiB まで。ホストではインストールも実行もせず、必要な実行ファイルとライブラリだけを読み取り専用 ISO に入れる。ゲストに NIC、書き込み可能なディスク、ホスト共有はない。

## 合否の判定

1. 在庫表に商品 1 を 20 個、商品 2 を 10 個登録する。`BEGIN` 後に商品 1 を 3 個減らし、集計結果 `pending|27` を分岐点とする。まず保存なしで `COMMIT` と `ROLLBACK` を別々の VM で最後まで実行し、商品 ID 順の全行を期待値と照合する。
2. 分岐試験では、共通入力を元 VM に 1 回だけ送る。元の QEMU が正常終了した後に、新しい QEMU を順に 3 回起動する。各復元先に続きだけを送ったこと、Linux の起動 ID が元と一致すること、`COMMIT`、`ROLLBACK`、`COMMIT` 後の在庫がそれぞれ `(17, 10)`、`(20, 10)`、`(17, 10)` で対照と一致することを検査する。
3. 別の分岐試験では最初の確定が成功した後、2 番目で既存の主キーを挿入する。制約違反で `-bail` が処理を中止し、完了行を受け取れず分岐全体が失敗すること、3 番目を起動しないことを確認する。成功時も失敗時も子プロセスの回収と一時保存先の削除を検査する。

対照は各 30 秒、分岐は 1 組につき 60 秒が通信期限。確認するのは同じ起動中のメモリ上の接続とクエリ結果であり、外部 DB への再接続、ディスク上の永続性、ホストの強制終了後の回収は対象外。
