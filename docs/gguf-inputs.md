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

パッケージ情報は Alpine の APKINDEX と照合済みです。`libgcc`、`libgomp`、`libstdc++` の `GPL-2.0-or-later AND LGPL-2.1-or-later` はパッケージ単位の表記で、個々の GCC ランタイムの再配布条件を確定するものではありません。GCC Runtime Library Exception の適用を前提とせず、再配布を検討する場合は対象ファイルごとにライセンス原文、例外の適用条件、表示や対応するソースの提供義務を確認してください。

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
