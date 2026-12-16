//! Where Go's crypto/tls is probed: `(*Conn).Write` and `(*Conn).Read`,
//! found by name in the symbol table or, in a stripped binary, Go's own
//! function table. Go moves goroutine stacks, which a uretprobe's rewritten
//! return address does not survive, so each function is probed at its entry
//! and at every RET instead.

use crate::profiler::symbols::{self, ElfSymbols, Mmap};

pub const WRITE: &str = "crypto/tls.(*Conn).Write";
pub const READ: &str = "crypto/tls.(*Conn).Read";

/// A function's probe points, as file offsets.
#[derive(Debug, PartialEq)]
pub struct Points {
    pub entry: u64,
    pub returns: Vec<u64>,
}

/// Write's and Read's points in a Go program that links crypto/tls and
/// passes arguments in registers (Go 1.18 and later; the probes read them).
pub fn find(path: &std::path::Path) -> Option<(Points, Points)> {
    let map = std::sync::Arc::new(Mmap::open(path).ok()?);
    if !symbols::is_go(&map) {
        return None;
    }
    let sym = ElfSymbols::load(map)?;
    if !sym.go_register_abi() {
        return None;
    }
    Some((points(&sym, WRITE)?, points(&sym, READ)?))
}

fn points(sym: &ElfSymbols, name: &str) -> Option<Points> {
    let range = sym.function(name)?;
    let data = sym.data();
    let entry = symbols::file_offset(data, range.start)?;
    let code = data.get(entry as usize..(entry + (range.end - range.start)) as usize)?;
    let returns: Vec<u64> = returns(code, range.start)
        .into_iter()
        .map(|at| entry + at as u64)
        .collect();
    (!returns.is_empty()).then_some(Points { entry, returns })
}

/// Offsets of the RET instructions in x86-64 code that starts at `ip`.
pub fn returns(code: &[u8], ip: u64) -> Vec<usize> {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic};
    let mut decoder = Decoder::with_ip(64, code, ip, DecoderOptions::NONE);
    let mut out = Vec::new();
    while decoder.can_decode() {
        let at = decoder.position();
        if decoder.decode().mnemonic() == Mnemonic::Ret {
            out.push(at);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ret_instructions_count_not_ret_bytes() {
        let code = [
            0x48, 0x83, 0xc4, 0x18, // add rsp, 0x18
            0x5d, // pop rbp
            0xc3, // ret
            0xb8, 0xc3, 0x00, 0x00, 0x00, // mov eax, 0xc3
            0xc3, // ret
            0xcc, 0xcc, // int3 padding
        ];
        assert_eq!(returns(&code, 0x401000), vec![5, 11]);
    }

    /// A stripped Go program built for linux/amd64 (`ARTEMIS_GO_TLS_BINARY`).
    #[test]
    #[ignore]
    fn a_stripped_go_binary_names_both_functions() {
        let path = std::env::var("ARTEMIS_GO_TLS_BINARY").expect("ARTEMIS_GO_TLS_BINARY");
        let (write, read) = find(std::path::Path::new(&path)).expect("crypto/tls found");
        assert!(!write.returns.is_empty() && !read.returns.is_empty());
        assert!(write.returns.iter().all(|r| *r > write.entry));
    }
}
