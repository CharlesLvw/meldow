"""Tests for the fork Windows-only release assembly and publishing."""
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'build-support'))
import fork_windows_release as F
from provenance import digest

COMMIT = 'a' * 40
TREE = 'b' * 64


class ForkWindowsRelease(unittest.TestCase):
    def setUp(self):
        identity = patch.object(F, 'IDENTITY', {**F.IDENTITY, 'version': '0.1.0'})
        identity.start()
        self.addCleanup(identity.stop)

    @staticmethod
    def mock_export(output, commit, *, version, tree):
        if (commit, version, tree) != (COMMIT, '0.1.0', TREE):
            raise AssertionError('wrong source binding')
        output.mkdir()
        path = output / (F.source_archive.stem(version, commit) + '.tar.gz')
        path.write_bytes(b'fixture archive')
        (output / 'SHA256SUMS').write_bytes(f'{digest(path)}  {path.name}\n'.encode())
        return dict(name=path.name, sha256=digest(path), size=path.stat().st_size)

    @staticmethod
    def staged(root, configured=False):
        downloads = root / 'downloads'
        downloads.mkdir(parents=True)
        name = 'Meldow-0.1.0-windows-x64.msi'
        msi = downloads / name
        msi.write_bytes(b'fixture msi')
        artifact = dict(name=name, size=msi.stat().st_size, sha256=digest(msi))
        record = dict(
            product='Meldow',
            version='0.1.0',
            build=28,
            built_commit=COMMIT,
            source_tree_sha256=TREE,
            reporting=dict(configured=configured, report_sent=False, version='0.1.0', build=28),
            artifacts=[artifact],
        )
        (downloads / 'release-windows.json').write_text(json.dumps(record))
        return downloads, record, artifact

    def assemble(self, downloads, output):
        with patch.object(F, 'source_tree_sha256', return_value=TREE), patch.object(
            F.source_archive, 'export', self.mock_export
        ):
            return F.assemble(downloads, output, 28, COMMIT)

    def test_assemble_writes_public_shape_and_checks_hashes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            downloads, _, artifact = self.staged(root)
            files = self.assemble(downloads, root / 'final')
            self.assertEqual(
                [path.name for path in files],
                [artifact['name'], 'Meldow-0.1.0-source-' + COMMIT[:12] + '.tar.gz', 'release.json', 'SHA256SUMS'],
            )
            release = json.loads((root / 'final/release.json').read_text())
            self.assertEqual(list(release['platforms']), ['windows'])
            self.assertEqual(release['artifacts'], [artifact])
            self.assertEqual(release['source_archive']['name'], files[1].name)
            self.assertEqual(
                (root / 'final/SHA256SUMS').read_text().splitlines()[1:],
                [f'{artifact["sha256"]}  {artifact["name"]}', f'{digest(root / "final/release.json")}  release.json'],
            )
            with patch.object(F, 'source_tree_sha256', return_value=TREE), patch.object(F.source_archive, 'verify'):
                self.assertEqual(F.release_files(root / 'final', COMMIT), files)
            (root / 'final' / artifact['name']).write_bytes(b'tampered')
            with self.assertRaisesRegex(ValueError, 'hash/size'):
                with patch.object(F, 'source_tree_sha256', return_value=TREE), patch.object(F.source_archive, 'verify'):
                    F.release_files(root / 'final', COMMIT)

    def test_reporting_release_and_foreign_commit_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            downloads, record, _ = self.staged(root, configured=True)
            with self.assertRaisesRegex(ValueError, 'reporting'):
                self.assemble(downloads, root / 'final')
            record['reporting']['configured'] = False
            record['built_commit'] = 'c' * 40
            (downloads / 'release-windows.json').write_text(json.dumps(record))
            with self.assertRaisesRegex(ValueError, 'differs'):
                self.assemble(downloads, root / 'bad')

    def test_publish_uses_public_asset_layout_and_fork_repository(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            downloads, _, _ = self.staged(root)
            final = root / 'final'
            files = self.assemble(downloads, final)
            notes = root / 'notes.md'
            notes.write_text('# Meldow 0.1.0\n')
            with patch.object(F, 'source_tree_sha256', return_value=TREE), \
                    patch.object(F.source_archive, 'verify'), \
                    patch.object(F.subprocess, 'check_output', return_value='') as remote, \
                    patch.object(F.subprocess, 'run') as run:
                F.publish(final, COMMIT, 'example/meldow', notes, draft=True)
                self.assertIn('refs/tags/v0.1.0', remote.call_args.args[0])
                command = run.call_args.args[0]
                self.assertEqual(command[:3], ['gh', 'release', 'create'])
                self.assertIn('--draft', command)
                self.assertEqual(command[command.index('--repo') + 1], 'example/meldow')
                self.assertEqual(command[command.index('--target') + 1], COMMIT)
                self.assertEqual(command[command.index('--notes-file') + 1], str(notes))
                self.assertEqual(command[-len(files):], list(map(str, files)))
                remote.return_value = 'c' * 40 + '\trefs/tags/v0.1.0\n'
                with self.assertRaisesRegex(ValueError, 'different'):
                    F.publish(final, COMMIT, 'example/meldow', notes)
                run.reset_mock()
                remote.return_value = COMMIT + '\trefs/tags/v0.1.0\n'
                F.publish(final, COMMIT, 'example/meldow', notes)
                self.assertNotIn('--draft', run.call_args.args[0])


if __name__ == '__main__':
    unittest.main()
