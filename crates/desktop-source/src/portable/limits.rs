use super::*;

#[test]
fn package_paths_distinguish_invalid_layout_and_unsafe_names() {
    let segment = "界".repeat(85);
    let path = format!("{segment}/{segment}/");
    let exact = format!("{segment}/a/{}", "a".repeat(254));
    assert_eq!(exact.len(), 512);
    validate_relative_path(&exact).unwrap();
    for invalid in ["/file", "dir/", &format!("{exact}a"), &path] {
        assert!(matches!(
            validate_relative_path(invalid),
            Err(PackageError::InvalidRelative(_))
        ));
    }
    for unsafe_name in [
        "dir//file",
        "dir/..",
        "dir/.",
        "dir/name.",
        "dir/name ",
        &format!("{segment}x"),
    ] {
        assert!(matches!(
            validate_relative_path(unsafe_name),
            Err(PackageError::UnsafeComponent(_))
        ));
    }
}

#[test]
fn header_and_manifest_have_distinct_inclusive_limits() {
    let mut bytes = MAGIC.to_vec();
    bytes.extend_from_slice(&0u32.to_le_bytes());
    let failure = |data: &[u8]| decode(data).unwrap_err();
    assert!(failure(&bytes).contains("清单长度非法"));
    bytes[8..].copy_from_slice(&((MAX_MANIFEST_BYTES + 1) as u32).to_le_bytes());
    assert!(failure(&bytes).contains("清单长度非法"));
    bytes[8..].copy_from_slice(&(MAX_MANIFEST_BYTES as u32).to_le_bytes());
    assert!(failure(&bytes).contains("清单长度越界"));
    bytes.resize(HEADER_LEN + MAX_MANIFEST_BYTES, b' ');
    assert!(failure(&bytes).contains("清单 JSON 无效"));
}

#[test]
fn manifest_rejects_unknown_fields_empty_files_and_malformed_digests() {
    let fields = ["size", "sha256"];
    for value in [
        json!({"size":1,"other":0}),
        json!({"size":1,"sha256":"","other":0}),
    ] {
        assert!(exact_keys(value.as_object().unwrap(), &fields, "文件").is_err());
    }
    for size in [0, 1, 8, 9] {
        let value = json!({"size":size});
        let result = read_size(value.as_object().unwrap(), 8, "文件");
        assert_eq!(result.is_ok(), matches!(size, 1 | 8));
        assert_eq!(check_size("载荷", size, 8).is_ok(), size <= 8);
    }
    for digest in ["a".repeat(63), "g".repeat(64)] {
        let value = json!({"sha256":digest});
        assert!(read_sha(value.as_object().unwrap(), "文件").is_err());
    }
}

#[test]
fn dependency_requires_a_regular_file_and_preserves_the_last_byte() {
    let dir = std::env::temp_dir().join(format!("openape-limit-{}", getrandom::u64().unwrap()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("limit.dbc");
    fs::write(&path, b"x").unwrap();
    assert!(matches!(
        parent_dir(&path.join("file")),
        Err(PackageError::InvalidParent(_))
    ));
    let read = |p: &Path| read_dependency(p, DependencyKind::Dbc, "dbc");
    assert!(read(&dir).unwrap_err().contains("必须是普通文件"));
    use std::io::{Seek as _, SeekFrom};
    let mut file = OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start(MAX_TEXT_DEPENDENCY_BYTES - 1))
        .unwrap();
    file.write_all(b"!").unwrap();
    let bytes = read(&path).unwrap();
    assert_eq!(bytes.len() as u64, MAX_TEXT_DEPENDENCY_BYTES);
    assert_eq!(bytes.last(), Some(&b'!'));
    file.write_all(b"?").unwrap();
    drop(file);
    assert!(read(&path).unwrap_err().contains("过大"));
    fs::remove_dir_all(dir).unwrap();
}
