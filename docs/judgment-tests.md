# 記録再生・分岐・保存の判定テスト

次の6モジュールは Linux 専用。Linux で `cargo test --locked --bin terra` を実行すると、特権や外部通信を使わずに右列の判定を確認できる。実際の隔離・記録再生・回収は[VM の結合試験](testing.md)で確認する。

| モジュール | 既存の結合試験と確認内容 | 単体試験で切り分ける境界 |
|---|---|---|
| [replay](../src/replay.rs) | [replay.sh](../tests/replay.sh)：保存時の障害注入と再生、ハッシュ照合 | ファイル不在とキー欠落、要求の順序・書込サイズ、未知の要求 |
| [stream](../src/stream.rs) | [stream.sh](../tests/stream.sh)：実ファイルの読み取り、位置指定・分散読み取りの再生 | errno・EOF・短い読み取り、版とオフセット、分散領域の個別長と合計 |
| [wire](../src/wire.rs) | [wire.sh](../tests/wire.sh)：ループバック停止後の再生、要求の改変・順序違い | HTTP 本文のバイト数と UTF-8、DNS・バイナリ応答の過不足 |
| [branch](../src/branch.rs) | [branches.sh](../tests/branches.sh)：並行分岐、差分、リンクをたどらない破棄 | mountinfo の似たパス名、別のマウント元、入れ子・重複 |
| [checkpoint](../src/checkpoint.rs) | [checkpoint.sh](../tests/checkpoint.sh)：実プロセスの停止・復元と失敗時の回収 | 制御メッセージの途中切断、受信済みデータと期限切れの優先順位 |
| [trials](../src/trials.rs) | [trials.sh](../tests/trials.sh)：成功・失敗・時間切れの報告と割り込み時の回収 | 監査結果の型、期待終了値、時間切れ判定の直前と境界値 |
