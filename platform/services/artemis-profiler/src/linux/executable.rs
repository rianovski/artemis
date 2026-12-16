use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    fs::File,
    io::{Read, Seek, SeekFrom},
    os::fd::AsRawFd,
    os::unix::fs::MetadataExt,
    path::Path,
};

use object::{Object, ObjectSegment, ObjectSymbol, SymbolKind};
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};

const MAX_MAP_BYTES: usize = 256 * 1024;
const MAX_ELF_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOTAL_ELF_BYTES: usize = 64 * 1024 * 1024;
const MAX_SYMBOLS: usize = 65_536;
const MAX_SYMBOL_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOTAL_SYMBOL_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOTAL_SYMBOLS: usize = 131_072;
const MAX_RANGES: usize = 128;
const MAX_MODULES: usize = 32;

type FileId = (u32, u32, u64);

#[derive(PartialEq, Eq)]
pub(super) struct Area {
    pub start: u64,
    pub end: u64,
    pub offset: u64,
    pub path: String,
    file: FileId,
}

pub(super) struct Executable {
    maps: File,
    before: Vec<Area>,
    files: BTreeMap<FileId, File>,
    main: Option<FileId>,
}

impl Executable {
    pub(super) fn open(process: &Path) -> Option<Self> {
        let mut maps = File::open(process.join("maps")).ok()?;
        let before = read_maps(&mut maps)?;
        let mut files = BTreeMap::new();
        let main = File::open(process.join("exe")).ok().and_then(|exe| {
            let id = file_id(&exe)?;
            files.insert(id, exe);
            Some(id)
        });
        if let Ok(root) = File::open(process.join("root")) {
            let mut seen = BTreeSet::new();
            for area in &before {
                if files.len() >= MAX_MODULES {
                    break;
                }
                if !files.contains_key(&area.file)
                    && seen.insert((area.file, &area.path))
                    && let Some(file) = open_mapping(&root, area)
                {
                    files.insert(area.file, file);
                }
            }
        }
        Some(Self {
            maps,
            before,
            files,
            main,
        })
    }

    pub(super) fn resolve(mut self) -> Option<Images> {
        self.maps.seek(SeekFrom::Start(0)).ok()?;
        let after = read_maps(&mut self.maps)?;
        self.before.retain(|area| {
            after
                .binary_search_by_key(&area.start, |entry| entry.start)
                .is_ok_and(|index| after[index] == *area)
        });
        Some(Images {
            areas: self.before,
            files: self.files,
            parsed: BTreeMap::new(),
            main: self.main,
            elf_bytes: MAX_TOTAL_ELF_BYTES,
            symbol_bytes: MAX_TOTAL_SYMBOL_BYTES,
            symbols: MAX_TOTAL_SYMBOLS,
        })
    }
}

fn file_id(file: &File) -> Option<FileId> {
    let stat = file.metadata().ok()?;
    (stat.is_file() && stat.len() <= MAX_ELF_BYTES as u64).then(|| {
        (
            rustix::fs::major(stat.dev()),
            rustix::fs::minor(stat.dev()),
            stat.ino(),
        )
    })
}

fn open_mapping(root: &File, area: &Area) -> Option<File> {
    let fd = openat2(
        root,
        area.path.as_str(),
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::IN_ROOT | ResolveFlags::NO_MAGICLINKS,
    )
    .ok()?;
    let path = File::from(fd);
    if file_id(&path)? != area.file {
        return None;
    }
    File::open(format!("/proc/self/fd/{}", path.as_raw_fd())).ok()
}

pub(super) struct Images {
    areas: Vec<Area>,
    files: BTreeMap<FileId, File>,
    parsed: BTreeMap<FileId, Option<Image>>,
    main: Option<FileId>,
    elf_bytes: usize,
    symbol_bytes: usize,
    symbols: usize,
}

impl Images {
    pub(super) fn is_main(&self, index: usize) -> bool {
        self.main == Some(self.areas[index].file)
    }

    pub(super) fn area(&mut self, pc: u64) -> Option<(usize, &Area, Option<&Image>)> {
        let index = self
            .areas
            .partition_point(|area| area.start <= pc)
            .checked_sub(1)?;
        let area = &self.areas[index];
        if pc >= area.end {
            return None;
        }
        let image = self.parsed.entry(area.file).or_insert_with(|| {
            let file = self.files.remove(&area.file)?;
            let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
            let limit = len.min(MAX_ELF_BYTES);
            self.elf_bytes = self.elf_bytes.checked_sub(limit)?;
            let bytes = read_limited(file, limit)?;
            Image::parse(&bytes, &mut self.symbols, &mut self.symbol_bytes)
        });
        Some((index, area, image.as_ref()))
    }
}

pub(super) struct Symbol {
    pub name: String,
    end: u64,
}

pub(super) struct Image {
    pub build_id: String,
    segments: Vec<(u64, u64, u64)>,
    symbols: BTreeMap<u64, Symbol>,
}

impl Image {
    fn parse(
        bytes: &[u8],
        remaining_symbols: &mut usize,
        remaining_names: &mut usize,
    ) -> Option<Self> {
        let object = object::File::parse(bytes).ok()?;
        if object.format() != object::BinaryFormat::Elf {
            return None;
        }
        let build_id = object
            .build_id()
            .ok()
            .flatten()
            .filter(|id| id.len() <= 64)
            .map(|id| id.iter().map(|byte| format!("{byte:02x}")).collect())
            .unwrap_or_default();
        let segments = object
            .segments()
            .take(MAX_RANGES)
            .map(|segment| {
                let (offset, bytes) = segment.file_range();
                (offset, bytes, segment.address())
            })
            .collect();
        let mut symbols = BTreeMap::new();
        let mut symbol_bytes = 0;
        for symbol in object
            .symbols()
            .chain(object.dynamic_symbols())
            .take(MAX_SYMBOLS.min(*remaining_symbols))
        {
            if symbol.kind() != SymbolKind::Text || !symbol.is_definition() || symbol.size() == 0 {
                continue;
            }
            let Some(end) = symbol.address().checked_add(symbol.size()) else {
                continue;
            };
            if let Ok(name) = symbol.name()
                && !name.is_empty()
                && name.len() <= 4096
                && let Entry::Vacant(entry) = symbols.entry(symbol.address())
            {
                if symbol_bytes + name.len() > MAX_SYMBOL_BYTES.min(*remaining_names) {
                    break;
                }
                symbol_bytes += name.len();
                entry.insert(Symbol {
                    name: name.into(),
                    end,
                });
            }
        }
        *remaining_symbols -= symbols.len();
        *remaining_names -= symbol_bytes;
        Some(Self {
            build_id,
            segments,
            symbols,
        })
    }

    pub(super) fn symbol(&self, pc: u64, area: &Area) -> Option<(u64, &Symbol)> {
        let offset = area.offset.checked_add(pc.checked_sub(area.start)?)?;
        let address = self.segments.iter().find_map(|&(start, len, base)| {
            let displacement = offset.checked_sub(start)?;
            (displacement < len)
                .then(|| base.checked_add(displacement))
                .flatten()
        })?;
        let (&start, symbol) = self.symbols.range(..=address).next_back()?;
        (address < symbol.end).then_some((start, symbol))
    }
}

fn read_limited(reader: impl Read, limit: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= limit).then_some(bytes)
}

fn read_maps(file: &mut File) -> Option<Vec<Area>> {
    let bytes = read_limited(file, MAX_MAP_BYTES)?;
    let mut areas = Vec::new();
    for line in bytes.split(|byte| *byte == b'\n') {
        let Ok(line) = std::str::from_utf8(line) else {
            continue;
        };
        if let Some(area) = parse_area(line) {
            if areas.len() >= MAX_RANGES {
                return None;
            }
            areas.push(area);
        }
    }
    areas.sort_unstable_by_key(|area| area.start);
    Some(areas)
}

fn parse_area(line: &str) -> Option<Area> {
    let mut fields = line.splitn(6, ' ');
    let (start, end) = fields.next()?.split_once('-')?;
    if fields.next()?.as_bytes().get(2) != Some(&b'x') {
        return None;
    }
    let offset = u64::from_str_radix(fields.next()?, 16).ok()?;
    let (major, minor) = fields.next()?.split_once(':')?;
    let mapping_device = (
        u32::from_str_radix(major, 16).ok()?,
        u32::from_str_radix(minor, 16).ok()?,
    );
    let inode = fields.next()?.parse::<u64>().ok()?;
    let path = fields.next()?.trim_start_matches(' ');
    let start = u64::from_str_radix(start, 16).ok()?;
    let end = u64::from_str_radix(end, 16).ok()?;
    (start < end && inode != 0 && path.starts_with('/') && path.len() <= 4096).then(|| Area {
        start,
        end,
        offset,
        path: path.into(),
        file: (mapping_device.0, mapping_device.1, inode),
    })
}
