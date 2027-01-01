//! A database's own certificate authority and certificate. Made once and kept, so clients that trust the authority
//! keep working.

use std::net::IpAddr;

use anyhow::Context;
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType};
use x509_parser::{extensions::GeneralName, pem::parse_x509_pem};

use crate::{deploy::log::Log, machine::Machine};

const FILES: [(&str, u32); 4] = [("ca.crt", 0o644), ("server.crt", 0o644), ("server.key", 0o600), ("server.pem", 0o600)];

pub fn dir(m: &Machine, service_id: &str) -> String {
    m.path(&format!("services/{service_id}/tls"))
}

fn authority_key(m: &Machine, service_id: &str) -> String {
    // Beside the mounted folder: the database does not need it.
    m.path(&format!("services/{service_id}/tls-ca/ca.key"))
}

fn params(name: &str, san: Vec<SanType>) -> CertificateParams {
    let mut p = CertificateParams::default();
    p.distinguished_name = DistinguishedName::new();
    p.distinguished_name.push(DnType::CommonName, name);
    p.subject_alt_names = san;
    let now = std::time::SystemTime::now();
    p.not_before = (now - std::time::Duration::from_secs(3600)).into();
    p.not_after = (now + std::time::Duration::from_secs(3650 * 86_400)).into();
    p
}

/// For the server and, since members of a MongoDB replica set show it to each other, for clients.
fn issue(issuer: &Issuer<'_, KeyPair>, name: &str, san: Vec<SanType>) -> anyhow::Result<(String, String)> {
    let mut p = params(name, san);
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth, ExtendedKeyUsagePurpose::ClientAuth];
    let key = KeyPair::generate()?;
    Ok((p.signed_by(&key, issuer)?.pem(), key.serialize_pem()))
}

async fn write(m: &Machine, service_id: &str, cert: &str, key: &str) -> anyhow::Result<()> {
    let dir = dir(m, service_id);
    m.write(&format!("{dir}/server.crt"), cert, Some(0o644)).await?;
    m.write(&format!("{dir}/server.key"), key, Some(0o600)).await?;
    m.write(&format!("{dir}/server.pem"), format!("{cert}{key}"), Some(0o600)).await?;
    Ok(())
}

pub async fn ensure(m: &Machine, service_id: &str, names: &[&str], log: &Log) -> anyhow::Result<()> {
    let dir = dir(m, service_id);
    if m.exists(&format!("{dir}/server.pem")).await? && m.exists(&format!("{dir}/ca.crt")).await? {
        return Ok(());
    }
    log.line("Creating a certificate authority and server certificate for TLS");
    let mut seen: Vec<&str> = Vec::new();
    for n in names.iter().filter(|n| !n.is_empty()) {
        if !seen.contains(n) {
            seen.push(n);
        }
    }
    let san =
        seen.iter().map(|n| Ok(n.parse::<IpAddr>().map_or_else(|_| (*n).try_into().map(SanType::DnsName), |ip| Ok(SanType::IpAddress(ip)))?)).collect::<anyhow::Result<_>>()?;
    let mut p = params(&format!("Serve database CA {service_id}"), Vec::new());
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign, KeyUsagePurpose::DigitalSignature];
    let key = KeyPair::generate()?;
    let (ca, ca_key) = (p.self_signed(&key)?.pem(), key.serialize_pem());
    let (cert, server_key) = issue(&Issuer::new(p, key), seen.first().unwrap_or(&"database"), san)?;
    m.write(&format!("{dir}/ca.crt"), ca, Some(0o644)).await?;
    m.write(&authority_key(m, service_id), ca_key, Some(0o600)).await?;
    // The last file last: the ones before are there when it is.
    write(m, service_id, &cert, &server_key).await
}

/// The certificate clients check the database with. None before TLS was turned on.
pub async fn authority(m: &Machine, service_id: &str) -> anyhow::Result<Option<String>> {
    let file = format!("{}/ca.crt", dir(m, service_id));
    if m.exists(&file).await? { Ok(Some(m.read_text(&file).await?)) } else { Ok(None) }
}

/// Whether a certificate is for servers only, and the names it has.
fn server_only(pem: &str) -> anyhow::Result<Option<(String, Vec<SanType>)>> {
    let (_, block) = parse_x509_pem(pem.as_bytes())?;
    let cert = block.parse_x509()?;
    if cert.extended_key_usage()?.is_none_or(|u| u.value.client_auth || u.value.any) {
        return Ok(None);
    }
    let name = cert.subject().iter_common_name().next().and_then(|n| n.as_str().ok()).unwrap_or("database").to_owned();
    let mut san = Vec::new();
    for n in cert.subject_alternative_name()?.iter().flat_map(|s| &s.value.general_names) {
        match n {
            GeneralName::DNSName(n) => san.push(SanType::DnsName((*n).try_into()?)),
            GeneralName::IPAddress(b) => {
                let ip = <[u8; 4]>::try_from(*b).map(IpAddr::from).or_else(|_| <[u8; 16]>::try_from(*b).map(IpAddr::from));
                san.extend(ip.map(SanType::IpAddress));
            }
            _ => {}
        }
    }
    Ok(Some((name, san)))
}

/// A certificate from before it was for clients too is issued again by the same authority, for the same names.
/// True when it was: the database restarts to load it.
pub async fn for_clients(m: &Machine, service_id: &str, log: &Log) -> anyhow::Result<bool> {
    let dir = dir(m, service_id);
    let file = format!("{dir}/server.crt");
    if !m.exists(&file).await? {
        return Ok(false);
    }
    let Some((name, san)) = server_only(&m.read_text(&file).await?)? else { return Ok(false) };
    let key = m.read_text(&authority_key(m, service_id)).await.context("The database's certificate authority key is missing: turn TLS off and on again to create a new one.")?;
    log.line("Renewing the database's certificate so replica set members can use it too");
    let issuer = Issuer::from_ca_cert_pem(&m.read_text(&format!("{dir}/ca.crt")).await?, KeyPair::from_pem(&key)?)?;
    let (cert, key) = issue(&issuer, &name, san)?;
    write(m, service_id, &cert, &key).await?;
    Ok(true)
}

/// The files on another server too, for a replica there.
pub async fn copy(from: &Machine, to: &Machine, service_id: &str) -> anyhow::Result<()> {
    if from.row.id == to.row.id {
        return Ok(());
    }
    for (name, mode) in FILES {
        let content = from.read_text(&format!("{}/{name}", dir(from, service_id))).await?;
        to.write(&format!("{}/{name}", dir(to, service_id)), content, Some(mode)).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_authority_of_openssl_still_signs() {
        let run = |args: &str| {
            let out = std::process::Command::new("sh").arg("-c").arg(args).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        };
        let dir = std::env::temp_dir().join(crate::common::ids::new_id());
        std::fs::create_dir(&dir).unwrap();
        run(&format!(
            "cd {} && openssl req -x509 -newkey rsa:2048 -nodes -days 9 -keyout ca.key -out ca.crt -subj '/CN=old CA' && openssl req -new -newkey rsa:2048 -nodes -keyout s.key -out s.csr -subj /CN=db && printf 'subjectAltName=DNS:db,IP:10.0.0.1\\nextendedKeyUsage=serverAuth\\n' > e && openssl x509 -req -in s.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 9 -out s.crt -extfile e",
            dir.display()
        ));
        let read = |n: &str| std::fs::read_to_string(dir.join(n)).unwrap();
        let (name, san) = server_only(&read("s.crt")).unwrap().unwrap();
        assert_eq!((name.as_str(), san.len()), ("db", 2));
        let issuer = Issuer::from_ca_cert_pem(&read("ca.crt"), KeyPair::from_pem(&read("ca.key")).unwrap()).unwrap();
        let (cert, _) = issue(&issuer, &name, san).unwrap();
        assert!(server_only(&cert).unwrap().is_none());
        std::fs::write(dir.join("n.crt"), cert).unwrap();
        run(&format!("cd {} && openssl verify -CAfile ca.crt -verify_hostname db n.crt", dir.display()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
