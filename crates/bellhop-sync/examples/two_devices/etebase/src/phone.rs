//! The phone, with Etebase. It signs in and changes the same list.
//! Start it with the address of your server.

mod app;

use std::error::Error;
use std::ops::Range;

use app::{ask, open, play, wait_for};
use etebase::error::Result;
use etebase::managers::ItemManager;
use etebase::{Account, FetchOptions, Item, PrefetchOption};

fn main() -> std::result::Result<(), Box<dyn Error>> {
    // Sign in, once
    let server = std::env::args()
        .nth(1)
        .ok_or("the address of the server is missing")?;
    let app = open(&server, "phone", |client| {
        Account::login(client, "anna", "a long password of Anna")
    })?;

    // Both devices change the list
    wait_for(|| app.list())?;
    ask("Press Enter to add butter.");
    app.add("butter")?;

    // The player asks for this part
    let range = 0..1_000_000;
    let beach = wait_for(|| find_video(&app.videos, "beach.mov"))?;
    play(&read_video(&app.videos, &beach, range)?);

    ask("Press Enter to stop.");
    println!(
        "The list on the phone: {:?}",
        app.list()?.unwrap_or_default()
    );
    Ok(())
}

/// Finds the video by its name, without a download of all parts.
fn find_video(items: &ItemManager, name: &str) -> Result<Option<Item>> {
    let mut stoken = None;
    loop {
        let since = FetchOptions::new()
            .stoken(stoken.as_deref())
            .prefetch(&PrefetchOption::Medium);
        let page = items.list(Some(&since))?;
        for item in page.data() {
            if item.meta()?.name() == Some(name) {
                return Ok(Some(items.fetch(item.uid(), None)?));
            }
        }
        stoken = page.stoken().map(str::to_owned);
        if page.done() {
            return Ok(None);
        }
    }
}

/// Play a long video, the second half
fn read_video(items: &ItemManager, beach: &Item, range: Range<usize>) -> Result<Vec<u8>> {
    const PART: usize = 1_000_000;
    // When you play it: find the parts of a range
    let list = String::from_utf8_lossy(&beach.content()?).into_owned();
    let parts = list.split(' ').skip(range.start / PART);
    let mut bytes = Vec::new();
    for part in parts.take(range.end.div_ceil(PART) - range.start / PART) {
        bytes.extend(items.fetch(part, None)?.content()?);
    }
    bytes.drain(..bytes.len().min(range.start % PART));
    bytes.truncate(range.len());
    Ok(bytes)
}
