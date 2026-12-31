"""Check local docs, or run python3 site/check_docs.py https://atomcode.atomgit.com after deployment."""
import sys
from pathlib import Path
from urllib.error import URLError
from urllib.request import urlopen

from build_docs import extract, plain


def check(base):
    failed = False
    for lang in ('zh', 'en'):
        for slug, markers in {
            'acp': ('atomcode acp', 'session/new'),
            'hooks': ('.hooks.json', 'atomcode trust'),
            'skills': ('.agents/skills/', '.claude/skills/'),
        }.items():
            url = f'{base.rstrip("/")}/docs/{lang}/{slug}.html'
            try:
                with urlopen(url, timeout=10) as response:
                    page = response.read().decode('utf-8')
                if f'data-page="{slug}"' not in page or f'data-lang="{lang}"' not in page:
                    raise ValueError('wrong page or language')
                body = plain(extract(page)[1])
                for marker in markers:
                    if marker not in body:
                        raise ValueError(f'missing {marker}')
            except (URLError, OSError, ValueError) as error:
                print(f'{url}: {error}', file=sys.stderr)
                failed = True
    return int(failed)


if __name__ == '__main__':
    sys.exit(check(sys.argv[1] if len(sys.argv) > 1 else Path(__file__).resolve().parent.as_uri()))
