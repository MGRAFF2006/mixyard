"""Disable the runner image's unused ondrej/php PPA before any lane runs apt.

The Boat runner image ships this PPA, which no lane uses. Its InRelease Label
changed to "PPA for PHP (deprecated)", and apt-get update rejects such a change
(exit 100) in every lane that installs packages, including Playwright's
--with-deps. Only this source is disabled, on the ephemeral runner; signature
checks and release-info checks for every other repository stay unchanged.
"""
from pathlib import Path
import re
import sys

UNUSED = re.compile(r'ppa\.launchpad(?:content)?\.net/ondrej/php(?=[/\s]|$)')
MARK = '# disabled by mixyard CI (unused, deprecated PPA): '


def disable_list(text):
    """One-line-style sources: comment out entries for the unused PPA."""
    lines = text.splitlines(keepends=True)
    changed = False
    for i, line in enumerate(lines):
        if not line.lstrip().startswith('#') and UNUSED.search(line):
            lines[i] = MARK + line
            changed = True
    return ''.join(lines), changed


def disable_deb822(text):
    """deb822 sources: mark stanzas whose URIs name the unused PPA as disabled."""
    stanzas = re.split(r'(\n[ \t]*\n)', text)
    changed = False
    for i in range(0, len(stanzas), 2):
        stanza = stanzas[i]
        uris = re.search(r'^URIs:[^\n]*(?:\n[ \t]+[^\n]*)*', stanza, re.MULTILINE | re.IGNORECASE)
        if not uris or not UNUSED.search(uris.group(0)):
            continue
        if re.search(r'^Enabled:\s*no\s*$', stanza, re.MULTILINE | re.IGNORECASE):
            continue
        without = re.sub(r'^Enabled:[^\n]*\n?', '', stanza, flags=re.MULTILINE | re.IGNORECASE)
        stanzas[i] = without.rstrip('\n') + '\nEnabled: no' + ('\n' if stanza.endswith('\n') else '')
        changed = True
    return ''.join(stanzas), changed


def disable(root):
    apt = Path(root) / 'etc/apt'
    disabled = []
    candidates = [apt / 'sources.list', *sorted((apt / 'sources.list.d').glob('*.list'))]
    for path in candidates:
        if path.is_file():
            text, changed = disable_list(path.read_text())
            if changed:
                path.write_text(text)
                disabled.append(str(path))
    for path in sorted((apt / 'sources.list.d').glob('*.sources')):
        text, changed = disable_deb822(path.read_text())
        if changed:
            path.write_text(text)
            disabled.append(str(path))
    return disabled


if __name__ == '__main__':
    found = disable(sys.argv[1] if len(sys.argv) > 1 else '/')
    print('Disabled unused apt source in: ' + ', '.join(found) if found
          else 'No ondrej/php apt source present; nothing to disable.')
