# シナリオの実行と結果の比較（M8・M15〜M16・M18〜M24）

初めての実行には [BusyBox で容量不足を比較する例](runtime.md#容量不足を比較する) を使う。以下は保存アプリの記録・再生も含む例。比較だけなら [実行前後のレポートを比較する](#m16--実行前後のレポートを比較する) へ。

## 実行前の検査（M18）

```sh
tera scenario check examples/scratch.json
```

macOS / Linux 共通。`test` と同じ形式・値・組み合わせの検査を行い、成功なら終了0で `trials` と `parallel` を表示する。形式違反は終了2。`cases[1]` は2番目のケースを指す。ファイルを作らず、実行ファイル・権限・カーネル・マウントの可否は検査しない（`runtime_checked: false`）。

## ケースを定義して実行する

信頼済みの変更されない `BASE` と、外部の新しいレポート先を破棄可能な Linux VM に用意する。[分岐](branches.md)と同じ OverlayFS の要件がある。

```sh
tera scenario test BASE suite.json REPORT
tera scenario diff REPORT 0001 0002
tera scenario replay BASE REPORT 0002 REPLAY_REPORT
```

`tests/scenario.sh` と同じ保存アプリを使う最小例。`count` はケース一覧の反復回数、`parallel` は一度に起動する最大件数。ID は開始順でなく定義順で、反復ごとに `0001` からの連番を続ける。

```json
{
  "count": 2, "parallel": 2,
  "cases": [
    {"command":["/bin/save"],"config":{"timeout_ms":3000,"limits":{"pids":8}},
     "record":{"seconds":1700000000,"byte":42},"expect":{"exit":0,"fired_count":0}},
    {"command":["/bin/save"],"config":{"timeout_ms":3000,"limits":{"pids":8}},
     "record":{"seconds":1700000000,"byte":42},
     "fault":{"target":"/data/value.tmp","nth_write":2,"fault":"ENOSPC","count":1},
     "expect":{"exit":28,"fired_count":1,"changes":[{"path":"data/attempt","kind":"added"}]}}
  ]
}
```

- 一般コマンドは `{"command":["/bin/busybox","echo","ok"],"config":{"timeout_ms":500},"expect":{"exit":0,"stdout":"ok\n"}}` のように指定する。シェル展開はしない。`config` は `run` と同じで、期限は必須。`stdout` は任意の完全一致。125〜127 は起動エラー用に予約。通常のコマンドには `record` を付けない。
- `record` と `fault` は [保存アダプター](replay.md) の対象専用。`expect.exit` はアプリの値、`fired_count` は実発火回数で、規則が発火しない対照も指定できる。`diff` は結果と差分パス・変更ファイルのハッシュなどを比較する。`replay` は記録済み ID のみ対象とし、記録のダイジェスト、イベント、初期・終了状態を照合する。ダイジェストは署名ではない。レポートは信頼できる場所で保持する。
- 合計 1〜256 試行、並列度 1〜16。`summary.json` に単調時計での開始終了時刻と成否、各 ID に設定、標準出力・エラー、`result.json`、記録時は `trace.json` を残す。`test` と `replay` は期待一致なら 0、不一致なら 1。不正な設定は起動前に拒否。障害や割り込み時も実行中のバッチを回収し、診断用の部分ログは残す。出力容量に余裕のある VM を使い、未信頼のプログラム・入力は与えない。

## M15 — 障害後のファイル差分を検査する

上の ENOSPC ケースでは、書き込みに失敗して終了28を返すだけでなく、`data/attempt` だけが追加されることを要求する。`data/value` を上書きしたり、`data/value.tmp` が残ったりすると不合格になる。保存した ID の `replay` でも同じ条件を適用する。

- `expect.changes` を省略すると差分は記録のみ。`[]` は分岐終了時に差分なしを要求する。リストを指定すると、`tera branch diff` の全項目（ディレクトリを含む）が順不同で一致する必要がある。一時的な変更や時刻だけの変更、マウント解除後に残らない tmpfs 内の変更は対象外。
- `path` は分岐ルートからの相対パス。絶対パス、空の要素、`.`、`..`、重複は起動前に拒否する。`kind` は `added`、`modified`、`deleted` のいずれか。作成・変更された通常ファイルの内容も照合するには `sha256` に小文字の16進64桁を指定する。リンク先をたどってハッシュを計算することはない。
- 不一致は `result.json` の `change_mismatches` にパス・判定項目・期待値・観測値を残し、試行と全体の `matched` が `false`、コマンドの終了値が1になる。差分の欠落と余分な変更は、それぞれ観測値または期待値が `null` になる。不正な指定は終了2。

検証: `python3 tests/vm.py scenario`。正常、障害、同じ・異なる結果、記録改変、期待外れ、不正設定、分岐破棄と元ファイルの保持を確認する。

## M16 — 実行前後のレポートを比較する

`diff` は同じ実行の中で2試行を見る。`compare` は2回の `test` が作ったレポート全体を名前と反復番号、または無名なら試行IDで対応付ける。たとえば、コードを変更する前後の rootfs で同じシナリオを試す。

```sh
# Linux VM 内。期待外れ（終了1）でも完了したレポートは比較できる。
tera scenario test BASE_V1 suite.json before
tera scenario test BASE_V2 suite.json after
# 完成した2ディレクトリを持ち帰れば、ここだけ macOS で実行してもよい。
tera scenario compare before after
```

`compare` はレポートを読むだけで、アプリの起動、外部への問い合わせ、root 権限は不要。時間と一覧の並び順は無視する。対応する `case.json` が異なるときは `case_changed` とし、設定変更をアプリの回帰と混同しない。無名のケースでは定義順でIDが付くため、並べ替えに注意する。

| 終了値 | 意味 |
|---|---|
| 0 | `equal: true`。比較対象はすべて一致。両方で同じテストが失敗している場合も含む。 |
| 1 | 差異あり。`differences` に `id` と `kind` を出力する。期待一致から不一致は `regression`、逆は `fixed`、合否が同じで結果が異なると `changed`。ほかに `case_changed`、`added`、`removed`。改善でも終了1。 |
| 2 | 読み込み不可、概要と結果の不整合、記録や標準出力・エラーのハッシュ不一致など。標準エラーに原因を出し、比較結果は出さない。 |

### ケース名で比較する（M19）

各ケースの `command` と同じ階層に `"name":"copy-small"` のような名前を指定すると、並べ替えても同じ名前・同じ反復番号どうしを比較できる。名前は完全一致。全件指定または全件省略とし、空文字列・前後の空白・制御文字・重複は禁止。名前をファイルパスに使わない。名前の変更は削除と追加になる。

`summary.json` は `format_version: 3`（M19〜M20 は 2）と1反復の件数 `case_count` を保存する。4桁の連番を `case_count` 件ずつ区切り、反復を1から数える。反復間のケース定義が違えば拒否する。名前付きの差分には `name`、`repetition`、`before_id`、`after_id` が付く。`diff` と `replay` には引き続き4桁の ID を渡す。

版なしの既存レポートは旧版として、新しい無名レポートと連番で比較できる。未知の版、重複や混在、名前付きと無名の比較は終了2。両側で名前を付け直してから基準レポートを取り直す。

### 実効制約とアプリの失敗を区別する（M20）

[サンプル](../examples/scratch.json) のように、ケースごとに `"audit":true` を指定する。省略時は従来どおり監査しない。指定時は [run --audit](runtime.md#制限が有効か確かめる) で子を起動直前に止め、要求した制約を検査する。監査結果が `different` または `unknown` ならアプリを起動しない。試行の `matched` は `false`、完了した `test` は終了1。監査ファイルを作れない場合は不完全な実行として失敗し、比較に使える概要を残さない。

- `audit.json` にホスト PID、各項目の要求・観測値、判定、根拠となるパスやエラーを保存する。`summary.json` の `audit_sha256` で照合する。PID や参照先が違うだけで差分にならないよう、`result.json` には `audit.outcome` と項目別の `audit.checks` を記録する。起動拒否時の監督プロセスの標準エラーはダイジェストを検査するが、実行間比較には使わない。
- 指定した上限だけを観測する。例えば `config.limits.memory_bytes` が 64 MiB でも、親 cgroup が 32 MiB なら `memory.max` は `different`。`compare` では前後の値を `checks` に示し、`environment_changed` として扱う。読み取り権限の確認に失敗するなど、どちらかの監査が確認不能で内容が異なる場合は `audit_unknown`。いずれもアプリの回帰数には含めない。
- `record`・`replay` は [保存操作の監査](#記録再生時の監査m23) に対応する。`service` の監査には `access` が必要で、遅延・DNS は未対応。これらの組み合わせは事前検査で拒否する。監査は実行中の状態を保証しない。

`python3 -B tests/vm.py audit` で、親の上限だけを変えた実験、権限不足、実際のアプリ失敗、期限超過と割り込み後の回収を検証する。

### 判定の再検査と実行条件（M20.1・M21）

比較時は概要と結果の `matched` が一致していても、終了値、標準出力の期待値、ファイル検査、記録時の発火回数とアプリ終了値を照合する。通常の試行でも、`contents` に記載できるのは `changes` の追加・変更パスのハッシュまたはリンク先だけで、削除したパスの内容は残せない。ディレクトリなどはハッシュを持たない。障害規則 `rule.json` は `fault` があるときだけ必要で、監査拒否時も設定と照合する。

記録済みの試行は比較・再生ともに `record.seconds` と `record.byte` がすべての時刻・乱数イベントに一致し、障害設定もトレースと一致することを要求する。対象は `fixtures/replay/save.c` の記録形式に限る。比較と再生前の検査では、時刻・乱数の順序、対象ごとの書き込み長、再試行を含む発火位置と回数上限、結果（Linux の ENOSPC は −28、EIO は −5、短い書き込みは 1）を照合する。短い書き込みの直後は残りの長さで再試行し、残り 1 バイトには短い書き込みを注入しない。さらに、初期ファイルの有無、保存前後のハッシュ、変更種別と `contents` を照合する。

`save.c` がどこまで進んだかによって、残り得るファイルは異なる。`attempt` の書き込み失敗時は `value.tmp` をまだ作っていない。`value.tmp` の書き込み失敗時は削除を試みるため、削除にも失敗した場合に限り書き込み済みの部分が残り得る。全量を書いた後の close・rename 失敗なら全量が残る。成功時のみ `value` を置き換える。記録対象外の書き込みは長さを断定せず、残り得る内容のハッシュと照合する。監査付きのケースでは拒否時を含めて、期限・制限・権限などの要求値と検査項目が設定に対応するかも確認する。矛盾は終了2。`expect.changes` は起動前の監査で拒否された場合も順不同。コマンド引数やイベント順は変えない。

形式3の各試行の `origin` は OS・カーネル・アーキテクチャ、`tera` の版と実行ファイルの SHA-256、アプリ本体と初期ツリーの SHA-256 を記録する。変更されない信頼済みベースを使う。開始前にファイルを読むため、大きなツリーは準備に時間がかかる。

- `application`：絶対パスで指定した通常ファイル本体のバイト列。リンクはたどらず、対象を特定できない場合は `application_unknown`。シェルを指定した場合はシェル本体であり、スクリプトは入力側。
- `inputs`：実行ファイル本体以外の相対パス、種別・モード、通常ファイルの内容、リンクの参照先表記。時刻、所有者、拡張属性、外部入力は含めない。全環境の同一性を保証しない。
- `runtime` と `platform`：`tera` 自体と実行環境の違い。旧形式では `unknown` とし、由来の確認済み扱いにはしない。

`compare` はこれらを `provenance` に項目名と試行IDで表示し、ファイルの中身は出さない。識別できた差は通常比較の終了1に含めるが、旧版の情報欠落だけでは従来の結果判定を変えない。`--regressions-only` は従来どおり期待値の合否で判定する。**入力が異なる結果を CI で採用したくない場合**は次のようにする。

```sh
tera scenario compare --regressions-only --same-inputs before after
```

この場合、アプリだけの変更は許容し、入力・環境・ランタイムの変更や識別情報の欠落は終了2とする。変更内容はオプションなしで調べる。

### メモリ不足と強制終了（M22）

[実行例](../examples/termination.json) は同じ `/load` を通常・メモリ不足・強制終了・期限超過の4条件で試す。`python3 -B tests/vm.py termination` で [負荷処理](../tests/termination.sh) を含めてオフライン VM 内で実行できる。ホストや共有 cgroup では実行しない。

- `"termination":{"kind":"oom"}`：`config.limits.memory_bytes` が必須。負荷を発生させるのはアプリ側。専用 cgroup の `memory.events.local` の `oom_kill` 増加とシグナル9の両方を要求する。
- `"termination":{"kind":"kill","after_ms":100}`：監督ループ開始後に、専用 pidfd を通じて当該試行の PID 1 にだけ SIGKILL を送る。指定値は正で `timeout_ms` 未満とする。期限は初期化・監査も含み、先に切れた場合は注入成功にしない。
- どちらも `expect.exit: 137` の通常コマンド専用。自発的な終了137だけでは不合格。`observation.json` と `result.json` の `termination` に `signal`、`injected`、`timed_out`、`oom_kill` を残す。カウンター不明は `null` で、OOM を立証できないときは正常な試行として扱わない。期限超過は終了124を優先し、それ以外のシグナル終了は128＋シグナル番号と照合する。期待した障害が起きなかった試行は不合格だが、観測と終了値が矛盾するレポートは比較自体を終了2で拒否する。

### 記録・再生時の監査（M23）

`/bin/save` のケースに `"audit":true` を付けると、記録と再生の両方で別々の `audit.json` を作る。`access` を使う場合は `/bin` と `/lib` の実行、`/data` の読み書きを許可する。`scenario replay` には完了した元レポート一式が必要。元の記録と監査を照合した後、復元先でも起動直前に制約を確認する。整合性の検査は署名による真正性の保証ではないため、信頼できるレポートのみを使用する。不一致・確認不能なら起動せず、成功した記録として扱わない。単独の `record` と `replay` では `--config FILE` の直後、トレースパスの前に `--audit NEW_FILE` を置く。

### 実行中の測定（M24）

通常コマンドに `"monitor":true` を付けると、監督ループで約20 ms ごとに最大512点を `samples.json` に保存する。`elapsed_us` は監督開始からの相対時刻。上限到達後に観測を打ち切ると `truncated` が真になる。短時間実行は0〜1点のこともある。起動前に監査が拒否された場合は測定しない。`record` との併用は非対応。

| 項目 | 観測対象 |
|---|---|
| `cpu_usage_us` | 専用 cgroup の `cpu.stat` の `usage_usec`（累積 CPU 時間） |
| `memory_bytes` | 専用 cgroup の `memory.current`（観測時点のメモリ使用量） |
| `rchar_bytes` / `wchar_bytes` | PID 1 の `/proc/PID/io` の `rchar` / `wchar`（論理入出力。物理ディスク転送量ではない） |

専用 cgroup がない場合や取得できない項目は `null`。CPU とメモリも見る場合は `limits.memory_bytes` を設定し、親に必要なコントローラーを用意する。測定差は機能の回帰に含めず、比較時は概要の `samples_sha256` を照合する。`python3 -B tests/vm.py monitor` で低負荷・CPU負荷・ファイルコピーを比較する。

### CI で新しい回帰だけを検出する

```sh
tera scenario compare --regressions-only before after
```

同じ試行に対応し条件も一致するとき、期待を満たしていた試行が失敗に変わったら終了1、それ以外は0。`regressions` はその件数を示す。修正、合否に影響しない出力の変化、既知の失敗の継続では失敗扱いにせず、差分は通常どおり JSON に残す。`equal: false` でも終了0になる場合がある。試行の追加・削除や設定変更は同じ基準で判定できないため終了2とし、比較結果は出さない。変更内容はオプションなしで確認する。不完全なレポート、監査結果の異なる環境、必須の監査が不一致・確認不能だった試行も終了2になる。両側で同じ監査に失敗している場合も合格にしない。

結果の違いは `fields`、ファイル差分や内容が変わったパスは `paths` で確認する。内容そのものは表示しない。比較対象は保存された結果であり、両実行で変更のなかった元ツリー全体の一致を示すものではない。`replay` 単体の出力先ではなく `summary.json` を含むレポート一式を渡す。チェックサムは署名ではないので信頼済みで、比較中に変更されないものを使う。
