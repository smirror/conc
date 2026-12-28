# M12 — ローカルのコーディングエージェントを比較する

`tools/agent_trials.py` は、実際のローカルモデルを呼び出し、失敗したテストと現在のコードを読んで編集・再試験する、小さな専用エージェント。M7 の保存処理の模擬試行とは別の入口。対象は [送料計算の Go 関数](../fixtures/agent/price.go) の修正で、任意のリポジトリを書き換える機能ではない。

## 実行

[使い捨て VM](isolation.md) と同じ Apple Silicon の前提に加え、Python 3.11 以降、Go、llama.cpp の `llama-completion`（検証版 build 12977）を使う。`--download` はホスト側で Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF の固定リビジョンから約491 MBの Q4_K_M を取得し、SHA-256 を照合する。モデルは実行後に削除する。代わりに `--model /path/to/file.gguf` を指定すると取得しない。入力や修正候補は外部 API に送らない。

```sh
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --locked --target aarch64-unknown-linux-musl --bin tera
python3 -B tools/agent_trials.py --download new-report
# 独立した検証。手元のモデルを使う場合は TERA_MODEL に絶対パスを指定する。
python3 -B tests/agent_trials.py new-test-report
```

1. 元の関数と変更できない [テスト](../fixtures/agent/check.go) を Linux 向けにビルドし、初回の失敗を取得する。
2. 別々の作業ディレクトリで2件のエージェントが同じ課題を開始する。異なるシードで実際に並行推論し、テストのフィードバックを使って各3回まで試す。推論はホスト上の信頼済みローカル実行で、1回60秒・2スレッド・32トークンまで。モデルには任意のファイルやシェルを操作するツールを渡さない。編集可能なのは変数3項と演算子2個から成る Go の return 式だけ。文法制約とは独立した検証を通し、ビルドする。外部依存・CGO・コード生成スクリプトは使わない。
3. 候補の実行は毎回別のオフライン VM。`tera run --audit` が CPU 1個相当、メモリ256 MiB、最大64プロセス、2秒、実行先 `/bin`、書込先 `/out` を検証する。起動から終了までの VM 全体にも30秒の期限がある。ゲスト内のテストは非公開データへのアクセス不可、実行ディレクトリへの書き込み不可、出力先への書き込み成功も照合する。
4. `comparison.json` にシード、実測の推論時間帯、差分、各テスト結果、VM 起動 ID を残す。全5ケースに合格し、元と異なる候補から、試行数が少ない順、同数では ID 順で1件のみ `selected.go` に取り出す。元ファイルを更新しない。全件失敗は終了1で比較だけを保存する。推論結果はモデルや実行環境に依存し、成功は保証しない。
5. 通常の終了・失敗時とも専用作業領域を削除する。TERM/INT/HUP は実行中の処理が戻るまで待ち、新たな試行や採用を止める。既存の出力先、モデルの不一致、実行環境の不備は拒否する。強制終了やホスト障害での片付けは保証しない。
