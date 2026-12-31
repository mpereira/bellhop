//! Every scenario. `docs/testing.md` says which kind of test proves what: here
//! is only what needs real processes, a real network and a real database.

mod accounts;
mod crashes;
mod files;
mod limits;
mod readme;
mod restores;
mod server;

use crate::world::World;

pub struct Scenario {
    /// The file and the function.
    pub name: &'static str,
    /// What must hold, for the report.
    pub proves: &'static str,
    pub run: fn(&World),
}

macro_rules! scenarios {
    ($($file:ident::$function:ident: $proves:literal,)*) => {
        &[$(Scenario {
            name: concat!(stringify!($file), "::", stringify!($function)),
            proves: $proves,
            run: $file::$function,
        }),*]
    };
}

pub const ALL: &[Scenario] = scenarios! {
    accounts::two_devices_share_records:
        "An invite makes an account, a second device pairs, and files go both ways",
    accounts::a_conflict_keeps_both_sides:
        "Two edits of one file end as two files on both devices",
    accounts::a_deletion_reaches_a_device_that_was_away:
        "A deleted file goes away on a device that comes back later, and nothing else does",
    accounts::a_removed_device_is_refused:
        "It cannot sync again, not even after a restart, and all rows get the new key",
    accounts::the_words_open_the_account_when_all_devices_are_gone:
        "A new device gets every file back from the recovery words alone",
    accounts::new_words_take_the_place_of_the_old_ones:
        "New words after a removal: the old ones are refused, and the new ones open the account, also after a restore",
    accounts::nothing_readable_leaves_the_device:
        "The database and the server's log hold no name, no content, no words and no token",
    crashes::a_device_dies_while_it_applies_changes:
        "Killed again and again, it ends with every file once",
    crashes::a_device_dies_before_it_hears_the_answer:
        "The server took the batch, and the next sync does not send it again",
    crashes::the_server_dies_in_the_middle_of_a_write:
        "The database keeps nothing of the write, and the next sync makes it once",
    crashes::a_server_that_is_stopped_finishes_its_answer:
        "A write that has begun is answered before the server ends",
    files::an_image_goes_to_another_device:
        "Its bytes go through the store, and neither the server nor the store sees its name or its content",
    files::a_killed_upload_goes_on:
        "The next sync sends only the parts that the store does not have",
    files::an_image_outlives_a_restore:
        "The backup is from before the upload. The device gives the image back, and a new one gets it",
    files::a_server_without_files_still_syncs_the_rest:
        "The image waits on the device with an error, until the server has a store",
    server::it_starts_only_after_migrate:
        "A new database without tables is an error that names the command",
    server::it_survives_a_database_that_goes_away:
        "It says that it is not healthy, answers with an error, and goes on by itself",
    server::an_update_changes_the_tables_under_old_accounts:
        "The server names `migrate` until it has run. Then the old devices go on, and send nothing again",
    restores::a_restore_loses_no_edit:
        "A dump, `restored` and `serve`: the devices put back what the dump did not have",
    restores::a_restore_that_the_server_notices_loses_no_edit:
        "The same, when somebody forgets `restored`. The next start does its work",
    restores::a_restore_that_nobody_notices_loses_no_edit:
        "The same, when the server was killed right after the dump",
    restores::unnoticed_restores_in_a_row_come_to_rest:
        "The devices ended a conflict differently, and none uploads for ever",
    restores::a_device_removed_after_the_backup_stays_out:
        "The removal log keeps it out, although the dump knows it",
    restores::a_restore_without_the_removal_log_leaves_only_the_words:
        "The steps of the guide: every device is out, and the words open the account",
    limits::a_record_without_room_is_named_and_the_others_sync:
        "A file that is too large, or one too many, is in the report until there is room",
    limits::an_account_has_no_room_for_another_device:
        "The pairing fails on both sides with a reason, and the old device goes on",
    limits::too_many_requests_only_slow_a_device_down:
        "It is told to wait, and each later try gets further",
    readme::its_commands_print_what_it_shows:
        "Every command under \"Run a server\", with the output that stands below it",
};

/// What cannot be tested yet, and what it waits for.
pub const WAITING: &[(&str, &str)] = &[(
    "An update from the last release, with its server and its devices",
    "Two releases with the same format and protocol",
)];
