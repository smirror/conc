# 開発ロードマップ

[初めて使う](README.md) · [目的別ガイド](docs/README.md) · [工程ごとの検証範囲](docs/milestones.md) · [テスト手順](docs/testing.md)

## M17〜M20：シナリオを継続して比較する

M16 までのレポート比較では、試行の並べ替えと条件変更を区別できず、要求した制約が実際に適用されたかも別途調べる必要があった。この版では、実行前・起動直前・実行後に確認する内容を分けている。

| 工程 | この版の変更 | 確認方法 |
|---|---|---|
| M17 | [CI](.github/workflows/rust.yml) を依存定義・テスト・ガイドの変更にも対応させ、自動修正の push を廃止 | [ローカル検査](docs/testing.md) と GitHub Actions の対象イベント・実行結果を別々に確認 |
| M18 | [scenario check](docs/scenarios.md#実行前の検査m18) でケース定義と期待値を事前検査 | `cargo test --locked`。Linux 固有の環境判定は含めない |
| M19 | [ケース名と反復番号](docs/scenarios.md#ケース名で比較するm19) で比較。版なしの旧レポートは従来の連番で読む | `python3 -B tests/vm.py scenario` |
| M20 | [監査付き試行](docs/scenarios.md#実効制約とアプリの失敗を区別するm20) で実効上限・権限とアプリの結果を分離 | `python3 -B tests/vm.py audit` |

## 既存のシナリオから移行する場合

1. `tera scenario check SUITE.json` で形式を確認する。既存の無名ケースは変更せずに使える。
2. 並べ替えが必要なら全ケースに一意の `name` を指定する。制約の実測が必要なケースには `audit: true` を付ける。例は [scratch.json](examples/scratch.json) を参照。
3. 名前や監査条件を変更した場合は、変更前と変更後のアプリに同じ新しい定義を適用して両方のレポートを取り直す。古いレポートの番号を名前に読み替えない。
4. `tera scenario compare --regressions-only BEFORE AFTER` で判定する。終了2なら通常の `compare` と `audit.json` を確認し、比較条件の違い・監査失敗・成果物の欠損を切り分ける。

## 残る制約

- 名前を付けてもアプリや元ツリー全体の同一性を保証するわけではない。入力の由来は実行者が記録する。
- 監査は起動直前の検査であり、実行中の上限変更の追跡、記録・再生との併用、遅延や DNS の監査は対象外。
- 汎用のマルチスレッド再生、VM 再起動をまたぐメモリ復元、OCI 全仕様への適合、未信頼コードに対する隔離保証は別途設計が必要。
