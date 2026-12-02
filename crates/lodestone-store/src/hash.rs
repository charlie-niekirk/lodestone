//! Streaming file hashing and verification.

use lodestone_types::{Error, HashAlgo, Hashes, Result};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use std::io::Read;
use std::path::Path;

/// Computes several hashes in one pass over the data.
pub struct MultiHasher {
    sha1: Option<Sha1>,
    sha256: Option<Sha256>,
    sha512: Option<Sha512>,
}

impl MultiHasher {
    /// `Murmur2` (CurseForge fingerprints) is not computed here and yields `Unsupported`.
    pub fn new(algos: &[HashAlgo]) -> Result<Self> {
        let mut h = Self {
            sha1: None,
            sha256: None,
            sha512: None,
        };
        for algo in algos {
            match algo {
                HashAlgo::Sha1 => h.sha1 = Some(Sha1::new()),
                HashAlgo::Sha256 => h.sha256 = Some(Sha256::new()),
                HashAlgo::Sha512 => h.sha512 = Some(Sha512::new()),
                other => return Err(Error::Unsupported(format!("hashing with {other:?}"))),
            }
        }
        Ok(h)
    }

    /// Hasher for the cryptographic hashes present in `expected` plus `extra`
    /// (unsupported algorithms in `extra` are ignored).
    pub fn for_expected(expected: &Hashes, extra: &[HashAlgo]) -> Self {
        let want = |algo: HashAlgo, present: bool| present || extra.contains(&algo);
        Self {
            sha1: want(HashAlgo::Sha1, expected.sha1.is_some()).then(Sha1::new),
            sha256: want(HashAlgo::Sha256, expected.sha256.is_some()).then(Sha256::new),
            sha512: want(HashAlgo::Sha512, expected.sha512.is_some()).then(Sha512::new),
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        if let Some(h) = &mut self.sha1 {
            h.update(data);
        }
        if let Some(h) = &mut self.sha256 {
            h.update(data);
        }
        if let Some(h) = &mut self.sha512 {
            h.update(data);
        }
    }

    pub fn finalize(self) -> Hashes {
        Hashes {
            sha1: self.sha1.map(|h| hex::encode(h.finalize())),
            sha256: self.sha256.map(|h| hex::encode(h.finalize())),
            sha512: self.sha512.map(|h| hex::encode(h.finalize())),
            murmur2: None,
        }
    }
}

/// Hash a file (streaming).
pub fn hash_file(path: &Path, algos: &[HashAlgo]) -> Result<Hashes> {
    let mut hasher = MultiHasher::new(algos)?;
    let mut file = std::fs::File::open(path).map_err(|e| Error::io(path, e))?;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| Error::io(path, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize())
}

/// Check every cryptographic hash present in `expected` against `actual`.
/// Murmur2 is ignored (it is a lookup key, not an integrity check). Returns
/// `Ok` when `expected` has nothing to verify.
pub fn verify_hashes(what: &str, expected: &Hashes, actual: &Hashes) -> Result<()> {
    let pairs = [
        ("sha1", &expected.sha1, &actual.sha1),
        ("sha256", &expected.sha256, &actual.sha256),
        ("sha512", &expected.sha512, &actual.sha512),
    ];
    for (name, want, got) in pairs {
        let Some(want) = want else { continue };
        let ok = got.as_deref().is_some_and(|g| g.eq_ignore_ascii_case(want));
        if !ok {
            return Err(Error::HashMismatch {
                what: what.to_owned(),
                expected: format!("{name}:{want}"),
                actual: format!("{name}:{}", got.as_deref().unwrap_or("<not computed>")),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC_SHA1: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";
    const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn known_vectors() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("abc");
        std::fs::write(&p, b"abc").unwrap();
        let h = hash_file(&p, &[HashAlgo::Sha1, HashAlgo::Sha256, HashAlgo::Sha512]).unwrap();
        assert_eq!(h.sha1.as_deref(), Some(ABC_SHA1));
        assert_eq!(h.sha256.as_deref(), Some(ABC_SHA256));
        assert!(h.sha512.as_deref().unwrap().starts_with("ddaf35a193617aba"));
        verify_hashes("abc", &Hashes::sha1(ABC_SHA1.to_uppercase()), &h).unwrap();
    }

    #[test]
    fn mismatch_and_unsupported() {
        let actual = Hashes::sha1(ABC_SHA1);
        let err = verify_hashes("f", &Hashes::sha1("00"), &actual).unwrap_err();
        assert!(matches!(err, Error::HashMismatch { .. }));
        // Expected hash that was never computed is a failure, not a pass.
        assert!(verify_hashes("f", &Hashes::sha512("00"), &actual).is_err());
        assert!(MultiHasher::new(&[HashAlgo::Murmur2]).is_err());
    }
}
