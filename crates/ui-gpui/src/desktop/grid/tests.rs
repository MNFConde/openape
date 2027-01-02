use super::{
    Change, FilterState, GridData, GridHistory, HISTORY_LIMIT, SelectionState, Sheet,
    ascii_preview, cell_message, parse_cell, parse_table, shape_label, sheet_metadata_matches,
    validate_sheet_shape,
};
use openape_desktop_source::editor::{CalibrationMetadata, ascii_values_from_text};
use openape_workbench::selection::Cell;
use std::cell::RefCell;

fn data_with(sheets: Vec<Sheet>) -> GridData {
    GridData {
        history: RefCell::default(),
        sheets,
        notice: RefCell::default(),
        active_sheet: RefCell::default(),
        active_cell: RefCell::default(),
        filter: RefCell::default(),
        show_diff: std::cell::Cell::new(false),
    }
}

fn selected_cells(state: &SelectionState) -> Vec<(usize, usize)> {
    state
        .selection
        .cells()
        .map(|cell| (cell.row, cell.col))
        .collect()
}

fn escape_state(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn serialize_grid(data: &GridData) -> String {
    let mut lines = vec![
        format!("active_sheet={:?}", *data.active_sheet.borrow()),
        format!(
            "active_cell={:?}",
            (*data.active_cell.borrow()).map(|cell| (cell.row, cell.col))
        ),
        format!("show_diff={}", data.show_diff.get()),
    ];
    let filter = data.filter.borrow().clone();
    lines.push(format!(
        "filter={}|{}",
        escape_state(&filter.query),
        filter.modified_only
    ));
    for (sheet_index, sheet) in data.sheets.iter().enumerate() {
        lines.push(format!(
            "sheet={sheet_index}|{}|{}|{}|{}|{}|{}",
            escape_state(&sheet.name),
            shape_label(&sheet.shape),
            sheet.rows,
            sheet.width,
            sheet.cell_count,
            sheet.preview_enabled()
        ));
        let mut edits = sheet
            .edits
            .borrow()
            .iter()
            .map(|(&index, value)| (index, value.clone()))
            .collect::<Vec<_>>();
        edits.sort_unstable_by_key(|(index, _)| *index);
        for (index, value) in edits {
            lines.push(format!("edit={index}|{}", escape_state(&value)));
        }
        for cell in sheet.selection.borrow().selection.cells() {
            lines.push(format!("selected={},{}", cell.row, cell.col));
        }
    }
    let history = data.history.borrow();
    for (name, stack) in [("undo", &history.undo), ("redo", &history.redo)] {
        for (batch_index, batch) in stack.iter().enumerate() {
            lines.push(format!("{name}_batch={batch_index}|{}", batch.len()));
            for change in batch {
                lines.push(format!(
                    "{name}_change={}|{}|{}|{}",
                    change.sheet,
                    change.index,
                    escape_state(&change.before),
                    escape_state(&change.after)
                ));
            }
        }
    }
    lines.join("\n")
}

#[test]
fn shape_label_and_cell_message_cover_full_dimensions() {
    assert_eq!(shape_label(&[]), "-");
    assert_eq!(shape_label(&[16]), "16");
    assert_eq!(shape_label(&[2, 3, 4]), "2x3x4");

    let sheet = Sheet::new(
        "map",
        &[2, 3, 4],
        &[0.0; 24],
        None,
        CalibrationMetadata::default(),
    )
    .expect("三维表");
    assert_eq!(sheet.shape_label(), "2x3x4");
    assert_eq!(sheet.rows, 6);
    assert_eq!(sheet.width, 4);
    assert_eq!(sheet.cell_count, 24);
    assert_eq!(
        cell_message(&sheet, 5, "应填写有限数值"),
        "map 行 2 列 2（第 6 格）应填写有限数值"
    );
}

#[test]
fn parse_cell_validates_finite_range_and_ascii_bytes() {
    let ranged = CalibrationMetadata::new(false, None, Some(-10.0), Some(10.0));
    assert_eq!(parse_cell(&ranged, " 10 ").expect("上界"), 10.0);
    assert_eq!(parse_cell(&ranged, "-10").expect("下界"), -10.0);
    assert!(
        parse_cell(&ranged, "10.1")
            .expect_err("超上界")
            .contains("超出量程")
    );
    assert!(
        parse_cell(&ranged, "-10.1")
            .expect_err("超下界")
            .contains("超出量程")
    );
    for text in ["NaN", "inf", "abc", ""] {
        assert!(parse_cell(&ranged, text).is_err(), "非法数值: {text:?}");
    }

    let inverted = CalibrationMetadata::new(false, None, Some(10.0), Some(-10.0));
    assert_eq!(
        parse_cell(&inverted, "1000").expect("上下限颠倒视为未声明量程"),
        1000.0
    );
    assert_eq!(inverted.range_label(), "-");

    let ascii = CalibrationMetadata::new(true, None, Some(0.0), Some(255.0));
    for (text, expected) in [("0", 0.0), ("32", 32.0), ("126", 126.0)] {
        assert_eq!(parse_cell(&ascii, text).expect("合法 ASCII 字节"), expected);
    }
    assert!(
        parse_cell(&ascii, "1")
            .expect_err("不可打印字节")
            .contains("可打印 ASCII")
    );
    for text in ["31", "127", "255", "65.5", "256", "-1"] {
        assert!(parse_cell(&ascii, text).is_err(), "非法 ASCII: {text}");
    }
}

#[test]
fn ascii_preview_requires_printable_prefix_and_trailing_zeros() {
    let ascii = CalibrationMetadata::new(true, None, Some(0.0), Some(255.0));
    let values = [79.0, 80.0, 69.0, 78.0, 0.0, 0.0];
    assert_eq!(
        ascii_preview(&ascii, values.len(), |index| values[index].to_string()).expect("合法 ASCII"),
        "OPEN"
    );

    let full = [65.0, 66.0, 67.0];
    assert_eq!(
        ascii_preview(&ascii, full.len(), |index| full[index].to_string()).expect("填满无尾零"),
        "ABC"
    );
    assert_eq!(
        ascii_preview(&ascii, 3, |_| "0".to_owned()).expect("全零"),
        ""
    );

    let bad_byte = [65.0, 1.0, 0.0];
    let (index, reason) =
        ascii_preview(&ascii, bad_byte.len(), |index| bad_byte[index].to_string())
            .expect_err("非法字节");
    assert_eq!(index, 1);
    assert!(reason.contains("可打印 ASCII"), "{reason}");

    let bad_padding = [65.0, 0.0, 66.0];
    let (index, reason) = ascii_preview(&ascii, bad_padding.len(), |index| {
        bad_padding[index].to_string()
    })
    .expect_err("尾零后非零");
    assert_eq!(index, 2);
    assert!(reason.contains("尾零之后"), "{reason}");

    let printable_only = CalibrationMetadata::new(true, None, Some(32.0), Some(126.0));
    let padded = [65.0, 0.0];
    let (index, reason) = ascii_preview(&printable_only, padded.len(), |index| {
        padded[index].to_string()
    })
    .expect_err("尾零超出量程");
    assert_eq!(index, 1);
    assert!(reason.contains("超出量程"), "{reason}");
}

#[test]
fn sparse_sheet_keeps_large_map_edits_and_folds_committed_values() {
    let values = (0..4096).map(f64::from).collect::<Vec<_>>();
    let mut staged = values.clone();
    staged[7] = 7000.0;
    staged[4095] = -1.0;
    let metadata = CalibrationMetadata::new(false, Some(vec![0xaa, 0xbb]), None, None);
    let sheet =
        Sheet::new("big_map", &[2, 2048], &values, Some(&staged), metadata).expect("大 Map");
    assert_eq!(sheet.rows, 2);
    assert_eq!(sheet.width, 2048);
    assert_eq!(sheet.cell_count, 4096);
    {
        let edits = sheet.edits.borrow();
        assert_eq!(edits.len(), 2, "只为有差异的格建立覆盖");
        assert_eq!(edits.get(&7).map(String::as_str), Some("7000"));
        assert_eq!(edits.get(&4095).map(String::as_str), Some("-1"));
    }
    assert_eq!(sheet.current_text(0), "0");
    assert_eq!(sheet.current_text(7), "7000");
    assert_eq!(sheet.original_value(7), "7");
    assert!(sheet.has_staged_edits());

    sheet.set_override(7, "7".to_owned());
    assert_eq!(sheet.current_text(7), "7");
    assert_eq!(sheet.edits.borrow().len(), 1, "恢复原值即移除覆盖");
    sheet.set_override(4095, "4095".to_owned());
    assert!(!sheet.has_staged_edits());

    sheet.set_override(10, "10.0".to_owned());
    assert_eq!(sheet.current_text(10), "10.0");
    assert!(!sheet.has_staged_edits(), "文本不同但数值未变不计暂存修改");
    sheet.set_override(10, "11".to_owned());
    sheet.set_override(11, "12".to_owned());
    assert!(sheet.has_staged_edits());
    assert_eq!(sheet.edits.borrow().len(), 2);
    sheet.set_override(sheet.cell_count, "越界".to_owned());
    assert_eq!(sheet.edits.borrow().len(), 2);

    sheet.commit_edits();
    assert_eq!(sheet.original_value(10), "11");
    assert_eq!(sheet.original_value(11), "12");
    assert_eq!(sheet.current_text(4095), "4095");
    assert!(sheet.edits.borrow().is_empty());
    assert!(!sheet.has_staged_edits());

    sheet.set_override(0, "bad".to_owned());
    sheet.commit_edits();
    assert_eq!(sheet.original_value(0), "0", "非法文本不得改写基线");
    assert!(sheet.edits.borrow().is_empty());
}

#[test]
fn ascii_text_fill_converts_selection_to_padded_values() {
    let values = ascii_values_from_text("OK", 4).expect("ASCII 转换");
    assert_eq!(values, [79.0, 75.0, 0.0, 0.0]);
    let metadata = CalibrationMetadata::new(true, None, Some(0.0), Some(255.0));
    let sheet = Sheet::new("label", &[4], &[0.0; 4], None, metadata).expect("ASCII 表");
    for (index, value) in values.into_iter().enumerate() {
        sheet.set_override(index, value.to_string());
    }
    let metadata = sheet.metadata.borrow();
    assert_eq!(
        ascii_preview(&metadata, sheet.cell_count, |index| sheet
            .current_text(index))
        .expect("ASCII 预览"),
        "OK"
    );
    assert_eq!(sheet.current_text(3), "0");
    assert!(ascii_values_from_text("TOO-LONG", 4).is_err());
}

#[test]
fn sheet_new_rejects_mismatched_shape_and_empty_values() {
    assert!(
        Sheet::new(
            "bad",
            &[2, 3],
            &[1.0, 2.0],
            None,
            CalibrationMetadata::default()
        )
        .is_none()
    );
    assert!(Sheet::new("empty", &[0], &[], None, CalibrationMetadata::default()).is_none());
    assert!(
        Sheet::new(
            "zero",
            &[0, 1],
            &[1.0],
            None,
            CalibrationMetadata::default()
        )
        .is_none()
    );
}

#[test]
fn sheet_shape_validation_reports_zero_overflow_mismatch_and_empty() {
    assert_eq!(
        validate_sheet_shape(&[], 3).expect("未声明维度按一维"),
        (1, 3)
    );
    assert_eq!(validate_sheet_shape(&[2, 3], 6).expect("二维"), (2, 3));
    assert!(
        validate_sheet_shape(&[], 0)
            .expect_err("空值")
            .contains("读取值为空")
    );
    assert!(
        validate_sheet_shape(&[0, 2], 2)
            .expect_err("零维度")
            .contains("含 0")
    );
    assert!(
        validate_sheet_shape(&[2, 3], 5)
            .expect_err("维度不一致")
            .contains("不一致")
    );
    assert!(
        validate_sheet_shape(&[u32::MAX, u32::MAX, u32::MAX, 4], 4)
            .expect_err("乘积溢出")
            .contains("溢出")
    );
}

#[test]
fn preview_toggle_matches_shape_and_skips_ascii_sheets() {
    let curve = Sheet::new(
        "curve",
        &[4],
        &[1.0, 2.0, 3.0, 4.0],
        None,
        CalibrationMetadata::default(),
    )
    .expect("Curve 表");
    assert_eq!(
        curve.preview_kind(),
        Some(super::preview::PreviewKind::Curve)
    );
    curve.set_preview_enabled(true);
    assert!(curve.preview_enabled());

    let map = Sheet::new(
        "map",
        &[2, 2],
        &[1.0, 2.0, 3.0, 4.0],
        None,
        CalibrationMetadata::default(),
    )
    .expect("Map 表");
    assert_eq!(
        map.preview_kind(),
        Some(super::preview::PreviewKind::Heatmap)
    );

    let ascii = Sheet::new(
        "label",
        &[4],
        &[65.0, 66.0, 67.0, 0.0],
        None,
        CalibrationMetadata::new(true, None, Some(0.0), Some(255.0)),
    )
    .expect("ASCII 表");
    assert_eq!(ascii.preview_kind(), None);
    ascii.set_preview_enabled(true);
    assert!(!ascii.preview_enabled());
}

#[test]
fn selection_state_covers_rows_columns_ctrl_shift_and_out_of_bounds() {
    let mut state = SelectionState::new(4, 5);
    assert!(state.begin(Cell::new(1, 2), false, false));
    state.finish();
    assert_eq!(selected_cells(&state), [(1, 2)]);

    assert!(state.begin(Cell::new(3, 4), false, false));
    assert!(state.drag_to(Cell::new(2, 3)));
    state.finish();
    assert_eq!(
        selected_cells(&state),
        [(2, 3), (2, 4), (3, 3), (3, 4)],
        "反向拖动按矩形归一"
    );

    assert!(!state.begin(Cell::new(4, 0), false, false));
    assert!(!state.begin(Cell::new(0, 5), false, false));
    assert_eq!(selected_cells(&state).len(), 4);

    assert!(state.begin(Cell::new(1, 1), false, false));
    assert!(!state.drag_to(Cell::new(4, 4)), "越界拖动被拒绝");
    state.finish();
    assert_eq!(
        selected_cells(&state),
        [(1, 1)],
        "越界停在最后有效位置，不改变已有效区域"
    );

    assert!(state.begin(Cell::new(0, 0), true, false));
    state.finish();
    assert_eq!(selected_cells(&state), [(0, 0), (1, 1)]);
    assert!(state.begin(Cell::new(0, 0), true, false));
    state.finish();
    assert_eq!(selected_cells(&state), [(1, 1)], "Ctrl 再次点击切换移除");

    assert!(state.begin(Cell::new(2, 2), false, true));
    state.finish();
    assert_eq!(selected_cells(&state).len(), 9, "Shift 从锚点扩展矩形");

    assert!(state.select_row(1, false, false));
    assert_eq!(
        selected_cells(&state),
        [(1, 0), (1, 1), (1, 2), (1, 3), (1, 4)]
    );
    assert!(state.select_row(1, true, false));
    assert!(
        selected_cells(&state).is_empty(),
        "Ctrl 点击已选整行可切换取消"
    );
    assert!(state.select_row(0, false, false));
    assert!(state.select_row(2, true, false));
    assert_eq!(selected_cells(&state).len(), 10, "Ctrl 追加另一整行");
    assert!(state.select_row(3, false, true));
    assert_eq!(selected_cells(&state).len(), 10, "Shift 扩展相邻行");
    assert!(state.is_selected(Cell::new(2, 0)));
    assert!(state.is_selected(Cell::new(3, 4)));
    assert!(!state.select_row(4, false, false));

    assert!(state.select_col(4, false, false));
    assert_eq!(selected_cells(&state), [(0, 4), (1, 4), (2, 4), (3, 4)]);
    assert!(state.select_col(2, true, false));
    assert_eq!(selected_cells(&state).len(), 8, "Ctrl 追加整列");
    assert!(!state.select_col(5, false, false));

    assert!(state.select_all());
    assert_eq!(selected_cells(&state).len(), 20, "全选覆盖整表");
    assert!(state.clear());
    assert!(selected_cells(&state).is_empty());
    assert!(!state.clear());
}

#[test]
fn filter_matches_name_and_shape_and_tracks_query_normalization() {
    let sheet = Sheet::new(
        "EngineMap",
        &[2, 4],
        &[0.0; 8],
        None,
        CalibrationMetadata::default(),
    )
    .expect("二维表");
    assert!(sheet_metadata_matches(&sheet, ""));
    assert!(sheet_metadata_matches(&sheet, " engine "));
    assert!(sheet_metadata_matches(&sheet, "2X4"));
    assert!(!sheet_metadata_matches(&sheet, "4x2"));

    let mut filter = FilterState::default();
    filter.set_query("  ENGINE  ");
    assert_eq!(filter.query, "engine");
    assert!(!filter.modified_only);
}

#[test]
fn history_is_bounded_and_discard_prunes_sheet_changes() {
    let mut history = GridHistory::default();
    let change = |sheet: usize, index: usize| Change {
        point_batch: false,
        sheet,
        index,
        before: "0".to_owned(),
        after: (index + 1).to_string(),
    };
    for index in 0..(HISTORY_LIMIT + 5) {
        history.record(vec![change(0, index)]);
    }
    assert_eq!(history.undo.len(), HISTORY_LIMIT);
    assert_eq!(history.undo[0][0].index, 5, "最旧批次被移出");

    let mut undone = 0;
    while let Some(batch) = history.take(false) {
        undone += 1;
        history.complete(false, batch);
    }
    assert_eq!(undone, HISTORY_LIMIT);
    assert!(history.undo.is_empty());
    assert_eq!(history.redo.len(), HISTORY_LIMIT);
    assert!(history.take(false).is_none(), "撤销不越界");

    let mut redone = 0;
    while let Some(batch) = history.take(true) {
        redone += 1;
        history.complete(true, batch);
    }
    assert_eq!(redone, HISTORY_LIMIT);
    assert!(history.redo.is_empty());
    assert_eq!(history.undo.len(), HISTORY_LIMIT);
    assert!(history.take(true).is_none(), "重做不越界");

    let batch = history.take(false).expect("可撤销批次");
    history.complete(false, batch);
    assert_eq!(history.redo.len(), 1);
    history.record(vec![change(1, 0)]);
    assert!(history.redo.is_empty(), "新操作清空重做栈");

    history.record(vec![change(0, 1), change(1, 1)]);
    history.discard_sheet(1);
    assert!(
        history
            .undo
            .iter()
            .flatten()
            .all(|change| change.sheet == 0)
    );

    let batch = history.take(false).expect("可撤销批次");
    let remaining = history.undo.len();
    history.restore(false, batch);
    assert_eq!(history.undo.len(), remaining + 1, "冲突时可恢复原批次");
    history.clear();
    assert!(history.undo.is_empty() && history.redo.is_empty());
}

#[test]
fn multi_sheet_selection_and_discard_keep_original_values_untouched() {
    let curve = Sheet::new(
        "curve",
        &[4],
        &[1.0, 2.0, 3.0, 4.0],
        Some(&[1.0, 9.0, 3.0, 4.0]),
        CalibrationMetadata::default(),
    )
    .expect("Curve 表");
    let map = Sheet::new(
        "map",
        &[2, 2],
        &[10.0, 20.0, 30.0, 40.0],
        Some(&[10.0, 25.0, 30.0, 41.0]),
        CalibrationMetadata::default(),
    )
    .expect("Map 表");
    let data = data_with(vec![curve, map]);

    data.sheets[0]
        .selection
        .borrow_mut()
        .select_row(0, false, false);
    data.sheets[1]
        .selection
        .borrow_mut()
        .select_col(1, false, false);
    assert_eq!(data.selected_sheet_count(), 2);
    assert_eq!(data.selected_count(), 6);
    assert_eq!(
        data.selected_targets().expect("跨表选区"),
        [(0, 0), (0, 1), (0, 2), (0, 3), (1, 1), (1, 3)]
    );
    assert_eq!(data.sheets[0].original_value(1), "2");
    assert_eq!(data.sheets[0].current_text(1), "9");
    assert_eq!(data.sheets[1].original_value(1), "20");
    assert_eq!(data.sheets[1].current_text(1), "25");
    assert_eq!(
        data.sheets[1].edits.borrow().len(),
        2,
        "选择只改变选区，不触发编辑或写入"
    );

    data.sheets[0].clear_edits();
    assert_eq!(data.sheets[0].original_value(1), "2");
    assert_eq!(data.sheets[0].current_text(1), "2");
    assert!(!data.sheets[0].has_staged_edits());
    assert_eq!(data.sheets[1].current_text(1), "25");
}

#[test]
fn grid_state_serialization_tracks_drafts_history_and_filter() {
    let curve = Sheet::new(
        "curve",
        &[4],
        &[1.0, 2.0, 3.0, 4.0],
        Some(&[1.0, 9.0, 3.0, 4.0]),
        CalibrationMetadata::default(),
    )
    .expect("Curve 表");
    let map = Sheet::new(
        "map",
        &[2, 2],
        &[10.0, 20.0, 30.0, 40.0],
        Some(&[10.0, 20.0, 30.0, 41.0]),
        CalibrationMetadata::default(),
    )
    .expect("Map 表");
    let data = data_with(vec![curve, map]);
    data.sheets[0]
        .selection
        .borrow_mut()
        .select_row(0, false, false);
    data.sheets[1]
        .selection
        .borrow_mut()
        .select_col(1, false, false);
    *data.active_sheet.borrow_mut() = Some(1);
    *data.active_cell.borrow_mut() = Some(Cell::new(1, 1));
    data.filter.borrow_mut().set_query(" Map ");
    data.filter.borrow_mut().modified_only = true;
    data.show_diff.set(true);
    data.history.borrow_mut().record(vec![Change {
        point_batch: false,
        sheet: 0,
        index: 1,
        before: "2".to_owned(),
        after: "9".to_owned(),
    }]);

    let encoded = serialize_grid(&data);
    assert!(encoded.contains("active_sheet=Some(1)"), "{encoded}");
    assert!(encoded.contains("active_cell=Some((1, 1))"), "{encoded}");
    assert!(encoded.contains("show_diff=true"), "{encoded}");
    assert!(encoded.contains("filter=map|true"), "{encoded}");
    assert!(encoded.contains("sheet=0|curve|4|1|4|4|false"), "{encoded}");
    assert!(encoded.contains("edit=1|9"), "{encoded}");
    assert!(encoded.contains("selected=0,0"), "{encoded}");
    assert!(encoded.contains("selected=1,1"), "{encoded}");
    assert!(encoded.contains("undo_batch=0|1"), "{encoded}");
    assert!(encoded.contains("undo_change=0|1|2|9"), "{encoded}");
    assert_eq!(encoded, serialize_grid(&data), "序列化文本确定且可复核");

    data.sheets[0].clear_edits();
    data.history.borrow_mut().discard_sheet(0);
    let cleared = serialize_grid(&data);
    assert!(!cleared.contains("edit=1|9"), "{cleared}");
    assert!(!cleared.contains("undo_batch"), "{cleared}");
    assert_eq!(data.sheets[0].original_value(1), "2");
}

#[test]
fn parse_table_validates_shape_and_locates_invalid_cells() {
    let table = parse_table("1\t2\n3\t4\n").expect("合法表格");
    assert_eq!(
        table,
        vec![
            vec!["1".to_owned(), "2".to_owned()],
            vec!["3".to_owned(), "4".to_owned()]
        ]
    );

    let ragged = parse_table("1\t2\n3").expect_err("列数不一致");
    assert_eq!(ragged.offset, Some((1, 1)));
    assert!(ragged.message.contains("应为 2 列"), "{}", ragged.message);

    let empty = parse_table("1\t\n").expect_err("空单元格");
    assert_eq!(empty.offset, Some((0, 1)));
    assert!(empty.message.contains("为空"), "{}", empty.message);

    let non_numeric = parse_table("1\tabc").expect_err("非数值");
    assert_eq!(non_numeric.offset, Some((0, 1)));
    assert!(
        non_numeric.message.contains("不是数值"),
        "{}",
        non_numeric.message
    );

    let non_finite = parse_table("1\tNaN").expect_err("非有限数值");
    assert_eq!(non_finite.offset, Some((0, 1)));
    assert!(
        non_finite.message.contains("不是有限数值"),
        "{}",
        non_finite.message
    );
}

#[test]
fn header_detail_shows_shape_range_raw_hex_and_ascii_preview() {
    let metadata = CalibrationMetadata::new(true, Some(b"OPEN\0".to_vec()), Some(0.0), Some(255.0));
    let sheet = Sheet::new(
        "label",
        &[5],
        &[79.0, 80.0, 69.0, 78.0, 0.0],
        None,
        metadata,
    )
    .expect("ASCII 表");
    let ok: Result<String, (usize, String)> = Ok("OPEN".to_owned());
    let detail = sheet.header_detail(Some(&ok));
    assert!(detail.contains("完整维度 5"), "{detail}");
    assert!(detail.contains("维度校验通过"), "{detail}");
    assert!(detail.contains("量程 [0, 255]"), "{detail}");
    assert!(detail.contains("原始 4f 50 45 4e 00"), "{detail}");
    assert!(detail.contains("ASCII 文本 \"OPEN\""), "{detail}");

    let invalid: Result<String, (usize, String)> = Err((2, "0x01 不是可打印 ASCII".to_owned()));
    let detail = sheet.header_detail(Some(&invalid));
    assert!(
        detail.contains("ASCII 无效（第 3 格：0x01 不是可打印 ASCII）"),
        "{detail}"
    );

    sheet.metadata.borrow_mut().clear_raw();
    let detail = sheet.header_detail(None);
    assert!(detail.contains("完整维度 5"), "{detail}");
    assert!(detail.contains("量程 [0, 255]"), "{detail}");
    assert!(detail.contains("原始 -"), "{detail}");
    assert!(!detail.contains("ASCII"), "{detail}");

    let plain =
        Sheet::new("plain", &[1], &[1.0], None, CalibrationMetadata::default()).expect("普通表");
    let detail = plain.header_detail(None);
    assert_eq!(
        detail,
        "完整维度 1（1 行 × 1 列，共 1 格，维度校验通过） ｜ 单位 - ｜ 量程 - ｜ 原始 -"
    );
}

#[test]
fn assist_cell_selection_is_bounded_deduplicated_and_rejects_invalid_input() {
    use super::{ASSIST_SELECTION_LIMIT, validate_assist_cells};

    assert!(validate_assist_cells(4, 5, &[]).is_err());
    assert!(validate_assist_cells(4, 5, &[(4, 0)]).is_err());
    assert!(validate_assist_cells(4, 5, &[(0, 5)]).is_err());

    let cells =
        validate_assist_cells(4, 5, &[(1, 2), (0, 0), (1, 2)]).expect("有效且重复坐标应规范化");
    assert_eq!(
        cells,
        [Cell::new(1, 2), Cell::new(0, 0)],
        "保持用户给定次序并去重"
    );

    let maximum = (0..ASSIST_SELECTION_LIMIT)
        .map(|index| (index / 16, index % 16))
        .collect::<Vec<_>>();
    assert_eq!(
        validate_assist_cells(16, 16, &maximum).unwrap().len(),
        ASSIST_SELECTION_LIMIT
    );
    let over_limit = (0..=ASSIST_SELECTION_LIMIT)
        .map(|index| (index / 16, index % 16))
        .collect::<Vec<_>>();
    assert!(
        validate_assist_cells(1, 1, &over_limit)
            .expect_err("超过上限应拒绝")
            .contains("最多选择")
    );
}

#[test]
fn assist_cell_selection_keeps_sparse_cells_without_expanding_a_rectangle() {
    use super::validate_assist_cells;

    let cells = validate_assist_cells(5, 5, &[(0, 0), (4, 4)]).expect("有效格");
    let mut state = SelectionState::new(5, 5);
    state.select_cells(&cells);
    assert_eq!(selected_cells(&state), [(0, 0), (4, 4)]);
}

#[test]
fn offscreen_axis_change_and_revert_do_not_restore_the_binding_epoch() {
    let axis = Sheet::new(
        "axis",
        &[10],
        &(0..10).map(f64::from).collect::<Vec<_>>(),
        None,
        CalibrationMetadata::default(),
    )
    .unwrap();
    let original = axis.edit_revision.get();
    axis.set_override(9, "9".into());
    axis.set_override(10, "20".into());
    assert_eq!(axis.edit_revision.get(), original);
    axis.set_override(9, "10".into());
    let edited = axis.edit_revision.get();
    assert_ne!(edited, original);
    axis.store_override(9, "10".into());
    assert_eq!(axis.edit_revision.get(), edited);
    axis.set_override(9, "9".into());
    assert_ne!(axis.edit_revision.get(), original);
    assert!(!axis.has_staged_edits());
}
