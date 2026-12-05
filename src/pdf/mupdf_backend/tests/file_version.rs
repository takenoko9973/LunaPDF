use std::time::SystemTime;

use super::{DocumentVersion, stable_open_version};
#[cfg(windows)]
use super::{file_identity, fs};

#[cfg(windows)]
#[test]
fn windows_file_identity_is_stable_across_file_handles() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("identity.pdf");
    fs::write(&path, b"file identity fixture").unwrap();
    let first_identity = {
        let first = fs::File::open(&path).unwrap();
        let first_metadata = first.metadata().unwrap();
        file_identity(&first, &first_metadata).unwrap()
    };
    let second = fs::File::open(&path).unwrap();
    let second_metadata = second.metadata().unwrap();

    assert_eq!(
        first_identity,
        file_identity(&second, &second_metadata).unwrap()
    );
}

#[test]
fn document_change_during_open_is_rejected() {
    let before = DocumentVersion {
        identity_primary: 1,
        identity_secondary: 2,
        length: 100,
        modified: SystemTime::UNIX_EPOCH,
    };
    let after = DocumentVersion {
        length: 101,
        ..before
    };

    assert!(stable_open_version(before, before).is_ok());
    assert!(stable_open_version(before, after).is_err());
}
