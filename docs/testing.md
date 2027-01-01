# What the tests prove

Each layer of tests exercises more of Bellhop than the one above it and takes longer to run. In the diagram, double-bordered boxes are test suites, rounded boxes are devices, solid rectangles/cylinders are server components, and dashed boxes are in-memory stand-ins.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  subgraph one["One function"]
    u[["Unit tests and vectors"]]:::check
  end
  subgraph two["Devices in one process"]
    direction LR
    n[["Named cases"]]:::check ~~~ s[["Short sequences"]]:::check ~~~ r[["Random orders"]]:::check
    d1([Devices]):::device --> m("Server in memory"):::standin
  end
  subgraph three["The server's code in the test's process"]
    direction LR
    c[["Conformance"]]:::check
    q("Requests"):::standin --> m2("Server in memory"):::standin
    q --> p2["Server and Postgres"]:::server
  end
  subgraph four["Every part a process of its own"]
    direction LR
    e[["End to end"]]:::check
    d2([Devices]):::device -->|"HTTP"| b["bellhop-server"]:::server --> p3[("Postgres")]:::server
    d2 --> g[("Garage")]:::server
  end
  one ~~~ two ~~~ three ~~~ four
  class one,two,three,four area
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef standin fill:#ffffff,stroke:#6b7280,color:#1f2937,stroke-dasharray:4 3
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
```

**Each test lives once, in the lowest layer that can prove its claim.**

| Layer | Location | What it proves | Outside its scope |
| --- | --- | --- | --- |
| Unit tests & vectors | `src/` and `bellhop-protocol/tests/vectors` | Wire-format bytes and single-step protocol rules across valid and invalid inputs. | Multi-step interactions. |
| Examples in the reference | The comments in `bellhop-sync/src` | What an app copies from docs.rs compiles and works with the in-memory server. | Rare cases. |
| Named cases | `bellhop-sync/tests/cases.rs`, `devices.rs`, `collections.rs`, `folder.rs`, `large.rs`, `bellhop.rs`, `waits.rs`, `words.rs`, `keep.rs` | Specific rules for conflicts, restores, key rotation, malicious servers, and files in a real folder, including crashes after each step. | Processes and networks. |
| File tests | `bellhop-sync/tests/transfers.rs`, `records.rs` | Resumable uploads, corrupted part rejection, and record-to-file bindings. | Real file store (covered with Garage in `folder.rs`, `files.rs` and `random_files.rs` of `bellhop-server/tests`). |
| Short sequences | `bellhop-sync/tests/sequences.rs` | Exhaustive outcomes for one record across every 3-event sequence on two devices (plus 2-event sequences with interrupted syncs). [Nightly CI](ci.md) adds one more event. | Longer sequences and more devices. Known exceptions from [known gaps](../THREAT_MODEL.md#known-gaps) or [`FORMAT.md`](../FORMAT.md) are pinned in [`known_losses.txt`](../crates/bellhop-sync/tests/known_losses.txt) (or by count and checksum for nightly). Tests fail if the list changes in either direction. |
| Random interleavings | `bellhop-sync/tests/interleavings.rs` | No random ordering of edits, crashes, restores, and removals silently loses an edit. | Diagnosing which rule broke (reproduce and add a named case). |
| Random orders on the disk | `bellhop-sync/tests/folder.rs` | With real files that go away, come back, move or cannot be read, also between two calls to the disk: each text is on a device or in a backup, unless a user deleted it. A file that is only away never counts as deleted. | Diagnosing which rule broke. |
| Random file interleavings | `bellhop-server/tests/random_files.rs` | Against real Postgres and a real file store: no sequence of uploads, edits, deletions, restores, purges, and time advances loses a referenced file or leaks an unreferenced one (except under [G9](../THREAT_MODEL.md#it-can-lose-a-file) when a restore goes unnoticed). | Diagnosing which rule broke. |
| Random orders of files that wait | `bellhop-sync/tests/large.rs` | No order of edits, deletions, downloads, stops, restores and purges loses a file that is only on the server, unless a user deleted or replaced it. | Files on a real server (random file interleavings, and a removed download with an outage of the file store in `bellhop-server/tests/folder.rs`). |
| Conformance | `bellhop-server/tests/conformance.rs` | In-memory server matches Postgres behavior, keeping the fast client tests faithful to production. | Client library logic. |
| Server integration | `bellhop-server/tests/postgres.rs`, `files.rs`, `config.rs`, `secrets.rs` | Concurrency, pagination, table invariants, migrations, real file store preconditions, and that the example configs fit the server. | Process startup and CLI wiring. |
| End to end | [`bellhop-e2e/src/scenarios`](../crates/bellhop-e2e/src/scenarios/mod.rs) | Full stack integration: startup, config parsing, CLI commands, HTTP, limits, disk files, file store, and process kills. | Fine-grained protocol rules (one scenario per promise to a user or operator). |

## Run them end to end

```bash
scripts/e2e.sh            # run all scenarios (requires Docker)
scripts/e2e.sh crashes    # run scenarios matching prefix
```

Each scenario gets its own server, database, and device directories, sharing one file store. Order does not matter, and the only randomness is key generation, so re-running repeats failures. Results live under `target/e2e`:

| File | Contents |
| --- | --- |
| `story.txt` | Timestamped step log for manual reproduction. |
| `server.log`, `<device>.log` | Process logs (`garage.log` sits next to the report and logs every request to the file store). |
| `devices/<device>` | Local files, keys, and sync state under `.bellhop`. |
| `database.sql` | Database dump taken at failure. |

Pull requests attach the report to the workflow summary and retain failure artifacts for 14 days.

## Special cases

[Special cases](special-cases.md) names each rare case with its smallest steps and the test that goes through them. `scripts/special_cases.py` fails when a row names a function or a test that does not exist.

## Add a scenario

Add a function under `scenarios/` and register it in `mod.rs` with a one-sentence description of what it proves (clippy rejects unregistered functions). Pending scenarios go in `WAITING` and appear in the report.

These scenarios do not cover HTTPS (clients only trust public CAs) or the released Docker image. [Nightly CI](ci.md) covers both the image and the full [deploy guide](deploy.md) via `scripts/try_deploy.py`, except for public TLS certificates, managed databases, and fetching published releases during pre-release testing.
