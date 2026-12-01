"""No root access: exercise the apt source rewrite on temporary trees."""
import importlib.util
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('apt_source', Path(__file__).with_name('disable_apt_source.py'))
apt_source = importlib.util.module_from_spec(spec)
spec.loader.exec_module(apt_source)

PPA_LIST = 'deb https://ppa.launchpadcontent.net/ondrej/php/ubuntu/ noble main\n'
PPA_SOURCES = ('Types: deb\nURIs: https://ppa.launchpadcontent.net/ondrej/php/ubuntu/\nSuites: noble\n'
               'Components: main\nSigned-By: /etc/apt/keyrings/ondrej.gpg\n')
OTHER_SOURCES = ('Types: deb\nURIs: http://archive.ubuntu.com/ubuntu/\nSuites: noble noble-updates\n'
                 'Components: main universe\nSigned-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg\n')


class DisableUnusedPpa(unittest.TestCase):
    def tree(self, files):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        (root / 'etc/apt/sources.list.d').mkdir(parents=True)
        for name, text in files.items():
            (root / 'etc/apt' / name).write_text(text)
        return root

    def test_one_line_sources_are_commented_and_others_kept(self):
        other = 'deb https://download.docker.com/linux/ubuntu noble stable\n'
        root = self.tree({'sources.list.d/ondrej-ubuntu-php-noble.list': PPA_LIST,
                          'sources.list.d/docker.list': other,
                          'sources.list': '# deb https://ppa.launchpad.net/ondrej/php/ubuntu noble main\n' + other})
        found = apt_source.disable(root)
        self.assertEqual(found, [str(root / 'etc/apt/sources.list.d/ondrej-ubuntu-php-noble.list')])
        text = (root / 'etc/apt/sources.list.d/ondrej-ubuntu-php-noble.list').read_text()
        self.assertTrue(text.startswith(apt_source.MARK + 'deb '))
        self.assertEqual((root / 'etc/apt/sources.list.d/docker.list').read_text(), other)
        self.assertEqual(apt_source.disable(root), [], 'idempotent')

    def test_deb822_stanza_is_disabled_without_touching_keys_or_other_stanzas(self):
        mixed = OTHER_SOURCES + '\n' + PPA_SOURCES.replace('Components: main\n', 'Components: main\nEnabled: yes\n')
        root = self.tree({'sources.list.d/ondrej-ubuntu-php-noble.sources': PPA_SOURCES,
                          'sources.list.d/mixed.sources': mixed,
                          'sources.list.d/ubuntu.sources': OTHER_SOURCES})
        self.assertEqual(len(apt_source.disable(root)), 2)
        ppa = (root / 'etc/apt/sources.list.d/ondrej-ubuntu-php-noble.sources').read_text()
        self.assertEqual(ppa, PPA_SOURCES + 'Enabled: no\n')
        first, second = (root / 'etc/apt/sources.list.d/mixed.sources').read_text().split('\n\n')
        self.assertEqual(first + '\n', OTHER_SOURCES)
        self.assertIn('Signed-By: /etc/apt/keyrings/ondrej.gpg', second)
        self.assertEqual(second.count('Enabled:'), 1)
        self.assertTrue(second.rstrip('\n').endswith('Enabled: no'))
        self.assertEqual((root / 'etc/apt/sources.list.d/ubuntu.sources').read_text(), OTHER_SOURCES)
        self.assertEqual(apt_source.disable(root), [], 'idempotent')

    def test_absent_source_is_a_no_op(self):
        root = self.tree({'sources.list.d/ubuntu.sources': OTHER_SOURCES})
        self.assertEqual(apt_source.disable(root), [])
        self.assertFalse(apt_source.UNUSED.search('https://ppa.launchpadcontent.net/ondrej/php-qa/ubuntu'))


if __name__ == '__main__':
    unittest.main()
