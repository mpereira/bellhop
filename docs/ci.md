# What GitHub checks

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  pr("A pull request, or a push to main"):::start --> need[["What has to run"]]:::check --> fast
  subgraph fast["ci.yml, as needed"]
    direction TB
    t[["Readme, links, workflows"]]:::check ~~~ l[["Format, clippy, docs"]]:::check ~~~ p[["Tests with Postgres"]]:::check ~~~ o[["The oldest Rust"]]:::check
    d[["Dependencies"]]:::check ~~~ x[["Examples in the docs"]]:::check ~~~ e2[["End-to-end tests"]]:::check ~~~ m[["macOS, iOS, Android"]]:::check
  end
  fast --> ok[["CI passed"]]:::check
  fast ~~~ w[["site.yml: the website"]]:::check --> pages[["On main, GitHub Pages"]]:::check
  pr --> w
  n("Every night, or by hand"):::start --> slow
  subgraph slow["nightly.yml"]
    direction TB
    s[["100,000 random orders,<br/>10,000 with a folder,<br/>and 1,000 with files"]]:::check ~~~ q[["Every sequence of four events"]]:::check ~~~ r[["Each safety rule taken out"]]:::check
    all[["Everything of a pull request"]]:::check ~~~ b[["Stable and beta Rust"]]:::check ~~~ a[["New warnings about dependencies"]]:::check
    e[["Links to other sites"]]:::check ~~~ c[["The server of the readme,<br/>released and from the source"]]:::check ~~~ g[["The deploy guide"]]:::check
  end
  class fast,slow area
  classDef start fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
```

Checks run nightly when they take several minutes or can fail independently of repository changes. GitHub emails nightly failures to whoever last edited the schedule, and pauses scheduled runs on public repositories [after 60 days of inactivity](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#schedule).

Two pull requests that pass independently can still break `main` when combined (for instance, adding a struct field in one and constructing it in another). Rebase or update your branch and wait for green checks before merging when `main` moves.

## What a change runs

| Every changed file is | Tests that run |
| --- | --- |
| In `site/`, a page or picture in `docs/`, a text in `changes/`, or a document at the top, such as `CHANGELOG.md` | None |
| The same, and one is `README.md`, `docs/app.md` or `docs/quickstart.md` | Only those that compile or run what these documents show |
| **Anything else, also a file that nobody thought of** | All |

The checks of the text run each time, and the one of the website in each pull request. [`scripts/ci_jobs.py`](../scripts/ci_jobs.py) has the rules. Its `--check` tests them, and fails when a test in `crates/` reads a document that is not in the second row.

- **`CI passed` knows what had to run.** It fails when a test was skipped that the change needs, and when nobody could say what it needs.
- **A pull request is compared with `main`,** also one on top of another. It can get `main` as its base later, and no job runs again then. So a page on top of a change to the code runs all tests.
- **A push to `main` is compared with the commit before.** It skips tests only when that one has passed, because [a release](releasing.md) trusts the check of a single commit.
- **The nightly run calls the same jobs and skips none,** whatever changed. So a wrong skip shows on `main` within a day.

## Before you hand over a stack

A stack is a chain of pull requests where each builds on the one before. Because the maintainer merges from the top, nothing inside the stack should stay paused for a resolved reason:

- **A draft marks unfinished work, never a hold.** Mark a pull request ready as soon as its checks pass and its review is approved.
- **Note co-landing PRs explicitly.** If two pull requests must merge together, state that in one line of each description.
- **Before handing over a stack,** replay the top branch onto the current `main` and review any remaining drafts.

## When a check fails

| Check | Remediation |
| --- | --- |
| Readme, links, and workflows | Run `scripts/version.sh` for version mismatches, `scripts/words.py` for glossary words, `scripts/special_cases.py` for the [special cases](special-cases.md), `scripts/safety_rules.py --check` for mutation rules, `scripts/lines.sh --test` for what counts as a line, `scripts/draw.py` to regenerate SVGs, or `.github/scripts/links.sh --offline` for links between pages. Only the pull request for a release runs `scripts/lines.sh --write`, for the count of lines. `shellcheck` and `zizmor` explain what they find in scripts and workflows. |
| Check the website | Run `scripts/site.py` to catch broken links, missing assets, or numbers/commands out of sync with `README.md`. |
| What has to run | Run `git diff --name-only --no-renames origin/main HEAD \| scripts/ci_jobs.py` for the answer. When `--check` fails, a test reads another document than before: change `EXAMPLES` in the script and the table above. |
| Examples in the docs | Run `cargo test -p bellhop-sync --test readme --test start` and `scripts/e2e.sh readme`. |
| Dependencies | Run `cargo deny check`. Adding a license requires updating `deny.toml` intentionally. |
| Library with oldest Rust | Either bump `rust-version` in `Cargo.toml` deliberately or avoid the newer language/library feature. |
| End-to-end tests | Check the job summary and failure artifact (logs + database dump). Replay locally with `scripts/e2e.sh <scenario>`. See [What the tests prove](testing.md). |
| Random orders | Replay the logged seed with `BELLHOP_SEED=<seed> cargo test -p bellhop-sync --test interleavings` (or `-p bellhop-server --test random_files` for file tests, and `-p bellhop-sync --all-features --test folder` for those on the disk). For files that wait on the server, use `BELLHOP_FIRST_SEED=<seed> BELLHOP_DISK_SEEDS=1 cargo test -p bellhop-sync --all-features --test large in_any_order`. |
| Every sequence of four events | `another list` means the failing sequence set changed. The log shows only count and checksum (pinned in [`known_losses.txt`](../crates/bellhop-sync/tests/known_losses.txt)); download the `sequences` artifact (retained 14 days) to diff against the last green run. Replay one entry (the prefix before `: `) with `BELLHOP_SEQUENCE='<sequence>' cargo test -p bellhop-sync --test sequences -- --nocapture`. |
| The deploy guide | Logs show every command from [`deploy.md`](deploy.md) and its output. Update the guide or `deploy/`, not just `scripts/try_deploy.py`. |
| Checks labeled "released" | These fetch published artifacts and the folder example from that release, just as users do. Failures are expected between merging a release PR and approving deployment; otherwise, docs are ahead of the latest release. |
| Everything of a pull request | Fix what failed. When that job was skipped for the change that broke it, correct the rules in `scripts/ci_jobs.py` too. |
| Stable or beta Rust | Fix the issue, then bump `RUSTUP_TOOLCHAIN` in `ci.yml`, `nightly.yml` and `release.yml`, and the image in `Dockerfile`. |

## Supply-chain protections

| Threat | Mitigation |
| --- | --- |
| Untrusted PR reading secrets | Workflows use no secrets and never use `pull_request_target`. |
| Untrusted PR modifying repo or site | Job tokens are read-only. GitHub Pages deployment runs exclusively on `main`. |
| Cache poisoning | GitHub isolates PR caches [from `main`](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching#restrictions-for-accessing-a-cache), and only `main` writes caches. Release builds read no caches. |
| Compromised action or tool | Actions are pinned by commit SHA; downloaded tools are pinned by version and SHA-256 checksum. |
| Compromised crate release | Dependabot waits 7 days before proposing version bumps. |
| Workflow misconfiguration | `zizmor` audits all workflows on every PR. |

GitHub recommends [workflow dependency lockfiles](https://docs.github.com/en/actions/concepts/security/workflow-dependency-lockfiles) to pin transitive actions too. Only the Pages deployment action uses a nested action (also commit-pinned), so a lockfile adds little value today.

## Prior art

| Practice | Adapted from |
| --- | --- |
| Single summary check job | [zizmor](https://github.com/zizmorcore/zizmor/blob/af64eb3b9658e16fb4b1c846a9a4093e045dce07/.github/workflows/ci.yml), [ruff](https://github.com/astral-sh/ruff/blob/45089a8a078e56841c7a98df2ba605d37aa8fb86/.github/workflows/ci.yaml) |
| Only `main` writes caches | [cargo-nextest](https://github.com/nextest-rs/nextest/blob/c3a6d2ac35e7ad0d52ed2fe2a566d27b6b1d0fd6/.github/workflows/ci.yml), [vaultwarden](https://github.com/dani-garcia/vaultwarden/blob/bbfe49ccf14be226aaf977c6d16a5e15110ac337/.github/workflows/build.yml) |
| Cancel superseded PR runs, not `main` | [tokio](https://github.com/tokio-rs/tokio/blob/dd77de25ced8055364479293555b3f9d306463b9/.github/workflows/ci.yml) |
| Pinned Rust toolchain for PRs | [jj](https://github.com/jj-vcs/jj/blob/cfad040e32c66ca9cc325de754534841a0958cac/.github/workflows/ci.yml) |
| MSRV check for libraries only | [rustls](https://github.com/rustls/rustls/blob/e3b09eeb8ad93913901d20fca08884685a5b364f/.github/workflows/build.yml) |
| Deny rustdoc warnings (including private items) | [rustls](https://github.com/rustls/rustls/blob/e3b09eeb8ad93913901d20fca08884685a5b364f/.github/workflows/build.yml), [tokio](https://github.com/tokio-rs/tokio/blob/dd77de25ced8055364479293555b3f9d306463b9/.github/workflows/ci.yml) |
| Run advisory audit only when deps change | [jj](https://github.com/jj-vcs/jj/blob/cfad040e32c66ca9cc325de754534841a0958cac/.github/workflows/ci.yml), [tokio](https://github.com/tokio-rs/tokio/blob/dd77de25ced8055364479293555b3f9d306463b9/.github/workflows/pr-audit.yml) |
| iOS and Android build checks | [openmls](https://github.com/openmls/openmls/blob/a5570bdc75b07a8a35a870eceea53704c1d5bc1b/.github/workflows/build.yml), [matrix-rust-sdk](https://github.com/matrix-org/matrix-rust-sdk/blob/cfcc7542404abd13df2f0eb578aa659cae521871/.github/workflows/bindings_ci.yml) |
| Sharded nightly randomized testing | [openmls](https://github.com/openmls/openmls/blob/a5570bdc75b07a8a35a870eceea53704c1d5bc1b/.github/workflows/random_group_operations.yml) |
| Scheduled mutation testing | [rage](https://github.com/str4d/rage/blob/39ca692d9aa5d1b58cde5ac4786115fbf1a884f6/.github/workflows/mutants.yml) |
| Workflow security linting | [uv](https://github.com/astral-sh/uv/blob/1bd308f6848f211c09685ee8dbc4475e12c3d0e9/.github/workflows/check-zizmor.yml), [sigstore-rs](https://github.com/sigstore/sigstore-rs/blob/a966e8ee6334ce68f0f4ee5a13d1df4a85bed7e1/.github/workflows/zizmor.yml) |
| Grouped weekly dependency updates with 7-day cooldown | [zizmor](https://github.com/zizmorcore/zizmor/blob/af64eb3b9658e16fb4b1c846a9a4093e045dce07/.github/dependabot.yml), [jj](https://github.com/jj-vcs/jj/blob/cfad040e32c66ca9cc325de754534841a0958cac/.github/dependabot.yml) |

## Cost

Free. GitHub's [standard runners are free for public repositories](https://docs.github.com/en/billing/concepts/product-billing/github-actions), including macOS. Larger runners cost money even on public repos, so workflows must not select them.
