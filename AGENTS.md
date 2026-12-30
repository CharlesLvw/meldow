# Meldow agent instructions

Meldow is a GPL-3.0-only modified version of an upstream project, based on upstream commit `4101114`. [NOTICE](NOTICE) names that project and its repository. [CONTRIBUTING.md](CONTRIBUTING.md) lists the checks CI runs, the license of contributions and the naming rules. This file adds what an agent needs to build, package and test.

## Use GitHub Actions for builds and tests

Use GitHub-hosted runners for development checks, compilation, tests and packaging. This applies to every agent and worktree, including quick checks, background jobs and temporary test programs. **Do not run Cargo, npm, Tauri builds, test suites or packagers on the user's computer unless the user explicitly asks for that local run.** A queue, failed job or missing credential never grants that permission.

Edit files, use Git, monitor Actions, inspect logs and verify downloaded packages locally. Use an isolated desktop for interaction tests. Leave the user's pointer and keyboard alone. When investigating lag or heat, avoid extra screen capture and check for competing processes before attributing load to Meldow. Report hosted desktop trials separately from measurements on the actual pair of computers.

1. Use the authorized branch. Check the remote commit before dispatch and verify each run's `headSha` against that commit. Keep test changes off the default branch. Get approval before changing workflow files or runner labels.
2. For code changes run **Build and test** (`.github/workflows/ci.yml`). Check existing runs first. It runs on pull requests and pushes to `main`. On a test branch without a matching run, use `gh workflow run ci.yml --ref "$BRANCH"`. Check both the Mac and Windows jobs. Where present, `independent-window-trial.yml` runs on matching pushes and checks the Windows viewer with synthetic content.
3. For a requested test build, dispatch **In-house test packages** on the same commit with `gh workflow run inhouse-packages.yml --ref "$BRANCH" -f build="$BUILD"`. Check the build number and tag rules below first. This workflow can run alongside CI. A successful package job alone does not establish that CI passed.
4. Monitor both runs by ID. If a job was cancelled with no runner and no steps, check `retry-starved-jobs.yml` and the run attempt before retrying. It retries eligible failed runs up to five total attempts. For unresolved runner shortages, retry only the failed jobs on the same run with `gh run rerun "$RUN_ID" --failed` when appropriate. Respect deliberate cancellations. Investigate failures that executed steps and report any remaining blocker with the run link.
5. Verify the draft target, version, build, source commit and source tree against both package records. Check the ZIP and MSI against `SHA256SUMS` and verify the Mac signature and signing certificate. Give the user the run links, verified packages and any untested scenarios. Leave the prerelease in draft. Publishing, installing, stopping or replacing a running app requires a user request.

## Working rules

- Before fixing a bug in inherited code, look for a fix in the upstream repository, in commits after `4101114`. Port it with its tests and name the upstream commit in the commit message. The extended display (`window_share`) exists only in Meldow.
- Keep the internal `oink-*`, `apps/oink` and `OINK_*` names. Apart from them, name the upstream project only in the legal notices and in the README paragraph on where Meldow came from. In commit messages, release notes and other documents write "upstream".
- When Codex contributes to a change, add `Co-Authored-By: Codex <noreply@openai.com>` to the trailers at the end of the commit message. Keep any other co-authors.
- Packaging refuses uncommitted product sources. A new `.md` file stays out of the source export unless it is listed in `PRODUCT_DOCUMENTS` in `build-support/provenance.py`.
- Say so when a change to Windows code was only type-checked and never ran on Windows.
- Keep machine details out of everything that is published: files, commit messages, release notes and packages. That covers home directory paths, user, host and device names, network addresses, account names and mail addresses. Do not write down here where local tools or credentials are kept. Ask instead.

## Toolchain

Pinned versions: Rust 1.99.0 (`rust-toolchain.toml`), Node 24.14.1 with npm 11.11.0 (`.npmrc` sets `engine-strict`), `cargo-about` 0.9.2 and CMake.

Do not install these system-wide on a computer you were given access to. Use the toolchain that is already set up, and ask where it is when these versions are not on `PATH`. `work/` is ignored by git and is the place for local tools, caches and packages.

For an explicitly requested local build or test, isolate the data first.

```sh
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
export MELDOW_HOME="$PWD/target/home"
```

`MELDOW_HOME` moves every storage root to that directory, so tests and a development instance leave the data of an installed Meldow alone.

## Checks on GitHub-hosted runners

Run the checks in CONTRIBUTING.md that cover the change, plus the lint CI enforces:

```sh
cargo clippy --locked --all-targets --workspace -- -D warnings
```

- Prefer targeted tests: `cargo test --locked -p <crate> --lib -- <filter>`. The `oink-input`, `oink-clipboard` and `oink-audio` suites contain tests that use native input, the pasteboard and audio devices, so run those filtered.
- `cargo check -p oink-ui` needs the frontend first: `npm run -w apps/oink build`.
- Packaging tests: `python3 -m unittest discover -s packaging/tests`. The feed tests need OpenSSL 3 first on `PATH`.
- Watch free disk space. A debug test build of `oink-agent` takes about 3 GB of `target/`, and a release package build about 7 GB.

### Windows type checks on a local Mac only by explicit request

With the `x86_64-pc-windows-msvc` standard library installed and the variables below, `cargo check` works for crates whose dependencies need no CMake build. At the time of writing that covers `oink-foundation`, `oink-input` and `oink-winsvc`, and excludes `oink-agent` and `oink-ui`.

```sh
sysroot="$(rustc --print sysroot)"; host="$(rustc -vV | sed -n 's/^host: //p')"
export CC_x86_64_pc_windows_msvc=/usr/bin/clang
export CFLAGS_x86_64_pc_windows_msvc='-ffreestanding -nostdlibinc -fgnuc-version=4.2.1 -DRING_CORE_NOSTDLIBINC=1'
export AR_x86_64_pc_windows_msvc="$sysroot/lib/rustlib/$host/bin/gcc-ld/lld-link" ARFLAGS_x86_64_pc_windows_msvc=/lib
export DYLD_FALLBACK_LIBRARY_PATH="$sysroot/lib" CARGO_TARGET_DIR="$PWD/target/win-check"
cargo check --offline --locked --target x86_64-pc-windows-msvc --tests -p oink-input
```

This checks types only. It links and runs nothing. The `windows-2022` job in `.github/workflows/ci.yml` is the real Windows build and test.

## Test packages

Check existing drafts, releases and pending builds. Use the next build number and an unused version tag. Read `packaging/identity.json` and `build-support/versioning.py` on the target branch. The default branch uses `<inhouse_version>-inhouse.<build>`. For branches using `<inhouse_version>-test`, advance `inhouse_version` as well, since the build number alone leaves the tag unchanged. Use the same build on every computer in a group. Test packages carry no Apple Developer ID or Windows publisher signature. A package checks for updates only when `packaging/update-trust.json` enables the feed of its platform.

### On GitHub

The workflow `In-house test packages` (`.github/workflows/inhouse-packages.yml`) builds the Mac package and the Windows MSI on hosted runners, from the branch it is started on. It takes the build number as input and opens a draft prerelease `v<version>` with both packages, the source archive and `SHA256SUMS`. The maintainer decides whether to publish or delete it.

- The Mac package is signed with the project's self-signed certificate. The repository secret `MELDOW_INHOUSE_SIGNING_P12` holds the Base64 text of the certificate file and `MELDOW_INHOUSE_SIGNING_PASSWORD` its password.
- `.github/inhouse-release-notes.txt` holds the install instructions that follow the generated file list in the release notes.
- `Release packages` (`release.yml`) builds a public release as the draft `v<version>`: the Mac package under the same certificate, labelled with the plain version, and the MSI. It needs no Apple Developer ID. It stays off until the repository variables `MELDOW_RELEASE_ENABLED` and `MELDOW_RELEASE_REPOSITORY` are set. `packaging/update-trust.json` names the repository and the address of the update feeds, and every installed copy keeps that address. `build-support/update/README.md` describes the release and the update feeds.
- `.github/release-notes.txt` is the text of the release page. Write it in English only. `.github/update-notes.json` holds the notes Meldow shows in its update prompt, in every language of the interface.

### Local Mac package only by explicit request

Build it from a checkout whose product sources are all committed:

```sh
COMMIT="$(git rev-parse HEAD)"
TREE="$(python3 build-support/provenance.py)"
BUILD=<number>
BIN="${CARGO_TARGET_DIR:-$PWD/target}/aarch64-apple-darwin/release"
python3 build-support/build.py --target aarch64-apple-darwin --source-tree-sha256 "$TREE" \
  --source-commit "$COMMIT" --build "$BUILD" --sparkle-cache "$PWD/work/sparkle-cache"
python3 packaging/macos/local_app.py --binaries "$BIN" --source-commit "$COMMIT" \
  --source-tree-sha256 "$TREE" --build "$BUILD" --sparkle-cache "$PWD/work/sparkle-cache" \
  --signing-certificate "$CERTIFICATE" --output "$PWD/work/local-$BUILD"
```

- The build takes 8 to 15 minutes with `CARGO_BUILD_JOBS=6`. Run one build at a time. It prints nothing for minutes while it links, so check for a running `rustc` before deciding it has stopped. The first run downloads the pinned Sparkle archive into the cache and checks its hash.
- Do not change product sources while it runs. The build stops when the source tree no longer matches its hash.
- The output directory must not exist yet. It receives `Meldow.app`, a ZIP and `local-build.json`.
- `MELDOW_APPLE_TEAM_ID`, `MELDOW_REPORT_DSN` and `MELDOW_SPONSOR_MANIFEST` must be unset.
- Install or launch the package only when asked. Otherwise give the path.

### The signing certificate

macOS ties privacy grants to the code signature. Without `--signing-certificate` the package is ad-hoc signed. That signature is new in every build, so every build needs Accessibility and Screen Recording granted again. Packages signed with the same self-signed certificate keep the grants, whether they were built locally or on GitHub.

- `--signing-certificate` takes a PKCS #12 file. Its password is read from `MELDOW_LOCAL_SIGNING_PASSWORD`. The package records the certificate as `signing_certificate_sha1` in `local-build.json`.
- The certificate file and its password are kept outside the repository. Ask the maintainer for them. Never print the password, and never copy either into the repository, a log or a message.
- A new certificate makes every computer grant the permissions once more, so make one only when the old one is lost. Use Apple's `/usr/bin/openssl`, whose files every supported macOS imports:

```sh
cat > request.cnf <<'EOF'
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = Meldow Self-Signed Build
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
EOF
/usr/bin/openssl req -x509 -newkey rsa:2048 -sha256 -days 7300 -nodes -keyout key.pem -out certificate.pem -config request.cnf
/usr/bin/openssl pkcs12 -export -inkey key.pem -in certificate.pem -out identity.p12 -passout file:password
rm key.pem request.cnf
```

### Install a Mac package when asked

1. Extract the verified GitHub ZIP. Match `macos.app` and `bundle_id` in the target branch's identity to the extracted app. Meldow Test has a separate app, data directory and permission grants.
2. Check the actual path of the running copy. Use its `Contents/MacOS/meldow-agent stop` and wait for exit. Preserve the existing copy of the matching app under a unique backup path before replacement. Leave the other edition intact.
3. Use `ditto` to copy the extracted app to Applications. Open that copy and verify the build and running paths. Set `A` to its `Contents/MacOS/meldow-agent` and run `"$A" call permissions`. The examples below use the regular Meldow identifier. For Meldow Test, use its own bundle ID.

- When the old and the new build carry the same certificate, `call permissions` reports `accessibility` and `input_monitoring` as `Granted` a few seconds after the start. `codesign -d -r- /Applications/Meldow.app` shows the certificate of the installed build as `certificate leaf = H"…"`.
- When the signature changed, the old grant no longer applies. Run `tccutil reset Accessibility app.meldow.workspace` to remove the stale entry, and from macOS 27.3 on also `tccutil reset AccessibilityPerTarget app.meldow.workspace`. Then run `"$A" call request_permission '{"kind":"accessibility"}'`. It opens the list in System Settings with a small window next to it that shows the way. Only the person at the Mac can give the grant. Up to macOS 27.2 they drag Meldow from that window into the list. From 27.3 on they add it with the "+" button and choose Override System Protections. Access to chosen apps only is not enough, so `call permissions` reports it as `NotGranted` and the window shows how to widen it. The running app picks up the grant without a restart, and `native input lifecycle` lines appear in the log. The grant includes Input Monitoring.
- System Settings calls that list Accessibility up to macOS 26, Device Control and Data Access in 27.0 to 27.2, and System & App Protection Override from 27.3 on. The list named Accessibility in 27.3 is for assistive tools only and cannot take Meldow. The interface of Meldow says "Keyboard and mouse control" on every version.
- The extended display also needs Screen Recording. Onboarding and Settings list it with the other permissions, and a click on the extended display button without it shows a prompt. Each of these opens the Screen Recording list with the same small window. Only the person at the Mac can give the grant. Meldow uses it without a restart, so choose Later when macOS offers to quit and reopen it. `call permissions` reports the state as `screen_recording`. After a signature change the switch can still show on while the state stays `NotGranted`. Run `tccutil reset ScreenCapture app.meldow.workspace` then and grant it again from the prompt.
- Sending this Mac's sound to another computer needs System Audio Recording, and macOS ties that grant to the signature too. `"$A" call audio_status` reports it as `capture_permission`. When it is not `authorized`, this Mac's speaker shows a fault and no sound is sent. Run `"$A" call request_permission '{"kind":"audio_capture"}'` to show the macOS prompt. Only the person at the Mac can allow it. No `tccutil reset` is needed.
- The Local Network grant survives the replacement.
- A self-signed package ships without the File Provider extension. It logs `this package has no File Provider` at startup, reports the file service as `unsupported`, and the interface leaves the file service row out. Files from another computer then arrive as plain files in the clipboard file cache. A drag offers them as file promises and logs `drag files are promised`, so a target that accepts only file URLs refuses the drop. A paste fetches the whole selection first and waits at most five seconds, so a large selection needs a second paste once the transfer has finished.

### Windows kit only by explicit request

The MSI requires Windows, MSVC and the Windows SDK. Use the hosted Windows job by default. If the user requests a separate Windows build kit, make one ZIP with the following layout.

```text
MeldowLab/
  Meldow-0.4.0-source-<commit12>/   source/ and source-inventory.json, unpacked from the export below
  windows-acceptance/               copy of docs/verification/windows-acceptance/
  START-HERE.zh-CN.md               commit, source tree SHA-256, build number, preflight and build commands
  acceptance.json                   the same values as JSON
  SHA256SUMS                        every file above, paths relative to MeldowLab
```

```sh
python3 build-support/source_archive.py export --commit "$COMMIT" --source-tree-sha256 "$TREE" \
  --output "$NEW_DIRECTORY_OUTSIDE_THE_CHECKOUT"
```

- Use the commit and build number of the Mac package.
- Export the source once. Add no separate source tarball and no dependency source bundle, and delete the intermediate files.
- Hand over the ZIP with a task text for the builder. The text states the ZIP's SHA-256, the commit, the source tree SHA-256, the number of `SHA256SUMS` entries and the build number.
- The kit always builds an unsigned MSI and reports `built_unsigned`.

## Logs of the installed app

- On a Mac, check `macos_logs_directory` in the installed build's identity. The backend writes `~/Library/Logs/<macos_logs_directory>/oink.<date>.log` and the interface `oink-ui.<date>.log` in the same folder. Timestamps are UTC.
- Useful filters: `oink_agent::window_share` for the extended display, `oink_file_diagnostics` for drags and file transfer, `native input lifecycle` for mode switches. Drop the `window video (rate|motion)` lines, which dominate the file.
- The logs contain device identifiers, addresses and file names. Read them locally and never send them to an external service.
