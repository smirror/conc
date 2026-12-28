# M9 — 同じアプリで通常時と障害時を比較する

```sh
python3 tests/vm.py apps
```

[VM の実験環境](../README.md#実験環境)で実行する。[3つの CLI](../fixtures/apps/) は標準ライブラリだけを使い、障害注入用の分岐やライブラリを含まない。[ゲストのテスト](../tests/apps.sh) は各 CLI を `tera run ROOTFS --config CONFIG --audit REPORT -- COMMAND ...` で2回起動する。実行ファイル・引数・入力・出力の初期内容を同じにして、設定の1項目だけを変える。

| 処理 | 設定（通常時 → 障害時） | 通常時の標準出力と保存内容 | 障害時の標準エラー |
|---|---|---|---|
| [Python](../fixtures/apps/unpack.py) で gzip を一時領域に展開し、CRC 検査後に書き出す | `scratch_bytes`: 1048576 → 65536 | `unpacked 131072 bytes`、圧縮前のログと同じ内容 | `unpack: [Errno 28] No space left on device` |
| [Node.js](../fixtures/apps/mirror.mjs) で URL ファイルを読み、HTTP 応答を保存する | `service.disconnect`: `false` → `true` | `downloaded 3 bytes`、`ok` と改行 | `mirror: ECONNRESET` |
| [Rust](../fixtures/apps/wordcount.rs) で2ファイルを並列に読み、単語の出現数を集計する | `limits.pids`: 4 → 1 | `3 distinct words`、blue 2・green 1・red 2 の順の TSV | `wordcount: Resource temporarily unavailable (os error 11)` |

通常時は終了 0・標準エラーなし、障害時は終了 1・標準出力なし。両ストリームを改行まで比較し、起動前の監査が成功したことも確認する。`access` で `/input` は読み取り専用とし、書き込みは `/out` と Python の `/scratch` だけに許可する。毎回、入力の SHA-256 と属性、永続出力の一覧・内容を検査する。障害時は既存の `/out/result` の内容と属性が変わらず、作業ファイルも残らないことを確認する。読み取りで変わり得るアクセス時刻は比較しない。

Python の容量制限は `/scratch` の tmpfs だけにかかる。この領域は終了時に消えるので、展開途中のデータは調べない。Node.js の接続先は専用 Network Namespace の `127.0.0.1:8080` だけで、切断は応答前に起きる。Linux の `pids` 制限はスレッドも数えるため、上限 1 では Rust の最初のワーカーを作れない。いずれも保存前の障害であり、最終出力の書き込み中断や電源断に対する保全、並列実行の完全な再生は検証しない。

## 依存物と実行境界

[apps-assets.py](../tests/apps-assets.py) が [Alpine Linux v3.22 main/aarch64](https://dl-cdn.alpinelinux.org/alpine/v3.22/main/aarch64/) から Python 3.12.16、Node.js 22.24.0、musl と必要な共有ライブラリ・ICU データを取得する。パッケージの版と SHA-256 は `PACKAGES` に固定している。取得不能または不一致なら停止し、新版には自動で切り替えない。配布元が旧版を削除した場合は、依存関係とダイジェストを再確認して更新する必要がある。

ホストでは取得した APK を照合して必要なファイルを取り出すだけで、インストール処理や同梱プログラムを実行しない。Rust の CLI はインストール済みの `rustc` と `rust-lld` で `aarch64-unknown-linux-musl` 向けにビルドする。追加の Cargo 依存、pip、npm は不要。ホストのツールチェーンと VM カーネルの版は固定していない。VM に外部ネットワークや共有ディレクトリはなく、テスト用のコピーと監査結果は一時領域で破棄する。
