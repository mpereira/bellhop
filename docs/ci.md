# What GitHub checks

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  pr("A pull request, or a push to main"):::start --> fast
  subgraph fast["ci.yml, all at the same time"]
    direction TB
    t[["Readme, links, workflows"]]:::check ~~~ l[["Format, clippy, docs"]]:::check ~~~ p[["Tests with Postgres"]]:::check ~~~ o[["The oldest Rust"]]:::check
    d[["Dependencies"]]:::check ~~~ e2[["End-to-end tests"]]:::check ~~~ m[["macOS, iOS, Android"]]:::check
  end
  fast --> ok[["CI passed"]]:::check
  fast ~~~ w[["site.yml: the website"]]:::check --> pages[["On main, GitHub Pages"]]:::check
  pr --> w
  n("Every night, or by hand"):::start --> slow
  subgraph slow["nightly.yml"]
    direction TB
    s[["100,000 random orders,<br/>and 1,000 with files"]]:::check ~~~ q[["Every sequence of four events"]]:::check ~~~ r[["Each safety rule taken out"]]:::check
    b[["Stable and beta Rust"]]:::check ~~~ a[["New warnings about dependencies"]]:::check
    e[["Links to other sites"]]:::check ~~~ c[["The server of the readme,<br/>released and from the source"]]:::check ~~~ g[["The deploy guide"]]:::check
  end
  class fast,slow area
  classDef start fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
```

A check belongs into the nightly run when it takes minutes, or when it can fail without a change here. GitHub sends a failure of the nightly run by mail to the person who last changed its schedule. It also stops the schedule of a public repository [after 60 days without activity](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#schedule).

Two pull requests that are green alone can break `main` together, for example when one adds a field and the other fills in the struct. So when `main` has moved, bring the branch up to date and wait for its checks before the merge.

## Before you hand over a stack

A stack is several pull requests, each built on the one before. The maintainer merges all of it from the top, so nothing in it may wait for a reason that is gone:

- **A draft is unfinished work, and never a hold.** Mark a pull request ready as soon as its checks are green and its review has approved it.
- **Two that must land together say so** in one line of their descriptions.
- **Before you report the stack,** replay its top onto the current `main`, and go through the drafts that are left.

## When a check fails

| Check | What to do |
| --- | --- |
| Readme, links and workflows | `scripts/lines.sh --write` for the numbers, `scripts/version.sh` to see which place names another version, `scripts/draw.py` for the pictures. `zizmor` explains each finding about a workflow |
| Check the website | `scripts/site.py` says what is wrong with `site/index.html`: a link, a picture, or a number or command that the readme does not have |
| Dependencies | `cargo deny check` shows the same. A new licence is a decision, so it goes into `deny.toml` by hand |
| Library with the oldest Rust | Raise `rust-version` in `Cargo.toml` on purpose, or do without the new feature |
| End-to-end tests | The summary of the run says what failed, and its artifact has the logs and the database. `scripts/e2e.sh <scenario>` repeats it. See [What the tests prove](testing.md) |
| Random orders | The log has the seed. `BELLHOP_SEED=<seed> cargo test -p bellhop-sync --test interleavings` replays it, or `-p bellhop-server --test random_files` for those with files |
| Every sequence of four events | With `another list`, other sequences than before do not end as they should. The log has only their number and a checksum, which must be in [`known_losses.txt`](../crates/bellhop-sync/tests/known_losses.txt). The artifact `sequences` has the whole list, for 14 days. Compare it with the one of the last run that passed. `BELLHOP_SEQUENCE='<sequence>' cargo test -p bellhop-sync --test sequences -- --nocapture` replays one: the part of its line before the first `: `. When a note alone ends otherwise than among others, the log names the sequence |
| The deploy guide | The log has each command of [`deploy.md`](deploy.md) with its output. Change the guide or the files in `deploy/`, and not only `scripts/try_deploy.py` |
| Anything with "released" | It uses the published files, as a reader does, and the folder example of that release. Between the merge of a release and its approval they are not there yet. Else the readme or the guide is ahead of the last release |
| Stable or beta Rust | Fix it, and then raise `RUSTUP_TOOLCHAIN` in `ci.yml` and `nightly.yml` |

## What an attacker could try

| Attack | What stops it |
| --- | --- |
| A stranger's pull request reads a secret | There are no secrets, and `pull_request_target` is not used |
| It changes the repository or the website | The token of each run can only read. The job that publishes the website runs on main only, and a pull request never starts it |
| It leaves a poisoned cache for others | GitHub keeps the cache of a pull request [apart from main's](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching#restrictions-for-accessing-a-cache), and only main saves one. A release reads none |
| Somebody takes over an action or a tool | Each action is pinned by its commit, and each tool by its version and a checksum |
| A stolen crate comes in with an update | Dependabot waits seven days before it proposes a new version |
| A workflow opens a hole by mistake | `zizmor` reads all workflows in each pull request |

GitHub now recommends a [lock file](https://docs.github.com/en/actions/concepts/security/workflow-dependency-lockfiles) in place of pinned commits. It also covers the actions that an action uses. Only the one that packs the website uses another, and pins it by its commit too, so the file would add little today.

## Where this comes from

| Practice | Copied from |
| --- | --- |
| One last job that says whether all passed | [zizmor](https://github.com/zizmorcore/zizmor/blob/af64eb3b9658e16fb4b1c846a9a4093e045dce07/.github/workflows/ci.yml), [ruff](https://github.com/astral-sh/ruff/blob/45089a8a078e56841c7a98df2ba605d37aa8fb86/.github/workflows/ci.yaml) |
| Only main writes a cache | [cargo-nextest](https://github.com/nextest-rs/nextest/blob/c3a6d2ac35e7ad0d52ed2fe2a566d27b6b1d0fd6/.github/workflows/ci.yml), [vaultwarden](https://github.com/dani-garcia/vaultwarden/blob/bbfe49ccf14be226aaf977c6d16a5e15110ac337/.github/workflows/build.yml) |
| A new push stops the older run, but not on main | [tokio](https://github.com/tokio-rs/tokio/blob/dd77de25ced8055364479293555b3f9d306463b9/.github/workflows/ci.yml) |
| A fixed Rust for each pull request | [jj](https://github.com/jj-vcs/jj/blob/cfad040e32c66ca9cc325de754534841a0958cac/.github/workflows/ci.yml) |
| The oldest Rust, for the library only | [rustls](https://github.com/rustls/rustls/blob/e3b09eeb8ad93913901d20fca08884685a5b364f/.github/workflows/build.yml) |
| Docs with warnings as errors, private items too | [rustls](https://github.com/rustls/rustls/blob/e3b09eeb8ad93913901d20fca08884685a5b364f/.github/workflows/build.yml), [tokio](https://github.com/tokio-rs/tokio/blob/dd77de25ced8055364479293555b3f9d306463b9/.github/workflows/ci.yml) |
| A new warning about a dependency stops only a pull request that changes them | [jj](https://github.com/jj-vcs/jj/blob/cfad040e32c66ca9cc325de754534841a0958cac/.github/workflows/ci.yml), [tokio](https://github.com/tokio-rs/tokio/blob/dd77de25ced8055364479293555b3f9d306463b9/.github/workflows/pr-audit.yml) |
| The library for iOS and Android | [openmls](https://github.com/openmls/openmls/blob/a5570bdc75b07a8a35a870eceea53704c1d5bc1b/.github/workflows/build.yml), [matrix-rust-sdk](https://github.com/matrix-org/matrix-rust-sdk/blob/cfcc7542404abd13df2f0eb578aa659cae521871/.github/workflows/bindings_ci.yml) |
| Long random tests at night, in parts | [openmls](https://github.com/openmls/openmls/blob/a5570bdc75b07a8a35a870eceea53704c1d5bc1b/.github/workflows/random_group_operations.yml) |
| Taking code out to test the tests, on a schedule | [rage](https://github.com/str4d/rage/blob/39ca692d9aa5d1b58cde5ac4786115fbf1a884f6/.github/workflows/mutants.yml) |
| A check of the workflows themselves | [uv](https://github.com/astral-sh/uv/blob/1bd308f6848f211c09685ee8dbc4475e12c3d0e9/.github/workflows/check-zizmor.yml), [sigstore-rs](https://github.com/sigstore/sigstore-rs/blob/a966e8ee6334ce68f0f4ee5a13d1df4a85bed7e1/.github/workflows/zizmor.yml) |
| Weekly updates in groups, after seven days | [zizmor](https://github.com/zizmorcore/zizmor/blob/af64eb3b9658e16fb4b1c846a9a4093e045dce07/.github/dependabot.yml), [jj](https://github.com/jj-vcs/jj/blob/cfad040e32c66ca9cc325de754534841a0958cac/.github/dependabot.yml) |

## What it costs

Nothing. GitHub's [standard runners are free in public repositories](https://docs.github.com/en/billing/concepts/product-billing/github-actions), macOS too. The larger ones cost money even there, so no workflow may name one.
