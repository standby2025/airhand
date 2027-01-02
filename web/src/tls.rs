//! 网页的 HTTPS 证书。
//!
//! 浏览器只在安全的页面（HTTPS 或 localhost）上提供 WebCodecs 视频解码，所以从其它电脑打开控制台必须用 HTTPS。
//! 默认用自签名证书（浏览器第一次打开时会提示不受信任，确认继续即可）；也可以换成自己的证书。

use std::path::Path;
use std::sync::Arc;

use airhand_paths::write_new;
use anyhow::{Context, Result, ensure};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sha2::{Digest, Sha256};
use tokio_rustls::TlsAcceptor;
use tracing::info;

pub struct Tls {
    pub acceptor: TlsAcceptor,
    /// 叶子证书的 SHA-256 指纹（浏览器的证书详情里能看到，可以核对）
    pub fingerprint: String,
}

/// 读取证书。只有两个文件都不存在时才生成，绝不覆盖已有文件。
pub fn load_or_generate(cert_path: &Path, key_path: &Path, names: &[String]) -> Result<Tls> {
    let cert_exists = crate::present(cert_path)?;
    ensure!(
        cert_exists == crate::present(key_path)?,
        "incomplete HTTPS pair: restore both {} and {}; refusing to replace either file",
        cert_path.display(),
        key_path.display()
    );
    if !cert_exists {
        info!(
            "no HTTPS certificate found, generating a self-signed one: {}",
            cert_path.display()
        );
        let ck = rcgen::generate_simple_self_signed(names.to_vec())
            .context("can't generate the certificate")?;
        write_new(cert_path, ck.cert.pem().as_bytes())
            .with_context(|| format!("can't create the certificate: {}", cert_path.display()))?;
        write_new(key_path, ck.signing_key.serialize_pem().as_bytes())
            .with_context(|| format!("can't create the private key: {}", key_path.display()))?;
    }

    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert_path)
        .with_context(|| format!("can't read the certificate: {}", cert_path.display()))?
        .collect::<Result<_, _>>()
        .context("can't parse the certificate")?;
    anyhow::ensure!(
        !chain.is_empty(),
        "the certificate file is empty: {}",
        cert_path.display()
    );
    let key = PrivateKeyDer::from_pem_file(key_path)
        .with_context(|| format!("can't read the private key: {}", key_path.display()))?;

    let fingerprint = Sha256::digest(chain[0].as_ref())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .context("the certificate and private key don't match")?;
    // WebSocket 走 HTTP/1.1 的 Upgrade
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Tls {
        acceptor: TlsAcceptor::from(Arc::new(config)),
        fingerprint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_signed() {
        let dir = tempfile::tempdir().unwrap();
        let (cert, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
        let first =
            load_or_generate(&cert, &key, &["localhost".into(), "192.168.1.10".into()]).unwrap();
        assert_eq!(first.fingerprint.len(), 64);
        // 第二次读取同一张证书
        let again = load_or_generate(&cert, &key, &["localhost".into()]).unwrap();
        assert_eq!(first.fingerprint, again.fingerprint);
        let original = std::fs::read(&cert).unwrap();
        let missing = dir.path().join("missing.pem");
        assert!(load_or_generate(&cert, &missing, &[]).is_err());
        assert!(load_or_generate(&missing, &key, &[]).is_err());
        assert!(!missing.exists());
        assert_eq!(std::fs::read(&cert).unwrap(), original);
    }
}
