use super::*;

fn write_snapshot_fixture(path: &Path, payload: &[u8], zip_format: bool) {
    if zip_format {
        let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
        zip.start_file("pkg/source.atto", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(payload).unwrap();
        zip.finish().unwrap();
    } else {
        let encoder = flate2::write::GzEncoder::new(
            fs::File::create(path).unwrap(),
            flate2::Compression::default(),
        );
        let mut tar = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "pkg/source.atto", payload)
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap();
    }
}

#[test]
fn verified_snapshot_survives_source_replacement_and_in_place_writes() {
    for zip_format in [false, true] {
        for replace_path in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let archive = temp.path().join("artifact");
            let output = temp.path().join("output");
            fs::create_dir(&output).unwrap();
            write_snapshot_fixture(&archive, b"verified", zip_format);
            let (digest, _) = crate::pack::sha256_file(&archive).unwrap();
            let snapshot = snapshot_verified_archive(&archive, &digest).unwrap();
            if replace_path {
                fs::remove_file(&archive).unwrap();
            }
            write_snapshot_fixture(&archive, b"tampered", zip_format);
            assert_ne!(crate::pack::sha256_file(&archive).unwrap().0, digest);
            extract_archive_from_file(snapshot, &archive, &output).unwrap();
            assert_eq!(
                fs::read(output.join("pkg/source.atto")).unwrap(),
                b"verified"
            );
            assert!(snapshot_verified_archive(&archive, &digest).is_err());
        }
    }
}
