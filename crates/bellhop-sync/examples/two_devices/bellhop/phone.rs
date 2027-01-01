//! The phone, with Bellhop. It joins the account and changes the same list.
//! Start it with the code that the laptop shows.

mod app;

use std::fs;
use std::path::Path;

use app::{DATA, ask, open, play, wait_for};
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
    wait_for(|| app.list())?;
    ask("Press Enter to add butter.");
    app.add("butter")?;

    // The player asks for this part
    let range = 0..1_000_000;

    // When your user plays it
    let here = Path::new(DATA).join("phone/photos/beach.mov");
    let bytes = wait_for(|| {
        let cancel = CancelToken::new();
        let waiting = app.photos.waiting_files()?;
        if let Some(video) = waiting.iter().find(|it| it.name == "beach.mov") {
            return Ok(app.photos.read_range(video, range.clone(), &cancel)?);
        }
        // A small one comes by itself
        let whole = fs::read(&here).ok();
        Ok(whole.map(|it| it[..range.end.min(it.len() as u64) as usize].to_vec()))
    })?;
    play(Some(bytes));

    ask("Press Enter to stop.");
    println!(
        "The list on the phone: {:?}",
        app.list()?.unwrap_or_default()
    );
    Ok(())
}
