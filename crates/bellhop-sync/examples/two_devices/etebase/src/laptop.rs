//! The laptop, with Etebase. It makes the account, and locks the phone out later.
//! Start it with the address of your server.

mod app;

use std::error::Error;
use std::fs;
use std::path::Path;

use app::{DATA, ask, open, save_account, sync};
use etebase::error::Result;
use etebase::fs_cache::FileSystemCache;
use etebase::managers::ItemManager;
use etebase::{Account, Client, Collection, FetchOptions, ItemMetadata, User};

fn main() -> std::result::Result<(), Box<dyn Error>> {
    // The account, once for each user
    let server = std::env::args()
        .nth(1)
        .ok_or("the address of the server is missing")?;
    let app = open(&server, "laptop", |client| {
        let user = User::new("anna", "anna@example.com");
        Account::signup(client, &user, "a long password of Anna")
    })?;

    // What the account has already comes with the first sync
    let mut local = app.local.lock().unwrap();
    let collections = app.account.collection_manager()?;
    sync(&collections, &app.notes, &app.items, &mut local)?;
    if local.find("shopping.md").is_none() {
        // Your user picks a video
        let video = fs::read(Path::new(DATA).join("beach.mov"))?;
        save_video(&app.videos, &video)?;

        // Your user writes something. The next sync sends it.
        let about = |name| ItemMetadata::new().set_name(Some(name)).to_owned();
        local.edit(&app.items.create(&about("plan.md"), b"Go to the beach")?)?;
        local.edit(&app.items.create(&about("shopping.md"), b"milk\nbread")?)?;
    }
    drop(local);

    // Both devices change the list
    ask("Sign in on the phone, and press Enter to add eggs.");
    app.add("eggs")?;

    ask("Press Enter when the phone is stolen.");
    println!(
        "The list on the laptop: {:?}",
        app.list()?.unwrap_or_default()
    );

    // The new account gets what the server has, so everything has to be there
    drop(app.sync);
    let mut local = app.local.lock().unwrap();
    loop {
        sync(&collections, &app.notes, &app.items, &mut local)?;
        if local.edited().is_empty() {
            break;
        }
    }
    let user = User::new("anna-2", "anna@example.com");
    let password = "a new long password of Anna";
    let fresh = new_key(app.account, &app.notes, app.client, &user, password)?;

    // The next start uses the new account. The old files go when the new ones are safe.
    let old = Path::new(DATA).join("laptop");
    let new = Path::new(DATA).join("laptop-new");
    fs::create_dir_all(&new)?;
    save_account(
        &FileSystemCache::new(&new, "anna")?,
        &new.join("secret"),
        &fresh,
    )?;
    fs::remove_dir_all(&old)?;
    fs::rename(&new, &old)?;
    Ok(())
}

/// Lock out a stolen phone
fn new_key(
    mut account: Account,
    notes: &Collection,
    client: Client,
    user: &User,
    password: &str,
) -> Result<Account> {
    // Sign out all other devices. The account keeps its key.
    account.change_password(password)?;
    let from = account.collection_manager()?.item_manager(notes)?;

    // Another account key needs another account
    let fresh = Account::signup(client, user, password)?;
    let collections = fresh.collection_manager()?;
    let new = collections.create("notes", &notes.meta()?, b"")?;
    collections.upload(&new, None)?;
    let to = collections.item_manager(&new)?;

    // Copy every note into it
    let mut stoken = None;
    loop {
        let since = FetchOptions::new().stoken(stoken.as_deref());
        let page = from.list(Some(&since))?;
        for item in page.data().iter().filter(|item| !item.is_deleted()) {
            let moved = to.create(&item.meta()?, &item.content()?)?;
            to.batch(vec![&moved].into_iter(), None)?;
        }
        stoken = page.stoken().map(str::to_owned);
        if page.done() {
            break;
        }
    }

    // Then your user signs in again on every other device
    Ok(fresh)
}

/// Play a long video, the first half
fn save_video(items: &ItemManager, video: &[u8]) -> Result<()> {
    // When you save it: cut it into items of your own
    const PART: usize = 1_000_000;
    let mut parts = Vec::new();
    for bytes in video.chunks(PART) {
        let part = items.create(&ItemMetadata::new(), bytes)?;
        items.batch(vec![&part].into_iter(), None)?;
        parts.push(part.uid().to_owned());
    }
    let list = parts.join(" ");
    let about = ItemMetadata::new().set_name(Some("beach.mov")).to_owned();
    let beach = items.create(&about, list.as_bytes())?;
    items.batch(vec![&beach].into_iter(), None)?;
    Ok(())
}
