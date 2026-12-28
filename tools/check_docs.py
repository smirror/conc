"""Check local Markdown links, heading anchors and JSON examples without network I/O."""

import json
from pathlib import Path
import re
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[1]
FENCE = re.compile(r'^```(\w*)[^\n]*\n(.*?)^```\s*$', re.M | re.S)


def anchors(text):
    used = set()
    for title in re.findall(r'^#+ (.+)$', FENCE.sub('', text), re.M):
        slug = ''.join(c for c in title.lower() if c.isalnum() or c in ' -_').replace(' ', '-')
        name = slug
        i = 0
        while name in used:
            i += 1
            name = f'{slug}-{i}'
        used.add(name)
    return used


def check_json(path, text):
    try:
        json.loads(text)
    except ValueError as error:
        raise SystemExit(f'{path}: {error}') from error


def main():
    pages = [*ROOT.glob('*.md'), *ROOT.glob('docs/**/*.md')]
    links = 0
    for page in pages:
        text = page.read_text(encoding='utf-8')
        for language, body in FENCE.findall(text):
            if language == 'json':
                check_json(page, body)
        for link in re.findall(r'\]\(([^)]+)\)', FENCE.sub('', text)):
            url = urlsplit(link)
            if url.scheme or url.netloc:
                continue
            target = (page.parent / unquote(url.path)).resolve() if url.path else page
            if ROOT not in target.parents or not target.exists():
                raise SystemExit(f'{page}: missing target: {link}')
            if url.fragment and unquote(url.fragment) not in anchors(target.read_text(encoding='utf-8')):
                raise SystemExit(f'{page}: missing heading: {link}')
            links += 1
    examples = list(ROOT.glob('examples/**/*.json'))
    for path in examples:
        check_json(path, path.read_text(encoding='utf-8'))
    print(f'Checked {len(pages)} pages, {links} local links and {len(examples)} JSON files')


if __name__ == '__main__':
    main()
