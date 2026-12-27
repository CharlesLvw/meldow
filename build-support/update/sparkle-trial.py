#!/usr/bin/env python3
"""Runs the Mac update driver against the real Sparkle.

First the isolated tests of the driver. Then a small application that follows
the backend's side of an update is installed as build 1 in a folder of its own
for each scenario. A signed feed is served on the loopback address, and each
scenario waits for the build that Sparkle installs and starts.

The scenarios launch that application, Sparkle's installer and its helper, and
end with them closed and Sparkle's state of the trial removed. Pass
--background-only on a computer in use: the application can then never take
the focus. Without it the application is an interface element, as the backend.
"""
import argparse
import base64
import functools
import http.server
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'build-support'))
from sparkle import prepare

NATIVE = ROOT / 'crates/oink-agent/native'
IDENTIFIER = 'app.meldow.update-trial'
RUNNING = 'Trial.app/Contents/MacOS/update-trial'
# RFC 8032 TEST key; never a production trust root.
SEED = bytes.fromhex('9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60')
PUBLIC = bytes.fromhex('d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a')


def run(*command, check=True, **options):
    return subprocess.run([str(part) for part in command], check=check, capture_output=True, **options)


def compile_native(source, output, sparkle, runpath):
    built = run('clang', '-fobjc-arc', '-fblocks', '-Werror', '-mmacosx-version-min=14.2', f'-I{NATIVE}',
                f'-F{sparkle}', '-framework', 'Sparkle', '-framework', 'AppKit', f'-Wl,-rpath,{runpath}',
                source, '-o', output, check=False)
    if built.returncode:
        sys.exit(built.stderr.decode())


def application(work, sparkle, binary, build, background_only):
    app = work / 'versions' / str(build) / 'Trial.app'
    contents = app / 'Contents'
    (contents / 'MacOS').mkdir(parents=True)
    shutil.copy2(binary, contents / 'MacOS/update-trial')
    run('ditto', sparkle / 'Sparkle.framework', contents / 'Frameworks/Sparkle.framework')
    info = dict(CFBundleIdentifier=IDENTIFIER, CFBundleName='Trial', CFBundleExecutable='update-trial',
                CFBundlePackageType='APPL', CFBundleVersion=str(build), CFBundleShortVersionString=f'1.0.{build}',
                LSMinimumSystemVersion='14.2', SUPublicEDKey=base64.b64encode(PUBLIC).decode(),
                NSAppTransportSecurity={'NSAllowsLocalNetworking': True})
    info['LSBackgroundOnly' if background_only else 'LSUIElement'] = True
    (contents / 'Info.plist').write_bytes(plistlib.dumps(info))
    run('codesign', '--force', '--deep', '--sign', '-', app)
    return app


def archive(app, site, build, sparkle):
    path = site / f'Trial-{build}.zip'
    run('ditto', '-c', '-k', '--sequesterRsrc', '--keepParent', app, path)
    signed = run(sparkle / 'bin/sign_update', '--ed-key-file', '-', '-p', path, input=base64.b64encode(SEED))
    return path, signed.stdout.decode().strip()


def appcast(site, base, archives, builds):
    items = ''.join(
        f'<item><title>{build}</title><sparkle:version>{build}</sparkle:version>'
        f'<sparkle:shortVersionString>1.0.{build}</sparkle:shortVersionString>'
        f'<enclosure url="{base}/{archives[build][0].name}" length="{archives[build][0].stat().st_size}" '
        f'type="application/octet-stream" sparkle:edSignature="{archives[build][1]}"/></item>'
        for build in builds)
    text = ('<?xml version="1.0" encoding="utf-8"?><rss version="2.0" '
            'xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">'
            f'<channel><title>Trial</title>{items}</channel></rss>')
    pending = site / 'appcast.pending'
    pending.write_text(text)
    pending.replace(site / 'appcast.xml')


def processes(pattern):
    return [int(pid) for pid in run('pgrep', '-f', pattern, check=False).stdout.decode().split()]


def clean():
    """Ends what a scenario left running and removes Sparkle's state of the trial."""
    for pattern in (RUNNING, f'Caches/{IDENTIFIER}/'):
        for pid in processes(pattern):
            try:
                os.kill(pid, 9)
            except ProcessLookupError:
                pass
    for line in run('launchctl', 'list', check=False).stdout.decode().splitlines():
        label = line.split('\t')[-1]
        if label.startswith(IDENTIFIER):
            run('launchctl', 'remove', label, check=False)
    run('defaults', 'delete', IDENTIFIER, check=False)
    library = Path.home() / 'Library'
    for path in (library / 'Caches' / IDENTIFIER, library / 'HTTPStorages' / IDENTIFIER,
                 library / 'Preferences' / f'{IDENTIFIER}.plist'):
        if path.is_dir():
            shutil.rmtree(path, ignore_errors=True)
        elif path.exists():
            path.unlink()


def wait(path, seconds):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline and not path.exists():
        time.sleep(0.1)
    return path.exists()


class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *arguments):
        pass


class Trial:
    def __init__(self, work, apps, archives, site, base):
        self.work, self.apps, self.archives, self.site, self.base = work, apps, archives, site, base
        self.failures = []

    def scenario(self, name, *, installs, later=None, hangs=False, expect=(), refuse=(), **settings):
        """Runs build 1 with `settings`, on a feed that offers build 2.

        `later` is the feed from the moment build 2 is offered, when the
        application is told that the person has clicked Download.
        """
        clean()
        directory = self.work / 'runs' / name
        run('ditto', self.apps[1], directory / 'Trial.app')
        appcast(self.site, self.base, self.archives, (2,))
        (directory / 'trial.json').write_text(json.dumps(
            {'feed': f'{self.base}/appcast.xml', 'from': 1, 'shutdown_ms': 300, 'download': 'now', **settings}))
        run('open', '-g', '-n', directory / 'Trial.app')
        problems = []
        if later is not None:
            if wait(directory / 'offered-2', 30):
                appcast(self.site, self.base, self.archives, later)
                (directory / 'download-again').write_text('')
            else:
                problems.append('build 2 was never offered')
        installed = wait(directory / f'launched-{installs}', 20 if hangs else 60)
        if hangs:
            # The installer must still be waiting for the old build to end.
            if installed:
                problems.append('the installation finished without the quit request')
            if not processes(RUNNING):
                problems.append('the old build is gone')
        elif not installed:
            problems.append(f'build {installs} was not installed and started')
        time.sleep(1.5)
        log = directory / 'events.log'
        events = log.read_text() if log.exists() else ''
        problems += [f'missing in the record: {line}' for line in expect if line not in events]
        # What must not follow the click on Download.
        after = events.split('downloads after a new look')[-1]
        problems += [f'not expected in the record: {line}' for line in refuse if line in after]
        clean()
        print(f'=== {name}: {"FAILED: " + "; ".join(problems) if problems else "passed"}')
        print(events, flush=True)
        if problems:
            self.failures.append(name)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--sparkle-cache', type=Path, required=True, help='holds or receives the pinned Sparkle')
    parser.add_argument('--work', type=Path, required=True, help='a folder that does not exist yet')
    parser.add_argument('--background-only', action='store_true')
    parser.add_argument('--only', action='append', help='a scenario to run, in place of all')
    a = parser.parse_args()
    sparkle = prepare(a.sparkle_cache)
    work = a.work.resolve()
    work.mkdir(parents=True)

    isolated = work / 'update-tests'
    compile_native(NATIVE / 'update-tests.m', isolated, sparkle, sparkle)
    result = run(isolated, check=False)
    if result.returncode:
        sys.exit('isolated driver tests failed:\n' + result.stderr.decode())
    print('=== isolated driver tests: passed', flush=True)

    binary = work / 'update-trial'
    compile_native(NATIVE / 'update-trial.m', binary, sparkle, '@executable_path/../Frameworks')
    site = work / 'site'
    site.mkdir()
    apps = {build: application(work, sparkle, binary, build, a.background_only) for build in (1, 2, 3)}
    archives = {build: archive(apps[build], site, build, sparkle) for build in (2, 3)}
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), functools.partial(Quiet, directory=str(site)))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    trial = Trial(work, apps, archives, site, f'http://127.0.0.1:{server.server_address[1]}')
    stops = 'stops for the installer'
    request = 'quit request for the approved installation'
    looked = dict(self_stop=True, lose_quit_request=True, download='again', refuse=['event 1 ', 'event 8 ', 'event 9 '])
    scenarios = {
        # Without the stop: an installation ends only when the quit request of
        # Sparkle's helper arrives, and waits without end when it does not.
        'request-arrives-without-the-stop': dict(
            installs=2, self_stop=False, lose_quit_request=False, expect=[request, 'answers the quit request']),
        'request-lost-without-the-stop': dict(
            installs=2, hangs=True, self_stop=False, lose_quit_request=True, expect=['event 6 build 2']),
        # The application stops by itself once the installer waits.
        'request-lost': dict(installs=2, self_stop=True, lose_quit_request=True, expect=[stops, 'stops its loop']),
        'request-arrives-during-the-stop': dict(
            installs=2, self_stop=True, lose_quit_request=False, shutdown_ms=1500,
            expect=[stops, request, 'answers the quit request']),
        'stop-without-delay': dict(installs=2, self_stop=True, lose_quit_request=False, shutdown_ms=0, expect=[stops]),
        # A download of an old offer looks at the feed again.
        'download-takes-the-newest': dict(
            installs=3, later=(2, 3), expect=['event 2 build 2 progress 0', 'event 2 build 3 progress 1'], **looked),
        'download-finds-the-same': dict(installs=2, later=(2,), expect=['event 2 build 2 progress 1'], **looked),
        # Cancel right after Download withdraws the look before it starts. The
        # driver reports that end, and a later check and download still work.
        'download-cancelled-before-the-look': dict(
            installs=3, later=(2, 3), self_stop=True, lose_quit_request=True, download='cancel',
            expect=['cancels', 'event 9 ', 'checks again', 'event 2 build 3 progress 0'],
            refuse=['event 2 build 3 progress 1']),
    }
    unknown = set(a.only or ()) - set(scenarios)
    if unknown:
        sys.exit('unknown scenario: ' + ', '.join(sorted(unknown)))
    for name, settings in scenarios.items():
        if not a.only or name in a.only:
            trial.scenario(name, **settings)
    server.shutdown()
    if trial.failures:
        sys.exit('failed: ' + ', '.join(trial.failures))
    print('all scenarios passed')


if __name__ == '__main__':
    main()
