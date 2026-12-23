//! Encryption at rest for what a store writes under its data directory.
//!
//! It is on when `ARTEMIS_STORAGE_KEY_FILE` names a file of keys: one key of
//! 64 hex digits (32 bytes) per line, `#` starts a comment. The first key
//! seals everything written from then on; every key opens what it sealed, so
//! a key is replaced by putting the new one above it. Without the variable,
//! stores write as they always did.
//!
//! Data written before encryption was turned on stays readable: a sealed file
//! says so in its first bytes and anything else is read as it is. Old files
//! are replaced by sealed ones as the store compacts and checkpoints, and the
//! rest leave with retention.
//!
//! Two shapes are sealed, both with AES-256-GCM under a key derived (HKDF-
//! SHA256) from the configured key and a random salt, so no nonce repeats:
//!
//! - whole files, written once and then read at any offset ([`Writer`],
//!   [`File`]): `"ARTSEAL1" | key id (8) | salt (16)`, then pages of 4096
//!   bytes each followed by its tag. A page's nonce is its number, and the
//!   last page is marked, so pages cannot be moved, dropped or cut off;
//! - single records of a log that is appended to ([`seal`], [`open`]):
//!   `key id (8) | salt (16) | ciphertext | tag (16)`, bound to a context the
//!   log chooses, such as the record's sequence number.

use std::{
    fs,
    io::{self, BufWriter, Read, Write},
    os::unix::fs::FileExt,
    path::Path,
    sync::OnceLock,
};

use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    digest, hkdf,
    rand::{self, SystemRandom},
};
use zeroize::Zeroizing;

/// The environment variable that names the key file.
pub const KEY_FILE: &str = "ARTEMIS_STORAGE_KEY_FILE";
/// What [`seal`] adds to a record.
pub const OVERHEAD: usize = KEY_ID + SALT + TAG;

const MAGIC: &[u8; 8] = b"ARTSEAL1";
const KEY_ID: usize = 8;
const SALT: usize = 16;
const TAG: usize = 16;
const HEADER: usize = MAGIC.len() + KEY_ID + SALT;
const PAGE: usize = 4096;
const SEALED_PAGE: usize = PAGE + TAG;
const MAX_KEY_FILE: u64 = 64 << 10;

#[derive(Clone, Debug, thiserror::Error)]
pub enum VaultError {
    #[error("{KEY_FILE}: {0}")]
    Keys(String),
    #[error("data is encrypted with key {0}, which is not in {KEY_FILE}")]
    MissingKey(String),
    #[error("encrypted data is damaged, or its key is wrong")]
    Damaged,
    #[error("the system gave no random bytes")]
    Random,
}

impl From<VaultError> for io::Error {
    fn from(error: VaultError) -> Self {
        io::Error::new(io::ErrorKind::InvalidData, error)
    }
}

struct Key {
    id: [u8; KEY_ID],
    secret: hkdf::Prk,
}

/// The configured keys, the one that seals first.
pub struct Keys(Vec<Key>);

impl Keys {
    /// Parses a key file's text.
    pub fn parse(text: &str) -> Result<Self, VaultError> {
        let mut keys = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or_default().trim();
            if line.is_empty() {
                continue;
            }
            // The line itself is never repeated: it may be most of a key.
            let bytes = unhex(line).ok_or_else(|| {
                VaultError::Keys(format!("line {} is not 64 hex digits", index + 1))
            })?;
            let mut id = [0; KEY_ID];
            let mut context = digest::Context::new(&digest::SHA256);
            context.update(b"artemis storage key id\0");
            context.update(bytes.as_slice());
            id.copy_from_slice(&context.finish().as_ref()[..KEY_ID]);
            let secret =
                hkdf::Salt::new(hkdf::HKDF_SHA256, b"artemis storage v1").extract(bytes.as_slice());
            keys.push(Key { id, secret });
        }
        if keys.is_empty() {
            return Err(VaultError::Keys("the file holds no key".into()));
        }
        Ok(Self(keys))
    }

    /// The sealing key's id, as errors and logs name it.
    pub fn id(&self) -> String {
        hex(&self.0[0].id)
    }

    fn derive(&self, id: &[u8], salt: &[u8]) -> Result<LessSafeKey, VaultError> {
        let key = self
            .0
            .iter()
            .find(|key| key.id == id)
            .ok_or_else(|| VaultError::MissingKey(hex(id)))?;
        let unbound: UnboundKey = key
            .secret
            .expand(&[salt], &AES_256_GCM)
            .map_err(|_| VaultError::Damaged)?
            .into();
        Ok(LessSafeKey::new(unbound))
    }

    fn seal(&self, context: &[u8], payload: &[u8]) -> Result<Vec<u8>, VaultError> {
        let salt = salt()?;
        let id = self.0[0].id;
        let mut out = Vec::with_capacity(payload.len() + OVERHEAD);
        out.extend_from_slice(&id);
        out.extend_from_slice(&salt);
        out.extend_from_slice(payload);
        let tag = self
            .derive(&id, &salt)?
            .seal_in_place_separate_tag(
                nonce(0, true),
                Aad::from(context),
                &mut out[KEY_ID + SALT..],
            )
            .map_err(|_| VaultError::Damaged)?;
        out.extend_from_slice(tag.as_ref());
        Ok(out)
    }
}

fn unhex(text: &str) -> Option<Zeroizing<[u8; 32]>> {
    let text = text.as_bytes();
    if text.len() != 64 {
        return None;
    }
    let mut out = Zeroizing::new([0; 32]);
    for (byte, pair) in out.iter_mut().zip(text.as_chunks::<2>().0) {
        let digit = |c: u8| char::from(c).to_digit(16);
        *byte = (digit(pair[0])? << 4 | digit(pair[1])?) as u8;
    }
    Some(out)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn salt() -> Result<[u8; SALT], VaultError> {
    static RANDOM: OnceLock<SystemRandom> = OnceLock::new();
    rand::generate(RANDOM.get_or_init(SystemRandom::new))
        .map(|random| random.expose())
        .map_err(|_| VaultError::Random)
}

fn nonce(page: u64, last: bool) -> Nonce {
    let mut bytes = [0; NONCE_LEN];
    bytes[..8].copy_from_slice(&page.to_le_bytes());
    bytes[NONCE_LEN - 1] = u8::from(last);
    Nonce::assume_unique_for_key(bytes)
}

fn load() -> Result<Option<Keys>, VaultError> {
    let Some(path) = std::env::var_os(KEY_FILE).filter(|path| !path.is_empty()) else {
        return Ok(None);
    };
    let mut text = Zeroizing::new(String::new());
    fs::File::open(&path)
        .and_then(|file| file.take(MAX_KEY_FILE).read_to_string(&mut text))
        .map_err(|error| VaultError::Keys(format!("{}: {error}", Path::new(&path).display())))?;
    Keys::parse(&text).map(Some)
}

/// The keys this process seals and opens with, read once. `None` when
/// encryption is off. Services call it before they open a store, so that a
/// wrong key file stops them with its own message.
pub fn keys() -> Result<Option<&'static Keys>, VaultError> {
    static KEYS: OnceLock<Result<Option<Keys>, VaultError>> = OnceLock::new();
    match KEYS.get_or_init(load) {
        Ok(keys) => Ok(keys.as_ref()),
        Err(error) => Err(error.clone()),
    }
}

/// Seals one record, or `None` when encryption is off.
pub fn seal(context: &[u8], payload: &[u8]) -> Result<Option<Vec<u8>>, VaultError> {
    keys()?.map(|keys| keys.seal(context, payload)).transpose()
}

/// Opens a record that [`seal`] made with the same context.
pub fn open(context: &[u8], sealed: Vec<u8>) -> Result<Vec<u8>, VaultError> {
    open_with(keys()?, context, sealed)
}

fn open_with(
    keys: Option<&Keys>,
    context: &[u8],
    mut sealed: Vec<u8>,
) -> Result<Vec<u8>, VaultError> {
    if sealed.len() < OVERHEAD {
        return Err(VaultError::Damaged);
    }
    let (id, rest) = sealed.split_at(KEY_ID);
    let key = keys
        .ok_or_else(|| VaultError::MissingKey(hex(id)))?
        .derive(id, &rest[..SALT])?;
    let length = key
        .open_in_place(
            nonce(0, true),
            Aad::from(context),
            &mut sealed[KEY_ID + SALT..],
        )
        .map_err(|_| VaultError::Damaged)?
        .len();
    sealed.copy_within(KEY_ID + SALT..KEY_ID + SALT + length, 0);
    sealed.truncate(length);
    Ok(sealed)
}

/// Writes one file from start to end, sealed when encryption is on. Nothing
/// is whole until [`Writer::finish`].
pub struct Writer {
    out: BufWriter<fs::File>,
    seal: Option<Pages>,
}

struct Pages {
    key: LessSafeKey,
    page: Vec<u8>,
    number: u64,
}

impl Pages {
    fn write(&mut self, out: &mut impl Write, last: bool) -> io::Result<()> {
        self.key
            .seal_in_place_append_tag(nonce(self.number, last), Aad::empty(), &mut self.page)
            .map_err(|_| VaultError::Damaged)?;
        out.write_all(&self.page)?;
        self.page.clear();
        self.number += 1;
        Ok(())
    }
}

impl Writer {
    pub fn create(path: &Path) -> io::Result<Self> {
        Self::new(fs::File::create(path)?)
    }

    /// Writes to a file the caller created, which must be empty.
    pub fn new(file: fs::File) -> io::Result<Self> {
        Self::with(file, keys()?)
    }

    fn with(file: fs::File, keys: Option<&Keys>) -> io::Result<Self> {
        let mut out = BufWriter::new(file);
        let seal = match keys {
            None => None,
            Some(keys) => {
                let (id, salt) = (keys.0[0].id, salt()?);
                out.write_all(MAGIC)?;
                out.write_all(&id)?;
                out.write_all(&salt)?;
                Some(Pages {
                    key: keys.derive(&id, &salt)?,
                    page: Vec::with_capacity(SEALED_PAGE),
                    number: 0,
                })
            }
        };
        Ok(Self { out, seal })
    }

    /// Writes what is left and syncs the file.
    pub fn finish(mut self) -> io::Result<()> {
        if let Some(pages) = &mut self.seal {
            pages.write(&mut self.out, true)?;
        }
        self.out.flush()?;
        self.out.get_ref().sync_all()
    }
}

impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let Some(pages) = &mut self.seal else {
            return self.out.write(bytes);
        };
        let mut rest = bytes;
        while !rest.is_empty() {
            // A full page waits until more follows: the last one is marked.
            if pages.page.len() == PAGE {
                pages.write(&mut self.out, false)?;
            }
            let (now, later) = rest.split_at(rest.len().min(PAGE - pages.page.len()));
            pages.page.extend_from_slice(now);
            rest = later;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// A finished file, sealed or not, read at any offset. Offsets and lengths
/// are those of the data, not of the file on disk.
pub struct File {
    file: fs::File,
    len: u64,
    key: Option<LessSafeKey>,
}

impl File {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::new(fs::File::open(path)?)
    }

    pub fn new(file: fs::File) -> io::Result<Self> {
        Self::with(file, keys)
    }

    fn with<'a>(
        file: fs::File,
        keys: impl FnOnce() -> Result<Option<&'a Keys>, VaultError>,
    ) -> io::Result<Self> {
        let size = file.metadata()?.len();
        let mut header = [0; HEADER];
        let sealed = size >= HEADER as u64 && {
            file.read_exact_at(&mut header, 0)?;
            &header[..MAGIC.len()] == MAGIC
        };
        if !sealed {
            return Ok(Self {
                file,
                len: size,
                key: None,
            });
        }
        let (id, salt) = header[MAGIC.len()..].split_at(KEY_ID);
        let key = keys()?
            .ok_or_else(|| VaultError::MissingKey(hex(id)))?
            .derive(id, salt)?;
        let body = size - HEADER as u64;
        let pages = body.div_ceil(SEALED_PAGE as u64);
        let len = body
            .checked_sub(pages * TAG as u64)
            .filter(|_| pages > 0)
            .ok_or(VaultError::Damaged)?;
        let opened = Self {
            file,
            len,
            key: Some(key),
        };
        // The last page proves the key and that nothing was cut off.
        opened.page(pages - 1, &mut Vec::new())?;
        Ok(opened)
    }

    /// What the file system says of the file on disk; its length is not the
    /// data's when it is sealed.
    pub fn metadata(&self) -> io::Result<fs::Metadata> {
        self.file.metadata()
    }

    /// The data's length in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn page(&self, number: u64, page: &mut Vec<u8>) -> io::Result<()> {
        let key = self.key.as_ref().ok_or(VaultError::Damaged)?;
        let last = (self.len.max(1) - 1) / PAGE as u64;
        let size = if number == last {
            (self.len - last * PAGE as u64) as usize
        } else {
            PAGE
        };
        page.resize(size + TAG, 0);
        self.file
            .read_exact_at(page, HEADER as u64 + number * SEALED_PAGE as u64)?;
        key.open_in_place(nonce(number, number == last), Aad::empty(), page)
            .map_err(|_| VaultError::Damaged)?;
        page.truncate(size);
        Ok(())
    }

    /// Reads up to `out.len()` bytes at `offset`; fewer only at the end.
    pub fn read_at(&self, out: &mut [u8], offset: u64) -> io::Result<usize> {
        if self.key.is_none() {
            return self.file.read_at(out, offset);
        }
        let want = self.len.saturating_sub(offset).min(out.len() as u64) as usize;
        let mut done = 0;
        let mut page = Vec::with_capacity(SEALED_PAGE);
        while done < want {
            let at = offset + done as u64;
            self.page(at / PAGE as u64, &mut page)?;
            let from = (at % PAGE as u64) as usize;
            let take = (page.len() - from).min(want - done);
            out[done..done + take].copy_from_slice(&page[from..from + take]);
            done += take;
        }
        Ok(want)
    }

    pub fn read_exact_at(&self, mut out: &mut [u8], mut offset: u64) -> io::Result<()> {
        while !out.is_empty() {
            match self.read_at(out, offset) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(read) => {
                    out = &mut out[read..];
                    offset += read as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Reads the data from its start. Wrap it in a buffer: every read opens
    /// the pages it touches.
    pub fn reader(&self) -> Reader<'_> {
        Reader { file: self, at: 0 }
    }
}

pub struct Reader<'a> {
    file: &'a File,
    at: u64,
}

impl Read for Reader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let read = self.file.read_at(out, self.at)?;
        self.at += read as u64;
        Ok(read)
    }
}

/// Writes a whole file, sealed when encryption is on, and syncs it.
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut out = Writer::create(path)?;
    out.write_all(bytes)?;
    out.finish()
}

/// Reads a whole file, sealed or not, of at most `limit` bytes of data;
/// `None` when it holds more.
pub fn read(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let file = File::open(path)?;
    if file.len() > limit {
        return Ok(None);
    }
    let mut bytes = vec![0; file.len() as usize];
    file.read_exact_at(&mut bytes, 0)?;
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
    const B: &str = "ff112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    fn write(path: &Path, keys: Option<&Keys>, data: &[u8], step: usize) {
        let mut writer = Writer::with(fs::File::create(path).unwrap(), keys).unwrap();
        for part in data.chunks(step) {
            writer.write_all(part).unwrap();
        }
        writer.finish().unwrap();
    }

    fn open_file(path: &Path, keys: Option<&Keys>) -> io::Result<File> {
        File::with(fs::File::open(path).unwrap(), || Ok(keys))
    }

    fn data(length: usize) -> Vec<u8> {
        (0..length).map(|at| (at * 31 % 251) as u8).collect()
    }

    #[test]
    fn files_of_every_length_read_back_at_any_offset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let keys = Keys::parse(A).unwrap();
        for length in [0, 1, 15, 4095, 4096, 4097, 8192, 8193, 20_000] {
            let data = data(length);
            for (keys, step) in [(None, 700), (Some(&keys), 700), (Some(&keys), 9000)] {
                write(&path, keys, &data, step);
                let file = open_file(&path, keys).unwrap();
                assert_eq!(file.len(), length as u64);
                let mut all = Vec::new();
                file.reader().read_to_end(&mut all).unwrap();
                assert_eq!(all, data);
                for (at, want) in [(0, 10), (4090, 12), (4096, 4096), (length, 5), (9000, 9000)] {
                    let mut out = vec![0; want];
                    let read = file.read_at(&mut out, at as u64).unwrap();
                    let expected = &data[at.min(length)..(at + want).min(length)];
                    assert_eq!(&out[..read], expected, "{length} at {at}");
                    assert_eq!(
                        file.read_exact_at(&mut out, at as u64).is_ok(),
                        at + want <= length
                    );
                }
            }
        }
    }

    #[test]
    fn a_sealed_file_shows_nothing_and_refuses_damage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let keys = Keys::parse(A).unwrap();
        let data = b"payment failed for customer ".repeat(600);
        write(&path, Some(&keys), &data, 1000);
        let good = fs::read(&path).unwrap();
        assert!(!good.windows(8).any(|window| window == b"customer"));
        let whole = |bytes: &[u8]| {
            fs::write(&path, bytes).unwrap();
            open_file(&path, Some(&keys)).and_then(|file| {
                let mut all = Vec::new();
                file.reader().read_to_end(&mut all).map(|_| all)
            })
        };
        assert_eq!(whole(&good).unwrap(), data);
        for at in (8..good.len()).step_by(97) {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert!(whole(&bad).is_err(), "changed byte {at}");
        }
        // Cut in a page, and exactly between two pages.
        for cut in [good.len() - 1, HEADER + SEALED_PAGE, HEADER + 3, HEADER] {
            assert!(whole(&good[..cut]).is_err(), "cut at {cut}");
        }
        let mut swapped = good.clone();
        swapped[HEADER..HEADER + 2 * SEALED_PAGE].rotate_left(SEALED_PAGE);
        assert!(whole(&swapped).is_err());
    }

    #[test]
    fn a_replaced_key_still_opens_and_a_missing_one_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let old = Keys::parse(A).unwrap();
        let both = Keys::parse(&format!("# new\n{B}\n\n{A} # old\n")).unwrap();
        let new = Keys::parse(B).unwrap();
        assert_eq!(both.id(), new.id());
        write(&path, Some(&old), b"data", 10);
        let record = old.seal(b"7", b"record").unwrap();
        assert!(open_file(&path, Some(&both)).is_ok());
        assert_eq!(
            open_with(Some(&both), b"7", record.clone()).unwrap(),
            b"record"
        );
        for keys in [None, Some(&new)] {
            let error = open_file(&path, keys).err().unwrap().to_string();
            assert!(error.contains(&old.id()), "{error}");
            assert!(matches!(
                open_with(keys, b"7", record.clone()),
                Err(VaultError::MissingKey(id)) if id == old.id()
            ));
        }
    }

    #[test]
    fn records_are_bound_to_their_context() {
        let keys = Keys::parse(A).unwrap();
        for payload in [&b""[..], b"x", &data(10_000)] {
            let sealed = keys.seal(b"1", payload).unwrap();
            assert_eq!(sealed.len(), payload.len() + OVERHEAD);
            assert_ne!(sealed, keys.seal(b"1", payload).unwrap());
            assert_eq!(
                open_with(Some(&keys), b"1", sealed.clone()).unwrap(),
                payload
            );
            assert!(open_with(Some(&keys), b"2", sealed.clone()).is_err());
            assert!(open_with(Some(&keys), b"1", sealed[..sealed.len() - 1].to_vec()).is_err());
        }
        assert!(open_with(Some(&keys), b"1", vec![0; OVERHEAD - 1]).is_err());
    }

    #[test]
    fn a_wrong_key_file_is_refused_without_repeating_it() {
        for text in [
            "",
            "# only a comment\n",
            "abcd",
            &A[1..],
            &A.replace('0', "g"),
        ] {
            let error = Keys::parse(text).err().unwrap().to_string();
            assert!(
                !error.contains("abcd") && !error.contains("112233"),
                "{error}"
            );
        }
    }
}
