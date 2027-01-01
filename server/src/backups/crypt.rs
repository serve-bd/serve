//! Backups with a passphrase. The format is that of `openssl enc -aes-256-cbc
//! -pbkdf2 -iter 600000`, so a backup can be read without Serve. Its checksum is looked at before; what comes out
//! must also start like the kind of file its name says, since a wrong passphrase passes the padding check about
//! once in 256 tries.

use std::{
    fs::File,
    io::{BufReader, BufWriter, Read, Write},
    path::Path,
};

use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use anyhow::bail;
use sha2::Sha256;

use crate::common::crypto::Cipher;

const MAGIC: &[u8] = b"Salted__";
const ROUNDS: u32 = 600_000;
/// What openssl uses when nobody says a number.
const OPENSSL_ROUNDS: u32 = 10_000;
pub const SUFFIX: &str = ".enc";
const CHUNK: usize = 64 * 1024;

/// Which passphrase a backup was made with, without storing it. Never sent to the browser.
pub fn hint(cipher: &Cipher, passphrase: &str) -> String {
    cipher.keyed(&format!("serve-backup-key:{passphrase}"))[..12].to_owned()
}

fn key(passphrase: &str, salt: &[u8], rounds: u32) -> ([u8; 32], [u8; 16]) {
    let mut out = [0; 48];
    pbkdf2::pbkdf2_hmac::<Sha256>(passphrase.as_bytes(), salt, rounds, &mut out);
    (out[..32].try_into().expect("32 bytes"), out[32..].try_into().expect("16 bytes"))
}

/// Fills a buffer as far as the file goes.
fn fill(from: &mut impl Read, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buffer.len() {
        match from.read(&mut buffer[n..])? {
            0 => break,
            more => n += more,
        }
    }
    Ok(n)
}

fn encrypt_now(from: &Path, to: &Path, passphrase: &str) -> anyhow::Result<()> {
    let salt: [u8; 8] = rand::random();
    let (key, iv) = key(passphrase, &salt, ROUNDS);
    let mut cipher = cbc::Encryptor::<aes::Aes256>::new(&key.into(), &iv.into());
    let (mut from, mut to) = (BufReader::new(File::open(from)?), BufWriter::new(File::create(to)?));
    to.write_all(MAGIC)?;
    to.write_all(&salt)?;
    let mut buffer = vec![0; CHUNK];
    loop {
        let n = fill(&mut from, &mut buffer)?;
        if n == CHUNK {
            let (blocks, _) = aes::Block::slice_as_chunks_mut(&mut buffer);
            cipher.encrypt_blocks(blocks);
            to.write_all(&buffer)?;
            continue;
        }
        // The last piece gets its padding.
        to.write_all(&cipher.encrypt_padded_vec::<Pkcs7>(&buffer[..n]))?;
        to.flush()?;
        return Ok(());
    }
}

/// False: the passphrase is not the one.
fn decrypt_with(from: &Path, to: &Path, key: [u8; 32], iv: [u8; 16]) -> anyhow::Result<bool> {
    let mut cipher = cbc::Decryptor::<aes::Aes256>::new(&key.into(), &iv.into());
    let mut file = BufReader::new(File::open(from)?);
    file.read_exact(&mut [0; 16])?;
    let mut to = BufWriter::new(File::create(to)?);
    // One piece is always kept back: the last one has the padding.
    let (mut now, mut next) = (vec![0; CHUNK], vec![0; CHUNK]);
    let mut n = fill(&mut file, &mut now)?;
    loop {
        let more = if n == CHUNK { fill(&mut file, &mut next)? } else { 0 };
        if more == 0 {
            let Ok(end) = cipher.decrypt_padded_vec::<Pkcs7>(&now[..n]) else { return Ok(false) };
            to.write_all(&end)?;
            to.flush()?;
            return Ok(true);
        }
        let (blocks, _) = aes::Block::slice_as_chunks_mut(&mut now);
        cipher.decrypt_blocks(blocks);
        to.write_all(&now)?;
        std::mem::swap(&mut now, &mut next);
        n = more;
    }
}

/// Whether a file starts like its name says. Every dump Serve writes has a head; SQL has none, so it must at
/// least be text. None: a kind this does not know.
fn starts_as_named(name: &str, head: &[u8]) -> Option<bool> {
    let name = name.to_lowercase();
    let ends = |all: &[&str]| all.iter().any(|e| name.ends_with(e));
    if ends(&[".gz", ".tgz"]) {
        return Some(head.len() >= 10 && head[..3] == [0x1f, 0x8b, 8] && head[3] & 0xe0 == 0);
    }
    if ends(&[".rdb"]) {
        return Some(head.starts_with(b"REDIS") || head.starts_with(b"VALKEY"));
    }
    if ends(&[".tar"]) {
        // Every tar has the sum of its head in it, counted with that field as spaces.
        let sum: u32 = head.iter().enumerate().map(|(i, b)| if (148..156).contains(&i) { 32 } else { u32::from(*b) }).sum();
        let written = head.get(148..156).and_then(|f| u32::from_str_radix(std::str::from_utf8(f).ok()?.trim_matches(['\0', ' ']), 8).ok());
        return Some(head.len() == 512 && written == Some(sum));
    }
    if ends(&[".sql", ".dump", ".dmp", ".backup"]) {
        return Some(head.starts_with(b"PGDMP") || (!head.is_empty() && head.iter().all(|b| *b >= 32 || (9..=13).contains(b))));
    }
    None
}

fn decrypt_now(from: &Path, to: &Path, passphrase: &str) -> anyhow::Result<()> {
    let mut head = [0; 16];
    if fill(&mut File::open(from)?, &mut head)? < 16 || head[..8] != *MAGIC {
        bail!("This file is not an encrypted backup.");
    }
    let mut unlike = false;
    for rounds in [ROUNDS, OPENSSL_ROUNDS] {
        let (key, iv) = key(passphrase, &head[8..], rounds);
        if decrypt_with(from, to, key, iv)? {
            let mut start = vec![0; 512];
            let n = fill(&mut File::open(to)?, &mut start)?;
            if starts_as_named(&to.to_string_lossy(), &start[..n]) != Some(false) {
                return Ok(());
            }
            unlike = true;
        }
        std::fs::remove_file(to)?;
    }
    bail!("The passphrase does not match this backup{}.", if unlike { ", or the file is not the kind its name says" } else { "" })
}

async fn aside(from: &Path, to: &Path, passphrase: &str, work: fn(&Path, &Path, &str) -> anyhow::Result<()>) -> anyhow::Result<()> {
    let (from, to, passphrase) = (from.to_owned(), to.to_owned(), passphrase.to_owned());
    tokio::task::spawn_blocking(move || work(&from, &to, &passphrase)).await?
}

pub async fn encrypt(from: &Path, to: &Path, passphrase: &str) -> anyhow::Result<()> {
    aside(from, to, passphrase, encrypt_now).await
}

/// `to` has to end like the backup itself (.sql.gz, .dump): it says what the content looks like.
pub async fn decrypt(from: &Path, to: &Path, passphrase: &str) -> anyhow::Result<()> {
    aside(from, to, passphrase, decrypt_now).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openssl_reads_it_and_the_other_way() {
        let dir = std::env::temp_dir().join(crate::common::ids::new_id());
        std::fs::create_dir(&dir).unwrap();
        let at = |n: &str| dir.join(n);
        let openssl = |args: &str| {
            let out =
                std::process::Command::new("sh").arg("-c").arg(format!("cd {} && openssl enc -aes-256-cbc -pbkdf2 -pass pass:secret {args}", dir.display())).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        };
        // Sizes around a block and around a piece.
        for size in [0, 1, 16, 17, CHUNK - 1, CHUNK, CHUNK + 1, CHUNK * 2] {
            let text = "select 1;\n".repeat(size / 10 + 1).into_bytes()[..size].to_vec();
            std::fs::write(at("a.sql"), &text).unwrap();
            encrypt_now(&at("a.sql"), &at("a.sql.enc"), "secret").unwrap();
            openssl("-d -iter 600000 -in a.sql.enc -out b.sql");
            assert_eq!(std::fs::read(at("b.sql")).unwrap(), text, "{size}");
            if size > 0 {
                openssl("-in a.sql -out c.sql.enc");
                decrypt_now(&at("c.sql.enc"), &at("d.sql"), "secret").unwrap();
                assert_eq!(std::fs::read(at("d.sql")).unwrap(), text, "{size}");
            }
        }
        assert!(decrypt_now(&at("a.sql.enc"), &at("e.sql"), "wrong").unwrap_err().to_string().starts_with("The passphrase does not match"));
        assert!(!at("e.sql").exists());
        // The right passphrase for a file with another name.
        assert!(decrypt_now(&at("a.sql.enc"), &at("e.sql.gz"), "secret").unwrap_err().to_string().contains("not the kind"));
        assert!(decrypt_now(&at("a.sql"), &at("e.sql"), "x").unwrap_err().to_string().contains("not an encrypted"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
