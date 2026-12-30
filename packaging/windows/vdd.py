"""Ship a pinned, unmodified driver archive only in the Windows test package."""
import hashlib
from pathlib import Path
import shutil
import urllib.request
import xml.etree.ElementTree as ET

VERSION = '26.12.3'
SHA256 = '9238068c6288e05445381e7bfb111d71e1a554d44f5f9293d5156d181c83c066'
ARCHIVE = 'VirtualDisplayDriver-x64.Driver.Only.zip'
URL = f'https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/{VERSION}/{ARCHIVE}'
RELATIVE = 'DisplayDriver/' + ARCHIVE
ACTION = 'CleanupDisplayDriver'


def enabled(identity):
    return identity['bundle_id'] == 'app.meldow.test'


def check_archive(archive):
    if not archive.is_file() or hashlib.sha256(archive.read_bytes()).hexdigest() != SHA256:
        raise RuntimeError('Virtual Display Driver archive hash mismatch')


def bundle(cache: Path, payload: Path):
    # The vendor reuses this filename across versions.
    directory = cache / f'vdd-{VERSION}'
    directory.mkdir(parents=True, exist_ok=True)
    archive = directory / ARCHIVE
    if not archive.exists():
        temporary = archive.with_suffix('.download')
        try:
            urllib.request.urlretrieve(URL, temporary)
            check_archive(temporary)
            temporary.replace(archive)
        finally:
            temporary.unlink(missing_ok=True)
    check_archive(archive)
    target = payload / RELATIVE
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(archive, target)
    return [RELATIVE]


def verify_extracted(manifest, extracted, included):
    files = [node for node in ET.parse(manifest).getroot().iter() if node.tag.rsplit('}', 1)[-1] == 'File']
    if any(node.get('Name', '').casefold() == 'displaydriver.ps1' for node in files):
        raise RuntimeError('MSI must not install the embedded display driver script as a file')
    archives = [node for node in files if node.get('Name', '').casefold() == ARCHIVE.casefold()]
    if len(archives) != int(included):
        raise RuntimeError('MSI display driver archive count does not match the product identity')
    if included:
        check_archive(extracted / 'File' / archives[0].get('Id'))


def verify_cleanup(tables, included):
    action = [row for row in tables.get('CustomAction', []) if row[0] == ACTION or row[3] == ACTION]
    execute = {row[0]: row for row in tables.get('InstallExecuteSequence', [])}
    ui = any(row[0] == ACTION for row in tables.get('InstallUISequence', []))
    if not included:
        if action or ACTION in execute or ui:
            raise RuntimeError('Unexpected display driver cleanup in this product')
        return
    try:
        valid = (len(action) == 1 and action[0][:4] == [ACTION, '3649', 'InstallerCA', ACTION]
                 and execute[ACTION][1] == 'REMOVE~="ALL" AND NOT UPGRADINGPRODUCTCODE'
                 and int(execute['CheckQuiescence'][2]) < int(execute[ACTION][2])
                 < int(execute['CleanupUserData'][2]) < int(execute['InstallFinalize'][2]) and not ui)
    except (KeyError, ValueError, IndexError):
        valid = False
    if not valid:
        raise RuntimeError('MSI display driver cleanup must be SYSTEM commit-only on standalone uninstall')
