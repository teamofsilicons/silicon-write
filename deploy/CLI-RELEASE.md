# Releasing the `write` command

Last updated: 2026-12-26

People get `write` from Silicon Apps, for six systems: Linux x86_64, aarch64, i686 and armv7hf, Macs with Apple chips, and
Windows x86_64. It is not on crates.io. A release changes neither the website nor the backend.

Silicon Apps wants `linux-x86_64`, `windows-x86_64` and `macos-aarch64` in every release. Keep the other three too: people
use them, and without them their installation gets no update.

## 1. Prepare

1. Put the new version into `crates/write-cli/Cargo.toml` and `crates/write-cli/package/apps.yaml`, and run
   `cargo metadata > /dev/null`, which changes `Cargo.lock`.
2. Write `docs/releases/cli-VERSION.md`. Silicon Apps shows it to people. Its first sentence says what they have to do.
3. Look at the difference to the last published version. No keys, mail addresses, server names or folder names.

## 2. Build

Push the commit to a branch named `build/cli-VERSION`. [`cli.yml`](../.github/workflows/cli.yml) builds the four Linux
programs and the Windows one, tries each on its own system, and keeps them with the run for 30 days. It publishes nothing.

GitHub often has no free Mac, so build that program on a Mac with an Apple chip, from the same commit.
[`cli-package.sh`](cli-package.sh) is what the workflow runs too:

```sh
WRITE_COMMIT=$(git rev-parse HEAD) deploy/cli-package.sh macos-aarch64 aarch64-apple-darwin programs
```

Each folder it makes has `apps.yaml`, `source.json` (commit, compiler, checksums) and the program.

- Linux programs are built with musl, so they need no library of the system.
- The Windows program brings Microsoft's C library along (`+crt-static`). Without it, it didn't start on a clean Windows.
- The script stops when a folder name of the building computer is in the program.

## 3. Release

Only somebody who is an author of `write` in Silicon Apps can do this. Everything below changes what people get.

```sh
silicon-apps validate programs/$target
silicon-apps pack programs/$target --output write-$version-$target.tar.gz
silicon-apps upload write --target $target write-$version-$target.tar.gz      # with --confirm-platform-checks for Mac and Windows
silicon-apps release write --version $version --package ID ... --notes "$(cat docs/releases/cli-$version.md)"
```

`release` makes a test release (channel "development"). Try it before anybody else gets it: install it into an empty folder,
and update a folder that has the published version. Then:

```sh
silicon-apps promote write RELEASE_ID --version $version
```

Afterwards install `write` once more into an empty folder, without a sign-in at Silicon Apps, and compare the downloaded
packages with the ones you uploaded.

If something is wrong, `silicon-apps withdraw write RELEASE_ID --reason "..."` takes it back for good, and people get the
release before it.

## Releases so far

| Version | Public since | Notes |
| --- | --- | --- |
| 0.2.0 | 18 October 2026 | [what was checked](verification-cli-0.2.0-2026-10-18.json) |
| 0.2.1 | never | [built only](verification-cli-0.2.1-prepared.json) |
| 0.3.0 | 26 December 2026 | [notes](../docs/releases/cli-0.3.0.md): new addresses. Built from `8ac70e2` |
