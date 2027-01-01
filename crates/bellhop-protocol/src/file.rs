//! How a file is encrypted, and the record that holds its key.
//!
//! A file never changes. New bytes are a new file, with another id and key.

use std::collections::HashMap;

use aead_stream::{NewStream, StreamBE32, StreamPrimitive};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::Payload;
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use sha2::{Digest, Sha256};

use crate::envelope::{Reader, length};
use crate::ids::{AccountId, FileId, PartHash, random};
use crate::keys::{ContentHash, Secret};

/// Each part but the last one holds this much of the file.
pub const PART: usize = 4 * 1024 * 1024;
const TAG: usize = 16;
/// The first byte of every file record.
const LAYOUT: u8 = 1;

/// The size of a file with the zeros at its end. The server learns no other.
///
/// Every one is padded: [`Padded::of`] rounds up, and another number in JSON is an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Padded(u64);

impl Padded {
    /// Rounds up as in Padmé, which adds at most 12%, and at least to 4096.
    #[must_use]
    pub fn of(size: u64) -> Self {
        let size = size.max(4096);
        let digits = size.ilog2();
        let zeros = (1 << (digits - digits.ilog2() - 1)) - 1;
        Self(size.saturating_add(zeros) & !zeros)
    }

    /// The number of bytes, such as for a limit. [`Padded::of`] gives the same one for it.
    #[must_use]
    pub fn bytes(self) -> u64 {
        self.0
    }

    /// How many parts it has, or nothing when it has more than a file may.
    #[must_use]
    pub fn parts(self) -> Option<u32> {
        self.0.div_ceil(PART as u64).try_into().ok()
    }

    /// The bytes of one encrypted part, or nothing when there is no such part.
    #[must_use]
    pub fn sealed(self, index: u32) -> Option<usize> {
        let rest = self.0.checked_sub(u64::from(index) * PART as u64)?;
        (rest > 0).then(|| within(rest) + TAG)
    }

    /// The parts that are not among these, or are there with another size.
    #[must_use]
    pub fn missing(self, there: &HashMap<u32, u64>) -> Vec<u32> {
        let size = |index| self.sealed(index).map(|size| size as u64);
        (0..self.parts().unwrap_or(u32::MAX))
            .filter(|index| there.get(index).copied() != size(*index))
            .collect()
    }

    /// Whether these are all parts. A false size can have too many to go through, so
    /// their number comes first.
    #[must_use]
    pub fn is_whole(self, there: &HashMap<u32, u64>) -> bool {
        let is_all = |parts: u32| there.len() == parts as usize;
        self.parts().is_some_and(is_all) && self.missing(there).is_empty()
    }
}

impl<'de> Deserialize<'de> for Padded {
    /// Refuses a size that no device makes, because it says more than it should.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let size = u64::deserialize(deserializer)?;
        let padded = Self::of(size);
        if padded.0 == size {
            Ok(padded)
        } else {
            Err(D::Error::custom("not a padded size"))
        }
    }
}

/// How many of the bytes that are left go into one part.
fn within(rest: u64) -> usize {
    usize::try_from(rest).map_or(PART, |rest| rest.min(PART))
}

/// What encrypts one file and no other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileKey {
    /// The name of the file at the server. A row names the same one.
    pub id: FileId,
    /// The key that encrypts every part.
    pub key: Secret,
    /// The start of every nonce. The number of the part and a mark for the last
    /// one come after it.
    pub prefix: [u8; 19],
}

impl FileKey {
    /// A new id and a new key. Each upload of new bytes needs one.
    #[must_use]
    pub fn random() -> Self {
        Self {
            id: FileId::random(),
            key: Secret::random(),
            prefix: random(),
        }
    }

    fn stream(&self) -> StreamBE32<XChaCha20Poly1305> {
        StreamBE32::new(&self.key.0.into(), &self.prefix.into())
    }

    fn data(&self, account: AccountId) -> Vec<u8> {
        [label!("file\0").as_bytes(), &account.0, &self.id.0].concat()
    }

    /// Encrypts one part, with zeros after the content. Returns nothing when
    /// the file has no such part, or one that is shorter than the content.
    ///
    /// Two contents of one part under one key would give both away. So a part
    /// may leave the device only when its hash is the one in the file's record.
    #[must_use]
    pub fn seal(
        &self,
        account: AccountId,
        size: Padded,
        index: u32,
        content: &[u8],
    ) -> Option<Vec<u8>> {
        let room = size.sealed(index)? - TAG;
        if content.len() > room {
            return None;
        }
        let mut plain = Vec::with_capacity(room + TAG);
        plain.extend(content);
        plain.resize(room, 0);
        let last = size.parts()? == index + 1;
        let data = self.data(account);
        let sealed = (self.stream()).encrypt_in_place(index, last, &data, &mut plain);
        sealed.ok().map(|()| plain)
    }

    fn open(&self, account: AccountId, index: u32, last: bool, sealed: &[u8]) -> Option<Vec<u8>> {
        let message = Payload {
            msg: sealed,
            aad: &self.data(account),
        };
        self.stream().decrypt(index, last, message).ok()
    }
}

/// What a device needs to read one file: the body of a record of its own kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRecord {
    /// The id and the key of the file.
    pub file: FileKey,
    /// Without the zeros.
    pub size: u64,
    /// SHA-256 of the whole file, without the zeros at its end.
    pub content: ContentHash,
    /// Of each encrypted part. A removed device has the key and could make other
    /// parts, but not with these.
    pub parts: Vec<PartHash>,
}

impl FileRecord {
    /// The bytes of the record, as the format lays them out.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![LAYOUT];
        out.extend(self.file.id.0);
        out.extend(self.file.key.0);
        out.extend(self.file.prefix);
        out.extend(self.size.to_be_bytes());
        out.extend(self.content.0);
        out.extend(length(self.parts.len()));
        out.extend(self.parts.iter().flat_map(|hash| hash.0));
        out
    }

    /// Reads a record, or returns nothing when it does not follow the format.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut rest = Reader(bytes);
        if rest.array()? != [LAYOUT] {
            return None;
        }
        let file = FileKey {
            id: FileId(rest.array()?),
            key: Secret(rest.array()?),
            prefix: rest.array()?,
        };
        let size = u64::from_be_bytes(rest.array()?);
        let content = ContentHash(rest.array()?);
        let count = u32::from_be_bytes(rest.array()?);
        if Padded::of(size).parts() != Some(count) {
            return None;
        }
        // Not made larger than what is there, whatever the count says.
        let parts = (0..count).map(|_| rest.array().map(PartHash));
        let parts = parts.collect::<Option<_>>()?;
        // One file has one record, so nothing may follow.
        rest.0.is_empty().then_some(Self {
            file,
            size,
            content,
            parts,
        })
    }

    /// Checks and decrypts one part, and cuts off the zeros. Returns nothing
    /// when these are not the bytes that the record means.
    #[must_use]
    pub fn open_part(&self, account: AccountId, index: u32, sealed: &[u8]) -> Option<Vec<u8>> {
        let at = usize::try_from(index).ok()?;
        let size = Padded::of(self.size).sealed(index)?;
        if sealed.len() != size || PartHash::of(sealed) != *self.parts.get(at)? {
            return None;
        }
        let last = at + 1 == self.parts.len();
        let mut plain = self.file.open(account, index, last, sealed)?;
        let start = u64::from(index) * PART as u64;
        let zeros = plain.split_off(plain.len().min(within(self.size.saturating_sub(start))));
        zeros.iter().all(|byte| *byte == 0).then_some(plain)
    }
}

impl PartHash {
    /// The hash of one encrypted part.
    #[must_use]
    pub fn of(sealed: &[u8]) -> Self {
        Self(Sha256::digest(sealed).into())
    }

    /// What an upload of the part sends along. The signature of its link covers
    /// them, so the link works for these bytes, once, and for nothing else.
    #[must_use]
    pub fn headers(&self, bytes: usize) -> [(&'static str, String); 3] {
        [
            ("content-length", bytes.to_string()),
            ("if-none-match", "*".into()),
            ("x-amz-checksum-sha256", STANDARD.encode(self.0)),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCOUNT: AccountId = AccountId([1; 16]);

    /// A file of two parts and some zeros, with its encrypted parts.
    fn sample() -> (FileRecord, Vec<Vec<u8>>, Vec<u8>) {
        let content: Vec<u8> = (0..PART + 5000).map(|at| (at % 251) as u8).collect();
        let size = Padded::of(content.len() as u64);
        let file = FileKey::random();
        let seal = |(index, part): (usize, &[u8])| {
            let index = u32::try_from(index).unwrap();
            file.seal(ACCOUNT, size, index, part).unwrap()
        };
        let sealed: Vec<_> = content.chunks(PART).enumerate().map(seal).collect();
        let record = FileRecord {
            size: content.len() as u64,
            content: ContentHash::of(&content),
            parts: sealed.iter().map(|part| PartHash::of(part)).collect(),
            file,
        };
        (record, sealed, content)
    }

    #[test]
    fn a_file_comes_back_and_its_size_is_padded() {
        let (record, sealed, content) = sample();
        assert_eq!(FileRecord::decode(&record.encode()).as_ref(), Some(&record));
        let open = |(index, part): (u32, &Vec<u8>)| record.open_part(ACCOUNT, index, part);
        let opened: Option<Vec<_>> = (0..).zip(&sealed).map(open).collect();
        assert_eq!(opened.unwrap().concat(), content);
        let size = Padded::of(record.size);
        assert_eq!(size.0, PART as u64 + 131_072);
        let sizes: Vec<_> = (0..3).map(|index| size.sealed(index)).collect();
        let whole = sealed.iter().map(|part| Some(part.len()));
        assert_eq!(sizes, whole.chain([None]).collect::<Vec<_>>());
    }

    /// Without looking at the hashes, because the cipher has to hold alone when
    /// somebody finds no fault with them.
    #[test]
    fn a_part_opens_only_in_its_own_place() {
        let (record, sealed, _) = sample();
        let file = &record.file;
        assert!(file.open(ACCOUNT, 0, false, &sealed[0]).is_some());
        assert!(file.open(ACCOUNT, 1, true, &sealed[1]).is_some());
        // As another part, and as the end of a file that somebody cut.
        assert_eq!(file.open(ACCOUNT, 1, false, &sealed[0]), None);
        assert_eq!(file.open(ACCOUNT, 0, true, &sealed[0]), None);
        assert_eq!(file.open(AccountId([2; 16]), 0, false, &sealed[0]), None);
        let other = FileKey {
            id: FileId::random(),
            ..file.clone()
        };
        assert_eq!(other.open(ACCOUNT, 0, false, &sealed[0]), None);
    }

    /// A removed device has the key, and can encrypt something else with it.
    #[test]
    fn a_part_with_another_hash_is_refused_also_from_who_has_the_key() {
        let (record, sealed, _) = sample();
        let size = Padded::of(record.size);
        let false_part = record.file.seal(ACCOUNT, size, 1, b"other").unwrap();
        assert!(record.file.open(ACCOUNT, 1, true, &false_part).is_some());
        assert_eq!(record.open_part(ACCOUNT, 1, &false_part), None);
        assert!(record.open_part(ACCOUNT, 1, &sealed[1]).is_some());
        assert_eq!(record.open_part(ACCOUNT, 2, &sealed[1]), None);
    }

    #[test]
    fn padding_that_is_not_zero_is_refused() {
        let (mut record, _, _) = sample();
        record.size = 4;
        let sealed = (record.file).seal(ACCOUNT, Padded::of(4), 0, b"milk and more");
        let sealed = sealed.unwrap();
        record.parts = vec![PartHash::of(&sealed)];
        assert_eq!(record.open_part(ACCOUNT, 0, &sealed), None);
        record.size = 13;
        let opened = record.open_part(ACCOUNT, 0, &sealed);
        assert_eq!(opened.as_deref(), Some(&b"milk and more"[..]));
    }

    /// Else a record with a wrong size would give a file that ends too early.
    #[test]
    fn a_part_of_another_length_is_refused() {
        let (mut record, _, _) = sample();
        let sealed = record.file.seal(ACCOUNT, Padded::of(4096), 0, &[7; 4096]);
        let sealed = sealed.unwrap();
        record.parts = vec![PartHash::of(&sealed)];
        record.size = 4097;
        assert_eq!(record.open_part(ACCOUNT, 0, &sealed), None);
        record.size = 4096;
        assert!(record.open_part(ACCOUNT, 0, &sealed).is_some());
    }

    #[test]
    fn a_part_takes_no_more_than_its_room() {
        let file = FileKey::random();
        let room = Padded::of(1);
        assert!(file.seal(ACCOUNT, room, 0, &[1; 4096]).is_some());
        assert_eq!(file.seal(ACCOUNT, room, 0, &[1; 4097]), None);
        assert_eq!(file.seal(ACCOUNT, room, 1, b""), None);
    }

    #[test]
    fn padding_adds_little_and_never_takes_away() {
        for size in (0..60).flat_map(|digits| [(1 << digits) - 1, 1 << digits, (1 << digits) + 1]) {
            let padded = Padded::of(size);
            assert!(padded.0 >= size.max(4096));
            assert!(size < 4096 || padded.0 - size <= size / 100 * 12, "{size}");
            // The server gets the padded size, and must count the same parts.
            assert_eq!(Padded::of(padded.0), padded);
        }
    }
}
