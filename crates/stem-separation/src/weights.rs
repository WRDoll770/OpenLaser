use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::StemError;

const URL: &str = "https://dl.fbaipublicfiles.com/demucs/hybrid_transformer/955717e8-8726e21a.th";
const FILE: &str = "htdemucs-955717e8.th";
const LENGTH: usize = 84_141_911;
const SHA256: &str = "8726e21a993978c7ba086d3872e7608d7d5bfca646ca4aca459ffda844faa8b4";

/// What the network has learned: a file that Meta offers for download. It is too
/// large to be part of the program.
pub struct Weights {
    file: PathBuf,
}

impl Weights {
    /// Size of the download in bytes.
    pub const LENGTH: usize = LENGTH;

    pub fn in_folder(folder: &Path) -> Self {
        Self {
            file: folder.join(FILE),
        }
    }

    pub fn is_present(&self) -> bool {
        fs::metadata(&self.file).is_ok_and(|m| m.len() == LENGTH as u64)
    }

    /// Downloads the file. `progress` gets the bytes so far and ends the download
    /// with `false`.
    pub fn download(&self, progress: impl FnMut(usize) -> bool) -> Result<(), StemError> {
        let failed = |e: ureq::Error| StemError::Download(e.to_string());
        let mut response = agent().get(URL).call().map_err(failed)?;
        self.store(response.body_mut().as_reader(), progress)
    }

    /// The file only gets its name once it is complete and correct.
    fn store(
        &self,
        mut from: impl Read,
        mut progress: impl FnMut(usize) -> bool,
    ) -> Result<(), StemError> {
        let failed = |e: std::io::Error| StemError::File(e.to_string());
        let mut bytes = Vec::with_capacity(LENGTH);
        let mut chunk = vec![0; 1 << 16];
        loop {
            let length = from
                .read(&mut chunk)
                .map_err(|e| StemError::Download(e.to_string()))?;
            if length == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..length]);
            if bytes.len() > LENGTH {
                return Err(StemError::Damaged);
            }
            if !progress(bytes.len()) {
                return Err(StemError::Cancelled);
            }
        }
        check(&bytes)?;
        if let Some(folder) = self.file.parent() {
            fs::create_dir_all(folder).map_err(failed)?;
        }
        let part = self.file.with_extension("part");
        let mut file = File::create(&part).map_err(failed)?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&part, &self.file))
            .map_err(failed)
    }

    pub(crate) fn read(&self) -> Result<Vec<u8>, StemError> {
        let bytes = fs::read(&self.file).map_err(|e| StemError::File(e.to_string()))?;
        if let Err(error) = check(&bytes) {
            // Otherwise it would never be fetched again.
            let _ = fs::remove_file(&self.file);
            return Err(error);
        }
        Ok(bytes)
    }
}

fn check(bytes: &[u8]) -> Result<(), StemError> {
    let sum: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if sum == SHA256 {
        Ok(())
    } else {
        Err(StemError::Damaged)
    }
}

// The successor of `ring` needs an assembler and CMake on every platform. What is
// fetched here is public and gets checked anyway.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(deprecated))]
fn agent() -> ureq::Agent {
    use std::time::Duration;
    use ureq::tls::{RootCerts, TlsConfig};

    let tls = TlsConfig::builder().root_certs(RootCerts::PlatformVerifier);
    #[cfg(any(target_os = "macos", windows))]
    let tls = tls.provider(ureq::tls::TlsProvider::NativeTls);
    #[cfg(not(any(target_os = "macos", windows)))]
    let tls = tls.unversioned_rustls_crypto_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ));
    ureq::Agent::config_builder()
        .tls_config(tls.build())
        .https_only(true)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(30 * 60)))
        .build()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_or_incomplete_downloads_are_not_kept() {
        let folder = tempfile::tempdir().unwrap();
        let weights = Weights::in_folder(folder.path());
        let wrong = vec![7u8; LENGTH];
        for bytes in [&wrong[..], &wrong[..1000], &[]] {
            assert_eq!(weights.store(bytes, |_| true), Err(StemError::Damaged));
        }
        let endless = std::io::repeat(1);
        assert_eq!(weights.store(endless, |_| true), Err(StemError::Damaged));
        assert_eq!(
            weights.store(&wrong[..], |n| n < 100_000),
            Err(StemError::Cancelled)
        );
        assert!(!weights.is_present());
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
    }

    #[test]
    fn damaged_file_is_fetched_again() {
        let folder = tempfile::tempdir().unwrap();
        let weights = Weights::in_folder(folder.path());
        fs::write(&weights.file, vec![0; LENGTH]).unwrap();
        assert!(weights.is_present());
        assert_eq!(weights.read(), Err(StemError::Damaged));
        assert!(!weights.is_present());
    }
}
