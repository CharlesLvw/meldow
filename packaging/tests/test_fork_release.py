"""Tests for the fork multi-platform release assembly and publishing."""
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'build-support'))
import fork_release as F
from provenance import digest

COMMIT = 'a' * 40
TREE = 'b' * 64


class ForkRelease(unittest.TestCase):
    def setUp(self):
        identity = patch.object(F, 'IDENTITY', {**F.IDENTITY, 'version': '0.1.0'})
        identity.start()
        self.addCleanup(identity.stop)
        env = patch.dict(os.environ, {'MELDOW_REPORT_DSN': '', 'MELDOW_REPORT_REGION': 'eu'})
        env.start()
        self.addCleanup(env.stop)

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
        mac = downloads / 'macos'
        win = downloads / 'windows'
        mac.mkdir(parents=True)
        win.mkdir(parents=True)
        proof = dict(configured=configured, report_sent=False, version='0.1.0', build=28)
        name = F.IDENTITY['name']
        mac_zip = mac / f'{name}-0.1.0-macos-arm64.zip'
        mac_zip.write_bytes(b'fixture mac zip')
        mac_archive = dict(name=mac_zip.name, size=mac_zip.stat().st_size, sha256=digest(mac_zip))
        mac_record = dict(
            product=name,
            version='0.1.0',
            build=28,
            source_tree_sha256=TREE,
            source_commit=None,
            distribution='public',
            signing='self-signed',
            signing_certificate_sha1='A' * 40,
            notarized=False,
            archive=mac_archive,
        )
        (mac / 'local-build.json').write_text(json.dumps(mac_record))
        (mac / 'report-configuration-check.json').write_text(json.dumps(proof))
        msi = win / f'{name}-0.1.0-windows-x64.msi'
        msi.write_bytes(b'fixture msi')
        artifact = dict(name=msi.name, size=msi.stat().st_size, sha256=digest(msi))
        win_record = dict(
            product=name,
            version='0.1.0',
            build=28,
            source_tree_sha256=TREE,
            source_commit=None,
            signing='unsigned',
            update_test_feed=None,
            update_test_fail_health=False,
            artifacts=[artifact],
        )
        (win / 'release.json').write_text(json.dumps(win_record))
        (win / 'report-configuration-check.json').write_text(json.dumps(proof))
        return downloads, mac_archive, artifact

    def assemble(self, downloads, output):
        with patch.object(F, 'source_tree_sha256', return_value=TREE), patch.object(
            F.source_archive, 'export', self.mock_export
        ):
            return F.assemble(downloads, output, 28, COMMIT)

    def test_assemble_writes_public_shape_for_both_platforms(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            downloads, mac_archive, win_artifact = self.staged(root)
            files = self.assemble(downloads, root / 'final')
            archive_name = F.source_archive.stem('0.1.0', COMMIT) + '.tar.gz'
            self.assertEqual(
                [path.name for path in files],
                [mac_archive['name'], win_artifact['name'], archive_name, 'release.json', 'SHA256SUMS'],
            )
            release = json.loads((root / 'final/release.json').read_text())
            self.assertEqual(list(release['platforms']), ['macos', 'windows'])
            self.assertEqual(release['artifacts'], [mac_archive, win_artifact])
            self.assertEqual(release['platforms']['macos']['artifacts'], [mac_archive])
            self.assertNotIn('archive', release['platforms']['macos'])
            self.assertEqual(release['platforms']['macos']['signing'], 'self-signed')
            self.assertEqual(release['source_archive']['name'], archive_name)
            lines = (root / 'final/SHA256SUMS').read_text().splitlines()
            self.assertEqual(len(lines), 4)
            self.assertEqual(lines[0].split('  ')[1], archive_name)
            self.assertEqual(lines[1].split('  ')[1], mac_archive['name'])
            self.assertEqual(lines[2].split('  ')[1], win_artifact['name'])
            self.assertEqual(lines[3], f'{digest(root / "final/release.json")}  release.json')
            with patch.object(F, 'source_tree_sha256', return_value=TREE), patch.object(F.source_archive, 'verify'):
                self.assertEqual(F.release_files(root / 'final', COMMIT), files)
            (root / 'final' / win_artifact['name']).write_bytes(b'tampered')
            with self.assertRaisesRegex(ValueError, 'hash/size'):
                with patch.object(F, 'source_tree_sha256', return_value=TREE), patch.object(F.source_archive, 'verify'):
                    F.release_files(root / 'final', COMMIT)

    def test_invalid_packages_are_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            downloads, _, _ = self.staged(root / 'one', configured=True)
            with self.assertRaisesRegex(ValueError, 'reporting'):
                self.assemble(downloads, root / 'final')
            downloads, _, _ = self.staged(root / 'two')
            win = downloads / 'windows/release.json'
            record = json.loads(win.read_text())
            record['source_tree_sha256'] = 'c' * 64
            win.write_text(json.dumps(record))
            with self.assertRaisesRegex(ValueError, 'differs'):
                self.assemble(downloads, root / 'bad')
            downloads, _, _ = self.staged(root / 'three')
            mac = downloads / 'macos/local-build.json'
            record = json.loads(mac.read_text())
            record['signing'] = 'ad-hoc'
            mac.write_text(json.dumps(record))
            with self.assertRaisesRegex(ValueError, 'self-signed'):
                self.assemble(downloads, root / 'bad-mac')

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
