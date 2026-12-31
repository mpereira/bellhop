# Releasing

Yellow flags mark manual maintainer steps, double-bordered boxes mark GitHub Actions jobs, and purple boxes mark published artifacts.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 28, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  p>"1. Merge the pull request<br/>with the number and the notes"]:::person --> ci[["CI passed on main"]]:::check
  ci --> t>"2. Push the tag 0.1.0"]:::person --> build
  subgraph build["release.yml, without any rights"]
    direction LR
    c[["Number, notes,<br/>public API"]]:::check ~~~ k[["Crates"]]:::check ~~~ s[["Server"]]:::check
  end
  build --> a>"3. Approve"]:::person --> publish
  subgraph publish["release.yml, with the right to publish"]
    direction TB
    d[["Sign the files, and make a draft"]]:::check --> i[["Upload the image"]]:::check --> r[["Upload the crates"]]:::check --> o[["Publish the draft"]]:::check
  end
  publish --> g["GitHub release"]:::out & h["Image on ghcr.io"]:::out & x["Crates on crates.io"]:::out
  class build,publish area
  classDef person fill:#fde047,stroke:#a16207,color:#422006
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
  classDef out fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
```

Nothing is published before step 3; built artifacts remain accessible on the workflow run page to signed-in GitHub users.

| Step | Who | Action |
| --- | --- | --- |
| Rehearse | PR author | `gh workflow run release.yml --ref <branch>` runs all builds and checks without publishing permissions. |
| 1. Merge | Maintainer | Bump version in every `Cargo.toml` and `Cargo.lock`, [readme](../README.md), [website](../site/index.html), [`quickstart.md`](quickstart.md), [`deploy/try/docker-compose.yml`](../deploy/try/docker-compose.yml), [`deploy.md`](deploy.md), [below](#install-the-server), and put the files of [`changes/`](../changes/README.md) into [`CHANGELOG.md`](../CHANGELOG.md) with `uvx towncrier@26.9.0 build --yes --version <version>`. When the changelog still has a part `## Next`, move its text into the new part by hand, and delete that heading, the comment above it, and "No significant changes" if it is there. Run `scripts/lines.sh --write` to put the count of lines into the readme and the website. Run `scripts/version.sh` and `scripts/release_ready.sh` to catch what is missing. Sync `deploy/try/bellhop.toml`, and the config block and the startup log line in `quickstart.md`, with any new required keys. Continue straight to step 2 after merging, because the readme and site point at the new version immediately. Merge nothing else before the tag, because the count of lines and the changelog are those of the release. |
| 2. Tag | Maintainer (once `CI passed` is green on `main`) | `git fetch origin`, `git tag -a <version> -m "Bellhop <version>" origin/main`, and `git push origin <version>`. The tag is only the number, without a letter before it. The first release of a crate needs [one more step](#the-first-release-of-a-crate) before you approve. |
| 3. Approve | Maintainer | On the workflow run page: **Review deployments**, select `release`, then **Approve and deploy**. Build artifacts expire after 7 days. |

## Which number

The library and server share one release version. The format and protocol have [independent stability names](#the-names-of-the-format-and-the-protocol).

A number has three parts, and a part that goes up sets the ones after it to zero.

| Change | Before 1.0, this part goes up | From 1.0 on |
| --- | --- | --- |
| **New format or protocol name** | **The middle one** | **The first one** |
| Breaking library API change | **The middle one** | **The first one** |
| `rusqlite` minor version bump (apps link SQLite once) | **The middle one** | **The first one** |
| New required server config key (no defaults) | **The middle one** | **The first one** |
| Higher MSRV (`rust-version`) | **The middle one** | The middle one |
| Backwards-compatible feature | The last one | The middle one |
| Bug fix | The last one | The last one |

`cargo-semver-checks` catches API breaks against the previous release, and `scripts/names.py` checks test vectors to catch format or protocol changes without a matching name bump.

## The names of the format and the protocol

| Property | **Format** | **Protocol** |
| --- | --- | --- |
| What it covers | Bytes readable only by an account's devices: records, bundles, pairing messages, recovery words, files. | HTTP requests and responses between devices and the server. |
| Where it appears | Every derivation label (and thus every key and ID) and pairing codes. | Request paths (`/api/v1alpha1/…`) and the first line of server logs. |
| Current name | `v1alpha1` | `v1alpha1` |
| Impact when bumped | The server cannot convert data it cannot read, so in alpha your users set up sync again. | Users update the app; their data stays intact. |

Separating the two ensures a changed API call never costs anyone their data. Both names are defined in `crates/bellhop-protocol/src/lib.rs`.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320}}}%%
flowchart TB
  a["<b>Alpha:</b> v1alpha1, v1alpha2, …<br/>Any 0.x release may break it"]:::out
  g{{"Somebody outside the project has reviewed it.<br/>Two months of real use without a new name.<br/>The way to convert stored data is tested"}}:::check
  b["<b>Beta:</b> v1beta1, v1beta2, …<br/>It may change, and stored data stays readable for good"]:::out
  h{{"Six months in an app with users from outside,<br/>without a new name.<br/>A second program passes the test vectors.<br/>The drafts behind the key exchange are final"}}:::check
  s(["<b>Stable:</b> v1, with Bellhop 1.0<br/>The last beta. No stored byte changes"]):::out
  n["<b>Alpha again:</b> v2alpha1<br/>Off, unless a developer turns it on"]:::out
  a --> g --> b --> h --> s
  s -.->|"when it has to break"| n
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
  classDef out fill:#5b21b6,stroke:#a78bfa,color:#ffffff
```

Hexagons mark exit criteria. The protocol advances alongside or behind the format, counting only real-world usage time.

| Guarantee | Alpha | Beta | Stable |
| --- | --- | --- | --- |
| **Client reads** | Current format only | Every beta format ever released | `v1` and prior betas |
| **Printed recovery words** | Regenerated after format bump | Stay valid | Stay valid |
| **Server speaks** | Current protocol only (update app and server together) | Previous protocol for 9 more months | `v1` across all `1.x`, and 12 months after `v2` |
| **Label changes on bump** | All labels | Only the changed message's label (so recovery words keep working) | None |

### What needs no new name

Any change to the format requires a new name, because readers reject unexpected bytes. A name counts from the first release that has it: until then nobody has data under it, so the format can change and keep it. `scripts/names.py` compares with the last release for that reason. For the protocol:

| Change | New name required? |
| --- | --- |
| New endpoint or response field | No, if new devices still work against older servers; otherwise yes. |
| New refusal code | No. Devices take an unknown refusal as a reason to update the app. |
| New request field the server must enforce | Yes. Older servers would ignore it and succeed. |
| Changed meaning or removed field/endpoint | Yes. |

**In alpha, update the server and the apps together**, because a server speaks only its own protocol. **From beta on, update the server first.** A new protocol then takes two releases: servers accept the new name in the first, and devices start sending it in the second.

**Three persistent places store protocol payloads:** the client state file stores an unacknowledged batch, the database stores each device's last response, and the removal log stores the entry of each account's recovery words. A change to the first needs a higher `SCHEMA_VERSION` in `state.rs`, and then each user sets up sync again (`ResetSync`). A change to the second needs a database migration, and one to the third a server that still reads the old lines.

### When the names do not match

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320}}}%%
flowchart TB
  d(["A device asks for<br/>/api/its name/…"]):::out --> q{"The server<br/>speaks it"}:::check
  q -->|"yes"| ok["The call"]:::out
  q -->|"no, but it is in its<br/>list of older ones"| old["device_too_old:<br/>update the app"]:::out
  q -->|"no, and it does<br/>not know it"| new["server_too_old:<br/>the server needs an update"]:::out
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
  classDef out fill:#5b21b6,stroke:#a78bfa,color:#ffffff
```

These two refusal codes are identical across versions. Nothing is negotiated, so a server cannot downgrade a device to an older format.

### Give one a new name

| Target | Files to update |
| --- | --- |
| Format | `format_name` in `lib.rs`; add the previous name to `OLD_FORMATS`, or devices with an old account ask for an update of the app; increment the envelope byte in `envelope.rs` if layout changes; regenerate vectors with `BELLHOP_WRITE_VECTORS=1 cargo test -p bellhop-protocol --lib`. |
| Protocol | `PROTOCOL` in `lib.rs`; move the previous name into `OLD_PROTOCOLS`. |
| Both | [`FORMAT.md`](../FORMAT.md), the [readme table](../README.md#what-each-release-means-for-your-users), and a file in [`changes/`](../changes/README.md) that starts with **Format** or **Protocol** and says what it means for your users. |

## What comes out

| Artifact | Target | Verification |
| --- | --- | --- |
| `bellhop-server-<version>-linux-x86_64.tar.gz` + SHA-256 | Linux `x86_64` (Debian 12, Ubuntu 24.04+) | `gh attestation verify` (below) |
| `bellhop-server-<version>-linux-aarch64.tar.gz` + SHA-256 | Linux `aarch64` (Debian 12, Ubuntu 24.04+) | `gh attestation verify` (below) |
| `ghcr.io/mpereira/bellhop-server:<version>` | Multi-arch Docker image (`_x86_64` and `_aarch64` manifest parts) | `gh attestation verify oci://ghcr.io/mpereira/bellhop-server:<version>` with the same flags |
| `bellhop-sync`, `bellhop-protocol` on crates.io | Rust apps | Cargo verifies the index SHA-256 checksum |

`bellhop-server` is intentionally omitted from crates.io so operators run verified release binaries rather than compiling from source. There is no `latest` Docker tag, because upgrades require running `migrate` explicitly.

### Install the server

Run on the target Linux host (so `uname -m` matches its architecture). Requires [`gh`](https://cli.github.com) authenticated to any GitHub account:

```bash
version=0.1.0
file=bellhop-server-$version-linux-$(uname -m).tar.gz
gh release download "$version" --repo mpereira/bellhop --pattern "$file" --clobber &&
  gh attestation verify "$file" --repo mpereira/bellhop \
    --signer-workflow mpereira/bellhop/.github/workflows/release.yml \
    --source-ref "refs/tags/$version" &&
  tar -xzf "$file"
```

The attestation proves this repository's release workflow built the archive from the tagged commit. (A SHA-256 checksum alone only confirms download integrity, since anyone who swaps the file could swap the checksum too.) After upgrading, run `migrate` before `serve`; see [Running a server](server.md).

## Settings of the repository

| Step | Where | Setup |
| --- | --- | --- |
| 1 | GitHub: **Settings → Environments → New environment** | Name it `release`. Enable **Required reviewers** and add yourself. Leave **Prevent self-review** unchecked so you can approve. Uncheck **Allow administrators to bypass**. Under **Deployment branches and tags**, pick **Selected** and add tag pattern `[0-9]*`. |
| 2 | GitHub: **Settings → General → Releases** | Enable **Release immutability** so published tags and release assets cannot be altered. |

`release.yml` fails if step 1 is missing.

crates.io trusts `release.yml` for both crates, so no crates.io token is stored anywhere. A new crate gets that trust after its first release.

### The first release of a crate

crates.io trusts a workflow only for a crate that it already has, so a person uploads the first version. Do it when the three build jobs are green, and before you approve. The workflow then sees that the crate comes from the same commit, and leaves it alone.

| Step | Action |
| --- | --- |
| 1. Token | On [crates.io](https://crates.io/settings/tokens/new), make one with the scope `publish-new` for the crates `bellhop-*`, and the shortest expiry. crates.io wants a verified email address for this. |
| 2. Clean copy | `git clone --branch <version> https://github.com/mpereira/bellhop bellhop-first-release`, and `cd bellhop-first-release`. |
| 3. Upload | `cargo login`, which asks for the token, then `cargo publish --locked -p bellhop-protocol -p bellhop-sync`, and `cargo logout`. |
| 4. Trust | Revoke the token. In each crate's **Settings → Trusted Publishing**, add the repository `mpereira/bellhop`, the workflow `release.yml` and the environment `release`. |

## When something goes wrong

| Problem | Action |
| --- | --- |
| Check failed before approval | Nothing was published. Delete the tag (`git push --delete origin <version>` and `git tag --delete <version>`), fix on `main`, and re-tag. |
| Step failed after approval | Click **Re-run failed jobs** and approve again. Steps are idempotent and skip already-published crates. |
| Bad release | Ship a new patch release and `cargo yank` the broken crate versions. Never reuse a version number. |
| Security vulnerability | Ship a fix release and publish a [GitHub security advisory](https://github.com/mpereira/bellhop/security/advisories) so Dependabot and `cargo deny` alert downstream apps. |

## What else we could use

| Option | What it does | Decision |
| --- | --- | --- |
| **Hand-written workflow** | Single readable file with manual approval gate | **Chosen.** Easy to audit; relies on GitHub and Cargo primitives. |
| [`cargo-dist`](https://github.com/axodotdev/cargo-dist/blob/96b686daf95ec7cefa58e1a4a83d3772ccbe4f91/.github/workflows/release.yml) | Generates multi-platform installer workflows | Overkill for one binary on two Linux architectures. Even `uv` moved away to a [hand-maintained workflow](https://github.com/astral-sh/uv/blob/1bd308f6848f211c09685ee8dbc4475e12c3d0e9/.github/workflows/release.yml). |
| [`release-plz`](https://github.com/release-plz/release-plz/blob/0daa0a154c7e78ad8388c53be3e95db8419664b7/.github/workflows/release-plz.yml) | Automates version bump PRs and crates.io publishing | Requires a write token and does not build server binaries. Worth revisiting if release cadence increases. |

## Where this comes from

| Practice | Adapted from |
| --- | --- |
| Tag only green `main` commits | [ripgrep](https://github.com/BurntSushi/ripgrep/blob/3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f/RELEASE-CHECKLIST.md) |
| Tag-matches-version check and draft release | [ripgrep](https://github.com/BurntSushi/ripgrep/blob/3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f/.github/workflows/release.yml) |
| Unprivileged build jobs separated from signing/publishing | [zizmor](https://github.com/zizmorcore/zizmor/blob/af64eb3b9658e16fb4b1c846a9a4093e045dce07/.github/workflows/release-binaries.yml) |
| Token-bearing job compiles nothing and runs outside source tree | [cargo-semver-checks](https://github.com/obi1kenobi/cargo-semver-checks/blob/b343916fbf914a0029b1d0978ec043d0b38d62c0/.github/workflows/release.yml) |
| Approval gate, dry-run rehearsal, no caches | [uv](https://github.com/astral-sh/uv/blob/1bd308f6848f211c09685ee8dbc4475e12c3d0e9/.github/workflows/release.yml) |
| Trusted publishing (no crates.io token) | [zizmor](https://github.com/zizmorcore/zizmor/blob/af64eb3b9658e16fb4b1c846a9a4093e045dce07/.github/workflows/release-crates.yml), [wasmtime](https://github.com/bytecodealliance/wasmtime/blob/02fda6edc6f58d9fbaeebe7f5711824af3da7781/.github/workflows/publish-to-cratesio.yml) |
| Publish crates before marking release immutable | [cargo-nextest](https://github.com/nextest-rs/nextest/blob/c3a6d2ac35e7ad0d52ed2fe2a566d27b6b1d0fd6/.github/workflows/release.yml) |
| Public API diffing (`cargo-semver-checks`) | [rustls](https://github.com/rustls/rustls/blob/e3b09eeb8ad93913901d20fca08884685a5b364f/.github/workflows/build.yml), [tokio](https://github.com/tokio-rs/tokio/blob/dd77de25ced8055364479293555b3f9d306463b9/.github/workflows/ci.yml) |
| Signed server binary and container image | [vaultwarden](https://github.com/dani-garcia/vaultwarden/blob/bbfe49ccf14be226aaf977c6d16a5e15110ac337/.github/workflows/release.yml), and unsigned [matrix-authentication-service](https://github.com/element-hq/matrix-authentication-service/blob/162119dd6651370fea5a74fdd5a7b6a2d26f1b20/.github/workflows/build.yaml) |
| Dry-run crate packaging on every PR | [rustls](https://github.com/rustls/rustls/blob/e3b09eeb8ad93913901d20fca08884685a5b364f/.github/workflows/build.yml), [uv](https://github.com/astral-sh/uv/blob/1bd308f6848f211c09685ee8dbc4475e12c3d0e9/.github/workflows/check-publish.yml) |

## What it costs

Free. For public repositories, [Actions runners](https://docs.github.com/en/billing/concepts/product-billing/github-actions), [GHCR images](https://docs.github.com/en/billing/concepts/product-billing/github-packages), [artifact attestations](https://docs.github.com/en/actions/concepts/security/artifact-attestations), and crates.io are all free.
