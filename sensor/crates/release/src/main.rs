//! `artemis-release`: makes the release key and signs with it. The publishing
//! scripts call it; see "Signed releases" in the README.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    process::ExitCode,
};

use artemis_release::{check, encode, sign};
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};

const USAGE: &str = "artemis-release keygen KEY_FILE
artemis-release public KEY_FILE
artemis-release sign KEY_FILE image|linux|windows VERSION DIGEST
artemis-release check image|linux|windows VERSION DIGEST SIGNATURE";

fn public(pkcs8: &[u8]) -> Result<String, String> {
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|e| format!("private key: {e}"))?;
    Ok(encode(pair.public_key().as_ref()))
}

fn read(path: &str) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| format!("{path}: {e}"))
}

fn run(args: &[&str]) -> Result<String, String> {
    match args {
        ["keygen", path] => {
            let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                .map_err(|e| format!("making a key: {e}"))?;
            let mut options = OpenOptions::new();
            // Never over an existing key: agents in the field trust it.
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options
                .open(path)
                .and_then(|mut file| {
                    file.write_all(pkcs8.as_ref())?;
                    file.sync_all()
                })
                .map_err(|e| format!("{path}: {e}"))?;
            public(pkcs8.as_ref())
        }
        ["public", path] => public(&read(path)?),
        ["sign", path, kind @ ("image" | "linux" | "windows"), version, digest] => {
            let signature = sign(&read(path)?, kind, version, digest)?;
            // A signature no agent would accept must not be published.
            check(kind, version, digest, &signature)?;
            Ok(signature)
        }
        ["check", kind, version, digest, signature] => {
            check(kind, version, digest, signature).map(|()| "ok".into())
        }
        _ => Err(USAGE.into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
