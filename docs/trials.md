# M7 — 同じ初期状態から3つの模擬タスクを試す

`terra trials BASE REPORT_DIR` は、[M6 の保存テスト](replay.md)と静的リンク版 BusyBox だけを使う。破棄できるオフラインの Linux arm64 VM で、信頼できるプログラムを root で実行する。未信頼コードの隔離や任意のエージェントの実行には使えない。

## 実行例

Apple Silicon Mac では `python3 tests/vm.py trials` を使う。ゲストで `sh /tests/trials.sh /terra /bin/busybox` を実行すると、[統合テスト](../tests/trials.sh)が cgroup v2 の `cpu`・`memory`・`pids` を有効にし、実行中の制限、結果と後片付けを検査する。次はコントローラーが有効なゲストで個別に試す例。`terra trials` 自体は親の設定を変更しない。

```sh
set -eu
d=$(mktemp -d)
cp -a /replay "$d/base"
chmod u+w "$d/base/bin"
cp /bin/busybox "$d/base/bin/busybox"
/terra trials "$d/base" "$d/reports"
cat "$d/reports/failure.json"
cat "$d/reports/review/data/value"
cat "$d/base/data/value"
```

`BASE` は未実行の初期ツリー、`REPORT_DIR` はその外に新しく作るディレクトリ。信頼できる既存の親を使い、実行中はどちらも変更しない。[分岐の条件](branches.md)に加え、Landlock などのアクセス制限が必要。各試行は同じ `BASE` から独立した OverlayFS を作り、順に実行して破棄する。保存時は分岐内だけで `/data` の所有者を UID 0、モードを `0700` にし、比較前に戻す。

## 判定とレビュー

|レポート|処理|`outcome`|終了値|期限|
|---|---|---|---:|---:|
|`success.json`|通常の保存|`success`|0|5 秒|
|`failure.json`|一時ファイルへの2回目の書き込みで `ENOSPC`|`test_failed`|28|5 秒|
|`timeout.json`|`/bin/busybox sleep 30` を期限で停止|`timeout`|124|1 秒|

- 全実行で CPU は 100 ms 当たり 50 ms、メモリは 64 MiB、PID 数は 8 が上限。通信は許可しない。保存と再生には `/bin`・`/lib` の読み取りと実行、`/data` の読み書きを許可する。待機には `/bin` の読み取りと実行だけを許可する。
- JSON の `config` は要求、`verification` は `exec` 直前の検査結果。監督側で `/proc`・cgroup・期限を確認する。期限は `clone3` 直前から起算し、起動前の検査に費やした時間を含む。監査の完了を待つ間に予算を使い切ったときはアプリに起動許可を与えず、実行直前にも子が同じ期限を確認する。子は Landlock が受理した対象と権限を記録し、実効権限を含む全 Capability 集合を空にした後に、実行ファイルのアクセス権、許可ディレクトリの読み取り、書き込み先での無名一時ファイルへの書き込み、ルート一覧と TCP 接続の拒否を検査してから親に報告する。親も `/proc/PID/status` で5つの Capability 集合が空であることを照合する。実行権限の検査だけでは実行形式の正しさは分からないので、続く実際の起動結果も確認する。`checks` に項目ごとの要求値・観測値・参照先を残す。監査記録がない場合や `verified` が `true` でない場合は成功としない。`code` は実行結果、`elapsed_ms` は呼び出しから復帰までの実測時間、`diff` は初期ツリーと比較した変更一覧。`trace` はレポートディレクトリからの相対パスで、M6 の対象外の待機は `null`。
- 保存失敗は別の新品の分岐で同じ制限をかけて再生する。`failure.json` の `replay` にその実行結果も残す。`matched: true` は初期状態、イベント、終了値、出力ハッシュが M6 の比較範囲で一致したことを示す。保存失敗時は `data/attempt` だけが増え、`data/value` は変わらない。
- 全件が表の期待どおりなら CLI は 0 を返す。`review/data/value` に取り出すのは成功時の通常ファイルの内容だけ。試行記録の `data/attempt` は含めず、元には反映しない。

中断（HUP・INT・QUIT・TERM）時は実行中の子の終了または期限まで待って回収し、後続の試行を打ち切る。異常時は非ゼロで終了し、回収できた場合は未完成のレポートを削除する。子の終了を確認できないときは `.work` を破棄せず、元の中断理由と回収失敗を併記する。強制終了（KILL）や破棄失敗で `.work` が残った場合はマウントを確認し、`terra branch discard REPORT_DIR/.work` で破棄する。マウントが残ったまま再帰削除しない。
