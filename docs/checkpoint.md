# チェックポイント：実行中の分岐と永続化

- 同じ VM でプロセスのメモリを保持したまま分岐する場合は M11 を使う。
- VM を停止してからアプリの処理状態を読み直す場合は [M25 の保存と復元](#永続チェックポイントm25) を使う。

## M11 — 実行中の処理をメモリとファイルごと分岐する

`tera checkpoint BASE OUT -- /absolute/program [ARG ...]`

**破棄できる Linux VM で信頼できる協調型アプリだけを使う。** `tera` はアプリを1回だけ起動し、処理の途中でメモリを保持する子プロセス（keeper）とファイルのコピーを作る。元のプロセスの正常終了を待ってから、同じ地点で `a`、`b` の順に別々のプロセスを再開する。入力の再生やアプリの再起動は行わない。

これは **1回の CLI 実行内だけ** 有効なメモリ上のチェックポイント。keeper を終了すると復元できない。`snapshot/` だけからの再開、VM 再起動後の復元、任意のプロセスへの後付け、CRIU 形式での保存には対応しない。

## 使い方

Linux VM で `tera` と `rustc` を用意し、リポジトリ直下で[サンプル](../fixtures/checkpoint/counter.rs)をビルドする例。VM ハーネスでは同じプログラムを `/counter` に用意する。

```sh
set -eu
d=$(mktemp -d /tmp/tera-checkpoint-demo.XXXXXX)
trap 'rm -rf "$d"' EXIT
rustc --edition=2021 fixtures/checkpoint/counter.rs -o "$d/counter"
mkdir -p "$d/base/data"
echo 40 > "$d/base/data/count"
tera checkpoint "$d/base" "$d/out" -- "$d/counter"
for root in base out/snapshot out/original out/a out/b; do
    echo "$root: $(cat "$d/$root/data/count")"
done
```

成功すると終了コード 0 で、回収済みの PID を標準出力に JSON 1 行で返す。例：`{"keeper":121,"original":120,"restored":{"a":131,"b":141}}`。`BASE` は変えない。`OUT` に残すのは次の4つの独立したツリーだけ。

| ツリー | ファイルの時点 | 例の `data/count` |
|---|---|---:|
| `snapshot` | アプリが 40 に 1 を足して書き込み、停止した時点 | 41 |
| `original` | 元のプロセスが 100 を足して終了 | 141 |
| `a` | 1回目の復元で 10 を加算 | 51 |
| `b` | 2回目の復元で 20 を加算 | 61 |

## 実例：受注の集計途中で異なる追加注文を処理する

[集計アプリ invoice](../fixtures/apps/invoice.rs) はタブ区切りの `商品コード・数量・単価（セント）` を読み、商品別に数量と金額を集計する。返品は負の数量で表す。通常の `/invoice 履歴.tsv 追加.tsv` はチェックポイントなしで使え、全入力から集計した結果を標準出力に書く。

`--split` を使う場合は、履歴を `BASE` の外に置く。以下は `tests/vm.py checkpoint` が用意するゲスト内の例。各 `orders/*.tsv` も同じ形式のファイルを用意する。

```sh
/tera checkpoint BASE NEW_OUT -- /invoice --split /tmp/history.tsv
/invoice /tmp/history.tsv BASE/orders/a.tsv > expected.tsv
cmp expected.tsv NEW_OUT/a/invoice.tsv
```

履歴を集計した時点でファイルを閉じ、`progress` に行数だけを記録する。商品別の数量と金額はメモリだけに残る。復元後は `chroot` により履歴を読めない。元の処理と2つの分岐はそれぞれ `orders/original.tsv`、`orders/a.tsv`、`orders/b.tsv` を続けて読み、同じ計算で `invoice.tsv` に出力する。検証では全件再計算との一致、追加分だけで計算した場合の不一致、注文と返品を入れ替えたときの結果の入れ替わりを確認する。2本目の不正な注文で両方とも破棄するケースも含む。

## アプリ側の契約と仕組み

- Linux の `/proc` と `CAP_SYS_CHROOT` が必要。VM 内で root を使う。`program` は VM 側の絶対パス。初期の作業ディレクトリは `BASE` の全コピー `OUT/original`。環境変数は空、標準入力は制御ソケット専用、標準出力は `/dev/null`、標準エラーは診断用に継承する。**チェックポイント前は chroot しない**。アプリは相対パスでこの作業ツリーだけを使う。これは `tera run` の隔離や権限管理を適用するコマンドではなく、`chroot` もセキュリティ境界ではない。
- [アプリ用モジュール](../src/checkpoint/point.rs) を組み込み、単一スレッドのまま書き込みを完了し、バッファをフラッシュしてファイルを閉じ、`let branch = unsafe { point::checkpoint()? };` を1回呼ぶ。エラー時は異常終了する。作業ディレクトリを変えない。`fork` 後も安全に実行できるアプリに限る。子プロセス、プロセスグループの変更、共有メモリ、データファイルのメモリマップ、非同期処理、通信、外部の書き手は不可。PID、時刻、乱数源、シグナル待ちなどのカーネル状態は復元しない。
- アプリがソケットで待つ間に、`tera` は `/proc` でスレッド数・標準入出力以外の FD の不在・作業ディレクトリを検査し、ツリーを `snapshot` に全コピーする。アプリ側は処理を進めずに `fork` し、プライベートなメモリ（スタック・ヒープなど）をコピーオンライトで保持する。元のプロセスだけがまず `"original"` を受け取る。
- `tera` は子孫を引き取る subreaper になり、元の PID を `waitpid` で回収して keeper が直接の子になったことを確認する。分岐ごとに `snapshot` を新規コピーし、keeper に `fork` を要求する。新しい子だけが同じ呼び出しから `"a"` または `"b"` を受け取る。どの場合も戻る前に専用のツリーへ `chroot` し、作業ディレクトリを `/` にする。keeper はアプリの続きを実行せず、各子の終了を待って PID と終了状態を報告する。ソケットには制御信号、PID、終了状態しか流さない。
- `OUT` は `BASE` 外の信頼できる親の下に新規作成する。小さなローカルツリーを使い、途中で外から変更しない。マウントの入れ子や別名を使わない。ディレクトリと単一リンクの通常ファイルだけをコピーし、リンクや特殊ファイルは拒否する。対象は内容とモードで、所有者、時刻、拡張属性やクラッシュ時の永続性は保証しない。

元のプロセスや分岐の異常終了、keeper の消失、期限超過、`tera` への TERM・INT・HUP・QUIT では専用プロセスグループを停止・回収し、作成した `OUT` を削除して失敗する。既存の `OUT` には触れない。期限は全体で10秒、制御待ちやファイルごとに検査する。個々のファイルコピーやカーネル処理を途中で打ち切るものではない。`tera` 自体の SIGKILL や VM の障害は回収保証の対象外。

## 永続チェックポイント（M25）

**破棄できるオフライン Linux VM で信頼済みの協調型アプリだけを使う。** このコマンドは VM 内でアプリを直接起動する。作業ディレクトリを切り替えるが、コンテナで隔離する機能ではない。アプリは外部ファイルを変更せず、作業領域外の履歴や追加入力を読み取り専用として扱うこと。

[受注集計アプリ](../fixtures/apps/invoice.rs) を `/invoice` として配置した例。新規の作業領域で、履歴は `BASE` の外に置く。保存先 `saved` は新規ディレクトリ名を指定する。

```sh
mkdir base
printf 'berry\t3\t30\napple\t1\t120\nberry\t-1\t25\n' > history.tsv
tera checkpoint save base saved -- /invoice "$PWD/history.tsv"
```

`save` は `BASE` を `saved/snapshot/` に複製し、そこでアプリを `--tera-save` 付きで起動する。アプリは SKU ごとの数量・金額の集計表と128ビットの識別値を `state` に、処理済み行数と同じ識別値を `progress` に書いて終了する。履歴そのものは保存しない。保存物は、ファイルを閉じて終了した後に作る `manifest.json` と `snapshot/` の両方。アプリ・保存物の取り扱いは次のとおり。

- `state` は予約名で、空でない通常ファイルが必要。単一リンクの通常ファイル・ディレクトリのみ。モードを保って移送し、リンク・特殊ファイル・入れ子のマウント・同時更新は使わない。小さなツリーを使い、子を残さず10秒以内に終了する協調型アプリが対象。
- `manifest.json` に形式 `tera.cooperative.v1`、アーキテクチャ、実行ファイルの SHA-256、保存元起動 ID、ファイルやディレクトリの一覧・モード・ファイルハッシュを記録する。保存元と同じ実行ファイルを別途用意する。署名や暗号化ではないため、信頼済みの保存物だけを使い、状態や個人情報を公開しない。
- `saved` を取り出してから元 VM を停止する。次の VM には `saved` と同一版のアプリ、追加入力だけを用意する。現在の VM に keeper は不要。元の `history.tsv` は使わない。

```sh
printf 'apple\t2\t110\nplum\t7\t45\n' > extra.tsv
tera checkpoint restore saved new-result -- /invoice "$PWD/extra.tsv"
cat new-result/restored/invoice.tsv
```

`restore` は `new-result/restored/` の私有コピーで一覧と内容を検証し、`--tera-restore` 付きで新しいプロセスを起動する。アプリは集計済みの表と進捗を読み、追加入力だけを処理する。`continued` に合計行数と識別値が残る。別の追加入力を試す場合は同じ保存物と別の新規出力先を使う。復元失敗時は作成中の出力を削除する。任意のスタック、レジスタ、開いたファイルや接続を復元するものではない。

## 検証

`python3 -B tests/persistent.py` は [保存側](../tests/persistent/save.sh) の一時 VM が停止してから、[復元側](../tests/persistent/restore.sh) を起動する。テスト専用の合成保存物をシリアル出力から取り出し、新しい読み取り専用 ISO に載せる。異なる起動 ID・同じ識別値・2通りの追加処理・連続実行との一致、破損、ファイル欠落、非互換、失敗時の原本保全と一時領域の片付けを確認する。

`python3 tests/vm.py checkpoint` で[統合テスト](../tests/checkpoint.sh)を実行する。上記の集計に加えて、検証用カウンターは起動時に一度だけ `getrandom` で 128 ビットの値をヒープに生成し、照合用に標準エラーへ出す。チェックポイントのファイルにはカウンターしかない。各プロセスは再開時にファイルとメモリの値を照合し、乱数を出力してからヒープの値を消す。元と両分岐の乱数はすべて起動時と一致し、カウンターの結果は上表のとおり異なる必要がある。

テストは元のプロセスを停止させ、実行ファイルを削除してから終了させる。両分岐を順に停止させ、`/proc` で元の PID が消えたこと、同じ keeper から生まれた別 PID、削除済みの実行ファイル、異なるルートを確認する。非協調アプリ、開いたファイル、リンク、復元先の終了 42、監督側への TERM、keeper の強制終了でも成功を返さず、途中の出力を残さないことを検査する。
