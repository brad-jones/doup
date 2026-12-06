//! A throwaway certificate authority that lives only in the sidecar proxy, used to mint a certificate for every host a
//! plugin connects to. Only the CA's certificate ever leaves the process.

use crate::util::random_hex;
use rcgen::{
  BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose,
  PKCS_ECDSA_P256_SHA256, SerialNumber,
};
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use time::{Duration, OffsetDateTime};

const LEAF_LIFETIME: Duration = Duration::days(7);
const MAX_LEAVES: usize = 1000;

/// Every way minting a certificate can fail.
#[derive(Debug, thiserror::Error)]
pub enum CaError {
  #[error("failed to generate a certificate")]
  Generate(#[from] rcgen::Error),

  #[error("failed to build the TLS config")]
  Tls(#[from] rustls::Error),
}

/// See the [module docs](self).
pub struct CertAuthority {
  issuer: Issuer<'static, KeyPair>,
  cert_pem: String,
  cert_der: CertificateDer<'static>,
  /// One key for every leaf is enough, they're all only trusted through the CA.
  leaf_key: KeyPair,
  leaves: Mutex<Leaves>,
}

#[derive(Default)]
struct Leaves {
  by_host: HashMap<String, (OffsetDateTime, Arc<ServerConfig>)>,
  order: VecDeque<String>,
}

fn serial() -> SerialNumber {
  let mut bytes = hex::decode(random_hex(16)).unwrap_or_default();
  if let Some(first) = bytes.first_mut() {
    *first &= 0x7f;
  }
  SerialNumber::from_slice(&bytes)
}

impl CertAuthority {
  /// Creates a new CA, valid for a year.
  ///
  /// # Errors
  ///
  /// [`CaError`] when generating a key or the certificate fails.
  pub fn new() -> Result<Self, CaError> {
    let now = OffsetDateTime::now_utc();
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let mut params = CertificateParams::default();
    params.serial_number = Some(serial());
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, format!("doup proxy CA {}", random_hex(4)));
    params.distinguished_name.push(DnType::OrganizationName, "doup");
    params.not_before = now - Duration::days(1);
    params.not_after = now + Duration::days(365);
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let cert = params.self_signed(&key)?;
    Ok(Self {
      cert_pem: cert.pem(),
      cert_der: cert.der().clone(),
      issuer: Issuer::new(params, key),
      leaf_key: KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?,
      leaves: Mutex::default(),
    })
  }

  /// The CA's certificate, which plugins must trust.
  pub fn cert_pem(&self) -> &str {
    &self.cert_pem
  }

  /// A TLS server config presenting a certificate for `host`, minted on first use & reused until it's close to
  /// expiring.
  ///
  /// # Errors
  ///
  /// [`CaError`] when minting the certificate fails, eg: `host` is not a valid DNS name.
  pub fn server_config(&self, host: &str) -> Result<Arc<ServerConfig>, CaError> {
    let host = crate::rules::normalize_host(host);
    let now = OffsetDateTime::now_utc();
    let mut leaves = self.leaves.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((expires, config)) = leaves.by_host.get(&host)
      && *expires > now + Duration::days(1)
    {
      let config = config.clone();
      leaves.order.retain(|known| *known != host);
      leaves.order.push_back(host);
      return Ok(config);
    }

    let expires = now + LEAF_LIFETIME;
    let config = Arc::new(self.mint(&host, now, expires)?);
    if leaves.by_host.insert(host.clone(), (expires, config.clone())).is_none() {
      leaves.order.push_back(host);
    }
    while leaves.order.len() > MAX_LEAVES {
      if let Some(oldest) = leaves.order.pop_front() {
        leaves.by_host.remove(&oldest);
      }
    }
    Ok(config)
  }

  fn mint(&self, host: &str, now: OffsetDateTime, expires: OffsetDateTime) -> Result<ServerConfig, CaError> {
    let mut params = CertificateParams::new(vec![host.to_string()])?;
    params.serial_number = Some(serial());
    params.distinguished_name = rcgen::DistinguishedName::new();
    let plain = host.len() <= 64 && !host.contains([',', '=', '+', '<', '>', '#', ';', '"', '\\']);
    params.distinguished_name.push(DnType::CommonName, if plain { host } else { "doup proxy" });
    params.not_before = now - Duration::days(1);
    params.not_after = expires;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.use_authority_key_identifier_extension = true;
    let leaf = params.signed_by(&self.leaf_key, &self.issuer)?;

    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.leaf_key.serialize_der()));
    let mut config = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
      .with_safe_default_protocol_versions()?
      .with_no_client_auth()
      .with_single_cert(vec![leaf.der().clone(), self.cert_der.clone()], key)?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(config)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn leaves_are_minted_once_per_host() {
    let ca = CertAuthority::new().unwrap();
    assert!(ca.cert_pem().starts_with("-----BEGIN CERTIFICATE-----"));
    let a = ca.server_config("Example.com").unwrap();
    let b = ca.server_config("example.com").unwrap();
    assert!(Arc::ptr_eq(&a, &b));
    let ip = ca.server_config("127.0.0.1").unwrap();
    assert!(!Arc::ptr_eq(&a, &ip));
    ca.server_config("::1").unwrap();
  }
}
