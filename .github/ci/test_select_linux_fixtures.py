"""No builds: exercise selection against real local Git histories."""
import fnmatch
import importlib.util
import json
import os
from pathlib import Path
import re
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('selection', Path(__file__).with_name('select_linux_fixtures.py'))
selection = importlib.util.module_from_spec(spec)
spec.loader.exec_module(selection)
CONFIG = json.loads(selection.CONFIG.read_text())


class Selection(unittest.TestCase):
    def test_shared_or_unknown_changes_run_every_lane(self):
        for paths in (None, [], ['Cargo.toml'], ['src/lib.rs'], ['.github/actions/foo/action.yml'],
                      ['.github/ci/select_linux_fixtures.py'], ['new-config.toml'], ['network/codecs/Cargo.toml'],
                      ['apps/web/pnpm-lock.yaml'], ['apps/desktop/package.json']):
            with self.subTest(paths=paths):
                self.assertEqual(selection.select(paths, CONFIG), set(CONFIG))

    def test_documentation_and_community_files_select_no_lane(self):
        self.assertEqual(selection.select(['README.md', 'CONTRIBUTING.md', 'docs/STATUS.md',
                                           'docs/guides/install.md', '.github/SECURITY.md',
                                           '.github/PULL_REQUEST_TEMPLATE.md',
                                           '.github/ISSUE_TEMPLATE/bug.yml',
                                           '.github/ISSUE_TEMPLATE/config.yml'], CONFIG), set())
        # Lane-mapped docs keep their lane; docs alongside code do not hide it.
        self.assertEqual(selection.select(['docs/dsp.md', 'README.md'], CONFIG), {'dsp-dsp'})
        self.assertEqual(selection.select(['README.md', 'src/lib.rs'], CONFIG), set(CONFIG))
        # Non-markdown docs, CI docs and look-alike directories stay conservative.
        for path in ('docs/plan.html', '.github/ci/README.md', '.github/workflows/README.md',
                     '.github/dependabot.yml', '.github/ISSUE_TEMPLATES/x.yml', 'LICENSE',
                     'adapters/linux/README.md'):
            with self.subTest(path=path):
                self.assertNotEqual(selection.select([path], CONFIG), set(), path)

    def test_lane_paths_and_overlapping_windows_paths(self):
        self.assertEqual(selection.select(['verification/native-linux/selfcheck.py'], CONFIG),
                         {'native-linux-evidence-fixture-safety', 'qualification-offline', 'qualification-core', 'qualification-linux'})
        self.assertEqual(selection.select(['adapters/windows/inventory/check.cpp'], CONFIG),
                         {'platform-native-inventory-portable', 'windows-worker-portable', 'qualification-offline', 'qualification-core', 'qualification-linux', 'windows-native-host-linked', 'runtime-lifecycle'})
        self.assertEqual(selection.select(['verification/native-linux/deleted.py',
                                           'verification/windows-input/added.cpp'], CONFIG),
                         {'native-linux-evidence-fixture-safety', 'windows-input-transport', 'qualification-offline', 'qualification-core', 'qualification-linux'})

    def test_manual_and_invalid_history_are_fail_safe(self):
        for name, event in [('workflow_dispatch', {}), ('push', {}),
                            ('push', {'before': '0' * 40, 'after': 'a' * 40}),
                            ('push', {'before': '--help', 'after': 'a' * 40}),
                            ('pull_request', {'pull_request': {}})]:
            self.assertIsNone(selection.changed_paths('.', name, event))

    def test_merge_base_push_deletion_and_rename(self):
        with tempfile.TemporaryDirectory() as temp:
            repo = Path(temp)
            def git(*args):
                return selection.git(repo, *args).decode().strip()
            def commit(message):
                git('add', '-A')
                git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                    'commit', '-qm', message)
                return git('rev-parse', 'HEAD')
            git('init', '-q')
            old = repo / 'verification/native-linux/old.py'
            old.parent.mkdir(parents=True)
            old.write_text('fixture\n')
            base = commit('base')
            git('checkout', '-qb', 'feature')
            new = repo / 'verification/windows-input/renamed.py'
            new.parent.mkdir(parents=True)
            old.rename(new)
            head = commit('rename across lanes')
            paths = selection.changed_paths(repo, 'push', {'before': base, 'after': head})
            self.assertEqual(set(paths), {'verification/native-linux/old.py',
                                          'verification/windows-input/renamed.py'})
            self.assertEqual(selection.select(paths, CONFIG), {'native-linux-evidence-fixture-safety', 'windows-input-transport', 'qualification-offline', 'qualification-core', 'qualification-linux'})
            # Advance the base independently. Its unrelated change must not be
            # mistaken for a deletion introduced by the PR.
            git('checkout', '-q', '--detach', base)
            (repo / 'Cargo.toml').write_text('shared base advance\n')
            advanced = commit('base advanced')
            pr = {'pull_request': {'base': {'sha': advanced}, 'head': {'sha': head}}}
            self.assertEqual(set(selection.changed_paths(repo, 'pull_request', pr)), set(paths))
            git('checkout', '-q', '--detach', head)
            new.unlink()
            deleted = commit('delete')
            self.assertEqual(selection.changed_paths(repo, 'push', {'before': head, 'after': deleted}),
                             ['verification/windows-input/renamed.py'])
            self.assertIsNone(selection.changed_paths(repo, 'push', {'before': 'a' * 40, 'after': deleted}))


REPO = Path(__file__).parents[2]
ACTIONS = REPO / '.github/actions/linux-fixtures'
ALL_TESTS = 'all test targets'
TARGET_SELECTORS = {'--lib', '--bins', '--bin', '--test', '--tests', '--example', '--examples',
                    '--bench', '--benches', '--doc', '--all-targets'}


def run_commands(action):
    """Shell command lines of every `run:` value, folding plain YAML scalars."""
    lines = re.sub(r'\\\n\s*', ' ', action).splitlines()
    i = 0
    while i < len(lines):
        match = re.match(r'(\s*(?:- )?)run: ?(.*)$', lines[i])
        i += 1
        if not match:
            continue
        body = []
        while i < len(lines) and (not lines[i].strip()
                                  or len(lines[i]) - len(lines[i].lstrip()) > len(match.group(1))):
            body.append(lines[i].strip())
            i += 1
        yield from body if match.group(2).startswith('|') else [' '.join([match.group(2), *body])]


def root_test_usage(action):
    """Integration test targets a lane formats, lints, builds or runs in the root crate."""
    used = set()
    for line in run_commands(action):
        for segment in re.split(r'\s(?:&&|\|\||\||;)\s', line):
            tokens = segment.split()
            if not tokens or tokens[0] == 'echo' or 'cargo' not in tokens:
                continue
            args = tokens[tokens.index('cargo') + 1:]
            args = [a for a in args[:args.index('--') if '--' in args else None] if not a.startswith('+')]
            manifest = next((v for flag, v in zip(args, args[1:]) if flag == '--manifest-path'), None)
            if manifest and not all(part in ('.', '..') for part in Path(manifest).parent.parts):
                continue
            command = args[0]
            if command == 'fmt' or '--all-targets' in args or '--tests' in args:
                return ALL_TESTS
            if command == 'test' and not TARGET_SELECTORS & {a.split('=')[0] for a in args}:
                return ALL_TESTS
            if command in ('test', 'clippy', 'check', 'build', 'run', 'bench'):
                used |= {v for flag, v in zip(args, args[1:]) if flag == '--test'}
                used |= {a.split('=', 1)[1] for a in args if a.startswith('--test=')}
    return used


def support_files(target):
    """tests/ files a target pulls in through #[path] modules or include_* macros."""
    source = (REPO / 'tests' / (target + '.rs')).read_text()
    found = set()
    for relative in re.findall(r'#\[path\s*=\s*"([^"]+)"\]|include_(?:str|bytes)!\(\s*"([^"]+)"', source):
        path = os.path.normpath(os.path.join('tests', ''.join(relative)))
        if path.startswith('tests/'):
            found.add(path)
    return found


class TestMapping(unittest.TestCase):
    """Every lane that uses a tests/ file must be selected when that file changes."""
    targets = {p.stem for p in (REPO / 'tests').glob('*.rs')}
    usage = {lane: root_test_usage((ACTIONS / lane / 'action.yml').read_text()) for lane in CONFIG}

    def matches(self, lane, path):
        return any(fnmatch.fnmatchcase(path, pattern) for pattern in CONFIG[lane])

    def test_audit_found_the_expected_users(self):
        # Guards the action parser against passing vacuously.
        self.assertEqual({lane for lane, used in self.usage.items() if used == ALL_TESTS},
                         {'automation-automation', 'automation-settings-settings', 'context-observers',
                          'qualification-core', 'web-service-http'})
        self.assertEqual(self.usage['runtime-lifecycle'],
                         {'runtime_lifecycle', 'runtime_readonly', 'runtime_inventory',
                          'runtime_native_inventory', 'recording', 'runtime_helper_publication'})
        self.assertEqual(self.usage['native-host-engine-abi'],
                         {'audio_host', 'audio_core', 'audio_precision', 'audio_allocations', 'dsp_live'})
        self.assertEqual(self.usage['web-ui-frontend'], set())
        self.assertEqual(list((REPO / 'tests').glob('*/main.rs')), [], 'directory test targets need support')
        self.assertEqual(support_files('dsp_core'), {'tests/dsp/channels.rs', 'tests/dsp/support.rs'})

    def test_every_lane_matches_the_test_files_it_uses(self):
        for lane, used in self.usage.items():
            if used == ALL_TESTS:
                for probe in selection.UNMAPPED_TEST_PROBES:
                    self.assertTrue(self.matches(lane, probe), (lane, probe))
                used = self.targets
            for target in used:
                self.assertIn(target, self.targets, lane)
                self.assertTrue(self.matches(lane, f'tests/{target}.rs'), (lane, target))
                for support in support_files(target):
                    self.assertTrue(self.matches(lane, support), (lane, target, support))
                    # Support directories are owned whole: sibling modules have the same users.
                    directory = os.path.dirname(support)
                    if directory != 'tests':
                        self.assertTrue(self.matches(lane, directory + '/zz-unmapped-probe.rs'),
                                        (lane, support))

    def test_non_cargo_readers_of_test_files_are_mapped(self):
        # The cargo-command audit above cannot see these readers, so pin them explicitly.
        # verification/desktop-native/evidence.py hashes tests/runtime*.rs into its evidence.
        self.assertIn("repo.glob('tests/runtime*.rs')",
                      (REPO / 'verification/desktop-native/evidence.py').read_text())
        for path in sorted((REPO / 'tests').glob('runtime*.rs')):
            self.assertTrue(self.matches('desktop-native-shell', path.relative_to(REPO).as_posix()), path)
        # tests/runtime_native_inventory.rs reads this helper source at run time.
        self.assertIn('tests/runtime_support/native_helper.rs',
                      (REPO / 'tests/runtime_native_inventory.rs').read_text())
        self.assertIn('runtime-lifecycle',
                      selection.select(['tests/runtime_support/native_helper.rs'], CONFIG))

    def test_every_existing_test_file_narrows_or_runs_every_lane(self):
        # A new test file need not be mapped: unmapped paths fall back to all lanes,
        # so adding one never fails CI here; mapping it later only saves runner time.
        for path in sorted((REPO / 'tests').rglob('*')):
            if path.is_file():
                relative = path.relative_to(REPO).as_posix()
                with self.subTest(path=relative):
                    selected = selection.select([relative], CONFIG)
                    self.assertEqual(selection.mapped_test(relative, CONFIG), selected != set(CONFIG))

    def test_specific_test_files_select_their_users_and_all_test_lanes(self):
        every_test = {'automation-automation', 'automation-settings-settings', 'context-observers',
                      'qualification-core', 'qualification-linux', 'qualification-offline',
                      'web-service-http'}
        self.assertEqual(selection.select(['tests/recording.rs'], CONFIG), every_test | {'runtime-lifecycle'})
        self.assertEqual(selection.select(['tests/web_activation.rs'], CONFIG), every_test)
        self.assertEqual(selection.select(['tests/profiles_cli.rs'], CONFIG),
                         every_test | {'desktop-profiles-boundary'})
        self.assertEqual(selection.select(['tests/dsp_live.rs'], CONFIG),
                         every_test | {'dsp-dsp', 'native-host-engine-abi',
                                       'mobile-core-mobile-target', 'mobile-core-portable-behavior'})
        # Support modules select every lane compiling one of their users.
        self.assertEqual(selection.select(['tests/web_support/mod.rs'], CONFIG), every_test | {'runtime-lifecycle'})
        self.assertEqual(selection.select(['tests/audio/support.rs'], CONFIG),
                         every_test | {'audio-core-pcm', 'native-host-engine-abi', 'native-worker-handoff',
                                       'mobile-core-mobile-target', 'mobile-core-portable-behavior'})
        self.assertEqual(selection.select(['tests/runtime_support/linux_inventory_helper.py'], CONFIG),
                         every_test | {'runtime-lifecycle'})

    def test_unmapped_tests_or_shared_sources_run_every_lane(self):
        for paths in (['tests/new_feature.rs'], ['tests/new_support/mod.rs'], ['tests/fixture.json'],
                      ['tests/recording.rs', 'src/runtime/recording.rs'],
                      ['tests/web_activation.rs', 'tests/new_feature.rs'],
                      ['tests/web_activation.rs', 'examples/config.json'], ['tests/data.toml']):
            with self.subTest(paths=paths):
                self.assertEqual(selection.select(paths, CONFIG), set(CONFIG))
        # A catch-all alone cannot vouch for a path, whatever its spelling.
        config = {'all': ['tests/**'], 'rs': ['tests/*.rs'], 'star': ['tests/*'],
                  'one': ['tests/one.rs'], 'other': ['tests/other.rs'], 'unrelated': ['web/**']}
        self.assertEqual(selection.select(['tests/one.rs'], config), {'all', 'rs', 'star', 'one'})
        self.assertEqual(selection.select(['tests/two.rs'], config), set(config))
        self.assertEqual(selection.select(['tests/sub/two.rs'], config), set(config))


class FailurePropagation(unittest.TestCase):
    def test_selected_skipped_cancelled_or_failed_cannot_pass(self):
        spec = importlib.util.spec_from_file_location('gate', Path(__file__).with_name('require_linux_fixtures.py'))
        gate = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(gate)
        for outcome in ('failure', 'cancelled', 'skipped', ''):
            with self.subTest(outcome=outcome):
                self.assertEqual(gate.gate_failures({'one': 'true'}, {'one': {'outcome': outcome}}), ['one'])
        self.assertEqual(gate.gate_failures({'one': 'true', 'two': 'false'},
                                           {'one': {'outcome': 'success'}, 'two': {'outcome': 'skipped'}}), [])


if __name__ == '__main__':
    unittest.main()
