# Changes since the last release

A change that users notice adds a file here, and leaves [`CHANGELOG.md`](../CHANGELOG.md) alone. So two changes never edit the same place. The pull request for a release puts all files into the changelog, with [towncrier](https://towncrier.readthedocs.io), and deletes them.

| For whom | Name of the file |
| --- | --- |
| The developer of an app | `+<a few words>.app.md` |
| Who runs a server | `+<a few words>.operator.md` |

- **Write only the text,** without a dash or a heading. It can have more than one paragraph, and a table.
- Start it with **Breaking** when an app or the config of a server has to change. Start it with **Format** when the format gets a new name, and with **Protocol** when the protocol does.
- Give each link its whole address, because the text also goes to GitHub's page of the release.
- A change to something that is not released yet edits the file that it already has.

To see the result, run `uvx towncrier@26.9.0 build --draft --version next`.
