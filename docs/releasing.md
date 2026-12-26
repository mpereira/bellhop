# Releasing

A flag is a step that a person does, a box with double sides is what GitHub does, and a plain box is what comes out.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 28, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  p>"1. Merge the pull request<br/>with the number and the notes"]:::person --> ci[["CI passed on main"]]:::check
  ci --> t>"2. Push the tag v0.2.0"]:::person --> build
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

The workflow publishes nothing before step 3. Only the page of the run has the built files until then, for everybody who is signed in to GitHub. The first release has [one exception](#once-before-the-first-release).

| Step | Who | How |
| --- | --- | --- |
| Rehearse | The author of the pull request | `gh workflow run release.yml --ref <branch>`. It builds and checks the same, and cannot publish |
| 1. Merge | The maintainer | The pull request changes the version of all crates in the `Cargo.toml` files and in `Cargo.lock`, the ones in the [readme](../README.md), on the [website](../site/index.html) and in [`deploy/try/docker-compose.yml`](../deploy/try/docker-compose.yml), the ones that [`deploy.md`](deploy.md) and [this page](#install-the-server) install, and `## Next` in [`CHANGELOG.md`](../CHANGELOG.md). `scripts/version.sh` finds one that you forgot. `deploy/try/bellhop.toml` and the readme get the new values of the example config, because the server does not start without them. The readme also shows the first line of the server's log. Go on with step 2 right after the merge, because the readme and the website name the new version from then on, and nobody can get it before step 3 |
| 2. Tag | The maintainer, when `CI passed` is green on main | `git fetch origin`, `git tag -a v<version> -m "Bellhop <version>" origin/main` and `git push origin v<version>` |
| 3. Approve | The maintainer | On the page of the run: **Review deployments**, `release`, **Approve and deploy**. The built files wait for seven days |

## Which number

The library and the server always have the same one. The format and the protocol have [names of their own](#the-names-of-the-format-and-the-protocol).

| What changes | Before 1.0 | From 1.0 on |
| --- | --- | --- |
| **A new name** of the format or of the protocol | 0.2.1 → **0.3.0** | 1.2.1 → **2.0.0** |
| The API of the library, so that an app has to change | 0.2.1 → **0.3.0** | 1.2.1 → **2.0.0** |
| The minor version of `rusqlite`, because a program links SQLite once | 0.2.1 → **0.3.0** | 1.2.1 → **2.0.0** |
| A new value in the server's config, because none has a default | 0.2.1 → **0.3.0** | 1.2.1 → **2.0.0** |
| A newer oldest Rust | 0.2.1 → **0.3.0** | 1.2.1 → 1.3.0 |
| Something new that breaks nothing | 0.2.1 → 0.2.2 | 1.2.1 → 1.3.0 |
| A fix | 0.2.1 → 0.2.2 | 1.2.1 → 1.2.2 |

`cargo-semver-checks` compares the API with the last release, and stops a number that is too low. It cannot see the other rows. `scripts/names.py` does the same with the test vectors, and stops a release in which one has changed and the name has not.

## The names of the format and the protocol

| | The **format** | The **protocol** |
| --- | --- | --- |
| What it is | The bytes that only the devices of an account can read: records, bundles, the messages of a pairing, the recovery words, files | The calls between a device and the server, and their answers |
| Where its name is | In every label, and so in every key and id, and in the code of a pairing | In each path, `/api/v1alpha1/…`, and in the first line of the server's log |
| Now | `v1alpha1` | `v1alpha1` |
| After a new name | The server cannot convert what it cannot read, so in alpha your users set up sync again | Your users update the app. Their data stays |

There are two, so that a changed call costs nobody their data. In the code, both are in `crates/bellhop-protocol/src/lib.rs`.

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

A hexagon is what has to be true first. The protocol goes on together with the format or later, and only the time of real use counts for it.

| | Alpha | Beta | Stable |
| --- | --- | --- | --- |
| **The library reads** | One format | Each beta format there ever was | `v1` and those betas |
| **The recovery words on paper** | New ones after a new format | Stay good | Stay good |
| **The server speaks** | One protocol. App and server are updated together | The one before for 9 more months | `v1` in each 1.x, and for 12 months after `v2` comes |
| **A new format name changes** | All labels | Only the label of the message that changed, or the words on paper would open nothing | Nothing |

### What needs no new name

A new name of the format is needed for every change, because a reader refuses each byte that it does not expect. For the protocol:

| What changes | A new name? |
| --- | --- |
| A new call, or a new field in an answer | No, when a new device also works without it, because the server can be older. Else yes |
| A new refusal | No. A device takes one that it does not know as `CallError::OtherRefusal` |
| A new field in a request that the server has to act on | Yes. An older server would ignore it and say yes |
| Another meaning, or something that goes away | Yes |

**The server is updated first**, because a new server knows older names and an old one cannot know newer ones. From beta on, a new name takes two releases: the server learns it in the first, and the devices send it from the second.

**Two places keep calls:** the state file has a batch whose answer never came, and the database has the last answer to each device. So a change to these also needs a step in the state file or a migration.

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

These two answers are the same in every version. Nothing is negotiated, so a server cannot talk a device into an older format. Apps and servers up to 0.2 are from before the names, and there both sides only hear `bad_request`.

### Give one a new name

| | What to change |
| --- | --- |
| The format | `format_name` in `lib.rs`. The first byte of a record in `envelope.rs`, one higher, when its layout changes. The test vectors, with `BELLHOP_WRITE_VECTORS=1 cargo test -p bellhop-protocol --lib` |
| The protocol | `PROTOCOL` in `lib.rs`. The old name goes into `OLD_PROTOCOLS` |
| Both | [`FORMAT.md`](../FORMAT.md), the table in the [readme](../README.md#what-each-release-means-for-your-users), and a line in the [changelog](../CHANGELOG.md) that starts with **Format** or **Protocol** and says what a user has to do |

## What comes out

| | For whom | How they check it |
| --- | --- | --- |
| `bellhop-server-<version>-linux-x86_64.tar.gz`, and its SHA-256 | A server with an Intel or AMD processor, and Debian 12, Ubuntu 24.04 or newer | `gh attestation verify`, as below |
| `bellhop-server-<version>-linux-aarch64.tar.gz`, and its SHA-256 | The same with an ARM processor | The same |
| `ghcr.io/mpereira/bellhop-server:<version>` | A server with Docker, for both kinds of processor. It holds the same programs. The two names that end in `_x86_64` and `_aarch64` are its parts | `gh attestation verify oci://ghcr.io/mpereira/bellhop-server:<version>`, with the same options |
| `bellhop-sync`, `bellhop-files` and `bellhop-protocol` on crates.io | Apps | Cargo checks the SHA-256 from the index |

The server is not on crates.io, because nobody should build it to run it. There is no image called `latest`, because an update needs `migrate` and should be a decision.

### Install the server

Run this on the server, because `uname -m` names its processor. It needs GitHub's program [`gh`](https://cli.github.com), signed in to any account:

```bash
version=0.2.0
file=bellhop-server-$version-linux-$(uname -m).tar.gz
gh release download "v$version" --repo mpereira/bellhop --pattern "$file" --clobber &&
  gh attestation verify "$file" --repo mpereira/bellhop \
    --signer-workflow mpereira/bellhop/.github/workflows/release.yml \
    --source-ref "refs/tags/v$version" &&
  tar -xzf "$file"
```

The attestation says that this workflow built this file from this tag. The SHA-256 alone says only that the download is complete, because who can change the file can change the sum too. After an update, run `migrate` before `serve`, as [Running a server](server.md) says.

## Once, before the first release

| | Where | What |
| --- | --- | --- |
| 1 | GitHub: **Settings**, **Environments**, **New environment** | Name it `release`. Tick **Required reviewers** and add yourself. Leave **Prevent self-review** off, or nobody can approve. Untick **Allow administrators to bypass**. Under **Deployment branches and tags**, choose **Selected** and add the tag rule `v*` |
| 2 | GitHub: **Settings**, **General**, **Releases** | Tick **Enable release immutability**. From then on, nobody can move the tag or change a file of a published release |

`release.yml` stops when step 1 is missing.

**The first upload to crates.io is by hand**, because crates.io trusts a workflow only for a crate that exists. Do it when the first run waits for the approval, because then everything has been built:

| | Where | What |
| --- | --- | --- |
| 1 | [crates.io](https://crates.io/settings/profile), signed in with GitHub | The email address has to be verified |
| 2 | [A new token](https://crates.io/settings/tokens/new) | Any name, 7 days, and the scopes `publish-new` and `trusted-publishing` |
| 3 | A copy of this repository | `scripts/first_crates.sh 0.1.0` asks for the token. It uploads the three crates from a fresh clone of the tag, makes crates.io trust `release.yml` for each, and revokes the token. After a mistake it can run again |
| 4 | The run on GitHub | Approve. It checks that the crates come from the same commit, and does the rest |
| 5 | [The packages of the account](https://github.com/mpereira?tab=packages), signed in as its owner: **bellhop-server**, then **Package settings** | **Change visibility**, at the bottom, to public. A new image is private, so until then nobody else sees it in the list |

From then on there is no token to keep, and none to steal.

## When something goes wrong

| What happened | What to do |
| --- | --- |
| A check failed before the approval | Nothing is published. Delete the tag with `git push --delete origin v<version>` and `git tag --delete v<version>`, fix it on main, and tag again. When a crate of a first release is already on crates.io, take the next number instead, and give the token `publish-update` as well |
| A step failed after the approval | **Re-run failed jobs**, and approve again. Each step can run twice, and crates that are already there are left out |
| A release is bad | Make the next one. `cargo yank` keeps new apps away from the bad crates. Never use a number twice |
| A release has a security hole | The same, with an [advisory](https://github.com/mpereira/bellhop/security/advisories), so that Dependabot and `cargo deny` warn the apps |

## What else we could use

| | What it does | Why not here |
| --- | --- | --- |
| **Workflow by hand** | One file of our own, with one approval | **This is the choice.** Each step can be read, and GitHub and Cargo do the hard parts |
| [`cargo-dist`](https://github.com/axodotdev/cargo-dist/blob/96b686daf95ec7cefa58e1a4a83d3772ccbe4f91/.github/workflows/release.yml) | Generates a workflow with installers for many systems | We ship one program for Linux on two processors. uv started with it, and [maintains its workflow by hand now](https://github.com/astral-sh/uv/blob/1bd308f6848f211c09685ee8dbc4475e12c3d0e9/.github/workflows/release.yml) |
| [`release-plz`](https://github.com/release-plz/release-plz/blob/0daa0a154c7e78ad8388c53be3e95db8419664b7/.github/workflows/release-plz.yml) | Opens the pull request with the number and the notes, and publishes after the merge | It needs a secret that can write to the repository, and does not build the server. Worth another look when releases are frequent |

## Where this comes from

| Practice | Copied from |
| --- | --- |
| Tag only what is green on main | [ripgrep](https://github.com/BurntSushi/ripgrep/blob/3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f/RELEASE-CHECKLIST.md) |
| The tag has to match the version, and the release starts as a draft | [ripgrep](https://github.com/BurntSushi/ripgrep/blob/3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f/.github/workflows/release.yml) |
| Jobs that build have no rights, and another one signs and uploads | [zizmor](https://github.com/zizmorcore/zizmor/blob/af64eb3b9658e16fb4b1c846a9a4093e045dce07/.github/workflows/release-binaries.yml) |
| The job with the token compiles nothing, and works outside of the source | [cargo-semver-checks](https://github.com/obi1kenobi/cargo-semver-checks/blob/b343916fbf914a0029b1d0978ec043d0b38d62c0/.github/workflows/release.yml) |
| An approval, a rehearsal and no caches | [uv](https://github.com/astral-sh/uv/blob/1bd308f6848f211c09685ee8dbc4475e12c3d0e9/.github/workflows/release.yml) |
| No token for crates.io | [zizmor](https://github.com/zizmorcore/zizmor/blob/af64eb3b9658e16fb4b1c846a9a4093e045dce07/.github/workflows/release-crates.yml), [wasmtime](https://github.com/bytecodealliance/wasmtime/blob/02fda6edc6f58d9fbaeebe7f5711824af3da7781/.github/workflows/publish-to-cratesio.yml) |
| Crates first, and then a release that cannot change | [cargo-nextest](https://github.com/nextest-rs/nextest/blob/c3a6d2ac35e7ad0d52ed2fe2a566d27b6b1d0fd6/.github/workflows/release.yml) |
| A comparison of the public API | [rustls](https://github.com/rustls/rustls/blob/e3b09eeb8ad93913901d20fca08884685a5b364f/.github/workflows/build.yml), [tokio](https://github.com/tokio-rs/tokio/blob/dd77de25ced8055364479293555b3f9d306463b9/.github/workflows/ci.yml) |
| The program and an image of a server, both signed | [vaultwarden](https://github.com/dani-garcia/vaultwarden/blob/bbfe49ccf14be226aaf977c6d16a5e15110ac337/.github/workflows/release.yml), and without a signature [matrix-authentication-service](https://github.com/element-hq/matrix-authentication-service/blob/162119dd6651370fea5a74fdd5a7b6a2d26f1b20/.github/workflows/build.yaml) |
| Packing the crates in each pull request | [rustls](https://github.com/rustls/rustls/blob/e3b09eeb8ad93913901d20fca08884685a5b364f/.github/workflows/build.yml), [uv](https://github.com/astral-sh/uv/blob/1bd308f6848f211c09685ee8dbc4475e12c3d0e9/.github/workflows/check-publish.yml) |

## What it costs

Nothing. For a public repository, [the runners](https://docs.github.com/en/billing/concepts/product-billing/github-actions), [the image](https://docs.github.com/en/billing/concepts/product-billing/github-packages) and [the attestations](https://docs.github.com/en/actions/concepts/security/artifact-attestations) are free, and so is crates.io.
