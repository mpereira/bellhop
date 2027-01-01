//! The laptop, with Bellhop. It makes the account, lets the phone in, and locks it out later.
//! Start it with the address of your server and an invite.

mod app;

use std::fs;
use std::path::Path;

use app::{DATA, ask, ask_three_back, finish_setup, open};
use bellhop_sync::{BoxError, CancelToken, SetupStage};

fn main() -> Result<(), BoxError> {
    let app = open("laptop", "Laptop")?;
    let bellhop = &app.bellhop;
    let cancel = CancelToken::new();

    // The account, once for each user
    if bellhop.setup_stage()? == SetupStage::Off {
        let mut arguments = std::env::args().skip(1);
        let server = arguments
            .next()
            .ok_or("the address of the server is missing")?;
        let invite = arguments.next().ok_or("the invite is missing")?;
        let words = bellhop.prepare_first_recovery_words()?;
        let typed = ask_three_back(&words);
        bellhop.create_account(&server, &invite, &typed, &cancel)?;
    }
    finish_setup(bellhop, &cancel)?;

    if app.list()?.is_none() {
        // Your user picks a video. Saving it is a copy into the folder, under a name that
        // does not sync until the copy is whole.
        let photos = Path::new(DATA).join("laptop/photos");
        let video = Path::new(DATA).join("beach.mov");
        fs::copy(video, photos.join(".beach.mov"))?;
        fs::rename(photos.join(".beach.mov"), photos.join("beach.mov"))?;

        // Your user writes something. It goes out by itself.
        app.notes.put("plan.md", b"Go to the beach")?;
        app.lists.put("shopping.md", b"milk\nbread")?;
    }

    // Let the phone in
    if bellhop.devices()?.len() == 1 {
        let pairing = bellhop.start_pairing(&cancel)?;
        println!("Scan this on the phone:\n{}", pairing.code());
        let joiner = pairing.wait(&cancel)?;
        if ask(&format!("Does the phone show {}? [y/n]", joiner.digits())) == "y" {
            joiner.confirm(&cancel)?;
        }
    }

    // Both devices change the list
    ask("Press Enter to add eggs.");
    app.add("eggs")?;

    // Lock out a stolen phone
    ask("Press Enter when the phone is stolen.");
    let devices = bellhop.devices()?;
    if let Some(phone) = devices.iter().find(|it| it.name == "Phone").map(|it| it.id) {
        // The next syncs encrypt every note with a new key
        let cancel = CancelToken::new();
        bellhop.remove_device(phone, &cancel)?;

        // The phone could misuse the old recovery words
        let words = bellhop.prepare_recovery_words(&cancel)?;
        let typed = ask_three_back(&words);
        bellhop.replace_recovery_words(&typed, &cancel)?;
    }

    ask("Press Enter to stop.");
    println!(
        "The list on the laptop: {:?}",
        app.list()?.unwrap_or_default()
    );
    Ok(())
}
