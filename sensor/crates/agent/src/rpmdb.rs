//! Installed RPMs from `rpmdb.sqlite` (RHEL 9, Rocky 9, Alma 9, Fedora 33+),
//! read without SQLite: the table b-tree of `Packages` is walked page by
//! page with positioned reads, so a 200 MB database costs a few pages of
//! memory. Each row is an RPM header blob; a package is named by its source
//! RPM, as the OSV feeds of Rocky Linux and AlmaLinux name them, and versioned
//! `epoch:version-release`.

use crate::sbom::Package;
use std::fs::File;
use std::path::Path;

/// The packages of the database at `path` (an empty list when it cannot be
/// read: another format, a WAL not yet checkpointed is not read).
pub fn packages(path: &Path) -> Option<Vec<Package>> {
    let db = Db::open(path)?;
    let root = db.table_root("Packages")?;
    let mut out = Vec::new();
    let mut budget = 200_000usize;
    db.walk(root, 0, &mut budget, &mut |payload| {
        if let Some(blob) = record_column(payload, 1) {
            if let Some(p) = header_package(blob) {
                out.push(p);
            }
        }
    })?;
    out.sort();
    out.dedup();
    Some(out)
}

struct Db {
    file: File,
    page_size: usize,
    usable: usize,
    pages: u64,
}

impl Db {
    fn open(path: &Path) -> Option<Db> {
        let file = File::open(path).ok()?;
        let mut head = [0u8; 100];
        read_at(&file, &mut head, 0)?;
        if &head[..16] != b"SQLite format 3\0" {
            return None;
        }
        let page_size = match u16::from_be_bytes([head[16], head[17]]) {
            1 => 65_536,
            n if n >= 512 && n.is_power_of_two() => n as usize,
            _ => return None,
        };
        let usable = page_size - head[20] as usize;
        let len = file.metadata().ok()?.len();
        Some(Db {
            file,
            page_size,
            usable,
            pages: len / page_size as u64,
        })
    }

    fn page(&self, n: u32) -> Option<Vec<u8>> {
        if n == 0 || u64::from(n) > self.pages {
            return None;
        }
        let mut buf = vec![0u8; self.page_size];
        read_at(
            &self.file,
            &mut buf,
            (u64::from(n) - 1) * self.page_size as u64,
        )?;
        Some(buf)
    }

    /// The root page of a table, from the schema table on page 1.
    fn table_root(&self, name: &str) -> Option<u32> {
        let mut root = None;
        let mut budget = 10_000usize;
        self.walk(1, 0, &mut budget, &mut |payload| {
            let kind = record_column(payload, 0);
            let table = record_column(payload, 1);
            if kind == Some(b"table".as_slice()) && table == Some(name.as_bytes()) {
                root = record_int(payload, 3).and_then(|n| u32::try_from(n).ok());
            }
        })?;
        root
    }

    /// Calls `row` with each row's payload of the table b-tree at `n`.
    fn walk(
        &self,
        n: u32,
        depth: usize,
        budget: &mut usize,
        row: &mut dyn FnMut(&[u8]),
    ) -> Option<()> {
        if depth > 20 || *budget == 0 {
            return None;
        }
        *budget -= 1;
        let page = self.page(n)?;
        let at = if n == 1 { 100 } else { 0 };
        let kind = *page.get(at)?;
        let cells = usize::from(u16::from_be_bytes([*page.get(at + 3)?, *page.get(at + 4)?]));
        let header = if kind == 0x05 { 12 } else { 8 };
        for i in 0..cells {
            let p = at + header + 2 * i;
            let cell = usize::from(u16::from_be_bytes([*page.get(p)?, *page.get(p + 1)?]));
            match kind {
                0x05 => {
                    let child = u32::from_be_bytes(page.get(cell..cell + 4)?.try_into().ok()?);
                    self.walk(child, depth + 1, budget, row)?;
                }
                0x0d => {
                    let (size, a) = varint(page.get(cell..)?)?;
                    let (_rowid, b) = varint(page.get(cell + a..)?)?;
                    let payload = self.payload(&page, cell + a + b, size as usize)?;
                    row(&payload);
                }
                _ => return None,
            }
        }
        if kind == 0x05 {
            let right = u32::from_be_bytes(page.get(at + 8..at + 12)?.try_into().ok()?);
            self.walk(right, depth + 1, budget, row)?;
        }
        Some(())
    }

    /// A leaf cell's payload, following its overflow pages.
    fn payload(&self, page: &[u8], at: usize, size: usize) -> Option<Vec<u8>> {
        if size > 16 << 20 {
            return None;
        }
        let u = self.usable;
        let x = u - 35;
        if size <= x {
            return page.get(at..at + size).map(<[u8]>::to_vec);
        }
        let m = (u - 12) * 32 / 255 - 23;
        let k = m + (size - m) % (u - 4);
        let local = if k <= x { k } else { m };
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(page.get(at..at + local)?);
        let mut next = u32::from_be_bytes(page.get(at + local..at + local + 4)?.try_into().ok()?);
        let mut hops = 0;
        while out.len() < size && next != 0 && hops < 10_000 {
            let p = self.page(next)?;
            next = u32::from_be_bytes(p.get(..4)?.try_into().ok()?);
            let take = (size - out.len()).min(u - 4);
            out.extend_from_slice(p.get(4..4 + take)?);
            hops += 1;
        }
        (out.len() == size).then_some(out)
    }
}

fn read_at(file: &File, buf: &mut [u8], offset: u64) -> Option<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(buf, offset).ok()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            let n = file
                .seek_read(&mut buf[done..], offset + done as u64)
                .ok()?;
            if n == 0 {
                return None;
            }
            done += n;
        }
        Some(())
    }
}

/// SQLite's big-endian varint: its value and length.
fn varint(b: &[u8]) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for i in 0..9 {
        let c = *b.get(i)?;
        if i == 8 {
            return Some(((v << 8) | u64::from(c), 9));
        }
        v = (v << 7) | u64::from(c & 0x7f);
        if c & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

/// Byte length of a value of a record serial type.
fn serial_len(t: u64) -> usize {
    match t {
        0 | 8 | 9 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 6,
        6 | 7 => 8,
        t if t >= 12 => ((t - 12) / 2) as usize,
        _ => 0,
    }
}

/// Column `i` of a record, with its serial type.
fn column(payload: &[u8], i: usize) -> Option<(u64, &[u8])> {
    let (header_len, mut h) = varint(payload)?;
    let header_len = header_len as usize;
    let mut body = header_len;
    let mut col = 0;
    while h < header_len {
        let (t, n) = varint(payload.get(h..)?)?;
        h += n;
        let len = serial_len(t);
        if col == i {
            return Some((t, payload.get(body..body + len)?));
        }
        body += len;
        col += 1;
    }
    None
}

/// A text or blob column.
fn record_column(payload: &[u8], i: usize) -> Option<&[u8]> {
    column(payload, i).filter(|(t, _)| *t >= 12).map(|(_, v)| v)
}

/// An integer column.
fn record_int(payload: &[u8], i: usize) -> Option<i64> {
    let (t, v) = column(payload, i)?;
    match t {
        1..=6 => {
            let mut n: i64 = if v.first()? & 0x80 != 0 { -1 } else { 0 };
            for b in v {
                n = (n << 8) | i64::from(*b);
            }
            Some(n)
        }
        8 => Some(0),
        9 => Some(1),
        _ => None,
    }
}

const TAG_NAME: u32 = 1000;
const TAG_VERSION: u32 = 1001;
const TAG_RELEASE: u32 = 1002;
const TAG_EPOCH: u32 = 1003;
const TAG_SOURCERPM: u32 = 1044;

/// One installed package from an RPM header blob (index count, data length,
/// 16-byte index entries, then the data store).
pub fn header_package(blob: &[u8]) -> Option<Package> {
    let be = |at: usize| -> Option<u32> {
        Some(u32::from_be_bytes(blob.get(at..at + 4)?.try_into().ok()?))
    };
    let il = be(0)? as usize;
    let dl = be(4)? as usize;
    if il > 100_000 {
        return None;
    }
    let data = 8 + il * 16;
    let store = blob.get(data..data + dl)?;
    let (mut name, mut version, mut release, mut epoch, mut source) =
        (None, None, None, None, None);
    for e in 0..il {
        let at = 8 + e * 16;
        let (tag, kind, offset) = (be(at)?, be(at + 4)?, be(at + 8)? as usize);
        let text = || -> Option<&str> {
            let s = store.get(offset..)?;
            let end = s.iter().position(|b| *b == 0)?;
            std::str::from_utf8(&s[..end]).ok()
        };
        match (tag, kind) {
            (TAG_NAME, 6) => name = text(),
            (TAG_VERSION, 6) => version = text(),
            (TAG_RELEASE, 6) => release = text(),
            (TAG_SOURCERPM, 6) => source = text(),
            (TAG_EPOCH, 4) => {
                epoch = Some(u32::from_be_bytes(
                    store.get(offset..offset + 4)?.try_into().ok()?,
                ))
            }
            _ => {}
        }
    }
    let (name, version, release) = (name?, version?, release?);
    // Imported signing keys are rows too.
    if name == "gpg-pubkey" {
        return None;
    }
    let source = source.and_then(source_name).unwrap_or(name);
    let v = match epoch {
        Some(e) => format!("{e}:{version}-{release}"),
        None => format!("{version}-{release}"),
    };
    Some(Package("rpm", source.to_string(), v))
}

/// `openssl-3.0.7-27.el9.src.rpm` → `openssl`: cut at the last two dashes.
fn source_name(srpm: &str) -> Option<&str> {
    let base = srpm
        .strip_suffix(".src.rpm")
        .or_else(|| srpm.strip_suffix(".nosrc.rpm"))?;
    let (rest, _release) = base.rsplit_once('-')?;
    let (name, _version) = rest.rsplit_once('-')?;
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(entries: &[(u32, u32, &[u8])]) -> Vec<u8> {
        let mut index = Vec::new();
        let mut store = Vec::new();
        for (tag, kind, data) in entries {
            index.extend_from_slice(&tag.to_be_bytes());
            index.extend_from_slice(&kind.to_be_bytes());
            index.extend_from_slice(&(store.len() as u32).to_be_bytes());
            index.extend_from_slice(&1u32.to_be_bytes());
            store.extend_from_slice(data);
        }
        let mut out = Vec::new();
        out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        out.extend_from_slice(&(store.len() as u32).to_be_bytes());
        out.extend_from_slice(&index);
        out.extend_from_slice(&store);
        out
    }

    #[test]
    fn headers_name_the_source_package_with_epoch() {
        let h = header(&[
            (TAG_NAME, 6, b"openssl-libs\0"),
            (TAG_VERSION, 6, b"3.0.7\0"),
            (TAG_RELEASE, 6, b"27.el9\0"),
            (TAG_EPOCH, 4, &1u32.to_be_bytes()),
            (TAG_SOURCERPM, 6, b"openssl-3.0.7-27.el9.src.rpm\0"),
        ]);
        assert_eq!(
            header_package(&h),
            Some(Package("rpm", "openssl".into(), "1:3.0.7-27.el9".into()))
        );
        let key = header(&[
            (TAG_NAME, 6, b"gpg-pubkey\0"),
            (TAG_VERSION, 6, b"8483c65d\0"),
            (TAG_RELEASE, 6, b"5ccc5b19\0"),
        ]);
        assert_eq!(header_package(&key), None);
        let plain = header(&[
            (TAG_NAME, 6, b"bash\0"),
            (TAG_VERSION, 6, b"5.1.8\0"),
            (TAG_RELEASE, 6, b"9.el9\0"),
        ]);
        assert_eq!(
            header_package(&plain),
            Some(Package("rpm", "bash".into(), "5.1.8-9.el9".into()))
        );
        assert_eq!(header_package(b"\0\0"), None);
    }

    #[test]
    fn source_names_drop_version_and_release() {
        assert_eq!(
            source_name("python3.11-3.11.7-1.el9.src.rpm"),
            Some("python3.11")
        );
        assert_eq!(
            source_name("kernel-5.14.0-427.13.1.el9_4.src.rpm"),
            Some("kernel")
        );
        assert_eq!(source_name("garbage"), None);
    }

    #[test]
    fn varints_and_records_decode() {
        assert_eq!(varint(&[0x05]), Some((5, 1)));
        assert_eq!(varint(&[0x81, 0x00]), Some((128, 2)));
        // header len 3, types: int8 (1), text "ab" (12+2*2+1 = 17)
        let rec = [3u8, 1, 17, 0x2a, b'a', b'b'];
        assert_eq!(record_int(&rec, 0), Some(42));
        assert_eq!(record_column(&rec, 1), Some(b"ab".as_slice()));
        assert_eq!(record_column(&rec, 2), None);
    }

    /// A real database when one is at hand: `ARTEMIS_RPMDB=/var/lib/rpm/rpmdb.sqlite`.
    #[test]
    fn reads_a_real_rpmdb_when_given() {
        let Ok(path) = std::env::var("ARTEMIS_RPMDB") else {
            return;
        };
        let pkgs = packages(Path::new(&path)).expect("readable");
        assert!(pkgs.len() > 50, "{}", pkgs.len());
        assert!(pkgs.iter().any(|p| p.1 == "bash"), "no bash");
    }
}
