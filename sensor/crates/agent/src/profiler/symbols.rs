//! Names for addresses, as today's profiler gives them (no demangling):
//! the ELF symbol tables, Go's own function table (`.gopclntab`) when a Go
//! binary is stripped, and `/proc/kallsyms` for the kernel.

use object::{Object, ObjectSegment};
use std::ops::{Deref, Range};
use std::sync::Arc;

#[cfg(unix)]
pub use mapped::Mmap;

#[cfg(unix)]
mod mapped {
    use std::ops::{Deref, Range};

    /// A read-only file mapping; only the pages read are resident.
    pub struct Mmap {
        ptr: *mut libc::c_void,
        len: usize,
    }

    // SAFETY: the mapping is read-only and lives until drop.
    unsafe impl Send for Mmap {}
    unsafe impl Sync for Mmap {}

    impl Mmap {
        pub fn open(path: &std::path::Path) -> std::io::Result<Mmap> {
            use std::os::fd::AsRawFd;
            let f = std::fs::File::open(path)?;
            let len = f.metadata()?.len() as usize;
            if len == 0 {
                return Err(std::io::Error::other("empty file"));
            }
            // SAFETY: a private read-only mapping of a file we opened.
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ,
                    libc::MAP_PRIVATE,
                    f.as_raw_fd(),
                    0,
                )
            };
            if ptr == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Mmap { ptr, len })
        }
    }

    impl Mmap {
        /// Hands the pages of `range` back; they are read again if touched.
        pub fn release(&self, range: Range<usize>) {
            let start = range.start & !0xfff;
            let end = range.end.min(self.len);
            if end <= start {
                return;
            }
            // SAFETY: a range inside our own private read-only mapping.
            unsafe {
                libc::madvise(
                    (self.ptr as *mut u8).add(start) as *mut libc::c_void,
                    end - start,
                    libc::MADV_DONTNEED,
                )
            };
        }
    }

    impl Deref for Mmap {
        type Target = [u8];
        fn deref(&self) -> &[u8] {
            // SAFETY: ptr/len describe the live mapping.
            unsafe { std::slice::from_raw_parts(self.ptr as *const u8, self.len) }
        }
    }

    impl Drop for Mmap {
        fn drop(&mut self) {
            // SAFETY: unmapping what open mapped.
            unsafe { libc::munmap(self.ptr, self.len) };
        }
    }
}

/// Off Unix the file is read whole (only symbol names are read there).
#[cfg(not(unix))]
pub struct Mmap(Vec<u8>);

#[cfg(not(unix))]
impl Mmap {
    pub fn open(path: &std::path::Path) -> std::io::Result<Mmap> {
        let data = std::fs::read(path)?;
        if data.is_empty() {
            return Err(std::io::Error::other("empty file"));
        }
        Ok(Mmap(data))
    }

    pub fn release(&self, _range: Range<usize>) {}
}

#[cfg(not(unix))]
impl Deref for Mmap {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

/// A slice of a shared mapping (section data for the unwinder).
#[derive(Clone)]
pub struct Bytes {
    map: Arc<dyn Deref<Target = [u8]> + Send + Sync>,
    range: Range<usize>,
}

impl Bytes {
    pub fn new(map: Arc<dyn Deref<Target = [u8]> + Send + Sync>, range: Range<usize>) -> Bytes {
        Bytes { map, range }
    }
}

impl Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.map[self.range.clone()]
    }
}

/// Function names of one ELF file, by stated address (SVMA).
///
/// The symbol tables are read once, straight from the section headers, into
/// a compact index (16 bytes a function); names stay in the file and are read
/// when a sample needs them, and the table pages are handed back after the
/// index is built, so a large binary costs little resident memory.
pub struct ElfSymbols {
    map: Arc<Mmap>,
    /// (start, size, name's file offset), sorted by start.
    table: Vec<(u64, u32, u32)>,
    go: Option<GoTable>,
}

struct Section {
    kind: u32,
    name: u32,
    addr: u64,
    offset: u64,
    size: u64,
    link: u32,
}

fn sections(d: &[u8]) -> Option<Vec<Section>> {
    if d.get(0..4)? != b"\x7fELF" || d[4] != 2 || d[5] != 1 {
        return None; // ELF64 little-endian only (x86_64)
    }
    let u16_ = |at: usize| -> Option<u16> {
        Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?))
    };
    let u32_ = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
    };
    let u64_ = |at: usize| -> Option<u64> {
        Some(u64::from_le_bytes(d.get(at..at + 8)?.try_into().ok()?))
    };
    let shoff = u64_(0x28)? as usize;
    let (entsize, num) = (u16_(0x3a)? as usize, u16_(0x3c)? as usize);
    (0..num)
        .map(|i| {
            let at = shoff + i * entsize;
            Some(Section {
                name: u32_(at)?,
                kind: u32_(at + 4)?,
                addr: u64_(at + 0x10)?,
                offset: u64_(at + 0x18)?,
                size: u64_(at + 0x20)?,
                link: u32_(at + 0x28)?,
            })
        })
        .collect()
}

fn section_name<'a>(d: &'a [u8], secs: &[Section], s: &Section) -> Option<&'a [u8]> {
    let shstrndx = u16::from_le_bytes(d.get(0x3e..0x40)?.try_into().ok()?) as usize;
    let at = secs.get(shstrndx)?.offset as usize + s.name as usize;
    let rest = d.get(at..)?;
    Some(&rest[..rest.iter().take(64).position(|b| *b == 0)?])
}

impl ElfSymbols {
    pub fn load(map: Arc<Mmap>) -> Option<ElfSymbols> {
        let d: &[u8] = &map;
        let secs = sections(d)?;
        let mut table = Vec::new();
        // Where an external linker merged Go's table into another section,
        // its symbols still mark it: runtime.{pclntab,epclntab,text}.
        let mut go_syms = [None; 3];
        for s in secs.iter().filter(|s| s.kind == 2 || s.kind == 11) {
            // SHT_SYMTAB, SHT_DYNSYM: 24-byte entries, names in the linked table.
            let Some(strtab) = secs.get(s.link as usize) else {
                continue;
            };
            let Some(bytes) = d.get(s.offset as usize..(s.offset + s.size) as usize) else {
                continue;
            };
            for e in bytes.as_chunks::<24>().0 {
                let kind = e[4] & 0xf;
                let value = u64::from_le_bytes(e[8..16].try_into().unwrap());
                let name = u32::from_le_bytes(e[0..4].try_into().unwrap());
                if s.kind == 2 && value != 0 {
                    let at = (strtab.offset + name as u64) as usize;
                    if d.get(at..at + 8) == Some(b"runtime.") {
                        let rest = d.get(at + 8..at + 17).unwrap_or_default();
                        for (i, n) in [&b"pclntab\0"[..], b"epclntab\0", b"text\0"]
                            .iter()
                            .enumerate()
                        {
                            if rest.starts_with(n) {
                                go_syms[i] = Some(value);
                            }
                        }
                    }
                }
                // STT_FUNC, STT_GNU_IFUNC
                if (kind != 2 && kind != 10) || value == 0 || name == 0 {
                    continue;
                }
                let size = u64::from_le_bytes(e[16..24].try_into().unwrap());
                let at = strtab.offset + name as u64;
                if at > u32::MAX as u64 {
                    continue;
                }
                table.push((value, size.min(u32::MAX as u64) as u32, at as u32));
            }
            map.release(s.offset as usize..(s.offset + s.size) as usize);
        }
        table.sort_unstable_by_key(|t| (t.0, std::cmp::Reverse(t.1)));
        table.dedup_by_key(|t| t.0);
        table.shrink_to_fit();
        // Go's own table names Go code even when the symbol table only
        // holds the cgo part (a stripped binary).
        // Go code's start: runtime.text, else the table's own header (unless
        // a PIE leaves it to a relocation), else the .text section.
        let text_section = secs
            .iter()
            .find(|s| section_name(d, &secs, s) == Some(b".text"))
            .map(|s| s.addr);
        // External linking of a PIE names it `.data.rel.ro.gopclntab`.
        let range = secs
            .iter()
            .find(|s| section_name(d, &secs, s).is_some_and(|n| n.ends_with(b".gopclntab")))
            .map(|s| s.offset as usize..(s.offset + s.size) as usize)
            .or_else(|| {
                let (start, end) = (go_syms[0]?, go_syms[1]?);
                // The file offset of the section holding it.
                let s = secs
                    .iter()
                    .find(|s| s.kind != 8 && s.addr <= start && end <= s.addr + s.size)?;
                let off = (start - s.addr + s.offset) as usize;
                Some(off..off + (end - start) as usize)
            })
            .or_else(|| {
                // Stripped of both: find the table by its header in the
                // read-only data (magic, two zero bytes, quantum 1, 8-byte
                // pointers), the way Go's own tools do.
                secs.iter()
                    .filter(|s| {
                        s.kind == 1
                            && matches!(
                                section_name(d, &secs, s),
                                Some(b".rodata" | b".data.rel.ro" | b".noptrdata")
                            )
                    })
                    .find_map(|s| {
                        let (start, end) = (s.offset as usize, (s.offset + s.size) as usize);
                        let body = d.get(start..end)?;
                        (0..body.len().saturating_sub(64)).step_by(8).find_map(|i| {
                            let h = &body[i..i + 8];
                            let magic = u32::from_le_bytes(h[..4].try_into().ok()?);
                            (matches!(magic, 0xfffffff1 | 0xfffffff0 | 0xfffffffa | 0xfffffffb)
                                && h[4..] == [0, 0, 1, 8])
                            .then_some(start + i..end)
                        })
                    })
            });
        let go = range.and_then(|r| GoTable::new(r, d, go_syms[2], text_section));
        Some(ElfSymbols { map, table, go })
    }

    /// The mapping the symbols were read from.
    pub fn data(&self) -> &[u8] {
        &self.map
    }

    /// Whether Go's table is 1.18's or later: Go code then takes its
    /// arguments in registers.
    pub fn go_register_abi(&self) -> bool {
        self.go
            .as_ref()
            .is_some_and(|g| g.version == GoVersion::V118)
    }

    /// The address range of the function named `name`, from the symbol
    /// table or, in a stripped Go binary, Go's own table.
    pub fn function(&self, name: &str) -> Option<Range<u64>> {
        for (i, &(start, size, at)) in self.table.iter().enumerate() {
            let rest = self.map.get(at as usize..at as usize + name.len() + 1)?;
            if &rest[..name.len()] == name.as_bytes() && rest[name.len()] == 0 {
                let end = if size > 0 {
                    start + size as u64
                } else {
                    self.table.get(i + 1)?.0
                };
                return Some(start..end);
            }
        }
        let g = self.go.as_ref()?;
        let t = self.map.get(g.range.clone())?;
        (0..g.nfunc).find_map(|i| {
            let (start, _) = g.entry(t, i)?;
            (g.name(&self.map, start)? == name).then_some(())?;
            Some(start..g.entry(t, i + 1)?.0)
        })
    }

    pub fn name(&self, svma: u64) -> Option<&str> {
        if let Some(n) = self.go.as_ref().and_then(|g| g.name(&self.map, svma)) {
            return Some(n);
        }
        let i = self.table.partition_point(|t| t.0 <= svma);
        if i > 0 {
            let (start, size, at) = self.table[i - 1];
            // A size of 0 (hand-written assembly) reaches to the next symbol.
            let end = if size > 0 {
                start + size as u64
            } else {
                self.table.get(i).map_or(u64::MAX, |n| n.0)
            };
            if svma < end {
                let rest = self.map.get(at as usize..)?;
                let len = rest.iter().take(4096).position(|b| *b == 0)?;
                return std::str::from_utf8(&rest[..len]).ok();
            }
        }
        None
    }
}

/// Whether an ELF file is a Go program (its build information section).
pub fn is_go(d: &[u8]) -> bool {
    sections(d).is_some_and(|secs| {
        secs.iter()
            .any(|s| section_name(d, &secs, s) == Some(b".go.buildinfo"))
    })
}

/// The file offset of a stated address, from the PT_LOAD segment holding it.
pub fn file_offset(data: &[u8], svma: u64) -> Option<u64> {
    let file = object::File::parse(data).ok()?;
    file.segments().find_map(|seg| {
        let (off, size) = seg.file_range();
        (svma >= seg.address() && svma < seg.address() + size).then(|| svma - seg.address() + off)
    })
}

/// The base of the module in the process: the actual address of SVMA 0,
/// from the PT_LOAD segment holding `file_offset`.
pub fn bias(data: &[u8], map_start: u64, file_offset: u64) -> Option<u64> {
    let file = object::File::parse(data).ok()?;
    // An executable mapping starts at its segment's page-aligned offset,
    // which can fall inside the read-only segment before it: prefer the
    // executable segment that the page holds.
    let mut best = None;
    for seg in file.segments() {
        let (off, size) = seg.file_range();
        if file_offset >= off & !0xfff && file_offset < off + size.max(1) {
            let exec =
                matches!(seg.flags(), object::SegmentFlags::Elf { p_flags } if p_flags & 1 != 0);
            let svma = seg.address() as i128 - off as i128 + file_offset as i128;
            if best.is_none() || exec {
                best = Some(map_start.wrapping_sub(svma as u64));
                if exec {
                    break;
                }
            }
        }
    }
    best
}

/// Go's function table: `runtime.pclntab`, read in place.
struct GoTable {
    range: Range<usize>,
    version: GoVersion,
    ptr: usize,
    nfunc: usize,
    text_start: u64,
    funcname: usize,
    functab: usize,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum GoVersion {
    V12,
    V116,
    V118,
}

impl GoTable {
    fn new(
        range: Range<usize>,
        data: &[u8],
        text_symbol: Option<u64>,
        text_section: Option<u64>,
    ) -> Option<GoTable> {
        let t = data.get(range.clone())?;
        let magic = u32::from_le_bytes(t.get(0..4)?.try_into().ok()?);
        let version = match magic {
            0xfffffffb => GoVersion::V12,
            0xfffffffa => GoVersion::V116,
            0xfffffff0 | 0xfffffff1 => GoVersion::V118,
            _ => return None,
        };
        let ptr = *t.get(7)? as usize;
        if ptr != 8 && ptr != 4 {
            return None;
        }
        let word = |i: usize| -> Option<usize> {
            let at = 8 + i * ptr;
            let b = t.get(at..at + ptr)?;
            Some(if ptr == 8 {
                u64::from_le_bytes(b.try_into().ok()?) as usize
            } else {
                u32::from_le_bytes(b.try_into().ok()?) as usize
            })
        };
        let g = match version {
            GoVersion::V12 => GoTable {
                range,
                version,
                ptr,
                nfunc: word(0)?,
                text_start: 0,
                funcname: 0,
                functab: 8 + ptr,
            },
            GoVersion::V116 => GoTable {
                range,
                version,
                ptr,
                nfunc: word(0)?,
                text_start: 0,
                funcname: word(2)?,
                functab: word(6)?,
            },
            GoVersion::V118 => GoTable {
                range,
                version,
                ptr,
                nfunc: word(0)?,
                text_start: text_symbol
                    .or(Some(word(2)? as u64).filter(|t| *t != 0))
                    .or(text_section)?,
                funcname: word(3)?,
                functab: word(7)?,
            },
        };
        (g.nfunc > 0).then_some(g)
    }

    /// Entry PC and function data offset of function `i`.
    fn entry(&self, t: &[u8], i: usize) -> Option<(u64, usize)> {
        match self.version {
            GoVersion::V118 => {
                let at = self.functab + i * 8;
                let e = u32::from_le_bytes(t.get(at..at + 4)?.try_into().ok()?) as u64;
                let f = u32::from_le_bytes(t.get(at + 4..at + 8)?.try_into().ok()?) as usize;
                Some((self.text_start + e, self.functab + f))
            }
            _ => {
                let at = self.functab + i * 2 * self.ptr;
                let rd = |a: usize| -> Option<u64> {
                    let b = t.get(a..a + self.ptr)?;
                    Some(if self.ptr == 8 {
                        u64::from_le_bytes(b.try_into().ok()?)
                    } else {
                        u32::from_le_bytes(b.try_into().ok()?) as u64
                    })
                };
                let e = rd(at)?;
                let f = rd(at + self.ptr)? as usize;
                let f = if self.version == GoVersion::V116 {
                    self.functab + f
                } else {
                    f
                };
                Some((e, f))
            }
        }
    }

    fn name<'a>(&self, data: &'a [u8], pc: u64) -> Option<&'a str> {
        let t = data.get(self.range.clone())?;
        let (first, _) = self.entry(t, 0)?;
        let (end, _) = self.entry(t, self.nfunc)?;
        if pc < first || pc >= end {
            return None;
        }
        let (mut lo, mut hi) = (0usize, self.nfunc);
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if self.entry(t, mid)?.0 <= pc {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let (_, func) = self.entry(t, lo)?;
        // _func: entry (uint32 offset since 1.18, else a pointer), then nameOff int32.
        let name_at = func
            + if self.version == GoVersion::V118 {
                4
            } else {
                self.ptr
            };
        let name_off = i32::from_le_bytes(t.get(name_at..name_at + 4)?.try_into().ok()?) as usize;
        let start = self.funcname + name_off;
        let rest = t.get(start..)?;
        let len = rest.iter().position(|b| *b == 0)?;
        std::str::from_utf8(&rest[..len]).ok()
    }
}

/// Kernel symbols from `/proc/kallsyms` (text symbols only), names in one
/// buffer.
#[derive(Default)]
pub struct Kallsyms {
    table: Vec<(u64, u32)>,
    names: String,
}

impl Kallsyms {
    pub fn parse(text: &str) -> Kallsyms {
        let mut k = Kallsyms::default();
        for l in text.lines() {
            let mut it = l.split_whitespace();
            let (Some(addr), Some(kind), Some(name)) = (it.next(), it.next(), it.next()) else {
                continue;
            };
            let Ok(addr) = u64::from_str_radix(addr, 16) else {
                continue;
            };
            if addr == 0 || !matches!(kind, "t" | "T" | "w" | "W") {
                continue;
            }
            k.table.push((addr, k.names.len() as u32));
            k.names.push_str(name);
            k.names.push('\0');
        }
        k.table.sort_unstable_by_key(|t| t.0);
        k.table.shrink_to_fit();
        k.names.shrink_to_fit();
        k
    }

    pub fn name(&self, addr: u64) -> Option<&str> {
        let i = self.table.partition_point(|t| t.0 <= addr);
        let at = self.table.get(i.checked_sub(1)?)?.1 as usize;
        let rest = self.names.get(at..)?;
        Some(&rest[..rest.find('\0')?])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_names_by_address() {
        let k = Kallsyms::parse(
            "ffffffff81000000 T _stext\nffffffff81001000 t do_syscall_64\nffffffff81002000 d some_data\nffffffff81003000 T entry_SYSCALL_64\n",
        );
        assert_eq!(k.name(0xffffffff81001234), Some("do_syscall_64"));
        assert_eq!(k.name(0xffffffff81002100), Some("do_syscall_64"));
        assert_eq!(k.name(0xffffffff81003001), Some("entry_SYSCALL_64"));
        assert_eq!(k.name(0x1000), None);
    }

    #[test]
    fn names_from_this_test_binary() {
        let exe = std::env::current_exe().unwrap();
        let Ok(map) = Mmap::open(&exe) else { return };
        let map = Arc::new(map);
        // Mach-O on a Mac: only ELF is read.
        if !map.starts_with(b"\x7fELF") {
            return;
        }
        let syms = ElfSymbols::load(map).unwrap();
        assert!(!syms.table.is_empty());
        let (start, _, _) = syms.table[syms.table.len() / 2];
        assert!(syms.name(start).is_some());
    }

    /// A hand-made Go 1.18+ table: two functions.
    #[test]
    fn go_function_table() {
        let mut t = Vec::new();
        t.extend_from_slice(&0xfffffff1u32.to_le_bytes());
        t.extend_from_slice(&[0, 0, 1, 8]);
        let header = 8 + 8 * 8;
        let funcname = header;
        let names = b"main.main\0runtime.goexit\0";
        let functab = funcname + names.len();
        // nfunc, nfiles, textStart, funcnameOffset, cuOffset, filetabOffset, pctabOffset, pclnOffset
        for w in [2u64, 0, 0x401000, funcname as u64, 0, 0, 0, functab as u64] {
            t.extend_from_slice(&w.to_le_bytes());
        }
        t.extend_from_slice(names);
        // functab: 3 entries (entryOff, funcOff), then two _func records.
        let funcs = 3 * 8;
        for (e, f) in [(0u32, funcs as u32), (0x100, funcs as u32 + 8), (0x200, 0)] {
            t.extend_from_slice(&e.to_le_bytes());
            t.extend_from_slice(&f.to_le_bytes());
        }
        for (e, n) in [(0u32, 0i32), (0x100, 10)] {
            t.extend_from_slice(&e.to_le_bytes());
            t.extend_from_slice(&n.to_le_bytes());
        }
        let g = GoTable::new(0..t.len(), &t, None, None).unwrap();
        assert_eq!(g.name(&t, 0x401010), Some("main.main"));
        assert_eq!(g.name(&t, 0x4011ff), Some("runtime.goexit"));
        assert_eq!(g.name(&t, 0x401200), None);
    }
}
