//! New recovery words, and which paper counts after each stop.

mod common;

use std::sync::{Mutex, mpsc};
use std::time::Duration;

use bellhop_protocol::ids::DeviceId;
use bellhop_protocol::keys::Secret;
use bellhop_protocol::wire::{Bundle, Call, Refusal};
use bellhop_sync::internal::{Cause, Seen};
use bellhop_sync::{
    CancelToken, Direction, Error, ErrorAction, PendingRecoveryWords, PromptReason, RecoveryWords,
    RecoveryWordsStatus, SecretStore, SetupProgress, SetupStage, WordsState, WrittenWords,
};
use common::{
    Device, Fault, Hook, Retry, SERVER, Why, World, answers, first_words, id, state_file,
};

fn never() -> CancelToken {
    CancelToken::new()
}

fn words(device: &Device) -> RecoveryWordsStatus {
    device.bellhop.recovery_words_status().unwrap()
}

fn paper(device: &Device) -> Option<WrittenWords> {
    words(device).written
}

fn new_words(device: &Device) -> PendingRecoveryWords {
    device
        .bellhop
        .prepare_recovery_words(&CancelToken::new())
        .unwrap()
}

fn replace(device: &Device, new: &PendingRecoveryWords) -> Result<(), Error> {
    device
        .bellhop
        .replace_recovery_words(&answers(new), &never())
}

/// Whether these are the same words.
fn is_same(one: &PendingRecoveryWords, other: &PendingRecoveryWords) -> bool {
    *one.words().to_text() == *other.words().to_text()
}

/// Your user reads what became of the papers from here.
fn read(device: &Device) {
    let now = words(device);
    device.bellhop.acknowledge_recovery_words(&now).unwrap();
}

/// Nobody gets other words before that.
fn is_unread(device: &Device) -> bool {
    let result = device.bellhop.prepare_recovery_words(&never());
    matches!(result.why(), Err(Cause::UnreadWords))
}

/// Other words from this device, which all arrive.
fn replaced(device: &Device) -> RecoveryWords {
    let new = new_words(device);
    replace(device, &new).unwrap();
    new.words().clone()
}

/// Words that the user wrote down, and whose request ends like this.
fn tried(device: &Device, fault: Fault) -> PendingRecoveryWords {
    let new = new_words(device);
    *device.link.faults.lock().unwrap() = [Fault::None, Fault::None, fault].into();
    assert!(replace(device, &new).unwrap_err().can_retry());
    new
}

/// Whether the words open the account. Nothing changes in it.
fn opens(world: &World, words: &RecoveryWords) -> bool {
    let looker = world.stranger("looker", "notes", Direction::Both);
    match looker.look(words) {
        Ok(_) => true,
        Err(Cause::UnknownWords) => false,
        Err(error) => panic!("{error}"),
    }
}

fn remove(by: &Device, name: &str) {
    let devices = by.bellhop.devices().unwrap();
    let other = devices.iter().find(|device| device.name == name).unwrap();
    by.bellhop
        .remove_device(other.id, &CancelToken::new())
        .unwrap();
}

#[test]
fn the_same_words_until_they_work() {
    let world = World::new();
    let a = world.device("a");
    let new = new_words(&a);
    assert_eq!(paper(&a), None, "nothing was sent");
    let mut wrong = answers(&new);
    wrong[1] = "zebra zebra".into();
    let error = a
        .bellhop
        .replace_recovery_words(&wrong, &never())
        .unwrap_err();
    assert!(matches!(error.cause(), Cause::OtherWords));
    // The same words come once more.
    let again = ErrorAction::PromptUser(PromptReason::Answers);
    assert_eq!(error.action(), again);
    assert!(is_same(&new, &new_words(&a)));
    let stopped = never();
    stopped.cancel();
    let result = a.bellhop.replace_recovery_words(&answers(&new), &stopped);
    assert!(matches!(result.why(), Err(Cause::Cancelled)));
    assert_eq!(paper(&a), None, "nothing was sent");
    a.sync();
    assert!(is_same(&new, &new_words(&a)));
    replace(&a, &new).unwrap();
    // A second click.
    replace(&a, &new).unwrap();
    let is_raise = |call: &&Call| matches!(call, Call::RaiseEpoch(_));
    let raised = a.link.sent.lock().unwrap().iter().filter(is_raise).count();
    assert_eq!(raised, 1);

    let now = words(&a);
    let expected = (
        id(new.words()),
        WordsState::Current,
        Some(WrittenWords::KeepNewest),
    );
    assert_eq!((now.id(), now.state, now.written), expected);
    a.bellhop.acknowledge_recovery_words(&now).unwrap();
    assert_eq!(paper(&a), None);
    // They are gone from memory.
    assert!(matches!(replace(&a, &new).why(), Err(Cause::OtherWords)));
    assert!(!is_same(&new_words(&a), &new));
}

/// The first paper is checked like each one after it.
#[test]
fn an_account_needs_three_words_of_its_paper() {
    let world = World::new();
    let mut a = world.stranger("a", "notes", Direction::Both);
    let (invite, new) = (world.server.invite(), first_words(&a.bellhop));
    let create = |a: &Device, typed: &[String; 3]| {
        (a.bellhop).create_account(SERVER, &invite, typed, &never())
    };
    let right = answers(&new);
    for at in 0..3 {
        let mut wrong = right.clone();
        wrong[at] = "no word".into();
        let error = create(&a, &wrong).unwrap_err();
        assert_eq!(
            error.action(),
            ErrorAction::PromptUser(PromptReason::Answers)
        );
    }
    assert!(a.link.sent.lock().unwrap().is_empty());
    assert_eq!(a.bellhop.setup_stage().unwrap(), SetupStage::Off);

    // Your user proves them once, also when the keychain is locked and the network is bad.
    a.store.refuse();
    let error = create(&a, &right).unwrap_err();
    assert_eq!(
        error.action(),
        ErrorAction::PromptUser(PromptReason::Storage)
    );
    *a.link.faults.lock().unwrap() = [Fault::LostReply].into();
    assert!(create(&a, &right).is_err());
    a.restart();
    assert_eq!(a.bellhop.wait_setup(&never()).unwrap(), SetupProgress::Done);
    assert!(opens(&world, new.words()));
}

fn first_again(device: &Device, first: &PendingRecoveryWords) -> bool {
    is_same(&first_words(&device.bellhop), first)
}

/// Your user closes the page, types a wrong word, or has no room on the disk. The paper stays
/// good, because nobody else has seen these words.
#[test]
fn the_first_words_stay_until_they_were_sent() {
    let world = World::new();
    let a = world.stranger("a", "notes", Direction::Both);
    let invite = world.server.invite();
    let create = |typed: &[String; 3]| {
        let made = (a.bellhop).create_account(SERVER, &invite, typed, &never());
        made.map_err(|error| error.action())
    };
    let answers_again = ErrorAction::PromptUser(PromptReason::Answers);
    let storage = ErrorAction::PromptUser(PromptReason::Storage);
    // No page was open yet.
    let nothing = ["", "", ""].map(str::to_owned);
    assert_eq!(create(&nothing), Err(answers_again));

    let first = first_words(&a.bellhop);
    assert_eq!(first.asked(), first_words(&a.bellhop).asked());
    assert!(first_again(&a, &first));
    assert_eq!(create(&nothing), Err(answers_again));
    assert!(first_again(&a, &first));
    assert_eq!(a.bellhop.cancel_setup().unwrap(), SetupStage::Off);
    assert!(first_again(&a, &first));
    // The keychain refuses the item, or has it and says no.
    for fault in [Fault::LostRequest, Fault::LostReply] {
        a.store.faults.lock().unwrap().push_back(fault);
        assert_eq!(create(&answers(&first)), Err(storage));
        assert!(first_again(&a, &first));
        let is_saved = a.bellhop.setup_stage().unwrap() != SetupStage::Off;
        assert_eq!(is_saved, fault == Fault::LostReply);
        a.bellhop.cancel_setup().unwrap();
        assert!(first_again(&a, &first));
    }
    assert!(a.link.sent.lock().unwrap().is_empty());
    create(&answers(&first)).unwrap();
    assert!(opens(&world, first.words()));
}

/// The invite was wrong, or the answer got lost, and your user opens the page again. The paper
/// stays good, because the next try goes on with the same account.
#[test]
fn the_first_words_stay_while_their_account_is_made() {
    for (what, link, store) in [
        ("invite", vec![], vec![]),
        ("lost request", vec![Fault::LostRequest], vec![]),
        ("lost reply", vec![Fault::LostReply], vec![]),
        // The server has the account, and the keychain has only the beginning of it.
        ("keychain", vec![], vec![Fault::None, Fault::LostRequest]),
        ("refused end", vec![Fault::LostReply], vec![]),
    ] {
        for asks_only_for_the_invite in [false, true] {
            let world = World::new();
            let a = world.stranger("a", "notes", Direction::Both);
            let first = first_words(&a.bellhop);
            let create = |invite: &str, typed: &[String; 3]| {
                (a.bellhop).create_account(SERVER, invite, typed, &never())
            };
            *a.link.faults.lock().unwrap() = link.clone().into();
            *a.store.faults.lock().unwrap() = store.clone().into();
            let invite = match what {
                "invite" => "guess".to_owned(),
                _ => world.server.invite(),
            };
            assert!(create(&invite, &answers(&first)).is_err(), "{what}");
            let begun = a.bundle_of("creating").keys;
            if what == "refused end" {
                // Your user begins to join, and the keychain does not let go of the new account.
                let pairing = world.owner.start_pairing(&never()).unwrap();
                a.store.refuse();
                let joined = a.bellhop.join_account(&pairing.code());
                assert!(matches!(joined.why(), Err(Cause::SecretStore(_))));
            }

            let wrong = ["", "", ""].map(str::to_owned);
            for _ in 0..2 {
                assert!(first_again(&a, &first), "{what}");
                let result = create(&invite, &wrong);
                assert!(matches!(result.why(), Err(Cause::OtherWords)), "{what}");
                assert!(a.bundle_of("creating").keys == begun, "{what}");
            }
            let invite = world.server.invite();
            match asks_only_for_the_invite {
                true => a.bellhop.retry_with_invite(SERVER, &invite, &never()),
                false => create(&invite, &answers(&first)),
            }
            .unwrap();
            assert!(a.keys() == begun, "{what}");
            assert!(opens(&world, first.words()), "{what}");
        }
    }
}

/// Your user looks into another account, and then goes back to the new one. A late click on the
/// page of the other one must remove nobody there.
#[test]
fn the_page_with_the_first_words_ends_a_recovery() {
    let world = World::new();
    let a = world.stranger("a", "notes", Direction::Both);
    let first = first_words(&a.bellhop);
    let made = (a.bellhop).create_account(SERVER, "guess", &answers(&first), &never());
    assert!(made.is_err());
    let recovery = a.look(&world.words).unwrap();
    assert!(first_again(&a, &first));
    assert!(a.bellhop.pending_recovery().is_none());
    let before = a.link.sent.lock().unwrap().len();
    let late = recovery.finish_keeping(&[], &never());
    assert!(matches!(late.why(), Err(Cause::Left)));
    assert_eq!(a.link.sent.lock().unwrap().len(), before);
    let invite = world.server.invite();
    (a.bellhop)
        .retry_with_invite(SERVER, &invite, &never())
        .unwrap();
    assert!(opens(&world, first.words()));
}

/// The server can have an account with them that nobody uses, whatever it answered.
#[test]
fn the_first_words_change_after_a_try_that_was_sent() {
    for what in [
        "lost request",
        "lost reply",
        "invite",
        "in use",
        "says in use",
        "restart",
        "again",
    ] {
        let world = World::new();
        let mut a = world.stranger("a", "notes", Direction::Both);
        let first = first_words(&a.bellhop);
        let create = |a: &Device, invite: &str| {
            (a.bellhop).create_account(SERVER, invite, &answers(&first), &never())
        };
        let faults: &[_] = match what {
            "lost request" | "restart" => &[Fault::LostRequest],
            "lost reply" | "in use" | "again" => &[Fault::LostReply],
            "says in use" => &[Fault::Refused(Refusal::WordsInUse)],
            _ => &[],
        };
        *a.link.faults.lock().unwrap() = faults.iter().copied().collect();
        let invite = match what {
            "invite" => "guess".to_owned(),
            _ => world.server.invite(),
        };
        assert!(create(&a, &invite).is_err(), "{what}");
        match what {
            "restart" => a.restart(),
            // The answer is enough for the next page.
            "says in use" => {}
            _ => assert_eq!(a.bellhop.cancel_setup().unwrap(), SetupStage::Off),
        }
        if what == "in use" {
            let error = create(&a, &world.server.invite()).unwrap_err();
            let in_use = ErrorAction::PromptUser(PromptReason::WordsInUse);
            assert_eq!(error.action(), in_use);
        }
        if what == "again" {
            // Nobody opens the page before that, and the server looks at the invite first.
            let error = create(&a, "guess").unwrap_err();
            let other_invite = ErrorAction::PromptUser(PromptReason::NewInvite);
            assert_eq!(error.action(), other_invite);
        }

        let new = first_words(&a.bellhop);
        assert!(!is_same(&new, &first), "{what}");
        // Nothing goes on with the first ones, and nobody can use them by mistake.
        assert_eq!(a.bellhop.setup_stage().unwrap(), SetupStage::Off, "{what}");
        let before = a.link.sent.lock().unwrap().len();
        assert!(matches!(
            a.bellhop.wait_setup(&never()).why(),
            Err(Cause::Left)
        ));
        let late = create(&a, &world.server.invite());
        assert!(matches!(late.why(), Err(Cause::OtherWords)), "{what}");
        assert_eq!(a.link.sent.lock().unwrap().len(), before, "{what}");
        assert!(first_again(&a, &new), "{what}");

        let (invite, typed) = (world.server.invite(), answers(&new));
        (a.bellhop)
            .create_account(SERVER, &invite, &typed, &never())
            .unwrap();
        assert!(opens(&world, new.words()), "{what}");
    }
}

/// Two windows: one creates the account, and in the other one the page opens again.
#[test]
fn the_page_with_the_first_words_opens_during_a_creation() {
    let world = World::new();
    let a = world.stranger("a", "notes", Direction::Both);
    let first = first_words(&a.bellhop);
    let (tell, shown) = mpsc::channel();
    let opens_page = || -> Hook {
        let (bellhop, tell) = (a.bellhop.clone(), tell.clone());
        Box::new(move || tell.send(first_words(&bellhop)).unwrap())
    };

    // Before anything was sent, the words are still good.
    let mut typed = answers(&first).map(|word| Typed(word, Mutex::default()));
    typed[0].1 = Mutex::new(Some(opens_page()));
    let made = (a.bellhop).create_account(SERVER, &world.server.invite(), &typed, &never());
    assert!(matches!(made.why(), Err(Cause::Left)));
    assert!(is_same(&shown.recv().unwrap(), &first));
    assert!(a.link.sent.lock().unwrap().is_empty());

    // The request is on its way, and goes on.
    *a.link.before_write.lock().unwrap() = Some(opens_page());
    let (invite, typed) = (world.server.invite(), answers(&first));
    (a.bellhop)
        .create_account(SERVER, &invite, &typed, &never())
        .unwrap();
    assert!(is_same(&shown.recv().unwrap(), &first));
    assert!(opens(&world, first.words()));
}

/// The page is at the keychain, and a creation that has begun waits for the words. The computer can
/// also begin with it too late, and then it is a new one, so this tries more than once.
#[test]
fn a_creation_that_waits_for_the_words_can_be_cancelled() {
    let is_cancelled = |_| {
        let world = World::new();
        let a = world.stranger("a", "notes", Direction::Both);
        let first = first_words(&a.bellhop);
        let (bellhop, invite, typed) = (a.bellhop.clone(), world.server.invite(), answers(&first));
        let (tell, made) = mpsc::channel();
        *a.store.after_load.lock().unwrap() = Some(Box::new(move || {
            std::thread::spawn(move || {
                tell.send(bellhop.create_account(SERVER, &invite, &typed, &never()))
            });
            std::thread::sleep(Duration::from_millis(100));
        }));
        assert!(first_again(&a, &first));
        match made.recv().unwrap().why() {
            Ok(()) => return false,
            Err(error) => assert!(matches!(error, Cause::Left), "{error}"),
        }
        assert!(a.link.sent.lock().unwrap().is_empty());
        assert!(a.store.load().unwrap().is_none());
        true
    };
    assert!((0..20).any(is_cancelled));
}

/// Nobody needs them in memory any more.
#[test]
fn the_first_words_go_when_their_account_is_on() {
    let world = World::new();
    let a = world.stranger("a", "notes", Direction::Both);
    let first = first_words(&a.bellhop);
    let create = || {
        let (invite, typed) = (world.server.invite(), answers(&first));
        (a.bellhop).create_account(SERVER, &invite, &typed, &never())
    };
    create().unwrap();
    // A second click.
    assert!(matches!(create().why(), Err(Cause::HasAccount)));
    let shown = a.bellhop.prepare_first_recovery_words();
    assert!(matches!(shown.why(), Err(Cause::HasAccount)));
    assert!(a.bellhop.is_on());
    a.bellhop.disconnect().unwrap();
    assert!(matches!(create().why(), Err(Cause::OtherWords)));
    assert!(!first_again(&a, &first));
}

/// Your user sees the words, and then joins the account of another device for a while. No account
/// has these words, so the paper is still good, however the other account came and went.
#[test]
fn first_words_that_were_only_shown_outlive_another_account() {
    for (fault, opens_it) in [
        (Fault::None, true),
        (Fault::LostReply, true),
        (Fault::LostReply, false),
    ] {
        let world = World::new();
        let a = world.stranger("a", "notes", Direction::Both);
        let first = first_words(&a.bellhop);
        let pairing = world.owner.start_pairing(&never()).unwrap();
        a.bellhop.join_account(&pairing.code()).unwrap();
        a.bellhop.poll_setup(&never()).unwrap();
        let joiner = pairing.poll(&never()).unwrap().unwrap();
        joiner.confirm(&never()).unwrap();
        a.store.faults.lock().unwrap().push_back(fault);
        assert_eq!(a.bellhop.poll_setup(&never()).is_ok(), fault == Fault::None);
        if opens_it {
            assert_eq!(a.bellhop.wait_setup(&never()).unwrap(), SetupProgress::Done);
        } else {
            a.bellhop.setup_stage().unwrap();
        }
        assert!(a.bellhop.is_on());
        a.bellhop.disconnect().unwrap();
        assert!(first_again(&a, &first));
        let (invite, typed) = (world.server.invite(), answers(&first));
        (a.bellhop)
            .create_account(SERVER, &invite, &typed, &never())
            .unwrap();
        assert!(opens(&world, first.words()));
    }
}

/// On the paper, in the list of what your user wrote here, and on another device.
#[test]
fn each_paper_has_a_code() {
    let world = World::new();
    let (mut a, b) = (world.device("a"), world.device("b"));
    let first = world.words.short_id();
    let codes = |device: &Device| {
        let now = words(device);
        (now.short_id(), now.written, now.written_short_ids())
    };
    assert_eq!(codes(&a), (Some(first.clone()), None, vec![]));
    let typed = RecoveryWords::parse(&world.words.to_text()).unwrap();
    assert_eq!(typed.short_id(), first);

    let lost = tried(&a, Fault::LostRequest).words().short_id();
    let both = vec![first.clone(), lost.clone()];
    a.restart();
    let expected = (
        Some(first.clone()),
        Some(WrittenWords::KeepAll),
        both.clone(),
    );
    assert_eq!(codes(&a), expected);
    let other = replaced(&b).short_id();
    a.sync();
    let expected = (Some(other.clone()), Some(WrittenWords::DiscardAll), both);
    assert_eq!(codes(&a), expected);
    // A window holds it as JSON.
    let now = words(&a);
    let json = serde_json::to_string(&now).unwrap();
    let held: RecoveryWordsStatus = serde_json::from_str(&json).unwrap();
    assert_eq!(held, now);
    a.bellhop.acknowledge_recovery_words(&held).unwrap();
    assert_eq!(codes(&a), (Some(other.clone()), None, vec![]));

    let newest = new_words(&a);
    let code = newest.words().short_id();
    replace(&a, &newest).unwrap();
    let expected = (
        Some(code.clone()),
        Some(WrittenWords::KeepNewest),
        vec![other, code],
    );
    assert_eq!(codes(&a), expected);
    // Only shown, with no paper before it that is unread, and void before anybody sent it.
    read(&b);
    let shown = new_words(&b).words().short_id();
    read(&a);
    replaced(&a);
    b.sync();
    let expected = (Some(WrittenWords::DiscardAll), vec![shown]);
    assert_eq!((codes(&b).1, codes(&b).2), expected);
}

/// The app asks for other words, and not for a sync before.
#[test]
fn an_unsure_paper_asks_the_server_before_it_shows_words() {
    let world = World::new();
    let mut a = world.device("a");
    let new = tried(&a, Fault::LostReply);
    a.restart();
    let before = words(&a);
    assert_eq!(before.written, Some(WrittenWords::KeepAll));
    a.link.faults.lock().unwrap().push_back(Fault::LostRequest);
    let error = a.bellhop.prepare_recovery_words(&never()).unwrap_err();
    assert!(error.can_retry());
    assert_eq!(words(&a), before);
    // The answer is that the paper counts, so your user reads that first.
    assert!(is_unread(&a));
    assert_eq!(paper(&a), Some(WrittenWords::KeepNewest));
    assert!(opens(&world, new.words()));
    // This call is for void words only.
    a.bellhop.acknowledge_void_words(&words(&a)).unwrap();
    assert!(is_unread(&a));
    read(&a);
    // Words that are in no doubt need no server.
    a.link.faults.lock().unwrap().push_back(Fault::LostRequest);
    new_words(&a);
}

/// Your user reads that their paper is void, and has not said yet whether they have the words
/// from the other device.
#[test]
fn void_words_are_read_before_others_are_shown() {
    let world = World::new();
    let (mut a, b) = (world.device("a"), world.device("b"));
    tried(&a, Fault::LostRequest);
    replaced(&b);
    assert!(is_unread(&a));
    let old = words(&a);
    let void = (WordsState::Replaced, Some(WrittenWords::DiscardAll));
    assert_eq!((old.state, old.written), void);
    // The page is old when your user has read it.
    read(&b);
    replaced(&b);
    a.sync();
    a.bellhop.acknowledge_void_words(&old).unwrap();
    let now = words(&a);
    assert_eq!((now.state, now.written), void);
    a.store.refuse();
    assert!(a.bellhop.acknowledge_void_words(&now).is_err());
    assert_eq!(words(&a), now);
    a.bellhop.acknowledge_void_words(&now).unwrap();
    a.restart();
    assert_eq!((words(&a).state, paper(&a)), (WordsState::Replaced, None));
    let newest = replaced(&a);
    assert!(opens(&world, &newest));
}

/// The page says that the paper counts, and is old when your user says yes.
#[test]
fn a_late_yes_does_not_hide_that_the_paper_is_void() {
    let world = World::new();
    let (mut a, b) = (world.device("a"), world.device("b"));
    let new = replaced(&a);
    a.restart();
    let old = words(&a);
    assert_eq!(old.written, Some(WrittenWords::KeepNewest));
    b.sync();
    replaced(&b);
    a.sync();
    a.bellhop.acknowledge_recovery_words(&old).unwrap();
    let now = words(&a);
    assert_eq!(now.written, Some(WrittenWords::DiscardAll));
    // The paper from before it is gone since your user has read that page.
    assert_eq!(now.written_short_ids(), [new.short_id()]);
    assert!(is_unread(&a));
    a.bellhop.acknowledge_void_words(&now).unwrap();
    new_words(&a);
}

/// What an app hands in, and something that happens when Bellhop reads it.
struct Typed(String, Mutex<Option<Hook>>);

impl AsRef<str> for Typed {
    fn as_ref(&self) -> &str {
        if let Some(happens) = self.1.lock().unwrap().take() {
            happens();
        }
        &self.0
    }
}

/// The second click waits, while the first one works, your user reads that, and begins with
/// other words.
#[test]
fn a_second_click_that_comes_late_names_no_paper() {
    let world = World::new();
    let mut a = world.device("a");
    let first = new_words(&a);
    let (bellhop, new) = (a.bellhop.clone(), first.clone());
    let hook: Hook = Box::new(move || {
        bellhop
            .replace_recovery_words(&answers(&new), &never())
            .unwrap();
        let seen = bellhop.recovery_words_status().unwrap();
        bellhop.acknowledge_recovery_words(&seen).unwrap();
        bellhop.prepare_recovery_words(&CancelToken::new()).unwrap();
    });
    let mut typed = answers(&first).map(|word| Typed(word, Mutex::default()));
    typed[0].1 = Mutex::new(Some(hook));
    a.bellhop.replace_recovery_words(&typed, &never()).unwrap();
    assert_eq!(paper(&a), None);
    assert!(opens(&world, first.words()));
    a.restart();
    assert_eq!(paper(&a), None);
}

/// The user turns sync off while Bellhop reads the words. To note them would bring the
/// keychain item back.
#[test]
fn a_yes_that_comes_after_the_end_saves_nothing() {
    let world = World::new();
    let a = world.device("a");
    let new = new_words(&a);
    let bellhop = a.bellhop.clone();
    let hook: Hook = Box::new(move || bellhop.disconnect().unwrap());
    let mut typed = answers(&new).map(|word| Typed(word, Mutex::default()));
    typed[0].1 = Mutex::new(Some(hook));
    let result = a.bellhop.replace_recovery_words(&typed, &never());
    assert!(matches!(result.why(), Err(Cause::Left)));
    assert_eq!(a.store.load().unwrap(), None);
    assert!(!a.bellhop.is_on());
}

/// Nobody has the words of an account that begins after your user has stopped.
#[test]
fn an_account_that_ends_while_its_words_are_read_does_not_begin() {
    let world = World::new();
    let a = world.stranger("a", "notes", Direction::Both);
    let new = first_words(&a.bellhop);
    let bellhop = a.bellhop.clone();
    let hook: Hook = Box::new(move || bellhop.disconnect().unwrap());
    let mut typed = answers(&new).map(|word| Typed(word, Mutex::default()));
    typed[0].1 = Mutex::new(Some(hook));
    let result = (a.bellhop).create_account(SERVER, &world.server.invite(), &typed, &never());
    assert!(matches!(result.why(), Err(Cause::Left)));
    assert!(a.link.sent.lock().unwrap().is_empty());
    assert_eq!(a.store.load().unwrap(), None);
}

/// Each try has an id of its own, and the keychain item would only grow.
#[test]
fn tries_that_cannot_work_any_more_leave_nothing() {
    let world = World::new();
    let mut a = world.device("a");
    let ids: Vec<_> = (0..3)
        .map(|_| {
            let new = tried(&a, Fault::LostRequest);
            a.restart();
            serde_json::to_string(&id(new.words()).unwrap()).unwrap()
        })
        .collect();
    let noted = |a: &Device| {
        let item = String::from_utf8(a.store.load().unwrap().unwrap().to_vec()).unwrap();
        ids.iter().filter(|id| item.contains(*id)).count()
    };
    assert_eq!(noted(&a), 3);
    replaced(&a);
    a.bellhop.acknowledge_recovery_words(&words(&a)).unwrap();
    assert_eq!(noted(&a), 0);
}

#[test]
fn a_lost_answer_is_a_yes_after_the_next_sync() {
    // Another device can have replaced the words before.
    for (restarts, foreign) in [(false, false), (true, false), (false, true), (true, true)] {
        let world = World::new();
        let (mut a, b) = (world.device("a"), world.device("b"));
        let mut old = world.words.clone();
        if foreign {
            old = replaced(&b);
            a.sync();
            assert_eq!(words(&a).state, WordsState::Replaced);
            assert_eq!(words(&a).id(), id(&old));
        }
        let new = tried(&a, Fault::LostReply);
        if restarts {
            a.restart();
        }
        assert_eq!(paper(&a), Some(WrittenWords::KeepAll));
        a.sync();
        let now = words(&a);
        assert_eq!(
            (now.state, now.written),
            (WordsState::Current, Some(WrittenWords::KeepNewest))
        );
        assert!(opens(&world, new.words()) && !opens(&world, &old));
    }
}

#[test]
fn a_lost_answer_that_was_none_goes_on_with_the_same_words() {
    let world = World::new();
    let a = world.device("a");
    let new = tried(&a, Fault::LostRequest);
    a.sync();
    assert_eq!(paper(&a), Some(WrittenWords::KeepAll));
    assert!(is_same(&new, &new_words(&a)));
    replace(&a, &new).unwrap();
    assert_eq!(paper(&a), Some(WrittenWords::KeepNewest));
    assert!(opens(&world, new.words()));
}

/// `KeepAll` does not say why, also not together with the state.
#[test]
fn a_lost_answer_and_a_removal_look_the_same() {
    let exposed = (WordsState::Exposed, Some(WrittenWords::KeepAll));
    for removes_first in [true, false] {
        let world = World::new();
        let (a, b, _c) = (world.device("a"), world.device("b"), world.device("c"));
        a.sync();
        let new = if removes_first {
            remove(&a, "c");
            tried(&a, Fault::LostRequest)
        } else {
            let new = tried(&a, Fault::LostReply);
            b.sync();
            remove(&b, "c");
            new
        };
        a.sync();
        let now = words(&a);
        assert_eq!((now.state, now.written), exposed, "{removes_first}");
        // Only the words in use differ.
        assert_eq!(now.id() == id(new.words()), !removes_first);
    }
}

/// A sync that brings the old words proves nothing.
#[test]
fn a_request_that_comes_late_voids_no_paper() {
    let world = World::new();
    let a = world.device("a");
    let new = tried(&a, Fault::Late);
    a.sync();
    assert_eq!(paper(&a), Some(WrittenWords::KeepAll));
    a.link.deliver_late();
    a.sync();
    assert_eq!(paper(&a), Some(WrittenWords::KeepNewest));
    assert!(opens(&world, new.words()));
}

#[test]
fn words_are_void_when_another_device_was_first() {
    let world = World::new();
    let (mut a, b) = (world.device("a"), world.device("b"));
    let new = tried(&a, Fault::LostRequest);
    let first = replaced(&b);
    a.sync();
    let now = words(&a);
    let expected = (WordsState::Replaced, Some(WrittenWords::DiscardAll));
    assert_eq!((now.state, now.written), expected);
    assert_eq!(now.id(), id(&first));
    assert!(matches!(
        replace(&a, &new).why(),
        Err(Cause::Outdated(Seen::Words))
    ));
    // The words in use are from the other device, so no paper from here is the newest one.
    assert_eq!(paper(&a), Some(WrittenWords::DiscardAll));

    // The page is old when your user says yes. After a restart, only the keychain item knows
    // of the paper.
    read(&b);
    let second = replaced(&b);
    a.sync();
    a.bellhop.acknowledge_recovery_words(&now).unwrap();
    a.restart();
    let now = words(&a);
    assert_eq!((now.state, now.written), expected);
    assert_eq!(now.id(), id(&second));
    a.bellhop.acknowledge_recovery_words(&now).unwrap();
    let now = words(&a);
    assert_eq!((now.state, now.written), (WordsState::Current, None));
}

/// The other device is faster while the request is on its way.
#[test]
fn a_try_never_replaces_words_that_came_after_it() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    let new = new_words(&a);
    let (other, link) = (b.bellhop.clone(), a.link.clone());
    let (tell, told) = mpsc::channel();
    *link.before_write.lock().unwrap() = Some(Box::new(move || {
        let new = other.prepare_recovery_words(&CancelToken::new()).unwrap();
        other
            .replace_recovery_words(&answers(&new), &never())
            .unwrap();
        tell.send(new).unwrap();
    }));
    assert!(matches!(
        replace(&a, &new).why(),
        Err(Cause::Outdated(Seen::Words))
    ));
    assert_eq!(paper(&a), Some(WrittenWords::DiscardAll));
    assert!(opens(&world, told.recv().unwrap().words()));
}

#[test]
fn after_a_restart_nobody_calls_them_void_before_a_sync() {
    let world = World::new();
    let mut a = world.device("a");
    let first = tried(&a, Fault::Late);
    a.restart();
    // The server does not have the second paper yet when your user writes a third one. When the
    // device cannot note that, it shows nothing.
    a.store.refuse();
    assert!(matches!(
        a.bellhop.prepare_recovery_words(&CancelToken::new()).why(),
        Err(Cause::SecretStore(_))
    ));
    let second = new_words(&a);
    assert!(!is_same(&first, &second));
    a.link.deliver_late();
    a.sync();
    assert_eq!(words(&a).id(), id(first.words()));
    assert_eq!(
        paper(&a),
        Some(WrittenWords::KeepAll),
        "the third paper is the newest"
    );

    // A late yes to the second paper leaves the third one as it is.
    a.bellhop.acknowledge_recovery_words(&words(&a)).unwrap();
    assert_eq!(paper(&a), Some(WrittenWords::KeepAll));
    assert!(is_same(&second, &new_words(&a)));
    replace(&a, &second).unwrap();
    assert_eq!(paper(&a), Some(WrittenWords::KeepNewest));
    assert!(opens(&world, second.words()) && !opens(&world, first.words()));
}

#[test]
fn a_try_that_never_arrived_begins_again_after_a_restart() {
    let world = World::new();
    let mut a = world.device("a");
    let first = tried(&a, Fault::LostRequest);
    a.restart();
    assert!(matches!(replace(&a, &first).why(), Err(Cause::OtherWords)));
    let second = replaced(&a);
    assert_eq!(paper(&a), Some(WrittenWords::KeepNewest));
    assert!(opens(&world, &second) && !opens(&world, first.words()));
}

/// The device that is gone could know them.
#[test]
fn a_removal_after_a_lost_answer_needs_other_words() {
    let world = World::new();
    let (a, b, _c) = (world.device("a"), world.device("b"), world.device("c"));
    let first = tried(&a, Fault::LostReply);
    b.sync();
    remove(&b, "c");
    a.sync();
    let now = words(&a);
    assert_eq!(
        (now.state, now.written),
        (WordsState::Exposed, Some(WrittenWords::KeepAll))
    );
    assert!(matches!(
        replace(&a, &first).why(),
        Err(Cause::Outdated(Seen::Words))
    ));
    let second = replaced(&a);
    let now = words(&a);
    assert_eq!(
        (now.state, now.written),
        (WordsState::Current, Some(WrittenWords::KeepNewest))
    );
    assert!(opens(&world, &second) && !opens(&world, first.words()));
}

/// The same in one call, which hears of the removal only with its second try.
#[test]
fn words_that_a_removed_device_could_know_are_no_yes() {
    let world = World::new();
    let (a, b, _c) = (world.device("a"), world.device("b"), world.device("c"));
    let new = tried(&a, Fault::LostReply);
    b.sync();
    remove(&b, "c");
    assert!(matches!(
        replace(&a, &new).why(),
        Err(Cause::Outdated(Seen::Words))
    ));
    assert_eq!(words(&a).state, WordsState::Exposed);
}

#[test]
fn void_words_and_a_removal_are_both_said() {
    let world = World::new();
    let (a, b, _c) = (world.device("a"), world.device("b"), world.device("c"));
    tried(&a, Fault::LostRequest);
    replaced(&b);
    remove(&b, "c");
    a.sync();
    let now = words(&a);
    assert_eq!(
        (now.state, now.written),
        (WordsState::Exposed, Some(WrittenWords::DiscardAll))
    );
}

/// A stolen device takes them out of the list. They do not come back with a second click.
#[test]
fn words_that_the_list_lost_are_not_used_again() {
    let world = World::new();
    let a = world.device("a");
    let new = new_words(&a);
    replace(&a, &new).unwrap();
    let mut bundle = a.bundle();
    bundle.members.retain(|member| member.recovery.is_none());
    bundle.keys.account_keys.insert(9, Secret::random());
    let me = bundle.members.iter().find(|m| m.name == "a").unwrap();
    let sealed = bundle.seal(me).unwrap();
    *a.link.bundle.lock().unwrap() = Some(Bundle {
        key_epoch: 9,
        sealed,
    });
    drop(a.try_sync(&never()));
    let now = words(&a);
    assert_eq!(
        (now.state, now.written),
        (WordsState::Missing, Some(WrittenWords::KeepAll))
    );
    assert!(matches!(
        replace(&a, &new).why(),
        Err(Cause::Outdated(Seen::Words))
    ));
    assert!(!is_same(&new_words(&a), &new));
}

/// Wherever it stops, a paper that counts opens the account, and the user goes on.
#[test]
fn a_paper_counts_after_every_stop() {
    let requests = [Fault::LostRequest, Fault::LostReply, Fault::Late].into_iter();
    let requests = requests.flat_map(|fault| (0..3).map(move |at| (Some(at), None, fault)));
    let saves = [Fault::LostRequest, Fault::LostReply].into_iter();
    let saves = saves.flat_map(|fault| (0..3).map(move |at| (None, Some(at), fault)));
    for (request, save, fault) in requests.chain(saves) {
        for restarts in [false, true] {
            let stop = format!("{fault:?} {request:?} {save:?} {restarts}");
            let world = World::new();
            let mut a = world.device("a");
            let new = new_words(&a);
            for (at, faults) in [(request, &a.link.faults), (save, &a.store.faults)] {
                if let Some(at) = at {
                    let faults = &mut faults.lock().unwrap();
                    faults.extend(std::iter::repeat_n(Fault::None, at).chain([fault]));
                }
            }
            assert!(replace(&a, &new).is_err(), "{stop}");
            if restarts {
                a.restart();
            }
            let is_true = |a: &Device| {
                let (old, new) = (opens(&world, &world.words), opens(&world, new.words()));
                assert!(old != new, "{stop}");
                match paper(a) {
                    Some(WrittenWords::KeepNewest) => assert!(new, "{stop}"),
                    Some(WrittenWords::DiscardAll) => panic!("{stop}"),
                    Some(WrittenWords::KeepAll) => {}
                    None => assert!(old, "{stop}"),
                }
            };
            is_true(&a);
            a.link.deliver_late();
            a.sync();
            is_true(&a);
            if paper(&a) == Some(WrittenWords::KeepNewest) {
                assert!(is_unread(&a), "{stop}");
                read(&a);
            }
            let newest = new_words(&a);
            replace(&a, &newest).unwrap();
            assert_eq!(paper(&a), Some(WrittenWords::KeepNewest), "{stop}");
            assert!(opens(&world, newest.words()), "{stop}");

            // The keychain has done it, or not, and says no.
            a.store.faults.lock().unwrap().push_back(fault);
            let known = words(&a);
            assert!(a.bellhop.acknowledge_recovery_words(&known).is_err());
            assert_eq!(paper(&a), Some(WrittenWords::KeepNewest));
            a.bellhop.acknowledge_recovery_words(&known).unwrap();
            a.restart();
            assert_eq!(paper(&a), None);
        }
    }
}

#[test]
fn words_are_never_in_a_file() {
    let world = World::new();
    let a = world.device("a");
    let new = tried(&a, Fault::LostReply);
    a.sync();
    let state = state_file(&a.config);
    let folder = std::fs::read_dir(state.parent().unwrap()).unwrap();
    let files = folder.map(|file| std::fs::read(file.unwrap().path()).unwrap());
    let kept = files.chain([a.store.load().unwrap().unwrap()]);
    let text = new.words().to_text();
    let start = text.split_inclusive(' ').take(2).collect::<String>();
    let new = common::protocol(new.words());
    let secrets = [new.seed(), new.proof()];
    let secrets = secrets.map(|secret| serde_json::to_string(&secret).unwrap());
    // Every device has the proof, to seal for the words.
    for (at, bytes) in kept.enumerate() {
        for secret in [&start, &secrets[0]] {
            let secret = secret.trim_matches('"').as_bytes();
            assert!(!bytes.windows(secret.len()).any(|it| it == secret), "{at}");
        }
    }
}

#[test]
fn words_answer_during_a_sync() {
    let world = World::new();
    let a = world.device("a");
    let (bellhop, (tell, told)) = (a.bellhop.clone(), mpsc::channel());
    *a.link.before_state.lock().unwrap() = Some(Box::new(move || {
        std::thread::spawn(move || tell.send(bellhop.recovery_words_status().unwrap().state));
        let state = told.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(state, WordsState::Current);
    }));
    a.sync();
}

#[test]
fn words_end_with_the_account() {
    let world = World::new();
    let a = world.device("a");
    let (new, seen) = (new_words(&a), words(&a));
    a.leave();
    for result in [
        a.bellhop.recovery_words_status().map(drop),
        a.bellhop
            .prepare_recovery_words(&CancelToken::new())
            .map(drop),
        a.bellhop.acknowledge_recovery_words(&seen),
        replace(&a, &new),
    ] {
        assert!(matches!(result.why(), Err(Cause::Left)));
    }
    let words = first_words(&a.bellhop);
    a.bellhop
        .create_account(
            SERVER,
            &world.server.invite(),
            &answers(&words),
            &CancelToken::new(),
        )
        .unwrap();
    assert!(matches!(replace(&a, &new).why(), Err(Cause::OtherWords)));
    assert!(!is_same(&new_words(&a), &new));
}

/// The user was told to write them down, and nothing was ever sent. Another device then
/// replaces the ones in use.
#[test]
fn words_that_were_only_shown_can_be_void_too() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    let new = new_words(&a);
    assert_eq!(paper(&a), None);
    replaced(&b);
    a.sync();
    assert_eq!(paper(&a), Some(WrittenWords::DiscardAll));
    assert_eq!(a.bellhop.status().recovery_words, Some(words(&a)));
    assert!(is_unread(&a));
    a.bellhop.acknowledge_void_words(&words(&a)).unwrap();
    assert_eq!(a.bellhop.status().recovery_words, Some(words(&a)));
    assert_eq!((words(&a).state, paper(&a)), (WordsState::Replaced, None));
    assert!(!is_same(&new_words(&a), &new));
    assert_eq!(paper(&a), None);

    read(&b);
    replaced(&b);
    a.sync();
    let seen = words(&a);
    assert_eq!(seen.written, Some(WrittenWords::DiscardAll));
    a.bellhop.acknowledge_recovery_words(&seen).unwrap();
    assert_eq!((words(&a).state, paper(&a)), (WordsState::Current, None));
}

/// Else your user could not tell which paper to destroy. Here only 16 of all 4096 codes are left.
#[test]
fn new_words_never_have_the_code_of_a_paper_that_is_known() {
    let (seen, code) = after_papers_with_codes(0x10);
    assert!(!seen.written_short_ids().contains(&code), "{code}");
    assert!(code.starts_with("22"), "{code}");
}

/// Nobody has so many papers, and a call that never returns helps nobody.
#[test]
fn new_words_come_also_when_each_code_is_taken() {
    let (seen, code) = after_papers_with_codes(0);
    assert!(seen.written_short_ids().contains(&code), "{code}");
}

/// What a device knows that has two papers with each code from this one on, and the code of its next
/// words.
fn after_papers_with_codes(first: u16) -> (RecoveryWordsStatus, String) {
    let world = World::new();
    let mut a = world.device("a");
    tried(&a, Fault::LostRequest);
    let item = a.store.load().unwrap().unwrap();
    let mut item: serde_json::Value = serde_json::from_slice(&item).unwrap();
    let papers = item["stage"]["on"]["access"]["papers"]
        .as_array_mut()
        .unwrap();
    // The code is the first three hex digits. Any of these papers can still count.
    let others = (first..=0xfff).chain(first..=0xfff).enumerate();
    let others = others.map(|(index, code)| {
        let mut id = [u8::from(index > 0xfff - usize::from(first)); 16];
        id[..2].copy_from_slice(&(code << 4).to_be_bytes());
        serde_json::to_value(DeviceId(id)).unwrap()
    });
    papers.splice(1..1, others);
    a.store.save(&serde_json::to_vec(&item).unwrap()).unwrap();
    a.restart();

    let seen = words(&a);
    assert_eq!(seen.written, Some(WrittenWords::KeepAll));
    let code = new_words(&a).words().short_id();
    (seen, code)
}

/// An older version of the app drops the list, and a newer one can add something.
#[test]
fn an_item_from_another_version_is_read() {
    let world = World::new();
    let mut a = world.device("a");
    tried(&a, Fault::LostReply);
    let item = a.store.load().unwrap().unwrap();
    let mut item: serde_json::Value = serde_json::from_slice(&item).unwrap();
    let access = item["stage"]["on"]["access"].as_object_mut().unwrap();
    assert!(access.remove("papers").is_some());
    access.insert("new_here".into(), 1.into());
    a.store.save(&serde_json::to_vec(&item).unwrap()).unwrap();
    a.restart();
    assert_eq!(paper(&a), None);
    a.sync();
    assert_eq!(words(&a).state, WordsState::Current);
}
