# A laptop and a phone, with Bellhop and with Etebase

The same small app, written twice. Nothing is left out: the account, your own storage, the windows and the sync are all here. [Why not just use Etebase?](../../../../README.md#why-not-just-use-etebase) shows the short version.

| Lines of code | Bellhop | Etebase |
| --- | ---: | ---: |
| The laptop | [54](bellhop/laptop.rs) | [101](etebase/src/laptop.rs) |
| The phone | [38](bellhop/phone.rs) | [57](etebase/src/phone.rs) |
| What both share: storage, windows, sync | [208](bellhop/app.rs) | [389](etebase/src/app.rs) |
| **All of it** | **300** | **547** |

Blank lines and comments do not count. Both sides are formatted by `rustfmt`.

## What happens

```mermaid
sequenceDiagram
    box rgba(37,99,235,0.2) Laptop
        participant L as Laptop
    end
    box rgba(109,40,217,0.2) Server
        participant S as Server
    end
    box rgba(37,99,235,0.2) Phone
        participant P as Phone
    end
    L->>S: A note, a list and a video
    S->>P: The phone joins, and gets them
    par At the same time
        L->>S: Eggs on the list
    and
        P->>S: Butter on the list
    end
    S->>P: The merged list
    S->>P: One part of the video
    L->>S: Lock out the phone
    S--xP: Nothing more
```

The two differ where the libraries differ. With Bellhop, the phone joins by a code from the laptop, and your user writes down recovery words. With Etebase, both devices sign in with a password. To lock out a phone that knows the account key, the Etebase side moves the notes into a new account, and leaves the videos in the old one.

In both, the secret of the device lies in a plain file, and the windows are a terminal. A real app uses the system's keychain and windows of its own.

Two rare cases are left on the Etebase side, both while its server comes back from a backup. When that happens in the middle of a sync, a line of the list can go. When the server is then away again and again, a note can get several copies.

## Run it

Each app keeps everything in `target/two-devices`, in the folder where you start it, and git ignores that. Put a video there with the name `beach.mov`. Take one over 50 MB, because Bellhop's phone downloads a smaller one by itself.

**With Bellhop**, start a server with a file store, as the [deploy guide](../../../../docs/deploy.md) says, and make an invite. Then run each line in a terminal of its own, from the root of the repository:

```bash
cargo run -p bellhop-sync --example laptop -- <server> <invite>
cargo run -p bellhop-sync --example phone -- <the code from the laptop>
```

**With Etebase**, start [its server](https://github.com/etesync/server), and go to the folder `etebase`. It is no part of Bellhop's workspace, so Bellhop never depends on Etebase.

```bash
cargo run --bin laptop -- <server>
cargo run --bin phone -- <server>
```
