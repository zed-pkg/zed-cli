//! Concrete witnesses for the finite package-store model.
//! These exercise production Store APIs, not a replacement implementation.
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::thread;

use flate2::{Compression, write::GzEncoder};
use zed_cli::{pack::sha256_file, store::Store};

const VERIFIED: &[u8] = b"verified source";
const TAMPERED: &[u8] = b"tampered source";

fn archive(path: &Path, payload: &[u8]) {
    let file = fs::File::create(path).unwrap();
    let mut tar = tar::Builder::new(GzEncoder::new(file, Compression::default()));
    let mut header = tar::Header::new_gnu();
    header.set_size(payload.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "pkg/src.atto", payload)
        .unwrap();
    tar.into_inner().unwrap().finish().unwrap();
}

struct Fixture {
    temp: tempfile::TempDir,
    good: PathBuf,
    bad: PathBuf,
    digest: String,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let good = temp.path().join("good.tar.gz");
        let bad = temp.path().join("bad.tar.gz");
        archive(&good, VERIFIED);
        archive(&bad, TAMPERED);
        let (digest, _) = sha256_file(&good).unwrap();
        assert_ne!(sha256_file(&bad).unwrap().0, digest);
        Self {
            temp,
            good,
            bad,
            digest,
        }
    }

    fn store(&self) -> Store {
        Store::new(&self.temp.path().join("home"))
    }

    fn assert_verified(&self) {
        let store = self.store();
        assert!(store.has(&self.digest));
        assert_eq!(
            fs::read(store.pkg_dir(&self.digest).join("src.atto")).unwrap(),
            VERIFIED
        );
    }

    fn reject_tampered(&self) {
        let error = self
            .store()
            .add_artifact(&self.bad, &self.digest)
            .unwrap_err();
        assert!(error.to_string().contains("artifact hash mismatch"));
    }
}

#[test]
fn mismatch_before_promotion_cannot_publish() {
    let f = Fixture::new();
    f.reject_tampered();
    assert!(!f.store().entry_dir(&f.digest).exists());
    assert!(!f.store().has(&f.digest));
    f.store().add_artifact(&f.good, &f.digest).unwrap();
    f.assert_verified();
}

#[test]
fn mismatch_after_promotion_cannot_replace_verified_bytes() {
    let f = Fixture::new();
    let first = f.store().add_artifact(&f.good, &f.digest).unwrap();
    f.reject_tampered();
    f.assert_verified();
    let second = f.store().add_artifact(&f.good, &f.digest).unwrap();
    assert_eq!(first, second);
    f.assert_verified();
}

#[test]
fn concurrent_matching_and_tampered_writers_refine_admission() {
    let f = Fixture::new();
    let start = Barrier::new(2);
    thread::scope(|scope| {
        let good = scope.spawn(|| {
            start.wait();
            f.store().add_artifact(&f.good, &f.digest).unwrap()
        });
        let bad = scope.spawn(|| {
            start.wait();
            f.reject_tampered();
        });
        assert_eq!(good.join().unwrap(), f.store().pkg_dir(&f.digest));
        bad.join().unwrap();
    });
    f.assert_verified();
}

#[test]
fn concurrent_matching_writers_agree_on_one_store_slot() {
    let f = Fixture::new();
    let start = Barrier::new(2);
    thread::scope(|scope| {
        let first = scope.spawn(|| {
            start.wait();
            f.store().add_artifact(&f.good, &f.digest).unwrap()
        });
        let second = scope.spawn(|| {
            start.wait();
            f.store().add_artifact(&f.good, &f.digest).unwrap()
        });
        let expected = f.store().pkg_dir(&f.digest);
        assert_eq!(first.join().unwrap(), expected);
        assert_eq!(second.join().unwrap(), expected);
    });
    f.assert_verified();
}
