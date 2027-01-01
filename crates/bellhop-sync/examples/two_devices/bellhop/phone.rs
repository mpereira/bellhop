//! The phone, with Bellhop. It joins the account and changes the same list.
//! Start it with the code that the laptop shows.

mod app;

use std::fs;

use app::{ask, open, play};
use bellhop_sync::{BoxError, CancelToken, SetupProgress, SetupStage};

fn main() -> Result<(), BoxError> {
    let app = open("phone", "Phone")?;
    let bellhop = &app.bellhop;
    let cancel = CancelToken::new();

    // Join the account, once
    if bellhop.setup_stage()? == SetupStage::Off {
        let code = std::env::args()
            .nth(1)
            .ok_or("the code of the laptop is missing")?;
        bellhop.join_account(&code)?;
        loop {
            match bellhop.wait_setup(&cancel)? {
                SetupProgress::Waiting | SetupProgress::Retrying => {}
                SetupProgress::Compare(digits) => println!("The laptop has to show {digits}"),
                SetupProgress::Done => break,
            }
        }
    }

    // Both devices change the list
    ask("Press Enter to add butter.");
    app.lists.put("shopping.md", b"milk\nbread\nbutter")?;

    // The player asks for this part
    let range = 0..1_000_000;

    // When your user plays it
    let cancel = CancelToken::new();
    let waiting = app.photos.waiting_files()?;
    if let Some(video) = waiting.iter().find(|it| it.name == "beach.mov") {
        play(app.photos.read_range(video, range, &cancel)?);
    } else {
        // A small one is here already
        play(fs::read("phone/photos/beach.mov").ok());
    }

    ask("Press Enter to stop.");
    let list = app.lists.get("shopping.md")?.unwrap_or_default();
    println!(
        "The list on the phone: {:?}",
        String::from_utf8_lossy(&list)
    );
    Ok(())
}
