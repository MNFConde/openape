use super::*;

#[test]
fn validated_root_and_selection_accept_exact_boundaries() {
    let root = temp_dir("root-kind");
    let regular = root.join("not-a-directory");
    fs::write(&regular, b"x").unwrap();
    let error = validate_root(&regular).unwrap_err();
    assert!(error.contains("真实目录"), "{error}");

    let selection_root = temp_dir("selection-limit");
    let mut bytes = selection_bytes(&sample_selection());
    bytes.resize(MAX_SELECTION_BYTES as usize, b' ');
    write_material(&selection_root, SELECTION_FILE, &bytes);
    let loaded = load_selection(&selection_root).unwrap();
    assert_eq!(loaded.size, MAX_SELECTION_BYTES);
    assert_eq!(loaded.selection, sample_selection());

    let fixed_root = temp_dir("fixed-limit");
    write_material(&fixed_root, "events.json", b"x");
    let canonical = validate_root(&fixed_root).unwrap();
    let mut planner = MaterialPlanner::new(&canonical);
    planner
        .plan_fixed_file("事件文件", Role::Events, "events.json", EVENTS_PATH, 1)
        .unwrap();

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(selection_root).unwrap();
    fs::remove_dir_all(fixed_root).unwrap();
}

#[test]
fn directory_walk_rejects_outside_canonical_boundary_and_cycle() {
    let root = temp_dir("walk-boundary");
    let canonical_root = validate_root(&root).unwrap();
    let allowed = canonical_root.join("allowed");
    fs::create_dir(&allowed).unwrap();
    write_material(&canonical_root, "outside.txt", b"x");
    let mut planner = MaterialPlanner::new(&canonical_root);
    let mut visited = BTreeSet::new();
    visited.insert(canonical_root.clone());
    let mut walk = RoleWalk {
        label: "报告目录",
        role: Role::Report,
        source_dir: "report",
        archive_dir: "report",
        canonical_directory: &allowed,
        visited,
    };
    assert!(
        planner
            .walk_role_directory(&mut walk, &canonical_root, "")
            .is_err()
    );

    // 单独走目录分支，避免文件拒绝或已访问标记掩盖目录越界。
    fs::remove_file(canonical_root.join("outside.txt")).unwrap();
    fs::create_dir(canonical_root.join("sibling")).unwrap();
    walk.visited = BTreeSet::from([canonical_root.clone()]);
    let error = planner
        .walk_role_directory(&mut walk, &canonical_root, "")
        .unwrap_err();
    assert!(
        error.contains("sibling") && error.contains("越界"),
        "{error}"
    );

    let cycle_root = temp_dir("walk-cycle");
    let canonical_cycle = validate_root(&cycle_root).unwrap();
    let child = canonical_cycle.join("child");
    fs::create_dir(&child).unwrap();
    let mut planner = MaterialPlanner::new(&canonical_cycle);
    let mut visited = BTreeSet::new();
    visited.insert(canonical_cycle.clone());
    visited.insert(child.clone());
    let mut walk = RoleWalk {
        label: "报告目录",
        role: Role::Report,
        source_dir: "report",
        archive_dir: "report",
        canonical_directory: &canonical_cycle,
        visited,
    };
    assert!(
        planner
            .walk_role_directory(&mut walk, &canonical_cycle, "")
            .is_err()
    );

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(cycle_root).unwrap();
}

#[test]
fn directory_walk_accepts_exact_visited_limit() {
    let root = temp_dir("walk-visited-limit");
    let canonical_root = validate_root(&root).unwrap();
    let child = canonical_root.join("child");
    fs::create_dir(&child).unwrap();
    let mut visited = BTreeSet::new();
    visited.insert(canonical_root.clone());
    for index in 0..(MAX_ENTRIES - 2) {
        visited.insert(canonical_root.join(format!("synthetic-{index}")));
    }
    assert_eq!(visited.len(), MAX_ENTRIES - 1);
    let mut planner = MaterialPlanner::new(&canonical_root);
    let mut walk = RoleWalk {
        label: "报告目录",
        role: Role::Report,
        source_dir: "report",
        archive_dir: "report",
        canonical_directory: &canonical_root,
        visited,
    };
    planner
        .walk_role_directory(&mut walk, &canonical_root, "")
        .unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn directory_walk_rejects_files_outside_canonical_root_and_empty_files() {
    let root = temp_dir("walk-file-boundary");
    let canonical_root = validate_root(&root).unwrap();
    let allowed = canonical_root.join("allowed");
    fs::create_dir(&allowed).unwrap();
    write_material(&canonical_root, "outside.txt", b"x");
    let mut planner = MaterialPlanner::new(&canonical_root);
    let mut visited = BTreeSet::new();
    visited.insert(canonical_root.clone());
    let mut walk = RoleWalk {
        label: "报告目录",
        role: Role::Report,
        source_dir: "report",
        archive_dir: "report",
        canonical_directory: &allowed,
        visited,
    };
    assert!(
        planner
            .walk_role_directory(&mut walk, &canonical_root, "")
            .is_err()
    );

    let empty_root = temp_dir("walk-empty-file");
    write_material(&empty_root, "report/empty.md", b"");
    let canonical_empty = validate_root(&empty_root).unwrap();
    let mut planner = MaterialPlanner::new(&canonical_empty);
    let error = planner
        .plan_role_directory("报告目录", Role::Report, "report", "report")
        .unwrap_err();
    assert!(error.contains("为空"), "{error}");
    write_material(&canonical_empty, "report/one.md", b"x");
    fs::remove_file(canonical_empty.join("report/empty.md")).unwrap();
    let mut planner = MaterialPlanner::new(&canonical_empty);
    planner
        .plan_role_directory("报告目录", Role::Report, "report", "report")
        .unwrap();

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(empty_root).unwrap();
}

#[test]
fn directory_walk_and_hash_accept_exact_limits() {
    let root = temp_dir("dependency-limit");
    let dependencies = root.join("dependencies");
    fs::create_dir_all(&dependencies).unwrap();
    let dependency = dependencies.join("limit.a2l");
    File::create(&dependency)
        .unwrap()
        .set_len(crate::portable::MAX_TEXT_DEPENDENCY_BYTES)
        .unwrap();
    let canonical_root = validate_root(&root).unwrap();
    let mut planner = MaterialPlanner::new(&canonical_root);
    planner
        .plan_role_directory(
            "工程依赖目录",
            Role::Dependency,
            "dependencies",
            "dependencies",
        )
        .unwrap();

    let one = root.join("one.bin");
    fs::write(&one, b"x").unwrap();
    let (size, sha) = hash_limited(&one, 1, "材料").unwrap();
    assert_eq!(size, 1);
    assert_eq!(sha.len(), 64);

    let directory = root.join("directory");
    fs::create_dir(&directory).unwrap();
    let error = hash_limited(&directory, 1, "材料").unwrap_err();
    assert!(error.contains("必须是普通文件"), "{error}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn material_planner_checks_reserved_paths_and_exact_count_and_size() {
    for reserved in [MANIFEST_FILE, CHECKSUM_FILE] {
        let planner = MaterialPlanner {
            root: Path::new("."),
            planned: vec![PlannedMaterial {
                source_path: reserved.into(),
                archive_path: reserved.into(),
                role: Role::Report,
                source: PathBuf::from(reserved),
                size: 1,
                limit: MAX_ENTRY_BYTES,
            }],
            count: 1,
            total_bytes: 1,
        };
        let error = planner.finish().unwrap_err();
        assert!(error.contains("保留路径"), "{error}");
    }

    let mut planner = MaterialPlanner {
        root: Path::new("."),
        planned: Vec::new(),
        count: usize::MAX,
        total_bytes: 0,
    };
    let error = planner.account_file(0).unwrap_err();
    assert!(error.contains("溢出"), "{error}");

    let mut planner = MaterialPlanner::new(Path::new("."));
    for _ in 0..(MAX_ENTRIES - 1) {
        planner.account_file(0).unwrap();
    }
    let error = planner.account_file(0).unwrap_err();
    assert!(error.contains("条目过多"), "{error}");

    let mut planner = MaterialPlanner::new(Path::new("."));
    planner.account_file(MAX_ARCHIVE_BYTES).unwrap();
}

#[test]
fn checked_material_path_rejects_empty_file_but_accepts_one_byte() {
    let root = temp_dir("checked-empty");
    write_material(&root, "empty", b"");
    let error = checked_material_path(&root, "empty", false, "实验选择").unwrap_err();
    assert!(error.contains("为空"), "{error}");
    write_material(&root, "one", b"x");
    assert_eq!(
        checked_material_path(&root, "one", false, "实验选择")
            .unwrap()
            .1,
        1
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn stale_preview_source_digest_blocks_publish() {
    let root = temp_dir("stale-source-digest");
    write_sample_materials(&root);
    let mut prepared = prepare_experiment_archive(&root).unwrap();
    prepared.preview.source_sha256 = "stale-source".into();
    let destination = temp_dir("stale-source-destination").join("archive");
    let error = prepared.publish(&destination).unwrap_err();
    assert!(error.contains("审批后实验材料发生变化"), "{error}");
    assert!(!destination.exists());
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(destination.parent().unwrap()).unwrap();
}

#[test]
fn preview_rejects_empty_payload_and_reports_zero_cdfx_changes() {
    let info = ExperimentInfo::new("车A", "怠速", "B-01");
    let mut archive = ExperimentArchive::new(info.clone()).unwrap();
    archive.files.push(crate::archive::ArchiveFile {
        path: "report/empty.md".into(),
        role: Role::Report,
        bytes: Vec::new(),
        kind: None,
    });
    let error = preview_from_archive(&archive, "selection".into(), "source".into()).unwrap_err();
    assert!(error.contains("大小非法"), "{error}");

    let archive = ExperimentArchive::new(info).unwrap();
    let preview = preview_from_archive(&archive, "selection".into(), "source".into()).unwrap();
    assert_eq!(preview.cdfx_changes, 0);
}

#[cfg(unix)]
#[test]
fn rejects_symlink_material_root_and_hash_input() {
    use std::os::unix::fs::symlink;

    let target = temp_dir("root-symlink-target");
    let root = temp_dir("root-symlink");
    let root_link = root.join("material-link");
    symlink(&target, &root_link).unwrap();
    let error = validate_root(&root_link).unwrap_err();
    assert!(error.contains("真实目录"), "{error}");

    let file_target = root.join("target");
    fs::write(&file_target, b"x").unwrap();
    let file_link = root.join("file-link");
    symlink(&file_target, &file_link).unwrap();
    let error = hash_limited(&file_link, 1, "材料").unwrap_err();
    assert!(error.contains("必须是普通文件"), "{error}");

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(target).unwrap();
}
