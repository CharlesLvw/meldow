"""Check the privileged display installer without running any privileged action."""
import importlib.util
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

WINDOWS = Path(__file__).resolve().parents[1] / 'windows'
SCRIPT = (WINDOWS / 'DisplayDriver.ps1').read_text(encoding='ascii')
SPEC = importlib.util.spec_from_file_location('vdd', WINDOWS / 'vdd.py')
VDD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(VDD)


class DisplayDriverScript(unittest.TestCase):
    def test_install_uses_only_the_pinned_package_and_stages_without_attaching(self):
        self.assertIn(f"$version = '{VDD.VERSION}'", SCRIPT)
        self.assertIn(f"$archiveHash = '{VDD.SHA256}'", SCRIPT)
        self.assertIn(VDD.RELATIVE.replace('/', '\\'), SCRIPT)
        self.assertRegex(SCRIPT, r"\$signer = '[A-F0-9]{40}'")
        self.assertIn("$signature.Status -ne 'Valid'", SCRIPT)
        self.assertIn('$signature.SignerCertificate.Thumbprint -ne $signer', SCRIPT)
        self.assertLess(SCRIPT.index('Get-FileHash -LiteralPath $bundle'), SCRIPT.index('ExtractToDirectory'))
        self.assertLess(SCRIPT.index('Get-AuthenticodeSignature'), SCRIPT.index('/add-driver'))
        self.assertNotRegex(SCRIPT, r'(?i)\b(?:Invoke-WebRequest|Invoke-RestMethod|Import-Certificate|TrustedPublisher)\b')
        self.assertNotRegex(SCRIPT, r'(?i)/(?:install|uninstall|force|enable-device|disable-device)\b')
        self.assertIn('Invoke-Pnp "/delete-driver $name"', SCRIPT)

    def test_tasks_have_fixed_arguments_and_the_off_task_is_the_only_boot_trigger(self):
        self.assertIn("$taskPath = '\\Meldow Test'", SCRIPT)
        self.assertIn("foreach ($mode in 'on','off')", SCRIPT)
        self.assertIn('$exec.Arguments = "display-driver $mode"', SCRIPT)
        self.assertNotIn('$(Arg', SCRIPT)
        self.assertIn("$task.Settings.ExecutionTimeLimit = 'PT0S'", SCRIPT)
        self.assertRegex(SCRIPT, r"if \(\$mode -eq 'off'\) \{[^{}]*\.Triggers\.Create\(8\)")
        self.assertEqual(SCRIPT.count('.Triggers.Create('), 1)
        self.assertIn("RegisterTaskDefinition($name, $task, 2, 'S-1-5-18', $null, 5, $taskAcl)", SCRIPT)
        self.assertIn('(A;;GRGX;;;BU)', SCRIPT)
        self.assertIn('$task.GetSecurityDescriptor(4)', SCRIPT)

    def test_uninstall_requires_a_matching_receipt_and_never_deletes_unknown_files(self):
        self.assertIn('$record.PublishedName -notmatch', SCRIPT)
        self.assertIn('Get-FileHash -LiteralPath $published', SCRIPT)
        self.assertIn('[IO.File]::ReadAllText($ownerFile) -cne $record.OwnerId', SCRIPT)
        self.assertIn('[IO.FileAttributes]::ReparsePoint', SCRIPT)
        self.assertIn('[IO.Directory]::Move($pending, $configuration)', SCRIPT)
        self.assertNotRegex(SCRIPT, r'(?i)Remove-Item[^\n]+-Recurse')
        self.assertNotRegex(SCRIPT, r'(?i)Directory\]::Delete\(\$configuration,')
        self.assertLess(SCRIPT.index('$task.Stop(0)'), SCRIPT.index('Remove-InactiveDisplay $record'))
        self.assertLess(SCRIPT.index('Remove-InactiveDisplay $record'), SCRIPT.index('Remove-Package $record.PublishedName'))
        self.assertIn('$record.LastInstance', SCRIPT)
        self.assertIn('$driver.InfPath -ne $record.PublishedName', SCRIPT)
        self.assertLess(SCRIPT.index('$driver.InfPath -ne $record.PublishedName'), SCRIPT.index('/remove-device'))
        self.assertLess(SCRIPT.index('Remove-Package $record.PublishedName'), SCRIPT.index('Remove-Configuration $record.OwnerId'))

    @unittest.skipUnless(os.name == 'nt', 'requires Windows PowerShell')
    def test_powershell_parses_the_installer_and_rejects_ambiguous_receipts(self):
        # Evaluate just the receipt predicate with a mocked file lookup. The
        # real marker, device list, scheduler and package store are untouched.
        command = r"""
$ErrorActionPreference = 'Stop'
$tokens = $null
$parseErrors = $null
$tree = [Management.Automation.Language.Parser]::ParseInput(
    [Console]::In.ReadToEnd(), [ref]$tokens, [ref]$parseErrors)
if ($parseErrors.Count) { throw 'PowerShell syntax error' }
$predicate = $tree.Find({param($node)
    $node -is [Management.Automation.Language.FunctionDefinitionAst] -and
    $node.Name -eq 'Test-Receipt'
}, $false)
if (!$predicate) { throw 'Missing receipt predicate' }
. ([ScriptBlock]::Create($predicate.Extent.Text))
$root = 'Application'
$infDirectory = [Environment]::CurrentDirectory
$configuration = 'Configuration'
$archiveHash = 'archive'
$infHash = 'inf'
function Test-Path($LiteralPath) { return $false }
$receipt = @{InstallDir=$root;DirectoryOwned=1;OwnerId=('a' * 32);PublishedName='oem19.inf';Archive='archive';InfHash='inf'}
if (!(Test-Receipt $receipt)) { throw 'Valid repair receipt rejected' }
foreach ($name in @('..\oem19.inf', 'oem19.inf /force', 'oem.inf', 'oem3.dll', '')) {
    $copy = $receipt.Clone()
    $copy.PublishedName = $name
    if (Test-Receipt $copy) { throw 'Invalid INF name accepted' }
}
foreach ($key in $receipt.Keys) {
    $copy = $receipt.Clone()
    $copy.Remove($key)
    if (Test-Receipt $copy) { throw 'Partial receipt accepted' }
}
function Test-Path($LiteralPath) { return $true }
function Get-FileHash($LiteralPath) { return @{Hash='new-owner'} }
if (Test-Receipt $receipt) { throw 'Reused INF name accepted' }
"""
        shell = Path(os.environ['SystemRoot']) / 'System32/WindowsPowerShell/v1.0/powershell.exe'
        with tempfile.TemporaryDirectory() as directory:
            result = subprocess.run([str(shell), '-NoProfile', '-NonInteractive', '-Command', command],
                                    cwd=directory, input=SCRIPT, capture_output=True, text=True, timeout=25)
        self.assertEqual(result.returncode, 0, result.stderr)
