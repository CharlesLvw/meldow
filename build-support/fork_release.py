#!/usr/bin/env python3
"""Assemble and publish a Meldow fork release in the public release layout.

The package records come from the same packagers the public release uses.
This script assembles both platforms (macOS ZIP and Windows MSI): it adds the
matching source archive, release.json and SHA256SUMS, and creates the GitHub
release for this repository. Mac packages use the fork build's self-signed
certificate; the upstream project certificate is not required.
"""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess

from identity import IDENTITY
from provenance import digest, source_tree_sha256
from public_release import reporting_configured, require_report_notice, verify_reporting
import source_archive


SUFFIX = {'macos': '.zip', 'windows': '.msi'}


def _one(paths, description):
    if len(paths) != 1:
        raise ValueError(f'expected one {description}')
    return paths[0]


def _record(downloads, filename, description):
    path = _one(list(Path(downloads).rglob(filename)), description)
    return path.parent, json.loads(path.read_text(encoding='utf-8-sig'))


def _proof(directory, record):
    path = directory / 'report-configuration-check.json'
    if not path.is_file():
        raise ValueError('missing report configuration check')
    proof = json.loads(path.read_text(encoding='utf-8-sig'))
    configured = verify_reporting(proof, record)
    if configured or configured != reporting_configured(os.environ):
        raise ValueError('fork release expects reporting to be unconfigured')
    return proof


def _artifact(directory, record, platform):
    artifacts = record.get('artifacts') or []
    if len(artifacts) != 1:
        raise ValueError(f'expected one {platform} artifact')
    artifact = artifacts[0]
    name = artifact.get('name', '')
    if not isinstance(name, str) or Path(name).name != name or Path(name).suffix != SUFFIX[platform]:
        raise ValueError(f'expected one {platform} artifact')
    source = directory / name
    if (
        source.is_symlink()
        or not source.is_file()
        or digest(source) != artifact.get('sha256')
        or source.stat().st_size != artifact.get('size')
    ):
        raise ValueError('package artifact hash/size mismatch')
    return artifact, source


def _mac_package(downloads, build, commit, tree):
    directory, record = _record(downloads, 'local-build.json', 'Mac package record')
    if record.get('product') != IDENTITY['name']:
        raise ValueError('different package product')
    if (record.get('version'), record.get('build'), record.get('source_tree_sha256')) != (
        IDENTITY['version'],
        build,
        tree,
    ):
        raise ValueError('Mac package version/build/source differs from checkout')
    if record.get('source_commit') is not None:
        raise ValueError('public packages must not carry a source commit')
    if record.get('distribution') != 'public' or record.get('notarized') is not False:
        raise ValueError('expected a public, non-notarized Mac package')
    if record.get('signing') != 'self-signed' or not re.fullmatch(
        '[0-9a-fA-F]{40}', str(record.get('signing_certificate_sha1', ''))
    ):
        raise ValueError('expected a self-signed Mac package')
    if not isinstance(record.get('archive'), dict):
        raise ValueError('Mac package record has no archive')
    record = dict(record)
    record['artifacts'] = [record.pop('archive')]
    proof = _proof(directory, record)
    artifact, source = _artifact(directory, record, 'macos')
    record.update(built_commit=commit, reporting=proof)
    return record, artifact, source


def _windows_package(downloads, build, commit, tree):
    directory, record = _record(downloads, 'release.json', 'Windows package record')
    if record.get('product') != IDENTITY['name']:
        raise ValueError('different package product')
    if (record.get('version'), record.get('build'), record.get('source_tree_sha256')) != (
        IDENTITY['version'],
        build,
        tree,
    ):
        raise ValueError('Windows package version/build/source differs from checkout')
    if record.get('source_commit') is not None:
        raise ValueError('public packages must not carry a source commit')
    if record.get('signing') != 'unsigned':
        raise ValueError('expected an unsigned Windows package')
    if record.get('update_test_feed') or record.get('update_test_fail_health'):
        raise ValueError('qualification test builds cannot become release assets')
    proof = _proof(directory, record)
    artifact, source = _artifact(directory, record, 'windows')
    record.update(built_commit=commit, reporting=proof)
    return record, artifact, source


def assemble(downloads, output, build, commit):
    if not re.fullmatch('[0-9a-f]{40}', commit):
        raise ValueError('full built commit required')
    if not 28 <= build < 2**31:
        raise ValueError('public release build must be 28..2147483647')
    tree = source_tree_sha256()
    records = {}
    artifacts = []
    sources = []
    for platform, read in (('macos', _mac_package), ('windows', _windows_package)):
        record, artifact, source = read(downloads, build, commit, tree)
        records[platform] = record
        artifacts.append(artifact)
        sources.append(source)
    require_report_notice(False)
    archive = source_archive.export(output, commit, version=IDENTITY['version'], tree=tree)
    for source in sources:
        shutil.copy2(source, output / source.name)
    release = dict(
        schema=1,
        product=IDENTITY['name'],
        version=IDENTITY['version'],
        build=build,
        built_commit=commit,
        source_tree_sha256=tree,
        platforms=records,
        artifacts=artifacts,
        source_archive=archive,
    )
    record_path = output / 'release.json'
    record_path.write_text(json.dumps(release, indent=2) + '\n')
    with (output / 'SHA256SUMS').open('a', encoding='ascii', newline='\n') as checksums:
        for path in [*(output / artifact['name'] for artifact in artifacts), record_path]:
            checksums.write(f'{digest(path)}  {path.name}\n')
    return [*(output / artifact['name'] for artifact in artifacts), output / archive['name'], record_path, output / 'SHA256SUMS']


def release_files(directory, commit):
    directory = Path(directory)
    metadata = directory / 'release.json'
    checksums = directory / 'SHA256SUMS'
    if metadata.is_symlink() or checksums.is_symlink():
        raise ValueError('release metadata must be regular files')
    record = json.loads(metadata.read_bytes())
    if (
        record.get('product') != IDENTITY['name']
        or record.get('built_commit') != commit
        or record.get('version') != IDENTITY['version']
        or record.get('source_tree_sha256') != source_tree_sha256()
    ):
        raise ValueError('release source differs from built commit')
    platforms = record.get('platforms') or {}
    if list(platforms) != ['macos', 'windows']:
        raise ValueError('fork release must contain both platforms')
    platform_assets = []
    for platform, suffix in SUFFIX.items():
        package = platforms[platform]
        if any(
            package.get(key) != record.get(key)
            for key in ('product', 'version', 'build', 'built_commit', 'source_tree_sha256')
        ):
            raise ValueError('inconsistent release platform')
        artifacts = package.get('artifacts') or []
        if len(artifacts) != 1 or Path(artifacts[0].get('name', '')).suffix != suffix:
            raise ValueError('inconsistent release platform')
        if platform == 'macos':
            if (
                package.get('distribution') != 'public'
                or package.get('signing') != 'self-signed'
                or package.get('notarized') is not False
                or not re.fullmatch('[0-9a-fA-F]{40}', str(package.get('signing_certificate_sha1', '')))
            ):
                raise ValueError('inconsistent Mac package signing')
        elif package.get('signing') != 'unsigned':
            raise ValueError('inconsistent Windows package signing')
        if verify_reporting(package.get('reporting'), package):
            raise ValueError('fork release expects reporting to be unconfigured')
        platform_assets.extend(artifacts)
    if record.get('artifacts') != platform_assets:
        raise ValueError('inconsistent release assets')
    require_report_notice(False)
    archive = record.get('source_archive')
    if not archive or archive['name'] != source_archive.stem(record['version'], commit) + '.tar.gz':
        raise ValueError('missing corresponding source archive')
    lines = []
    for asset in [archive, *platform_assets]:
        name = asset['name']
        path = directory / name
        if (
            not re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9_. -]*', name)
            or path.is_symlink()
            or not path.is_file()
            or path.stat().st_size != asset['size']
            or digest(path) != asset['sha256']
        ):
            raise ValueError('release asset hash/size mismatch')
        lines.append(f"{asset['sha256']}  {name}\n")
    lines.append(f'{digest(metadata)}  release.json\n')
    if checksums.read_bytes() != ''.join(lines).encode('ascii'):
        raise ValueError('release checksum list mismatch')
    source_archive.verify(directory / archive['name'], commit, record['version'], record['source_tree_sha256'])
    return [directory / item['name'] for item in [*platform_assets, archive]] + [metadata, checksums]


def publish(directory, commit, repository, notes, draft=False, replace=False, tag=None):
    if not re.fullmatch(r'[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+', repository):
        raise ValueError('repository must be owner/name')
    files = release_files(directory, commit)
    tag = tag or 'v' + IDENTITY['version']
    if not re.fullmatch(r'v[0-9A-Za-z_.-]+', tag):
        raise ValueError('invalid release tag')
    rows = subprocess.check_output(
        [
            'git',
            'ls-remote',
            '--tags',
            f'https://github.com/{repository}.git',
            f'refs/tags/{tag}',
            f'refs/tags/{tag}^{{}}',
        ],
        text=True,
    ).splitlines()
    targets = {}
    for row in rows:
        sha, ref = row.split()
        targets[ref] = sha
    if rows:
        target = targets.get(f'refs/tags/{tag}^{{}}') or targets[f'refs/tags/{tag}']
        if target != commit:
            raise ValueError('release tag already targets a different commit')
    if replace:
        existing = subprocess.run(
            ['gh', 'release', 'view', tag, '--repo', repository],
            check=False,
            capture_output=True,
            text=True,
        )
        if existing.returncode == 0:
            subprocess.run(
                ['gh', 'release', 'delete', tag, '--repo', repository, '--yes', '--cleanup-tag'],
                check=True,
            )
    command = [
        'gh',
        'release',
        'create',
        tag,
        '--repo',
        repository,
        '--target',
        commit,
        '--title',
        IDENTITY['name'] + ' ' + IDENTITY['version'],
    ]
    if draft:
        command.append('--draft')
    command += ['--notes-file', str(notes), *map(str, files)]
    subprocess.run(command, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest='operation', required=True)
    make = sub.add_parser('assemble')
    make.add_argument('--downloads', type=Path, required=True)
    make.add_argument('--output', type=Path, required=True)
    make.add_argument('--build', type=int, required=True)
    make.add_argument('--commit', required=True)
    share = sub.add_parser('publish')
    share.add_argument('--directory', type=Path, required=True)
    share.add_argument('--commit', required=True)
    share.add_argument('--repository', required=True)
    share.add_argument('--notes', type=Path, default=Path('.github/release-notes.txt'))
    share.add_argument('--draft', action='store_true')
    share.add_argument('--replace', action='store_true', help='replace an existing release for this tag')
    share.add_argument('--tag', help='release tag (defaults to v<version>)')
    args = parser.parse_args()
    try:
        if args.operation == 'assemble':
            files = assemble(args.downloads, args.output, args.build, args.commit)
            print('\n'.join(str(path) for path in files))
        else:
            publish(
                args.directory,
                args.commit,
                args.repository,
                args.notes,
                args.draft,
                args.replace,
                args.tag,
            )
    except (KeyError, ValueError, OSError, subprocess.CalledProcessError) as error:
        parser.error(str(error))


if __name__ == '__main__':
    main()
