"""Offline package tests for the optional Windows display driver."""
import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location('vdd', ROOT / 'packaging/windows/vdd.py')
V = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(V)


class DisplayDriverBundle(unittest.TestCase):
    def test_only_meldow_test_includes_the_driver_and_pins_its_license(self):
        self.assertTrue(V.enabled({'bundle_id': 'app.meldow.test'}))
        for name in ('app.meldow.workspace', 'app.meldow.test.ui', 'unknown'):
            self.assertFalse(V.enabled({'bundle_id': name}))
        manifest = json.loads((ROOT / 'licenses/native-inventory.json').read_text())
        entry, = [item for item in manifest['components'] if item['name'] == 'Virtual Display Driver']
        self.assertEqual(entry['version'], V.VERSION)
        script = (ROOT / 'packaging/windows/DisplayDriver.ps1').read_text(encoding='utf-8')
        self.assertIn(f"$version = '{V.VERSION}'", script)
        self.assertIn(f"$archiveHash = '{V.SHA256}'", script)
        self.assertIn(V.RELATIVE.replace('/', '\\'), script)
        self.assertEqual(entry['archive'], {'url': V.URL, 'sha256': V.SHA256})
        self.assertEqual(entry['source'], {'url': V.URL, 'integrity': 'sha256:' + V.SHA256})
        self.assertEqual(entry['selectedLicense'], 'MIT')
        self.assertFalse(entry['modified'])
        self.assertEqual(entry['platforms'], ['windows-x64'])
        self.assertEqual(entry['packagePatterns'], ['**/' + V.RELATIVE])
        license_file, = entry['licenseFiles']
        self.assertEqual(hashlib.sha256((ROOT / license_file['path']).read_bytes()).hexdigest(),
                         license_file['sha256'])

    def test_verified_archive_is_copied_unchanged_then_reused_offline(self):
        original = b'archive bytes'
        def download(url, path):
            self.assertEqual(url, V.URL)
            path.write_bytes(original)
        with tempfile.TemporaryDirectory() as folder, patch.object(V, 'SHA256', hashlib.sha256(original).hexdigest()), \
                patch.object(V.urllib.request, 'urlretrieve', side_effect=download) as fetch:
            root = Path(folder)
            for target in ('first', 'again'):
                payload = root / target
                self.assertEqual(V.bundle(root / 'cache', payload), [V.RELATIVE])
                self.assertEqual((payload / V.RELATIVE).read_bytes(), original)
                self.assertEqual([p for p in payload.rglob('*') if p.is_file()], [payload / V.RELATIVE])
            fetch.assert_called_once()
            archive, = (root / 'cache').rglob(V.ARCHIVE)
            self.assertIn(V.VERSION, archive.parent.name)
            archive.write_bytes(b'tampered')
            with self.assertRaisesRegex(RuntimeError, 'hash mismatch'):
                V.bundle(root / 'cache', root / 'other')
            fetch.assert_called_once()
            self.assertFalse((root / 'other').exists())

    def test_bad_download_is_never_promoted_or_packaged(self):
        def download(_, path):
            path.write_bytes(b'tampered')
        with tempfile.TemporaryDirectory() as folder, patch.object(V.urllib.request, 'urlretrieve', side_effect=download):
            root = Path(folder)
            with self.assertRaisesRegex(RuntimeError, 'hash mismatch'):
                V.bundle(root / 'cache', root / 'payload')
            self.assertFalse(any(p.is_file() for p in root.rglob('*')))
            self.assertFalse((root / 'payload').exists())

    def test_decompiled_msi_checks_the_count_hash_and_absence_of_a_script(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / 'File').mkdir()
            manifest = root / 'manifest.xml'
            entry = f'<File Name="{V.ARCHIVE}" Id="archive"/>'
            archive = root / 'File/archive'
            archive.write_bytes(b'fixture')
            with patch.object(V, 'SHA256', hashlib.sha256(archive.read_bytes()).hexdigest()):
                manifest.write_text('<Wix/>')
                V.verify_extracted(manifest, root, False)
                with self.assertRaisesRegex(RuntimeError, 'count'):
                    V.verify_extracted(manifest, root, True)
                manifest.write_text(f'<Wix>{entry}</Wix>')
                V.verify_extracted(manifest, root, True)
                with self.assertRaisesRegex(RuntimeError, 'count'):
                    V.verify_extracted(manifest, root, False)
                archive.write_bytes(b'changed')
                with self.assertRaisesRegex(RuntimeError, 'hash mismatch'):
                    V.verify_extracted(manifest, root, True)
                manifest.write_text(f'<Wix>{entry}{entry}</Wix>')
                with self.assertRaisesRegex(RuntimeError, 'count'):
                    V.verify_extracted(manifest, root, True)
                manifest.write_text(f'<Wix>{entry}<File Name="DisplayDriver.ps1"/></Wix>')
                with self.assertRaisesRegex(RuntimeError, 'must not install'):
                    V.verify_extracted(manifest, root, True)

    def test_cleanup_runs_as_system_only_at_the_commit_of_full_removal(self):
        tables = {
            'CustomAction': [[V.ACTION, '3649', 'InstallerCA', V.ACTION]],
            'InstallExecuteSequence': [['CheckQuiescence', '', '1901'],
                                       [V.ACTION, 'REMOVE~="ALL" AND NOT UPGRADINGPRODUCTCODE', '6596'],
                                       ['CleanupUserData', '', '6598'], ['InstallFinalize', '', '6600']],
        }
        V.verify_cleanup(tables, True)
        V.verify_cleanup({}, False)
        with self.assertRaisesRegex(RuntimeError, 'Unexpected'):
            V.verify_cleanup(tables, False)
        for case in ('missing', 'deferred', 'alias', 'install', 'upgrade', 'early', 'late', 'ui'):
            changed = copy.deepcopy(tables)
            if case == 'missing': changed['CustomAction'] = []
            if case == 'deferred': changed['CustomAction'][0][1] = '3137'
            if case == 'alias': changed['CustomAction'].append(['Alias', '1', 'InstallerCA', V.ACTION])
            if case == 'install': changed['InstallExecuteSequence'][1][1] = ''
            if case == 'upgrade': changed['InstallExecuteSequence'][1][1] = 'REMOVE~="ALL"'
            if case == 'early': changed['InstallExecuteSequence'][1][2] = '1000'
            if case == 'late': changed['InstallExecuteSequence'][1][2] = '6599'
            if case == 'ui': changed['InstallUISequence'] = [[V.ACTION, '', '6500']]
            with self.subTest(case=case), self.assertRaisesRegex(RuntimeError, 'commit-only'):
                V.verify_cleanup(changed, True)
