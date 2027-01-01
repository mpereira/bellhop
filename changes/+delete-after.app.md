**Breaking: `FolderStore::delete_after` gets the name of the record**, so each file can have its own time to be away. Give a longer one to a file that your app holds for a while.

| Before | Now |
| --- | --- |
| `fn delete_after(&self) -> Duration` | `fn delete_after(&self, name: &str) -> Duration` |

The default stays one hour. [What Bellhop asks, and when](https://github.com/mpereira/bellhop/blob/main/docs/app.md#files-that-other-programs-change-too).
