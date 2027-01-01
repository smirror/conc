# terrarium の使い方

[概要と最初のビルド](../README.md) · [検証コマンド](testing.md) · [実装済みの範囲](milestones.md) · [開発状況](../ROADMAP.md)

`terra` は Linux 用の実行コマンド。macOS でも実行計画の表示と既存レポートの比較はできる。アプリを実行するときは、信頼済みの入力と破棄可能な Linux VM を使う。

## 最初の実験

1. [容量不足を比較する](runtime.md#容量不足を比較する) — BusyBox と [サンプル設定](../examples/scratch.json) で、同じファイルのコピーを成功・失敗させる。
2. [ファイル差分を検査する](scenarios.md#m15--障害後のファイル差分を検査する) — 変更してよいパスを列挙し、余分な変更や欠落を検出する。
3. [実行前後のレポートを比較する](scenarios.md#m16--実行前後のレポートを比較する) — 同じ条件で新たに失敗した試行を調べる。

## 何を試したいかで選ぶ

| やりたいこと | 使う機能 | 必要なもの・制約 |
|---|---|---|
| 起動前に条件を確認する | [plan / explain](runtime.md#資源制限と障害の設定) | 実行計画だけ。起動や制約の適用はしない |
| 実際に適用された制限を調べる | [verify / run --audit](runtime.md#制限が有効か確かめる) | 既存プロセスからは確かめられない設定もある |
| 入力を保護し出力先だけ書き込み可にする | [access と rootless](access.md) | Landlock、マウント、ファイル権限の条件あり |
| 障害に対する実際の挙動を見る | [Python / Node.js / Rust](apps.md) | 容量不足、切断、スレッド作成失敗を別々に試す |
| ケースの形式と内容だけを調べる | [scenario check](scenarios.md#実行前の検査m18) | macOS / Linux。権限・実行環境は検査しない |
| ケースを繰り返し実行する | [scenario test / diff](scenarios.md) | JSON のケース定義、OverlayFS、変更されないベース |
| 環境差とアプリの回帰を区別する | [名前付き比較と監査](scenarios.md#実効制約とアプリの失敗を区別するm20) | `audit: true` で取得した比較可能なレポート |
| 同じ初期入力かを照合する | [実行条件の比較](scenarios.md#判定の再検査と実行条件m201m21) | 旧版は識別情報なし |
| 強制終了やメモリ不足を再現する | [障害と観測](scenarios.md#メモリ不足と強制終了m22) | 専用 cgroup を用意した使い捨て VM |
| VM 全体を途中分岐する | [SQLite](sqlite.md) / [計測](vm-bench.md) / [障害比較](vm-faults.md) | 信頼済みの行指向ゲスト、QEMU 11、読み取り専用 ISO |
| 通信を記録して再生する | [wire](wire.md) | 内蔵の HTTP・DNS・TCP クライアントのみ |
| 同じ Git コミットから修正を試す | [Git 試行](git-trials.md) | 固定した C の課題とローカルモデル、同じ VM 保存点 |
| AI の試行をモデルなしで確認する | [trials](trials.md) | 保存成功・失敗・期限超過の固定3試行 |
| 実モデルから修正案を得る | [ローカルエージェント](agents.md) | Apple Silicon、ローカルモデル。編集範囲は Go の算術式 |
| 静的実行ファイルを VM に渡す | [隔離の手順・脅威モデル](isolation.md) | Apple Silicon と Linux/arm64 の実行ファイル |
| OCI Bundle を起動する | [操作と制約](oci.md) / [適合試験](oci-tests.md) | `create`・`start`・`state`・`kill`・`delete` の限定実装 |

## 「同じ状態から試す」の違い

| 再利用するもの | 操作 | 保持しないもの・注意点 |
|---|---|---|
| 初期ファイルツリー | [branch create / diff / discard](branches.md) | 実行中のメモリは複製しない。ベースは作業中に変更しない |
| 保存処理の時刻・乱数・書き込み障害 | [record / inject / replay](replay.md) | `/bin/save` 専用。任意のアプリの実行履歴ではない |
| ファイルを開いて読んだ結果 | [stream record / replay](stream.md) | `/bin/count` 専用。記録に入力のバイト列が含まれる |
| 停止をまたいで復元する集計表とファイル | [checkpoint save / restore](checkpoint.md#永続チェックポイントm25) | 状態を明示的に書き出せる協調型アプリ専用 |
| 処理途中のメモリとファイル | [checkpoint](checkpoint.md) | 協調する単一スレッドのアプリが対象。保持プロセスが失われると復元できない |

レポート、トレース、差分には引数、パス、標準出力や入力データが含まれることがある。共有前に内容を確認する。ハッシュの照合は作成者の身元を保証しない。
