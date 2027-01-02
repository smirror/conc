# ④ GGUF テストの入力準備

④ はオフライン専用です。呼び出し側で、信頼できるローカルディレクトリに Alpine aarch64 の APK 14 個と GGUF 2 個を分けて用意してください。エンジン・依存 APK・重みをテストが自動取得・インストールすることはありません。共通の VM 準備では別途、固定した BusyBox をゲスト起動前に取得します。入力や、それらを含む生成物はリポジトリに追加せず、再配布しません。

## APK の事前取得（テストとは別に手動で実施）

[packages.json](../tests/gguf/packages.json) が取得を許可する APK の全リストです。各項目にバージョンとリリースを含むファイル名、取得先の完全な URL、バイト数、SHA256、パッケージのライセンス表記、コミット、取り出すファイルを記載しています。`common` は共通、`a` は llama-server `0.0.9564-r0` 用、`b` は `1.2.0-r0` 用です。

ネットワーク接続を許可した準備環境で、信頼できるチェックアウトのマニフェストと各取得先を確認してから、リポジトリのルートで次を実行します。新規ディレクトリ `gguf-apks` に、指定の HTTPS URL からリダイレクトを追わずに取得します。サイズと SHA256 が両方一致したものだけを書き出します。途中で失敗した場合はそのディレクトリを使わず、別バージョンや別の配布元で代用しないでください。

```sh
python3 - <<'PY'
import hashlib
import json
from pathlib import Path
import subprocess

pins = json.loads(Path('tests/gguf/packages.json').read_text())
out = Path('gguf-apks')
out.mkdir(mode=0o700)
for group, repo in [('common', 'edge/main'), ('a', 'v3.24/community'), ('b', 'edge/community')]:
    for name, pin in pins[group].items():
        url = f'https://dl-cdn.alpinelinux.org/alpine/{repo}/aarch64/{name}'
        if Path(name).name != name or not name.endswith('.apk') or pin['url'] != url:
            raise SystemExit('unexpected APK source')
        data = subprocess.check_output(['curl', '-q', '-fsS', '--proto', '=https', '--max-time', '120',
                                        '--max-filesize', str(pin['size']), '--', url])
        if len(data) != pin['size'] or hashlib.sha256(data).hexdigest() != pin['sha256']:
            raise SystemExit(f'APK mismatch: {name}')
        with (out / name).open('xb') as f:
            f.write(data)
PY
```

パッケージ情報は Alpine の APKINDEX と照合済みです。以下は取得・配置前に照合するファイル単位の条件です。今回の利用は自分の使い捨て VM 内での実行だけで、APK・ELF・重み・VM イメージは配布しません。

### 両エンジンで使う GCC ランタイム

3 件とも APK 内の `.PKGINFO` は `origin=gcc`、aarch64、`16.2.0-r2` です。パッケージ全体の表記 `GPL-2.0-or-later AND LGPL-2.1-or-later` を個々の共有ライブラリの利用許諾としては使いません。固定した [Alpine のビルド定義](https://github.com/alpinelinux/aports/blob/7d42a70b0b61e50aa2e418aee9469b2c32bf177c/main/gcc/APKBUILD) の分割先と [GCC 16.2.0 の配布元 SHA-512](https://gcc.gnu.org/pub/gcc/releases/gcc-16.2.0/sha512.sum) を照合しました。ビルド定義のパッチ 42 件も SHA-512 が一致し、対象のライセンス告知を変更する差分はありません。次の表は `/usr/lib/` 以下の採用ファイルと、バイト列を変えずに SONAME で配置する際の照合値です。

| APK・収録名 → 配置名 | ELF SHA-256 | 適用条件と上流の告知 |
| --- | --- | --- |
| `libgcc`：`libgcc_s.so.1` → 同名 | `6e68966c65201d4dae15b24192087739bfcaf41efd9c0646751313d7da0b3693` | GPL-3.0-or-later WITH GCC-exception-3.1（[演算](https://github.com/gcc-mirror/gcc/blob/releases/gcc-16.2.0/libgcc/libgcc2.c)・[例外処理](https://github.com/gcc-mirror/gcc/blob/releases/gcc-16.2.0/libgcc/unwind-dw2.c)） |
| `libgomp`：`libgomp.so.1.0.0` → `libgomp.so.1` | `747058b459e9e1d74c4b808c339cfd299ab30c86e506dc622d808f2b424e73f5` | GPL-3.0-or-later WITH GCC-exception-3.1（[並列実行](https://github.com/gcc-mirror/gcc/blob/releases/gcc-16.2.0/libgomp/parallel.c)） |
| `libstdc++`：`libstdc++.so.6.0.36` → `libstdc++.so.6` | `16e09b77142020b39864e929a7910634fb3223fcfed53bb4d4c929071785db45` | GPL-3.0-or-later WITH GCC-exception-3.1（[標準ライブラリ](https://github.com/gcc-mirror/gcc/blob/releases/gcc-16.2.0/libstdc%2B%2B-v3/src/c%2B%2B11/chrono.cc)） |

3 件のそれぞれについて、[GPLv3 原文](https://github.com/gcc-mirror/gcc/blob/releases/gcc-16.2.0/COPYING3)、[GCC Runtime Library Exception 3.1 原文](https://github.com/gcc-mirror/gcc/blob/releases/gcc-16.2.0/COPYING.RUNTIME)、[FSF の解説](https://www.gnu.org/licenses/gcc-exception-3.1-faq.html) を次のように適用します。

- **今回の利用**：GPLv3 §2 に基づく内部複製・実行です。第三者にコピーを渡さず、ソースの提供は不要です。例外に依存しません。
- **共有ライブラリ自体の再配布**：例外を包括的な免除とは扱いません。オブジェクト配布は §§4–6 に従い、著作権・ライセンス・無保証・例外の告知と原文を保ち、対応する完全なソース（当該版のソースに Alpine の適用パッチ、ビルド・インストール用スクリプト等を含む）を §6 の方法で提供します。例えばダウンロード配布なら §6(d) に従い同等のアクセスを追加料金なしで提供します。改変時は変更と日付を明示し、該当する利用者製品にはインストール情報も必要です。ハッシュや APK の URL だけでは代用できません。
- **独立モジュールとの結合物**：例外は告知のあるファイルについて、独立モジュールと結合した対象コードのすべてが適格なコンパイル過程（GCC と GPL 互換ソフトウェアのみ、または GCC に基づくものを使わない過程）で生成された場合に限り、独立モジュールの許諾と整合する条件での配布を認めます。今回はこの追加許諾による配布を行わず、単に動的リンクしたことを根拠に適格とも判断しません。

### その他の採用物

[ファイル一覧](../tests/gguf/packages.json) の両版の `llama-server`、`llama.cpp` 関連ライブラリ、GGML・CPU バックエンドと musl ローダーは MIT 表記です。内部利用可、コピーや重要部分の配布では著作権・許諾表示を保持します。`libcrypto.so.3` と `libssl.so.3`、下記の重みは [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0) で内部利用可。再配布時にはライセンスを添え、変更ファイルを明示し、該当する帰属表示と NOTICE を保持します。

## GGUF の事前準備

上のコマンドは GGUF を取得しません。呼び出し側で以下の固定リビジョンから重みを別途用意し、ファイル名の大文字・小文字を変えずに同じモデル用ディレクトリに置きます。使用前にバイト数と SHA256 の両方を照合してください。

| モデル | ファイル名（取得先） | バイト数 | SHA256 |
| --- | --- | ---: | --- |
| A | [SmolLM2-135M-Instruct-Q4_K_M.gguf](https://huggingface.co/bartowski/SmolLM2-135M-Instruct-GGUF/resolve/09816acd5d99df7be770d85ea30822623dab342c/SmolLM2-135M-Instruct-Q4_K_M.gguf) | 105454432 | `2e8040ceae7815abe0dcb3540b9995eaa1fa0d2ca9e797d0a635ae4433c68c2d` |
| B | [smollm-135m-instruct-add-basics-q8_0.gguf](https://huggingface.co/HuggingFaceTB/smollm-135M-instruct-v0.2-Q8_0-GGUF/resolve/53066c72a815622e28d006aefbe32df6dd4b1835/smollm-135m-instruct-add-basics-q8_0.gguf) | 144811552 | `a98d3857b95b96c156d954780d28f39dcb35b642e72892ee08ddff70719e6220` |

両モデルとも、GGUF 配布元と上流モデルのカードはそれぞれ `Apache-2.0` を明記しています。各配布元の宣言とファイルの同一性は、Hugging Face API の情報と blob の SHA256 で個別に照合済みです。以下の README のハッシュは重みのハッシュとは異なります。

- **A**：[bartowski/SmolLM2-135M-Instruct-GGUF の README](https://huggingface.co/bartowski/SmolLM2-135M-Instruct-GGUF/blob/09816acd5d99df7be770d85ea30822623dab342c/README.md) の SHA256 は `09b1f05942d11f5c47aac9789dde6fa8e431cdd541028532a7fb6f1c0e63d939`。上流は [HuggingFaceTB/SmolLM2-135M-Instruct](https://huggingface.co/HuggingFaceTB/SmolLM2-135M-Instruct/blob/12fd25f77366fa6b3b4b768ec3050bf629380bac/README.md)。
- **B**：[HuggingFaceTB/smollm-135M-instruct-v0.2-Q8_0-GGUF の README](https://huggingface.co/HuggingFaceTB/smollm-135M-instruct-v0.2-Q8_0-GGUF/blob/53066c72a815622e28d006aefbe32df6dd4b1835/README.md) の SHA256 は `e31c64b7a94a4513fd007b6285455c47940e0ea410c3c2e7377f295e343dc345`。上流は [HuggingFaceTB/SmolLM-135M-Instruct](https://huggingface.co/HuggingFaceTB/SmolLM-135M-Instruct/blob/b5f4b394abe60fe0e4d666139e57bfce520302a9/README.md)。

## オフラインでの配置

[stage.py](../tests/gguf/stage.py) には、空の ISO ルート、APK ディレクトリ、モデル用ディレクトリの順で渡します。入力ディレクトリはシンボリックリンクを含まない正規の絶対パスで指定し、入力ファイルは通常ファイルに限ります。信頼できる `PATH` に `llvm-readelf` をあらかじめ用意してください。

配置時にも APK のサイズと SHA256 を検証し、許可された ELF だけを実行せずに検査します。出力は `engine-a`、`engine-b` と各 `.pins`、およびコピー後の SHA256 まで検証した `gguf-a`、`gguf-b` です。検証に失敗した出力は使わないでください。外部へのアップロードは行わず、秘密情報、ホスト上のパス、プロンプトや応答の原文はログや報告に残さないでください。
