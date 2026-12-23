//! What a version of a record has seen.
//!
//! The server's order cannot tell an old version from a new one. After a restore
//! it gives out the same numbers again, and a server that lies can keep two
//! orders at once. So each author counts its own versions, and a version names
//! the newest one that it has seen of each author.

use serde::{Deserialize, Serialize};

use crate::ids::Author;

/// Ends with the author and the revision of the version itself, which together
/// name one version. The entries before it are what else its author, or the
/// device that holds it, has seen.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct History(pub Vec<(Author, u64)>);

/// How a version that the server holds relates to one that this device holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    /// The server's version was made by someone who had seen ours.
    Newer,
    /// Ours was made by someone who had seen the server's.
    Older,
    /// Neither author had seen the other's version.
    Apart,
}

impl History {
    /// Asks for the other version itself and not for all that it has seen. A
    /// device that has dealt with a conflict adds the losing side to the
    /// history of the version it holds. An edit of that version by someone who
    /// never saw the losing side is still a plain edit, and to call it apart
    /// would deal with the same conflict twice.
    fn sees(&self, other: &Self) -> bool {
        let Some((author, revision)) = other.0.last() else {
            return true;
        };
        self.0
            .iter()
            .any(|(seen, newest)| seen == author && newest >= revision)
    }

    /// Compares two versions with different write ids.
    #[must_use]
    pub fn relation(ours: &Self, theirs: &Self) -> Relation {
        match (theirs.sees(ours), ours.sees(theirs)) {
            (true, false) => Relation::Newer,
            (false, true) => Relation::Older,
            _ => Relation::Apart,
        }
    }

    /// The history of an edit on top of this one. An author never gives a record
    /// the same revision twice, and each is higher than the one before.
    #[must_use]
    pub fn edited(&self, author: Author, revision: u64) -> Self {
        let mut next: Vec<_> = self
            .0
            .iter()
            .copied()
            .filter(|entry| entry.0 != author)
            .collect();
        next.push((author, revision));
        Self(next)
    }

    /// Adds what `other` has seen. The version stays the one it was.
    #[must_use]
    pub fn joined(&self, other: &Self) -> Self {
        if self.0.is_empty() {
            return other.clone();
        }
        let mut joined = self.clone();
        for (author, revision) in &other.0 {
            match joined.0.iter_mut().find(|entry| entry.0 == *author) {
                Some(entry) => entry.1 = entry.1.max(*revision),
                None => joined.0.insert(0, (*author, *revision)),
            }
        }
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Author = Author([0; 16]);
    const B: Author = Author([1; 16]);

    #[test]
    fn versions_that_saw_each_other_are_ordered() {
        let first = History::default().edited(A, 1);
        let second = first.edited(A, 4);
        assert_eq!(second.0, [(A, 4)]);
        for next in [second.clone(), second.edited(B, 1)] {
            assert_eq!(History::relation(&first, &next), Relation::Newer);
            assert_eq!(History::relation(&next, &first), Relation::Older);
        }
    }

    #[test]
    fn a_higher_revision_of_another_author_does_not_mean_newer() {
        let common = History(vec![(A, 3)]);
        let kept = common.edited(A, 4);
        let other = common.edited(B, 7).edited(B, 8);
        assert_eq!(other.0, [(A, 3), (B, 8)]);
        assert_eq!(History::relation(&kept, &other), Relation::Apart);
    }

    #[test]
    fn a_settled_conflict_stays_settled() {
        let lost = History(vec![(A, 5)]);
        let taken = History(vec![(A, 3), (B, 4)]);
        let held = taken.joined(&lost);
        assert_eq!(held.0, [(A, 5), (B, 4)]);
        assert_eq!(
            History::relation(&held, &taken.edited(B, 5)),
            Relation::Newer
        );
        assert_eq!(History::default().joined(&held), held);
    }

    #[test]
    fn a_merge_has_seen_both_sides() {
        let kept = History(vec![(A, 5)]);
        let edited = History(vec![(A, 3), (B, 4)]);
        let merged = edited.joined(&kept).edited(B, 5);
        assert_eq!(History::relation(&kept, &merged), Relation::Newer);
        assert_eq!(History::relation(&edited, &merged), Relation::Newer);
    }
}
