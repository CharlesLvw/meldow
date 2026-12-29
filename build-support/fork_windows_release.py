#!/usr/bin/env python3
"""Assemble and publish a Windows-only Meldow fork release in the public layout.

The package and its staged record come from the same commands the upstream
release uses (`package.py --public-version` and `public_release.py stage`).
This script adds the Windows-only assembly: release.json, the matching source
archive and SHA256SUMS; and creates the GitHub release for this fork.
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
import source_archive
from public_release import SUFFIX, require_report_notice, verify_reporting


def staged_record(downloads):
    paths = list(Path(downloads).rglob('release-windows.json'))
    if len(paths) != 1:
        raise ValueError('expected one staged Windows release record')
    path = paths[0]
    return path, json.loads(path.read_text(encoding='utf-8-sig'))


def assemble(downloads, output, build, commit):
    downloads = Path(downloads)
    output = Path(output)
    if not re.fullmatch('[0-9a-f]{40}', commit):
        raise ValueError('full built commit required')
    if not 28 <= build < 2**31:
        raise ValueError('public release build must be 28..2147483647')
    path, record = staged_record(downloads)
    tree = source_tree_sha256()
    if record.get('product') != IDENTITY['name']:
        raise ValueError('different package product')
    if (record.get('version'), record.get('build'), record.get('built_commit'), record.get('source_tree_sha256')) != (
        IDENTITY['version'],
        build,
        commit,
        tree,
    ):
        raise ValueError('package version/build/commit/source differs from checkout')
    configured = verify_reporting(record.get('reporting'), record)
    if configured:
        raise ValueError('fork release expects reporting to be unconfigured')
    require_report_notice(configured)
    artifacts = record.get('artifacts') or []
    if len(artifacts) != 1:
        raise ValueError('expected one Windows MSI artifact')
    artifact = artifacts[0]
    if Path(artifact.get('name', '')).suffix != SUFFIX['windows'] or Path(artifact['name']).name != artifact['name']:
        raise ValueError('expected one Windows MSI artifact')
    source = path.parent / artifact['name']
    if (
        source.is_symlink()
        or not source.is_file()
        or digest(source) != artifact['sha256']
        or source.stat().st_size != artifact['size']
    ):
        raise ValueError('package artifact hash/size mismatch')

    archive = source_archive.export(output, commit, version=IDENTITY['version'], tree=tree)
    shutil.copy2(source, output / artifact['name'])
    release = dict(
        schema=1,
        product=IDENTITY['name'],
        version=IDENTITY['version'],
        build=build,
        built_commit=commit,
        source_tree_sha256=tree,
        platforms={'windows': record},
        artifacts=[artifact],
        source_archive=archive,
    )
    record_path = output / 'release.json'
    record_path.write_text(json.dumps(release, indent=2) + '\n')
    with (output / 'SHA256SUMS').open('a', encoding='ascii', newline='\n') as checksums:
        for item in (output / artifact['name'], record_path):
            checksums.write(f'{digest(item)}  {item.name}\n')
    return [output / artifact['name'], output / archive['name'], record_path, output / 'SHA256SUMS']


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
    if list(platforms) != ['windows']:
        raise ValueError('Windows fork release must contain exactly the Windows platform')
    package = platforms['windows']
    if any(
        package.get(key) != record.get(key)
        for key in ('product', 'version', 'build', 'built_commit', 'source_tree_sha256')
    ):
        raise ValueError('inconsistent release platform')
    artifacts = package.get('artifacts') or []
    if len(artifacts) != 1 or Path(artifacts[0].get('name', '')).suffix != SUFFIX['windows']:
        raise ValueError('inconsistent release platform')
    if record.get('artifacts') != artifacts:
        raise ValueError('inconsistent release assets')
    if verify_reporting(package.get('reporting'), package):
        raise ValueError('fork release expects reporting to be unconfigured')
    archive = record.get('source_archive')
    if not archive or archive['name'] != source_archive.stem(record['version'], commit) + '.tar.gz':
        raise ValueError('missing corresponding source archive')
    lines = []
    for asset in [archive, *artifacts]:
        name = asset['name']
        path = directory / name
        if (
            not re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9_.-]*', name)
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
    return [directory / item['name'] for item in [*artifacts, archive]] + [metadata, checksums]


def publish(directory, commit, repository, notes, draft=False):
    if not re.fullmatch(r'[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+', repository):
        raise ValueError('repository must be owner/name')
    files = release_files(directory, commit)
    tag = 'v' + IDENTITY['version']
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
    args = parser.parse_args()
    try:
        if args.operation == 'assemble':
            files = assemble(args.downloads, args.output, args.build, args.commit)
            print('\n'.join(str(path) for path in files))
        else:
            publish(args.directory, args.commit, args.repository, args.notes, args.draft)
    except (KeyError, ValueError, OSError, subprocess.CalledProcessError) as error:
        parser.error(str(error))


if __name__ == '__main__':
    main()
