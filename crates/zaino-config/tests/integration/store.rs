use std::io::{self, Read};

use tempfile::TempDir;
use zaino_config::{STORE_SUBDIRS, StoreError, StoreRoot, init_store, read_bounded};

#[test]
fn bounded_read_follows_actual_stream_length() -> io::Result<()> {
    const LIMIT: u64 = 64;
    for (advertised, actual, consumed, accepted) in [
        (64, 64, 64, true),
        (64, 65, 65, false),
        (0, 1000, 65, false),
        (1000, 63, 63, true),
    ] {
        let reader = tempfile::tempfile()?;
        reader.set_len(advertised)?;
        let advertised = reader.metadata()?.len();
        reader.set_len(actual)?;
        let mut bytes_read = 0;
        let result = read_bounded(
            CountingReader {
                reader,
                bytes_read: &mut bytes_read,
            },
            LIMIT,
        )?;
        assert_eq!(
            bytes_read, consumed,
            "advertised {advertised}, actual {actual}"
        );
        assert_eq!(
            result.map(|bytes| bytes.len() as u64),
            accepted.then_some(actual)
        );
    }
    Ok(())
}

struct CountingReader<'a, R> {
    reader: R,
    bytes_read: &'a mut u64,
}

impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.reader.read(buf)?;
        *self.bytes_read += len as u64;
        Ok(len)
    }
}

#[test]
fn init_store_creates_expected_subdirectories_and_is_idempotent() {
    let tmp = TempDir::new().expect("create temp dir");
    let root = StoreRoot::new(tmp.path().join(".zaino"));

    let first = init_store(&root).expect("initialize store");
    assert_eq!(first.root, root.as_path());
    assert!(root.as_path().is_dir());
    for subdir in STORE_SUBDIRS {
        assert!(
            root.as_path().join(subdir).is_dir(),
            "missing subdir `{subdir}`"
        );
    }
    assert_eq!(first.created_dirs.len(), 1 + STORE_SUBDIRS.len());

    let existing_rule = root.as_path().join("rules").join("keep.md");
    std::fs::write(&existing_rule, "# keep me\n").expect("write sample rule");

    let second = init_store(&root).expect("re-initialize store idempotently");
    assert_eq!(second.created_dirs, Vec::<std::path::PathBuf>::new());
    assert_eq!(
        std::fs::read_to_string(&existing_rule).expect("read existing rule"),
        "# keep me\n"
    );
}

#[test]
fn init_store_writes_default_gitignore() {
    let tmp = TempDir::new().expect("create temp dir");
    let root = StoreRoot::new(tmp.path().join(".zaino"));

    init_store(&root).expect("initialize store");

    let gitignore = std::fs::read_to_string(root.as_path().join(".gitignore"))
        .expect("read default .gitignore");
    for entry in [".env*", "*.key", "*.pem", "*~", ".DS_Store"] {
        assert!(
            gitignore.lines().any(|line| line == entry),
            "missing .gitignore entry `{entry}` in:\n{gitignore}"
        );
    }
}

#[test]
fn init_store_preserves_existing_gitignore() {
    let tmp = TempDir::new().expect("create temp dir");
    let root = StoreRoot::new(tmp.path().join(".zaino"));
    std::fs::create_dir_all(root.as_path()).expect("create store root");
    let gitignore = root.as_path().join(".gitignore");
    std::fs::write(&gitignore, "# custom\n").expect("write custom .gitignore");

    init_store(&root).expect("initialize store");

    assert_eq!(
        std::fs::read_to_string(&gitignore).expect("read custom .gitignore"),
        "# custom\n"
    );
}

#[test]
fn init_store_fails_when_root_is_existing_file() {
    let tmp = TempDir::new().expect("create temp dir");
    let file_path = tmp.path().join("not-a-dir");
    std::fs::write(&file_path, "occupant").expect("create regular file");

    let err = init_store(&StoreRoot::new(file_path)).expect_err("expected InvalidRoot error");
    assert!(matches!(err, StoreError::InvalidRoot { .. }));
}
