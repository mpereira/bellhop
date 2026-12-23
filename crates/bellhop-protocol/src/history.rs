//! What a version of a record has seen.
//!
//! Within one generation the server orders the versions of a record, so a
//! growing revision is enough to tell an old one from a new one. A restore
//! starts a second order from an earlier point, and the revisions of the two
//! say nothing about each other. A version therefore names, for each
//! generation that its author's copy went through, the newest revision in it.

use serde::{Deserialize, Serialize};

use crate::ids::Generation;

/// Ends with the generation and the revision of the version itself, which
/// together name one accepted version. The entries before it are what else its
/// author, or the device that holds it, has seen.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct History(pub Vec<(Generation, u64)>);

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
        let Some((generation, revision)) = other.0.last() else {
            return true;
        };
        self.0
            .iter()
            .any(|(seen, newest)| seen == generation && newest >= revision)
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

    /// The history of an edit made in `generation` on top of this one.
    #[must_use]
    pub fn edited(&self, generation: Generation) -> Self {
        let revision = self.0.iter().map(|entry| entry.1).max().unwrap_or(0) + 1;
        let mut next: Vec<_> = self
            .0
            .iter()
            .copied()
            .filter(|entry| entry.0 != generation)
            .collect();
        next.push((generation, revision));
        Self(next)
    }

    /// Adds what `other` has seen. The version stays the one it was.
    #[must_use]
    pub fn joined(&self, other: &Self) -> Self {
        if self.0.is_empty() {
            return other.clone();
        }
        let mut joined = self.clone();
        for (generation, revision) in &other.0 {
            match joined.0.iter_mut().find(|entry| entry.0 == *generation) {
                Some(entry) => entry.1 = entry.1.max(*revision),
                None => joined.0.insert(0, (*generation, *revision)),
            }
        }
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G0: Generation = Generation([0; 16]);
    const G1: Generation = Generation([1; 16]);

    #[test]
    fn versions_of_one_generation_are_ordered() {
        let first = History::default().edited(G0);
        let second = first.edited(G0);
        assert_eq!(second.0, [(G0, 2)]);
        assert_eq!(History::relation(&first, &second), Relation::Newer);
        assert_eq!(History::relation(&second, &first), Relation::Older);
    }

    #[test]
    fn a_higher_revision_after_a_restore_does_not_mean_newer() {
        let kept = History(vec![(G0, 5)]);
        let restored = History(vec![(G0, 3)]);
        let edited = restored.edited(G1).edited(G1).edited(G1);
        assert_eq!(edited.0, [(G0, 3), (G1, 6)]);
        assert_eq!(History::relation(&kept, &edited), Relation::Apart);

        let after_a_repair = kept.edited(G1).edited(G1);
        assert_eq!(History::relation(&kept, &after_a_repair), Relation::Newer);
    }

    #[test]
    fn a_settled_conflict_stays_settled() {
        let lost = History(vec![(G0, 5)]);
        let taken = History(vec![(G0, 3), (G1, 4)]);
        let held = taken.joined(&lost);
        assert_eq!(held.0, [(G0, 5), (G1, 4)]);
        assert_eq!(History::relation(&held, &taken.edited(G1)), Relation::Newer);
        assert_eq!(History::default().joined(&held), held);
    }

    #[test]
    fn a_merge_has_seen_both_sides() {
        let kept = History(vec![(G0, 5)]);
        let edited = History(vec![(G0, 3), (G1, 4)]);
        let merged = edited.joined(&kept).edited(G1);
        assert_eq!(History::relation(&kept, &merged), Relation::Newer);
        assert_eq!(History::relation(&edited, &merged), Relation::Newer);
    }
}
