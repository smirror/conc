# M14 — Apple Silicon で1回だけ使うオフライン VM

`smirror/terrarium` の [tools/isolate.py](../tools/isolate.py) は、指定した Linux/arm64 の静的実行ファイルを、新しい VM の `/tera run` で1回実行する。テストスイートの選択や Docker デーモンの起動は不要。**信頼できる実験用プログラム向けで、任意の未信頼コードを安全に実行できるという保証はない。**

## 実行

Apple Silicon の macOS、Virtualization.framework、Swift・codesign・tar、Python 3.10 以降、Go、Rust の `aarch64-unknown-linux-musl` ターゲット、ローカルの Cargo 依存関係を用意する。既定のカーネルは Docker Desktop 同梱の `/Applications/Docker.app/Contents/Resources/linuxkit/kernel`。`--kernel PATH` には信頼済みの互換カーネルだけを指定する。

```sh
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --locked --offline --target aarch64-unknown-linux-musl --bin tera

# 動作例：作成した tera 自体を、別の tera の管理下で実行する
python3 tools/isolate.py --timeout 30 target/aarch64-unknown-linux-musl/debug/tera --help

# 自分の静的実行ファイルを使う場合
python3 tools/isolate.py ./my-linux-arm64-app arg1 'arg 2'
```

`CARGO_TARGET_DIR` を設定した場合はその下の `aarch64-unknown-linux-musl/debug/tera` を使う。ビルド後に差し替えないこと。対象は通常ファイル1個、最大64 MiB。ゲストでの名前は `/bin/app`。後続の引数はシェルを介さず渡す。ローダー・共有ライブラリ・作業ツリーは付属しない。標準入力は `/dev/null`、環境変数は固定の `PATH` だけ。書き込み先 `/out` は RAM 上にあり、結果ファイルをホストへコピーしない。

- 正常に VM が停止して結果を認証できた場合、標準出力は JSON 1件。`boot_id`、ゲストの `network`、起動前監査の `verified`、`tera run` の `status`、標準出力・標準エラー合計の先頭4096バイトをテキスト化した `output`、切り詰めの有無 `truncated` を返す。終了コードは `status` と同じ。`verified` はアプリの成功を意味しない。
- `--timeout` は VM プロセス開始から停止までの秒数（1〜300、既定30、ビルド時間を除く）。超過時はホストが VM プロセスを強制終了・回収し、終了124。非対応の環境・隔離条件、異常停止、結果の欠落や認証失敗は終了125。これらの失敗では結果 JSON を出さない。ホストでの直接実行や制約を外しての再試行はしない。

## 脅威モデルと信頼境界

- **ホスト側で信頼するもの**：macOS、ハイパーバイザー、手元のソース・ビルド済み `tera`・カーネル、`PATH` 上のツール、Python ハーネス、[Swift ランチャー](../tests/vm.swift)、入力を選ぶ利用者。ビルド処理は隔離対象外。実行ごとに専用の一時ディレクトリで Go の監督プログラムと Swift ランチャーをビルドし、仮想化用の権限でアドホック署名する。ホストの HOME・環境変数一式・認証情報・ソケットをゲストに渡さない。対象ファイルや引数自体に秘密を含めないこと。
- **外側の境界**：2 vCPU、1536 MiB、読み取り専用 ISO、乱数デバイス、ゲストからの出力専用シリアルポート。NIC・共有フォルダー・書き込み可能なディスクなし。[ゲスト PID 1](../tools/isolate-init.go) は `/bin/sh` の位置に置く専用バイナリで、シェルではない。実行前に sysfs で仮想インターフェイス以外と稼働中の非ループバックを拒否する。LinuxKit の停止中の dummy・トンネル等は許容する。ゲスト内だけで TEST-NET-1 宛て UDP `connect` が `ENETUNREACH` になることを確認する。データ送信も名前解決も行わない。
- **内側の境界**：ゲストの `tera run --audit` が Namespace、[アクセス制約](access.md)、空の Capability 集合、seccomp、cgroup v2（CPU 1個相当、メモリ256 MiB、64タスク）等を起動前に確認する。ゲスト UID 0 での実行であり、rootless ではない。`/bin` の読み取り・実行、`/out` の読み書きだけを許可し、通信サービスは与えない。
- **完了判定**：ワークロードの出力は監督プログラムがパイプで受け、制御メッセージに解釈しない。VM ごとに生成した32バイトの使い捨て鍵は ISO 上の `/key` に置き、アプリのルートや引数・環境には入れない。ゲスト PID 1 が `tera` の終了とルート外の監査結果を確認し、結果全体に HMAC-SHA-256 を付ける。ホストは Swift の正常停止と、その鍵で検証できる一意な結果、`verified: true` をすべて要求する。開始ログや成功文字列だけでは成功しない。
- **限界**：ゲストカーネル、PID 1、`tera` の侵害があれば鍵の読み取りや結果の偽造があり得る。これはリモート証明ではない。仮想化実装の脆弱性、サイドチャネル、資源枯渇、出力に含まれる機密や虚偽、ホスト自体の侵害は防げない。通常終了・失敗・期限切れでは一時 ISO・鍵・ビルド領域を削除するが、ホストの電源断や Python 自体の強制終了後の回収、記憶媒体からの完全消去は保証しない。

## 実機検証

上のビルド後に `python3 -B tests/isolate_vm.py` を実行する。[検査プログラム](../tests/isolate_vm.py) は一時領域で静的バイナリを作り、通常の CLI から2回実行する。ホストだけに置いたファイルのパスを渡し、アプリからは存在せず読み取れないこと、ホスト側の内容が変わらないことを照合する。ゲストの経路検査とは別にアプリ側のソケット作成拒否も確認する。前回書いた `/out/state` が次の VM にはなく、起動 ID も異なることを検査する。

さらに、偽の成功出力に対する終了17の保持、改変・重複・別の鍵の結果の拒否、`/tera` 起動後のホスト期限切れと VM プロセス強制終了、その PID と一時領域の回収を確認する。非対応のアーキテクチャは模擬し、許可できない `/proc` 読み取りの要求は実際の VM で拒否させる。
