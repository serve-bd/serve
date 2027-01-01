//! The project folder the CLI uploads, a.tar.gz. Every entry is checked before it is written: no absolute paths, no
//! `.`, no devices, links only to places inside, and nothing is ever written through a link of the archive.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufReader, Read},
    path::Path,
};

use anyhow::{Context, bail};
use flate2::read::GzDecoder;
use tar::{Archive, EntryType};

const MOST_ENTRIES: usize = 1_000_000;
/// The disk is looked at each time this much was written.
const LOOK: u64 = 64 * 1024 * 1024;

#[derive(Debug, Default, PartialEq)]
pub struct Summary {
    pub files: u64,
    pub bytes: u64,
}

/// The entry's path inside the folder; empty for the folder itself.
fn entry_path(name: &str) -> anyhow::Result<String> {
    let drive = name.as_bytes().get(1) == Some(&b':') && name.as_bytes()[0].is_ascii_alphabetic();
    if name.starts_with('/') || drive || name.contains('\\') {
        bail!("The upload has an absolute path: {name}.");
    }
    let parts: Vec<&str> = name.split('/').filter(|p| !matches!(*p, "" | ".")).collect();
    if parts.contains(&"..") {
        bail!("The upload has a path that leads outside the folder: {name}.");
    }
    Ok(parts.join("/"))
}

/// Whether a link stays inside the folder. `..` out of another link does not count as inside: `a -> .` with
/// `b -> a/../etc` reads as `etc` but leads out.
fn link_stays(entry: &str, target: &str, links: &HashMap<String, String>) -> bool {
    if target.is_empty() || target.starts_with('/') {
        return false;
    }
    let mut at: Vec<&str> = entry.split('/').collect();
    at.pop();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                let through = (1..=at.len()).any(|n| links.contains_key(&at[..n].join("/")));
                if through || at.pop().is_none() {
                    return false;
                }
            }
            part => at.push(part),
        }
    }
    true
}

/// Reads an archive to its end, and writes it into `into` when that is given. `room`: called while it writes,
/// to stop before the disk is full.
fn read(file: impl Read, into: Option<&Path>, room: &dyn Fn() -> bool) -> anyhow::Result<Summary> {
    let mut archive = Archive::new(GzDecoder::new(file));
    let (mut links, mut files) = (HashMap::new(), HashSet::new());
    let (mut out, mut looked, mut count) = (Summary::default(), 0, 0);
    for entry in archive.entries()? {
        let mut entry = entry.context("The upload is not a valid tar archive.")?;
        let kind = entry.header().entry_type();
        if kind == EntryType::XGlobalHeader {
            continue;
        }
        count += 1;
        if count > MOST_ENTRIES {
            bail!("The upload has more than 1,000,000 entries. Leave generated folders out with .serveignore.");
        }
        let name = String::from_utf8(entry.path_bytes().into_owned()).context("The upload has an invalid file name.")?;
        let target = entry.link_name_bytes().map(|l| String::from_utf8_lossy(&l).into_owned()).unwrap_or_default();
        if name.len() > 4096 || target.len() > 4096 {
            bail!("The upload has a path name longer than 4096 characters.");
        }
        let path = entry_path(&name)?;
        let parts: Vec<&str> = path.split('/').collect();
        if !path.is_empty() && (1..=parts.len()).any(|n| links.contains_key(&parts[..n].join("/"))) {
            bail!("The upload writes through a symlink: {name}.");
        }
        match kind {
            EntryType::Regular | EntryType::Continuous => {
                out.files += 1;
                out.bytes += entry.size();
                files.insert(path.clone());
            }
            EntryType::Directory => drop(files.remove(&path)),
            EntryType::Symlink => {
                if !link_stays(&path, &target, &links) {
                    bail!("The upload has a symlink that points outside the folder: {name} -> {target}.");
                }
                files.remove(&path);
                links.insert(path.clone(), target);
            }
            EntryType::Link => {
                let of = entry_path(&target)?;
                if of == path || !files.contains(&of) {
                    bail!("The upload has a hard link to a file it does not hold: {name} -> {target}.");
                }
                out.files += 1;
                files.insert(path.clone());
            }
            _ => bail!("The upload has a device or other special file, which is not allowed: {name}."),
        }
        if let Some(into) = into.filter(|_| !path.is_empty()) {
            // Checks the place on the disk once more.
            if !entry.unpack_in(into)? {
                bail!("The upload has a path that leads outside the folder: {name}.");
            }
            if out.bytes - looked >= LOOK {
                looked = out.bytes;
                if !room() {
                    bail!("The server's disk ran out of room while unpacking the upload.");
                }
            }
        }
    }
    // A link that came later can change where an earlier one leads.
    if let Some((entry, target)) = links.iter().find(|(entry, target)| !link_stays(entry, target, &links)) {
        bail!("The upload has a symlink that points outside the folder: {entry} -> {target}.");
    }
    Ok(out)
}

/// Checks an archive without writing anything.
pub async fn check(file: &Path) -> anyhow::Result<Summary> {
    let file = File::open(file)?;
    tokio::task::spawn_blocking(move || read(BufReader::new(file), None, &|| true)).await?
}

/// Unpacks an archive into an empty folder.
pub async fn unpack(file: &Path, into: &Path) -> anyhow::Result<Summary> {
    let (file, into) = (File::open(file)?, into.to_owned());
    tokio::task::spawn_blocking(move || read(BufReader::new(file), Some(&into), &|| super::volumes::has_room(&into, 0))).await?
}

#[cfg(test)]
mod tests {
    use flate2::{Compression, write::GzEncoder};
    use tar::{Builder, Header};

    use super::*;

    type Entry<'a> = (&'a str, EntryType, &'a str);

    fn pack(entries: &[Entry<'_>]) -> Vec<u8> {
        let mut b = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (name, kind, content) in entries {
            let mut h = Header::new_gnu();
            h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            h.set_entry_type(*kind);
            h.set_mode(0o644);
            let is_file = *kind == EntryType::Regular;
            if !is_file {
                h.as_old_mut().linkname[..content.len()].copy_from_slice(content.as_bytes());
            }
            h.set_size(if is_file { content.len() as u64 } else { 0 });
            h.set_cksum();
            b.append(&h, if is_file { content.as_bytes() } else { b"" }).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn unpacks_only_inside() {
        use EntryType::{Directory, Fifo, Link, Regular, Symlink};
        let dir = std::env::temp_dir().join(crate::common::ids::new_id());
        std::fs::create_dir(&dir).unwrap();
        let good = pack(&[("./", Directory, ""), ("src/a.js", Regular, "hi"), ("b", Link, "src/a.js"), ("src/l", Symlink, "../b")]);
        assert_eq!(read(good.as_slice(), Some(&dir), &|| true).unwrap(), Summary { files: 2, bytes: 2 });
        assert_eq!(std::fs::read_to_string(dir.join("src/l")).unwrap(), "hi");
        std::fs::remove_dir_all(&dir).unwrap();
        for bad in [
            vec![("/etc/x", Regular, "")],
            vec![("a/../../x", Regular, "")],
            vec![("l", Symlink, "/etc")],
            vec![("l", Symlink, "../x")],
            vec![("a", Symlink, "."), ("b", Symlink, "a/../etc")],
            vec![("b", Symlink, "a/../etc"), ("a", Symlink, ".")],
            vec![("l", Symlink, "sub"), ("l/x", Regular, "")],
            vec![("h", Link, "nope")],
            vec![("p", Fifo, "")],
        ] {
            assert!(read(pack(&bad).as_slice(), None, &|| true).is_err(), "{:?}", bad.iter().map(|b| (b.0, b.2)).collect::<Vec<_>>());
        }
        assert!(read(&b"no archive"[..], None, &|| true).is_err());
    }
}
