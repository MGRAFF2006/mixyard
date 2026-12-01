"""Select all automatic Linux lanes. Uncertain history or shared paths run all.

The job always exists, so a path miss cannot leave its required gate pending.
This reads Git objects, not the GitHub changed-files API (which can truncate).
"""
import fnmatch
import json
import os
from pathlib import Path
import re
import subprocess

CONFIG = Path(__file__).with_name('linux-fixtures-paths.json')
SHA = re.compile(r'[0-9a-f]{40}')


def git(repo, *args):
    return subprocess.check_output(['git', '-C', str(repo), *args], stderr=subprocess.DEVNULL)


def changed_paths(repo, event_name, event):
    """None means uncertain: never turn an incomplete comparison into a skip."""
    try:
        if event_name == 'pull_request':
            base = event['pull_request']['base']['sha']
            head = event['pull_request']['head']['sha']
        elif event_name == 'push':
            base, head = event['before'], event['after']
        else:
            return None
        if any(not isinstance(ref, str) or not SHA.fullmatch(ref) or ref == '0' * 40
               for ref in (base, head)):
            return None
        if event_name == 'pull_request':
            base = git(repo, 'merge-base', base, head).decode().strip()
        # Disable rename detection: both the old and new paths must participate.
        raw = git(repo, 'diff', '--no-renames', '--name-only', '-z', base, head, '--')
        return [p.decode('utf-8') for p in raw.split(b'\0') if p]
    except (KeyError, TypeError, ValueError, UnicodeError, subprocess.CalledProcessError):
        return None


TEMPLATE_DIRECTORIES = ('.github/ISSUE_TEMPLATE', '.github/PULL_REQUEST_TEMPLATE')


def inert(path):
    """Documentation and GitHub community files that no lane builds, tests or reads."""
    directory, _, name = path.rpartition('/')
    if directory in ('', '.github', 'docs') or directory.startswith('docs/'):
        return name.endswith('.md')
    return directory in TEMPLATE_DIRECTORIES or directory.startswith(
        tuple(d + '/' for d in TEMPLATE_DIRECTORIES))


# Unknown names under tests/. A pattern matching one of these (tests/**, tests/*,
# tests/*.rs, ...) claims every test path, so it cannot vouch for a specific one.
# This probe only decides when an unknown tests/ path falls back to all lanes.
# It is a heuristic and not the safety mechanism: skipping a lane is safe only
# because every lane's own patterns cover each tests/ file it uses (see
# test_select_linux_fixtures.TestMapping).
UNMAPPED_TEST_PROBES = ('tests/zz-unmapped-probe.rs', 'tests/zz-unmapped-probe/mod.rs')


def mapped_test(path, config):
    """True when some lane names this tests/ path with a pattern narrower than a catch-all.

    Lanes that format, lint or run every test target carry tests/** and are
    therefore selected by any tests/ path; lanes using a subset name theirs.
    A path only catch-alls reach (a new test target or support file) runs all lanes.
    """
    return any(fnmatch.fnmatchcase(path, pattern)
               and not any(fnmatch.fnmatchcase(probe, pattern) for probe in UNMAPPED_TEST_PROBES)
               for patterns in config.values() for pattern in patterns)


def select(paths, config):
    if paths is None or not paths:
        return set(config)
    selected = set()
    for path in paths:
        # Unmapped files include CI/actions, manifests, shared code and config.
        # fnmatch's broader '*' matching is deliberately conservative here.
        matches = {lane for lane, patterns in config.items()
                   if any(fnmatch.fnmatchcase(path, pattern) for pattern in patterns)}
        # A docs-only path selects nothing; one a lane maps still selects that lane.
        if not matches and inert(path):
            continue
        if (path.startswith(('.github/', 'src/', 'examples/', 'scripts/'))
                or (path.startswith('tests/') and not mapped_test(path, config))
                or '/' not in path
                or Path(path).suffix in ('.toml', '.lock', '.yaml', '.yml')
                or Path(path).name in ('package.json', 'tsconfig.json')
                or not matches):
            return set(config)
        selected.update(matches)
    return selected


def main():
    config = json.loads(CONFIG.read_text())
    try:
        event = json.loads(Path(os.environ['GITHUB_EVENT_PATH']).read_text())
    except (KeyError, OSError, ValueError):
        event = {}
    paths = changed_paths(Path.cwd(), os.environ.get('GITHUB_EVENT_NAME'), event)
    selected = select(paths, config)
    print('Selected Linux fixtures: ' + ', '.join(sorted(selected)))
    with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
        for lane in config:
            output.write(f"{lane.replace('-', '_')}={'true' if lane in selected else 'false'}\n")


if __name__ == '__main__':
    main()
