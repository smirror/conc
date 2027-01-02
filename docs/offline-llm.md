# M53 — 使い捨て VM で小型モデルの推論を検証する

既知の合成要求を専用サーバーに 1 回送り、実際の CPU 推論から停止・回収までを[管理実行](managed.md)で検証する。任意のモデルやサーバーを持ち込む手順ではない。

## ホストでの準備

Apple Silicon の macOS、Virtualization.framework、信頼済みの Linux arm64 カーネル（既定は Docker Desktop 同梱）、Python 3.11 以降、`curl`、`clang`、`swiftc`、`codesign`、ISO 作成対応の `tar`、Rust（Cargo、`rustc`、`rust-lld`、`aarch64-unknown-linux-musl` ターゲット）を用意する。

**重みは試行前に利用者が手動で取得する。** 次の固定 URL から元のファイル名で保存し、バイト数と SHA-256 を照合する。自動取得や別モデルへの切り替えはない。

| karpathy/tinyllamas | バイト数 | SHA-256 |
|---|---:|---|
| [stories15M.bin](https://huggingface.co/karpathy/tinyllamas/resolve/0bd21da7698eaf29a0d7de3992de8a46ef624add/stories15M.bin) | 60816028 | `cd590644d963867a2b6e5a1107f51fad663c41d79c149fbecbbb1f95fa81f49a` |
| [stories42M.bin](https://huggingface.co/karpathy/tinyllamas/resolve/0bd21da7698eaf29a0d7de3992de8a46ef624add/stories42M.bin) | 167020572 | `9f65a1000e17d0bc167dd6332e0ce5119a0222a3d920cead5bce413bfab2ee7b` |

[同じ版のモデルカード](https://huggingface.co/karpathy/tinyllamas/raw/0bd21da7698eaf29a0d7de3992de8a46ef624add/README.md)（SHA-256 `f5d36081d79fc18b2b8ee80fbf05f307c30ea8d6f3ce605c3f393be29f7d8863`）の宣言は MIT。重み専用の別のライセンスファイルは確認していない。ハッシュで確認できるのは同一性であり、学習データの来歴や権利までは保証しない。

オフラインなのはゲスト。起動前にホストの [build.py](../tests/inference/build.py) が次のビルド入力を取得・照合し、静的なゲスト用実行ファイルを作る。[vm.py](../tests/vm.py) も固定版の BusyBox を取得・照合する。Cargo 依存関係の取得が必要な場合もある。

| ビルド入力（固定 URL） | SHA-256 |
|---|---|
| [karpathy/llama2.c A：run.c](https://raw.githubusercontent.com/karpathy/llama2.c/38c58ac336544ba08a814dea89135b0d07fd7450/run.c) | `a634dd9f3396d44ce2e2f36473f9fc807f38666cce035a2c8c43456266ad1664` |
| [karpathy/llama2.c B：run.c](https://raw.githubusercontent.com/karpathy/llama2.c/2fbf7059aab6f7e44047da1ff5c0ba53057a248e/run.c) | `9c4f2d5c6ae01b71726d1cc37530d71e60bff0ec7cc012565f16a43c1ca658bd` |
| MIT 通知（[A](https://raw.githubusercontent.com/karpathy/llama2.c/38c58ac336544ba08a814dea89135b0d07fd7450/LICENSE)・[B](https://raw.githubusercontent.com/karpathy/llama2.c/2fbf7059aab6f7e44047da1ff5c0ba53057a248e/LICENSE)） | `e87b912002f04cdfa837eaf7f70548ab79b9cb62a285495edf575f3da875aec4` |
| [Alpine musl-dev](https://dl-cdn.alpinelinux.org/alpine/v3.22/main/aarch64/musl-dev-1.2.5-r14.apk) | `05893b5ee0b24b77997a8e57e653d3215b3c466d2fda77dc4f7240dd0b102015` |
| [Alpine busybox-static](https://dl-cdn.alpinelinux.org/alpine/v3.22/main/aarch64/busybox-static-1.37.0-r24.apk) | `109b73f1c6cddcc7b4f16daf95fa2c2b907c80fe19287978a30f84c5efdc336c` |

取得元と内容を信頼できるかは利用者が判断する。重み・実行物・イメージを再配布する場合は、利用者の責任で各配布条件を確認し、上流の著作権表示・許諾文（同梱する llama2.c の MIT 通知、静的リンクする musl の通知など）を保持し、必要なソース提供等を行う。

## 実行

`models` に照合済みの通常ファイル 2 件を置いた信頼済みディレクトリの正規化済み絶対パスを設定する。途中のディレクトリも含めシンボリックリンクは使わない。ホストが低負荷のときにリポジトリ直下で単独実行する。

```sh
python3 -B tests/vm.py llm --llm-models "$models"
```

呼び出すたびに外部 NIC のない新しい専用 VM を起動し、その中で各ケースを直列に実行する。準備・隔離・起動に失敗してもホストで推論したり制約を緩めたりしない。上流ローダーはヘッダーの寸法を信用するため、ホストでの格納時とゲストでの起動前に重みのサイズと SHA-256 を再検査する。

[tests/llm.sh](../tests/llm.sh) がゲスト内で初回設定を行う。読み取り専用の重みと専用サーバーをベースに置き、`TERA_MANAGED` の `programs` に `infer` を登録する。次はスクリプトがゲスト内で行う操作で、`report` は保存先直下の新しい名前を含むパス。ホストで別途実行しない。

```sh
/terra run --scenario offline-llm --report "$report" -- infer
```

引数なし、1 プロセス、CPU 1 個相当、メモリ 384 MiB、全体 9 秒。書き込みは `/out` 配下だけ。外部・ループバックとも無効で、TCP サービスは設定しない。検証側の `test_client` は専用の標準入出力でやり取りし、対象の通信には数えない。原記録はゲストの非公開 tmpfs に留め、公開しない。

## 判定と限界

- **推論**：[infer.c](../tests/inference/infer.c) は固定入力から `forward` を 4 回実行する。各回でロジットの有限性を確認し、後半 3 回は最大値の ID を選び、うち最初の 2 件を次の入力に使う。トークナイザー、文字列変換、GPU は使わない。
- **応答**：準備（1 秒）、要求、語彙範囲内の ID 3 件の形式検査（5 秒）、待機（80 ms 以上）、停止要求、停止確認（1 秒）と終了 0 を区別する。応答形式だけでは計算の実施や正解を証明できない。既知の実装を前提とし、生成品質や未知の実装の信頼性は評価しない。
- **制約・観測・検査**：起動監査の名前空間分離・TCP 拒否と、`terra behavior` の実行・重みの読み取り・終了、CPU・メモリ、通信イベントの有無を別々に確認する。`model_open_observed` は対象が重みのパスを読み取り用に開いたことを示し、読み取った量は表さない。定期標本は瞬間的な変化を見逃し得る。`memory_peak_bytes` は cgroup に計上されたピークであり、別のグループで事前に置いたファイルのページが全て計上されるとは限らない。未観測は不在の証明ではない。`policy` は選択した検査の結果、`complete` は記録の完結で、推論の正しさや回収成功を意味しない。
- **起動拒否**：同じ大きさの別内容を対照として、重みのダイジェストが一致しない場合にレポート準備中に終了 125 で停止し、推論が始まらないことも確認する。
- **中断**：42M で初回の計算後に出る `INFER` を確認し、応答が揃う前に管理プロセスへ TERM を送る。期待するのは `ERROR`、`interrupted:true`、`complete:false`。観測のタイミングを逃した場合は中断確認に数えない。
- **失敗と回収**：期限超過、応答不正、停止未確認は成功扱いにしない。対象プロセス、マウント、分岐、cgroup の残留がないことを確認してから、同じ 42M で最初から再実行する。途中状態の復元ではない。`recovery_required` や回収の不確かさがあれば再試行や名前だけでの削除をせず、[回収手順](managed.md#回収失敗の扱い)に従い、確認できなければ VM ごと破棄する。
- **比較**：`terra scenario compare --behavior` で A・15M を基準に、同条件の再実行は `same`、A・42M の再実行は `environment_changed` の `model` のみ、B・15M は `application` のみを期待する。比較コマンドは予測内容や処理時間の一致、差の原因まで判定するものではない。別途、ゲストだけで同条件の応答一致を確認し、モデル変更時も内容を出さず一致・不一致だけを表示する。

`--with-srt` はこのシナリオと併用できない。現行 Linux 構成では [SRT の事前確認](managed.md#通信と-srt)も非対応で、SRT による制約適用の証拠にはならない。任意の対話入力、外部 API、常駐サービス、敵対的な入力や攻撃への耐性は検証対象外。
