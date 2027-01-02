//! Uploads a release. Nothing that is there already is replaced without being asked for.

use std::path::Path;

use crate::error::{Error, io_error};
use crate::files::{self, SourceFile};
use crate::names;
use crate::report::{Object, Report, Source, Status};
use crate::sign::sha256_hex;

const CACHE_CONTROL: &str = "private, max-age=31536000, immutable";

/// What the store says about an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stored {
    pub(crate) size: u64,
    pub(crate) sha256: Option<String>,
}

pub(crate) struct Upload<'a> {
    pub(crate) bucket: &'a str,
    pub(crate) key: &'a str,
    pub(crate) body: Vec<u8>,
    pub(crate) content_type: &'static str,
    pub(crate) cache_control: &'static str,
    /// Becomes `x-amz-meta-<name>`.
    pub(crate) metadata: [(&'static str, &'a str); 4],
}

/// A request can change the store, so each of them needs it for itself.
pub(crate) trait Store {
    fn bucket_exists(&mut self, bucket: &str) -> Result<bool, Error>;
    fn create_bucket(&mut self, bucket: &str) -> Result<(), Error>;
    fn head(&mut self, bucket: &str, key: &str) -> Result<Option<Stored>, Error>;
    fn put(&mut self, upload: Upload<'_>) -> Result<(), Error>;
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Policy {
    pub(crate) create_bucket: bool,
    pub(crate) overwrite: bool,
}

struct Loaded {
    key: String,
    size: u64,
    sha256: String,
}

/// The same bytes are measured and uploaded.
fn load(prefix: &str, file: &SourceFile) -> Result<(Loaded, Vec<u8>), Error> {
    let body = std::fs::read(&file.path).map_err(io_error(&file.path))?;
    let loaded = Loaded {
        key: format!("{prefix}/{}", file.relative),
        size: body.len() as u64,
        sha256: sha256_hex(&body),
    };
    Ok((loaded, body))
}

impl Loaded {
    fn is(&self, stored: &Stored) -> bool {
        stored.size == self.size && stored.sha256.as_deref() == Some(&self.sha256)
    }

    fn into_object(self, status: Status) -> Object {
        Object {
            key: self.key,
            sha256: self.sha256,
            size: self.size,
            status,
        }
    }
}

/// What a publication would upload. Asks nobody.
pub(crate) fn plan(source: Source, directory: &Path) -> Result<Report, Error> {
    let objects = files::collect(directory)?
        .iter()
        .map(|file| {
            load(&source.prefix, file).map(|(loaded, _)| loaded.into_object(Status::Planned))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Report::new(source, objects))
}

fn ensure_bucket(store: &mut impl Store, bucket: &str, policy: Policy) -> Result<(), Error> {
    if store.bucket_exists(bucket)? {
        return Ok(());
    }
    if !policy.create_bucket {
        return Err(Error::NoBucket(bucket.to_owned()));
    }
    store.create_bucket(bucket)?;
    if store.bucket_exists(bucket)? {
        Ok(())
    } else {
        Err(Error::BucketNotVisible(bucket.to_owned()))
    }
}

fn publish_file(
    store: &mut impl Store,
    source: &Source,
    file: &SourceFile,
    policy: Policy,
) -> Result<Object, Error> {
    let (loaded, body) = load(&source.prefix, file)?;
    let bucket = source.bucket.as_str();
    match store.head(bucket, &loaded.key)? {
        Some(stored) if loaded.is(&stored) => return Ok(loaded.into_object(Status::Unchanged)),
        Some(_) if !policy.overwrite => {
            return Err(Error::Different {
                bucket: bucket.to_owned(),
                key: loaded.key,
            });
        }
        Some(_) | None => {}
    }
    store.put(Upload {
        bucket,
        key: &loaded.key,
        body,
        content_type: names::content_type(&file.relative),
        cache_control: CACHE_CONTROL,
        metadata: [
            ("sha256", &loaded.sha256),
            ("release", &source.release),
            ("source-repository", &source.source_repository),
            ("source-run-id", &source.source_run_id),
        ],
    })?;
    match store.head(bucket, &loaded.key)? {
        Some(stored) if loaded.is(&stored) => Ok(loaded.into_object(Status::Uploaded)),
        Some(_) | None => Err(Error::NotStored {
            bucket: bucket.to_owned(),
            key: loaded.key,
        }),
    }
}

/// Uploads what is missing, and looks at each object again afterwards.
pub(crate) fn publish(
    store: &mut impl Store,
    source: Source,
    directory: &Path,
    policy: Policy,
) -> Result<Report, Error> {
    let files = files::collect(directory)?;
    ensure_bucket(store, &source.bucket, policy)?;
    let objects = files
        .iter()
        .map(|file| publish_file(store, &source, file, policy))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Report::new(source, objects))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{Policy, Store, Stored, Upload, plan, publish};
    use crate::error::{Error, io_error};
    use crate::report::{Report, Source, Status};
    use crate::sign::sha256_hex;

    const ARCHIVE: &str = "zed-cli/v1/zed-linux.tar.gz";

    #[derive(Default)]
    struct Memory {
        missing: bool,
        created: u32,
        /// Uploads arrive without their last byte.
        truncates: bool,
        objects: BTreeMap<String, Stored>,
    }

    impl Store for Memory {
        fn bucket_exists(&mut self, _: &str) -> Result<bool, Error> {
            Ok(!self.missing)
        }
        fn create_bucket(&mut self, _: &str) -> Result<(), Error> {
            self.missing = false;
            self.created += 1;
            Ok(())
        }
        fn head(&mut self, _: &str, key: &str) -> Result<Option<Stored>, Error> {
            Ok(self.objects.get(key).cloned())
        }
        fn put(&mut self, upload: Upload<'_>) -> Result<(), Error> {
            let size = upload.body.len() as u64 - u64::from(self.truncates);
            let sha256 = Some(sha256_hex(&upload.body));
            self.objects
                .insert(upload.key.to_owned(), Stored { size, sha256 });
            Ok(())
        }
    }

    fn source() -> Source {
        Source {
            bucket: "zed-pkg-releases".to_owned(),
            prefix: "zed-cli/v1".to_owned(),
            release: "v1".to_owned(),
            source_repository: "zed-pkg/zed-cli".to_owned(),
            source_run_id: "123".to_owned(),
        }
    }

    fn release() -> Result<tempfile::TempDir, Error> {
        let root = tempfile::tempdir().map_err(io_error("release".as_ref()))?;
        for (name, text) in [("zed-linux.tar.gz", "linux"), ("SHA256SUMS", "manifest\n")] {
            let path = root.path().join(name);
            std::fs::write(&path, text).map_err(io_error(&path))?;
        }
        Ok(root)
    }

    fn statuses(report: &Report) -> Vec<Status> {
        report.objects.iter().map(|object| object.status).collect()
    }

    #[test]
    fn a_plan_lists_every_file() -> Result<(), Error> {
        let root = release()?;
        assert_eq!(
            statuses(&plan(source(), root.path())?),
            [Status::Planned; 2]
        );
        Ok(())
    }

    #[test]
    fn a_second_run_uploads_nothing() -> Result<(), Error> {
        let root = release()?;
        let store = &mut Memory::default();
        let first = publish(store, source(), root.path(), Policy::default())?;
        assert_eq!(statuses(&first), [Status::Uploaded; 2]);
        let second = publish(store, source(), root.path(), Policy::default())?;
        assert_eq!(statuses(&second), [Status::Unchanged; 2]);
        Ok(())
    }

    #[test]
    fn another_object_is_replaced_only_on_request() -> Result<(), Error> {
        let root = release()?;
        let other = Stored {
            size: 9,
            sha256: Some(sha256_hex(b"different")),
        };
        let store = &mut Memory {
            objects: BTreeMap::from([(ARCHIVE.to_owned(), other.clone())]),
            ..Memory::default()
        };
        let refused = publish(store, source(), root.path(), Policy::default());
        assert!(matches!(refused, Err(Error::Different { key, .. }) if key == ARCHIVE));
        assert_eq!(store.objects.get(ARCHIVE), Some(&other));
        let asked = Policy {
            overwrite: true,
            ..Policy::default()
        };
        // The checksums went up before the first run stopped.
        let replaced = publish(store, source(), root.path(), asked)?;
        assert_eq!(statuses(&replaced), [Status::Unchanged, Status::Uploaded]);
        Ok(())
    }

    #[test]
    fn a_bucket_is_created_only_on_request() -> Result<(), Error> {
        let root = release()?;
        let store = &mut Memory {
            missing: true,
            ..Memory::default()
        };
        let refused = publish(store, source(), root.path(), Policy::default());
        assert!(matches!(refused, Err(Error::NoBucket(_))));
        assert_eq!(store.created, 0);
        let asked = Policy {
            create_bucket: true,
            ..Policy::default()
        };
        publish(store, source(), root.path(), asked)?;
        assert_eq!(store.created, 1);
        Ok(())
    }

    #[test]
    fn an_incomplete_upload_is_noticed() -> Result<(), Error> {
        let root = release()?;
        let store = &mut Memory {
            truncates: true,
            ..Memory::default()
        };
        let result = publish(store, source(), root.path(), Policy::default());
        assert!(matches!(result, Err(Error::NotStored { .. })));
        Ok(())
    }
}
