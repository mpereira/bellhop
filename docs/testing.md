# What the tests prove

Each kind of test sees more of Bellhop than the one above it, and takes longer. In the frames, a box with double sides is a test, one with round ends the devices, a plain one or a cylinder the server, and a dashed one a stand-in.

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

**A test lives once, in the first row that can prove it.**

| Kind | Where | What it alone proves | Not here |
| --- | --- | --- | --- |
| Unit tests and vectors | `src/` and `bellhop-protocol/tests/vectors` | The bytes of the format, and each rule of the protocol for every input | Anything that takes two steps |
| Named cases | `bellhop-sync/tests/cases.rs`, `devices.rs` | One rule for conflicts, restores, keys or a lying server, with a crash after any step | Processes, disks and networks |
| Files | `bellhop-files/tests` | A broken upload goes on, a false part is thrown away, and each edit names its file | A real file store. Images in the example go through one in `bellhop-server/tests/folder.rs` |
| Short sequences | `bellhop-sync/tests/sequences.rs` | What becomes of one record in every sequence of three events on two devices, or of two when a sync stops. The [nightly run](ci.md) adds one event to each | Longer sequences and more devices. Some do not end as they should, for a [known gap](../THREAT_MODEL.md#known-gaps) or a rule of [`FORMAT.md`](../FORMAT.md). [`known_losses.txt`](../crates/bellhop-sync/tests/known_losses.txt) lists them, or for the nightly run their number and a checksum. The test fails when they change, also when there are fewer |
| Random orders | `bellhop-sync/tests/interleavings.rs` | No order of edits, crashes, restores and removals loses an edit | Which rule is broken. The case for that goes into the named ones |
| Random orders with files | `bellhop-server/tests/random_files.rs` | On the real server and a file store: no order of uploads, edits, deletions, restores, purges and days loses a file that a record names, or leaves one that none names. When nobody notices a restore, it may lose one that no record named in the backup, which is a [known gap](../THREAT_MODEL.md#it-can-lose-a-file) | Which rule is broken, as above |
| Conformance | `bellhop-server/tests/conformance.rs` | The server in memory answers like the one on Postgres, so the three rows above are true for a real one | The library |
| The server's own | `bellhop-server/tests/postgres.rs`, `files.rs` | Many requests at once, pages, what a table keeps, each migration, and what a real file store refuses | The start of the program |
| End to end | [`bellhop-e2e/src/scenarios`](../crates/bellhop-e2e/src/scenarios/mod.rs) | The parts fit: start, config, commands, HTTP, limits, files on a disk and in a file store, and a process that dies | Rules. One scenario per promise to a user or to an operator |

## Run them end to end

```bash
scripts/e2e.sh            # all, with Docker running
scripts/e2e.sh crashes    # those whose name starts like this
```

Each scenario has a server, a database and devices of its own, and all share one file store, so the order does not matter and nothing is random but the keys. The same command repeats a failure. `target/e2e` has the report, and a folder for each scenario:

| File | What it holds |
| --- | --- |
| `story.txt` | Each step with its time, for a repeat by hand |
| `server.log`, `<device>.log` | What each process said. `garage.log`, beside the report, has each request to the file store |
| `devices/<device>` | The files, with the keys and the state in `.bellhop` |
| `database.sql` | The database at the failure |

In a pull request, the summary of the run shows the report, and a failure keeps the folder for 14 days.

## Add a scenario

Write a function in `scenarios/`, and add it to the list in `mod.rs` with the sentence that it proves. Clippy refuses one that is not in the list. What has to wait goes into `WAITING` there, and the report shows it.

Nothing here tests HTTPS, because the library trusts public certificates only, or the Docker image. The [nightly run](ci.md) starts the image, and does all that [the deploy guide](deploy.md) says with `scripts/try_deploy.py`. Three things it cannot do there: get a public certificate, use a database at a provider, and download a release.
