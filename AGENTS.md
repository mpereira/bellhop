# Bellhop

End-to-end encrypted sync: a library and a small server. `README.md` says what it is for.

## Rules

- **This repository is public.** Nothing private goes in: no code of an app that uses it, no address of a real server, no real data as a test value.
- **No edit is lost without a trace.** When two rules disagree, the one that keeps both versions wins.
- **The server is not trusted.** The library checks everything that it gets from it. A missing record is never a deletion.
- **One word for each concept.** `docs/glossary.md` has them. Use its word in the docs, the API, the comments and the messages. The readme, the website and the guides use only its words for everybody without an explanation. A new concept needs a line there in the same change, so first look whether an old one will do. `scripts/words.py` finds the words that it replaced.
- **`unsafe` is forbidden** in the whole workspace.
- **The format is fixed once real data exists.** A change to what only devices can read needs a new name of the format, and a change to a call that an app or a server cannot do without needs a new name of the protocol. `docs/releasing.md` says what needs none. `FORMAT.md` describes both, and the vectors in `crates/bellhop-protocol/tests/vectors/` pin them. Change the name, the text and the vectors together.
- **No default values in the config of the server.** A missing value is an error that names it. The library has one standard set, `Config::new`. Its values are in one place, the guide lists them, and an app can set each one.
- **Bellhop stays small.** Prefer the smaller fix, and report the count with each pull request. `scripts/lines.sh` prints it. Leave the numbers in the readme and the website alone, because two changes to the code would collide there. The pull request for a release updates them, and the published website always has the ones of `main`.
- **Many changes are built side by side, and merge in any order.** No rule and no check may make every change edit the same file. What each change to the code would move, such as a count, a list, a table or a version, is made when the website is published or for a release. No other change commits it. A rule or a check that breaks this is a defect. Fix it, and never build changes one after another because of it.
- The library blocks and has no async runtime. It has a thread only for `start_sync`. The server uses `tokio`.
- `rusqlite` keeps the minor version of the apps that use the library, because a program can link SQLite only once.

## Tests

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

- The server's tests need Postgres 18, and are skipped with a message when `TEST_DATABASE_URL` is not set. In CI a missing value is a failure. Each test makes a schema of its own:

  ```bash
  docker run -d --name bellhop-test -e POSTGRES_PASSWORD=bellhop -p 127.0.0.1:55450:5432 postgres:18-alpine
  export TEST_DATABASE_URL=postgres://postgres:bellhop@127.0.0.1:55450/postgres
  ```

- Those for files also need a file store. They are skipped in the same way without `TEST_S3_URL`:

  ```bash
  scripts/garage.sh 55460
  export TEST_S3_URL=http://127.0.0.1:55460
  ```

- `crates/bellhop-server/tests/conformance.rs` runs against the in-memory server and Postgres. A rule that both must follow is tested there, so that the library's tests stay true for a real server.
- A change to the tables goes in a new file in `migrations/` and in `schema.sql`. A test compares the two.
- `crates/bellhop-sync/tests/interleavings.rs` runs devices in random order from a seed. After a change to the engine, run `scripts/interleavings.sh 2000`. A failure prints its seed, and `BELLHOP_SEED=<seed>` replays it with its story. `crates/bellhop-server/tests/random_files.rs` does the same for files, with the real server. After a change to `folder.rs`, run `tests/folder.rs` with `BELLHOP_DISK_SEEDS=1500`.
- [`docs/special-cases.md`](docs/special-cases.md) lists each rare case that the code handles, and each limit. A new one gets a row there with the smallest steps and its test, and a function or a comment in the code that says what the case is. `scripts/special_cases.py` checks the names.
- `THREAT_MODEL.md` names the test behind each claim. A change that opens or closes an attack changes the page too.
- `scripts/version.sh` checks that the crates, the readme, the website and the guides name one version. `deploy/try/` is the folder that a reader of the readme downloads, from the tag of the last release. It names the image of that release, so a new config value gets there only with the next one.
- `scripts/draw.py` draws the pictures in `docs/` that Mermaid cannot draw well. Change the script and not the pictures. In the comparison, Bellhop gets a full circle only for what a test proves.
- [`docs/app.md`](docs/app.md) is for the developer of an app. A test checks that it names every setting. The compiler sees its other examples in `tests/examples.rs`, so change both. The short example in the readme is a part of `crates/bellhop-sync/tests/start.rs`, and the first page of the reference, in `src/lib.rs`, repeats its first lines. So change all three.
- Everything public in `bellhop-sync` and `bellhop-protocol` has a description, and clippy fails without one. It says what the developer does with the item, not its name again. Each main call has an example, which `cargo test` runs. Its hidden lines take their devices and files from `testing::example`.
- `crates/bellhop-sync/examples/two_devices` is one app, written with Bellhop and with Etebase. The website links to it, so change both sides together, keep them fair, and count the lines again. CI compiles only the side of Bellhop.
- `site/index.html` is the website, `bellhop.knowie.ai`. It says nothing that the readme does not say, and loads nothing from another place. `scripts/site.py` checks it, and `scripts/site.py <folder>` puts it together with its pictures from `docs/`. Its images are made by a model, and the prompt of each stands next to it.
- `scripts/cover.sh` makes the cover picture from `scripts/cover.html`: `docs/cover.webp` for the readme, and `site/images/share.png` for a shared link. Change the page and not the pictures.
- `scripts/safety_rules.py` takes out one safety rule at a time and expects a test to fail. Add a rule there when you add one to the code. After a change to code that has one, `scripts/safety_rules.py --check` says which rules no longer match.
- [`docs/testing.md`](docs/testing.md) says which kind of test proves what. A test lives once, in the first kind that can prove it. After a change to the start, the config, a command, a migration or the HTTP of the server, run `scripts/e2e.sh`, which needs Docker.
- `crates/bellhop-sync/tests/devices.rs` holds the cases for devices that come and go, and for a server that lies. `waits.rs` beside it has the waits of a pairing.
- [`docs/ci.md`](docs/ci.md) says what GitHub checks in a pull request and what at night. Pin a new action by its commit, and keep each workflow's rights to what it needs.
- [`docs/releasing.md`](docs/releasing.md) says how a release is made and which number it gets. A change that users notice adds a file to `changes/`, and [`changes/README.md`](changes/README.md) says how. Only a release edits `CHANGELOG.md`.
- Write the case that a rule is for as a test in `tests/cases.rs` before the code that handles it.

## Writing

Plain words and full sentences, in comments, docs and commits. No em dashes. A comment says what must hold and why, not what the next line does. Commit subjects follow `type: summary`, such as `fix: keep an edit that arrives during a restore`.

**A diagram for each concept.** A reader should get the idea from the pictures and the tables alone, so a paragraph next to one shrinks to a caption. Use Mermaid, with labels of a few plain words. A thing has the same shape and colour everywhere, and a longer document starts with a legend. **Some readers cannot tell the colours apart, so a shape or a word has to be enough.** A legend names shapes, and a new kind of thing gets a shape of its own. Copy the first line and the `classDef` lines from a diagram that has them:

| Thing | Shape | Class |
| --- | --- | --- |
| Device | `([Device])` | `device`, blue |
| Server | `[Server]`, and `[(Database)]` for its database | `server`, dark violet |
| Ciphertext | `[/"Ciphertext"/]` | `cipher`, green |
| Key or secret | `{{"Key"}}` | `key`, yellow |
| Readable data | `("Data")` | `plain`, white |
| Attacker | `[/"Attacker"\]` | `attacker`, dark red |
| Test or check, and a step of GitHub | `[["Check"]]` | `check`, teal |
| Step of a person | `>"Step"]` | `person`, yellow |

An arrow that ends in a cross is stopped, and a dotted one is an attack that works. A sequence diagram puts each side into a `box` of its colour, and there a dotted arrow goes from a screen to a camera. Look at each diagram on GitHub, in light and dark, before it is done. It must be readable without zooming. GitHub makes one smaller that is wider than about 830 pixels, and puts buttons over the lower right corner, so one that runs from top to bottom usually works best.
