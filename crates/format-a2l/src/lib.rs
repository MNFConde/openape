//! A2L 信息源：把 A2L 解析成 `cal-core` 的变量树与轴绑定。
//!
//! 这是"信息源墙"（[11-architecture-layers] 的三道屏蔽墙之一）的 A2L 实现：
//! 上层只认 `cal-core` 的 IR，不认 `a2lfile` 的任何类型。类型名、枚举与块
//! 结构全部在这里消化掉。
//!
//! 两档输入的差别也在这里落地：A2L 档给得出单位、量程与换算，于是 IR 的
//! 语义字段被填满；仅 ELF 档给不出，那些字段保持为空（[D-13]）。
//!
//! [11-architecture-layers]: ../../docs/11-architecture-layers.md
//! [D-13]: ../../docs/decisions.md

#![forbid(unsafe_code)]

mod convert;
mod error;
mod layout;
pub mod project;
mod writer;

pub use error::Error;
pub use openape_cal_core::{Notice, NoticeSeverity as Severity};

use openape_cal_core::{AxisBinding, VariableTree};

use a2lfile::A2lObjectName;

/// 解析结果：变量树、轴绑定与读入期的提示。
#[derive(Debug, Clone)]
pub struct A2lSource {
    module: String,
    tree: VariableTree,
    binding: AxisBinding,
    project_variables: Vec<project::Variable>,
    notes: Vec<Notice>,
}

impl A2lSource {
    /// 命中的模块名。A2L 可能描述多个 ECU，这里只取一个。
    pub fn module(&self) -> &str {
        &self.module
    }

    /// 变量树，含标定量、观测量与被引用的轴。
    pub fn tree(&self) -> &VariableTree {
        &self.tree
    }

    /// 轴与值的绑定。
    pub fn binding(&self) -> &AxisBinding {
        &self.binding
    }

    /// 工程语义抽取结果，供装配层组装面向前端的变量表。
    pub fn project_variables(&self) -> &[project::Variable] {
        &self.project_variables
    }

    /// 读入期提示：跳过的对象、降级的语义、`a2lfile` 的告警。
    pub fn notes(&self) -> &[Notice] {
        &self.notes
    }
}

/// 把变量树与轴绑定导出成 A2L 文本。
///
/// 只有带角色的变量能导出：A2L 的每个对象都必须声明是观测量还是标定量，
/// 仅 ELF 档由用户先指定角色。
pub fn write_a2l(tree: &VariableTree, binding: &AxisBinding) -> Result<String, Error> {
    writer::write(tree, binding)
}

/// 解析 A2L 文本。
///
/// `module` 为 `None` 时要求文件里只有一个模块；多个模块且未指名时列出来
/// 让调用方选，不猜。
pub fn load_str(text: &str, module: Option<&str>) -> Result<A2lSource, Error> {
    let (file, messages) = a2lfile::load_from_string(text, None, false)
        .map_err(|err| Error::Parse(err.to_string()))?;

    let mut notes: Vec<Notice> = messages
        .iter()
        .map(|message| Notice::warning("a2lfile", message.to_string()))
        .collect();

    let selected = select_module(&file, module)?;
    let (tree, binding) = convert::build(selected, &mut notes)?;
    let project_variables = project::extract(selected, &tree, &mut notes);
    Ok(A2lSource {
        module: selected.get_name().to_owned(),
        tree,
        binding,
        project_variables,
        notes,
    })
}

fn select_module<'a>(
    file: &'a a2lfile::A2lFile,
    wanted: Option<&str>,
) -> Result<&'a a2lfile::Module, Error> {
    if let Some(name) = wanted {
        return file
            .project
            .module
            .iter()
            .find(|module| module.get_name() == name)
            .ok_or_else(|| Error::ModuleNotFound {
                wanted: name.to_owned(),
                available: available_modules(file),
            });
    }
    let mut modules = file.project.module.iter();
    match (modules.next(), modules.next()) {
        (Some(only), None) => Ok(only),
        _ => Err(Error::ModuleAmbiguous {
            available: available_modules(file),
        }),
    }
}

fn available_modules(file: &a2lfile::A2lFile) -> Vec<String> {
    file.project
        .module
        .iter()
        .map(|module| module.get_name().to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn golden() -> String {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/a2l/axis-binding-golden.a2l"
        );
        std::fs::read_to_string(path).expect("golden 夹具必须存在")
    }

    use openape_cal_core as cal_core;

    #[test]
    fn golden_a2l_matches_expected_ir() {
        // 验收（M2-04）：M0-5 golden 的解析结果与 RFC 第 8 节期望一致
        let source = load_str(&golden(), None).expect("golden 必须能读");
        assert_eq!(source.module(), "ECU");

        let binding = source.binding();
        assert_eq!(binding.axes().len(), 2);
        assert_eq!(binding.values().len(), 1);

        let x = binding
            .axis(&cal_core::Id::new("x_speed").expect("合法"))
            .expect("有 x_speed");
        assert_eq!(x.points(), 3);
        assert_eq!(
            x.symbol().as_str(),
            "x_speed",
            "golden 没写 SYMBOL_LINK，符号即对象名"
        );
        assert_eq!(x.address(), cal_core::Address::new(0x2040));
        assert_eq!(x.elem(), cal_core::ElemType::F32);

        let y = binding
            .axis(&cal_core::Id::new("y_temp").expect("合法"))
            .expect("有 y_temp");
        assert_eq!(y.points(), 4);
        assert_eq!(y.address(), cal_core::Address::new(0x2030));

        let map = binding
            .value(&cal_core::Id::new("eff_map").expect("合法"))
            .expect("有 eff_map");
        assert_eq!(map.dims(), &[4, 3], "MATRIX_DIM 3 4 逆序成 dims [4, 3]");
        assert_eq!(
            map.axes(),
            &[
                cal_core::Id::new("y_temp").expect("合法"),
                cal_core::Id::new("x_speed").expect("合法")
            ],
            "AXIS_DESCR 是 x 在前，dims 顺序要反转"
        );
        assert_eq!(map.address(), cal_core::Address::new(0x2060));
        assert_eq!(map.kind(), cal_core::ValueKind::Map);
    }

    #[test]
    fn golden_variables_carry_semantics() {
        let source = load_str(&golden(), None).expect("golden 必须能读");
        let tree = source.tree();
        assert_eq!(tree.len(), 3, "两条轴加一个 Map");

        let map = tree
            .get(&cal_core::Symbol::new("eff_map").expect("合法"))
            .expect("树里有 eff_map");
        assert_eq!(map.dims(), &[4, 3]);
        assert_eq!(map.elem(), cal_core::ElemType::F32);
        assert_eq!(map.byte_len().map(cal_core::ByteLen::get), Some(48));
        assert_eq!(map.role(), Some(cal_core::Role::Characteristic));

        let range = map.semantics().range().expect("A2L 给了量程");
        assert_eq!(range.min(), -1.0e9);
        assert_eq!(range.max(), 1.0e9);
        assert!(
            map.semantics().unit().is_none(),
            "golden 里 NO_COMPU_METHOD 没有单位"
        );
    }

    #[test]
    fn golden_notes_are_empty() {
        let source = load_str(&golden(), None).expect("golden 必须能读");
        assert!(
            source.notes().is_empty(),
            "严格夹具不该有告警：{:?}",
            source.notes()
        );
    }

    #[test]
    fn binding_serializes_to_rfc_shape() {
        // RFC 第 8 节快照里的 symbol 是 ELF 的 C 符号（cal_axis_x），那份快照
        // 来自"ELF 加配置"路径；A2L 路径没有 SYMBOL_LINK 时符号就是对象名。
        // 这里锁的是形状与轴值关系，标志名差异不影响两者互相对应。
        let source = load_str(&golden(), None).expect("golden 必须能读");
        let json = serde_json::to_value(source.binding()).expect("可序列化");
        let expected = serde_json::json!({
            "axes": [
                {"id": "x_speed", "symbol": "x_speed", "len": 3, "kind": "shared", "elem": "f32"},
                {"id": "y_temp", "symbol": "y_temp", "len": 4, "kind": "shared", "elem": "f32"}
            ],
            "values": [
                {"id": "eff_map", "symbol": "eff_map", "kind": "map",
                 "dims": [4, 3], "axes": ["y_temp", "x_speed"], "elem": "f32"}
            ],
            "diagnostics": []
        });
        assert_eq!(json, expected);
    }

    #[test]
    fn symbol_link_wins_over_object_name() {
        // 带 SYMBOL_LINK 时符号取 C 符号名，与 ELF 对得上
        let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin AXIS_PTS x_obj "" 0x2040 NO_INPUT_QUANTITY RL 0 NO_COMPU_METHOD 3 -1.0E9 1.0E9
      SYMBOL_LINK "cal_axis_x" 0
    /end AXIS_PTS
    /begin CHARACTERISTIC c_obj "" CURVE 0x2100 RL 0 NO_COMPU_METHOD -1.0E9 1.0E9
      SYMBOL_LINK "cal_curve" 0
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 3 -1.0E9 1.0E9
        AXIS_PTS_REF x_obj
      /end AXIS_DESCR
    /end CHARACTERISTIC
  /end MODULE
/end PROJECT
"#;
        let source = load_str(text, None).expect("要能读");
        let tree = source.tree();
        assert!(
            tree.get(&cal_core::Symbol::new("cal_axis_x").expect("合法"))
                .is_some(),
            "轴变量要按 C 符号名入树：{:?}",
            tree.iter()
                .map(|v| v.symbol().to_string())
                .collect::<Vec<_>>()
        );
        let curve = tree
            .get(&cal_core::Symbol::new("cal_curve").expect("合法"))
            .expect("曲线按 C 符号名入树");
        assert_eq!(curve.dims(), &[3]);
        let value = source
            .binding()
            .value(&cal_core::Id::new("c_obj").expect("合法"))
            .expect("值按对象名作 id");
        assert_eq!(value.symbol().as_str(), "cal_curve");
    }

    #[test]
    fn curve_with_com_axis_resolves_shared_axis() {
        let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin AXIS_PTS x_speed "" 0x2040 NO_INPUT_QUANTITY RL 0 NO_COMPU_METHOD 3 -1.0E9 1.0E9
    /end AXIS_PTS
    /begin CHARACTERISTIC limiter "" CURVE 0x2200 RL 0 NO_COMPU_METHOD -1.0E9 1.0E9
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 3 -1.0E9 1.0E9
        AXIS_PTS_REF x_speed
      /end AXIS_DESCR
    /end CHARACTERISTIC
  /end MODULE
/end PROJECT
"#;
        let source = load_str(text, None).expect("要能读");
        let value = source
            .binding()
            .value(&cal_core::Id::new("limiter").expect("合法"))
            .expect("有 limiter");
        assert_eq!(value.kind(), cal_core::ValueKind::Curve);
        assert_eq!(value.dims(), &[3]);
        assert_eq!(value.axes(), &[cal_core::Id::new("x_speed").expect("合法")]);
    }

    #[test]
    fn cuboid_without_axis_descr_is_skipped_with_notice() {
        let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin CHARACTERISTIC cube "" CUBOID 0x2300 RL 0 NO_COMPU_METHOD -1.0E9 1.0E9
      MATRIX_DIM 2 2 2
    /end CHARACTERISTIC
  /end MODULE
/end PROJECT
"#;
        let source = load_str(text, None).expect("跳过不是错误");
        assert!(source.binding().values().is_empty());
        assert!(
            source.notes().iter().any(|note| {
                let message = note.message();
                message.contains("Cuboid") && message.contains("AXIS_DESCR")
            }),
            "要说清楚跳过了什么：{:?}",
            source.notes()
        );
    }

    #[test]
    fn val_blk_enters_tree_without_binding() {
        let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 UWORD ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin CHARACTERISTIC table "" VAL_BLK 0x2400 RL 0 NO_COMPU_METHOD 0 65535
      MATRIX_DIM 2 8
    /end CHARACTERISTIC
  /end MODULE
/end PROJECT
"#;
        let source = load_str(text, None).expect("要能读");
        assert!(
            source.binding().values().is_empty(),
            "没有轴的值数组不该进绑定表"
        );
        let variable = source
            .tree()
            .get(&cal_core::Symbol::new("table").expect("合法"))
            .expect("要进变量树");
        assert_eq!(variable.dims(), &[8, 2], "MATRIX_DIM 逆序");
        assert_eq!(variable.elem(), cal_core::ElemType::U16);
    }

    fn ascii_text(datatype: &str, conversion: &str, body: &str) -> String {
        format!(
            r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 {datatype} ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin COMPU_METHOD CM_LINEAR "" LINEAR "%6.2" ""
      COEFFS_LINEAR 1.0 0.0
    /end COMPU_METHOD
    /begin COMPU_METHOD CM_IDENT "" IDENTICAL "%s" ""
    /end COMPU_METHOD
    /begin CHARACTERISTIC label "" ASCII 0x2500 RL 0 {conversion} 0 255
{body}
    /end CHARACTERISTIC
  /end MODULE
/end PROJECT
"#
        )
    }

    #[test]
    fn ascii_requires_direct_explicit_storage() {
        let text = ascii_text("UBYTE", "NO_COMPU_METHOD", "NUMBER 16");
        for invalid in [
            text.replace("FNC_VALUES 1 UBYTE ROW_DIR DIRECT", ""),
            text.replace("ROW_DIR DIRECT", "ROW_DIR PLONG"),
            text.replace("FNC_VALUES 1", "FNC_VALUES 2"),
        ] {
            let source = load_str(&invalid, None).expect("解析工程");
            assert!(
                source
                    .tree()
                    .get(&cal_core::Symbol::new("label").expect("合法"))
                    .is_none()
            );
            assert!(
                source
                    .notes()
                    .iter()
                    .any(|note| note.message().contains("连续存储"))
            );
        }
    }

    #[test]
    fn ascii_characteristic_enters_tree_without_binding() {
        let source = load_str(
            &ascii_text("UBYTE", "NO_COMPU_METHOD", "      NUMBER 16"),
            None,
        )
        .expect("ASCII 要能读");
        assert!(source.binding().values().is_empty(), "ASCII 不进绑定表");
        let variable = source
            .tree()
            .get(&cal_core::Symbol::new("label").expect("合法"))
            .expect("ASCII 要进变量树");
        assert_eq!(variable.elem(), cal_core::ElemType::U8);
        assert_eq!(variable.dims(), &[16]);
        assert_eq!(variable.role(), Some(cal_core::Role::Characteristic));
        assert!(variable.semantics().is_ascii());
        assert!(variable.semantics().scale().is_none());
    }

    #[test]
    fn ascii_accepts_single_dimension_matrix_dim_and_identical_conversion() {
        let source = load_str(
            &ascii_text("UBYTE", "CM_IDENT", "      MATRIX_DIM 12"),
            None,
        )
        .expect("ASCII 要能读");
        let variable = source
            .tree()
            .get(&cal_core::Symbol::new("label").expect("合法"))
            .expect("ASCII 要进变量树");
        assert_eq!(variable.dims(), &[12]);
        assert!(variable.semantics().is_ascii());
        assert!(variable.semantics().scale().is_none());
    }

    #[test]
    fn ascii_accepts_matching_number_and_matrix_dim() {
        let source = load_str(
            &ascii_text(
                "UBYTE",
                "NO_COMPU_METHOD",
                "      NUMBER 12\n      MATRIX_DIM 12",
            ),
            None,
        )
        .expect("ASCII 要能读");
        let variable = source
            .tree()
            .get(&cal_core::Symbol::new("label").expect("合法"))
            .expect("ASCII 要进变量树");
        assert_eq!(variable.dims(), &[12]);
        assert!(variable.semantics().is_ascii());
    }

    #[test]
    fn ascii_rejects_invalid_declarations() {
        let cases = [
            ("UWORD", "NO_COMPU_METHOD", "      NUMBER 8", "U8"),
            ("UBYTE", "NO_COMPU_METHOD", "      MATRIX_DIM 2 4", "一维"),
            ("UBYTE", "NO_COMPU_METHOD", "      NUMBER 0", "大于 0"),
            ("UBYTE", "NO_COMPU_METHOD", "      MATRIX_DIM 0", "大于 0"),
            ("UBYTE", "NO_COMPU_METHOD", "", "长度"),
            (
                "UBYTE",
                "NO_COMPU_METHOD",
                "      NUMBER 8\n      MATRIX_DIM 4",
                "不一致",
            ),
            ("UBYTE", "CM_LINEAR", "      NUMBER 8", "换算"),
            ("UBYTE", "CM_MISSING", "      NUMBER 8", "不存在"),
            (
                "UBYTE",
                "NO_COMPU_METHOD",
                "      NUMBER 8\n      ENCODING UTF8",
                "ENCODING",
            ),
            (
                "UBYTE",
                "NO_COMPU_METHOD",
                "      NUMBER 8\n      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 8 0 255\n      /end AXIS_DESCR",
                "AXIS_DESCR",
            ),
            (
                "UBYTE",
                "NO_COMPU_METHOD",
                "      NUMBER 8\n      /begin MAP_LIST\n        map_a\n      /end MAP_LIST",
                "MAP_LIST",
            ),
            (
                "UBYTE",
                "NO_COMPU_METHOD",
                "      NUMBER 8\n      /begin VIRTUAL_CHARACTERISTIC\n        \"x\"\n        label\n      /end VIRTUAL_CHARACTERISTIC",
                "虚拟",
            ),
        ];
        for (datatype, conversion, body, needle) in cases {
            let source = load_str(&ascii_text(datatype, conversion, body), None)
                .expect("跳过 ASCII 不是解析错误");
            assert!(
                source.tree().is_empty(),
                "{needle} 应跳过：{:?}",
                source.notes()
            );
            assert!(
                source.notes().iter().any(|note| {
                    let message = note.message();
                    message.contains("ASCII") && message.contains(needle)
                }),
                "{needle} 的提示要说清原因：{:?}",
                source.notes()
            );
        }
    }

    fn cuboid_text(
        layout: &str,
        deposit: &str,
        matrix_dim: &str,
        axis_points: [u16; 3],
        z_axis_points: u16,
        extra: &str,
    ) -> String {
        format!(
            r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
{layout}
    /begin AXIS_PTS x_axis "" 0x2000 NO_INPUT_QUANTITY RL 0 NO_COMPU_METHOD {x} -1.0E9 1.0E9
    /end AXIS_PTS
    /begin AXIS_PTS y_axis "" 0x2010 NO_INPUT_QUANTITY RL 0 NO_COMPU_METHOD {y} -1.0E9 1.0E9
    /end AXIS_PTS
    /begin AXIS_PTS z_axis "" 0x2020 NO_INPUT_QUANTITY RL 0 NO_COMPU_METHOD {z_axis_points} -1.0E9 1.0E9
    /end AXIS_PTS
    /begin CHARACTERISTIC cube "" CUBOID 0x3000 {deposit} 0 NO_COMPU_METHOD -1.0E9 1.0E9
      {matrix_dim}
{extra}
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD {x} -1.0E9 1.0E9
        AXIS_PTS_REF x_axis
      /end AXIS_DESCR
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD {y} -1.0E9 1.0E9
        AXIS_PTS_REF y_axis
      /end AXIS_DESCR
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD {z} -1.0E9 1.0E9
        AXIS_PTS_REF z_axis
      /end AXIS_DESCR
    /end CHARACTERISTIC
  /end MODULE
/end PROJECT
"#,
            x = axis_points[0],
            y = axis_points[1],
            z = axis_points[2]
        )
    }

    #[test]
    fn cuboid_cube4_cube5_read_with_explicit_dims_and_axis_order() {
        let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin RECORD_LAYOUT RL_ROW
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin RECORD_LAYOUT RL_COL
      FNC_VALUES 1 FLOAT32_IEEE COLUMN_DIR DIRECT
    /end RECORD_LAYOUT
    /begin AXIS_PTS x_axis "" 0x2000 NO_INPUT_QUANTITY RL_ROW 0 NO_COMPU_METHOD 2 -1.0E9 1.0E9
    /end AXIS_PTS
    /begin AXIS_PTS y_axis "" 0x2010 NO_INPUT_QUANTITY RL_ROW 0 NO_COMPU_METHOD 3 -1.0E9 1.0E9
    /end AXIS_PTS
    /begin AXIS_PTS z_axis "" 0x2020 NO_INPUT_QUANTITY RL_ROW 0 NO_COMPU_METHOD 4 -1.0E9 1.0E9
    /end AXIS_PTS
    /begin AXIS_PTS a4_axis "" 0x2030 NO_INPUT_QUANTITY RL_ROW 0 NO_COMPU_METHOD 5 -1.0E9 1.0E9
    /end AXIS_PTS
    /begin AXIS_PTS a5_axis "" 0x2040 NO_INPUT_QUANTITY RL_ROW 0 NO_COMPU_METHOD 6 -1.0E9 1.0E9
    /end AXIS_PTS
    /begin CHARACTERISTIC cuboid "" CUBOID 0x3000 RL_ROW 0 NO_COMPU_METHOD -1.0E9 1.0E9
      MATRIX_DIM 2 3 4
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 2 -1.0E9 1.0E9
        AXIS_PTS_REF x_axis
      /end AXIS_DESCR
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 3 -1.0E9 1.0E9
        AXIS_PTS_REF y_axis
      /end AXIS_DESCR
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 4 -1.0E9 1.0E9
        AXIS_PTS_REF z_axis
      /end AXIS_DESCR
    /end CHARACTERISTIC
    /begin CHARACTERISTIC cube4 "" CUBE_4 0x3100 RL_COL 0 NO_COMPU_METHOD -1.0E9 1.0E9
      MATRIX_DIM 2 3 4 5
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 2 -1.0E9 1.0E9
        AXIS_PTS_REF x_axis
      /end AXIS_DESCR
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 3 -1.0E9 1.0E9
        AXIS_PTS_REF y_axis
      /end AXIS_DESCR
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 4 -1.0E9 1.0E9
        AXIS_PTS_REF z_axis
      /end AXIS_DESCR
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 5 -1.0E9 1.0E9
        AXIS_PTS_REF a4_axis
      /end AXIS_DESCR
    /end CHARACTERISTIC
    /begin CHARACTERISTIC cube5 "" CUBE_5 0x3200 RL_ROW 0 NO_COMPU_METHOD -1.0E9 1.0E9
      MATRIX_DIM 2 3 4 5 6
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 2 -1.0E9 1.0E9
        AXIS_PTS_REF x_axis
      /end AXIS_DESCR
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 3 -1.0E9 1.0E9
        AXIS_PTS_REF y_axis
      /end AXIS_DESCR
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 4 -1.0E9 1.0E9
        AXIS_PTS_REF z_axis
      /end AXIS_DESCR
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 5 -1.0E9 1.0E9
        AXIS_PTS_REF a4_axis
      /end AXIS_DESCR
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 6 -1.0E9 1.0E9
        AXIS_PTS_REF a5_axis
      /end AXIS_DESCR
    /end CHARACTERISTIC
  /end MODULE
/end PROJECT
"#;
        let source = load_str(text, None).expect("多维矩阵要能读");
        let binding = source.binding();
        assert_eq!(binding.values().len(), 3);
        assert_eq!(binding.axes().len(), 5, "共享轴去重后只有 5 条");
        let id = |name: &str| cal_core::Id::new(name).expect("合法");

        let cuboid = binding.value(&id("cuboid")).expect("有 cuboid");
        assert_eq!(cuboid.kind(), cal_core::ValueKind::Higher);
        assert_eq!(cuboid.dims(), &[4, 3, 2], "ROW_DIR 逆序");
        assert_eq!(cuboid.axes(), &[id("z_axis"), id("y_axis"), id("x_axis")]);

        let cube4 = binding.value(&id("cube4")).expect("有 cube4");
        assert_eq!(cube4.kind(), cal_core::ValueKind::Higher);
        assert_eq!(cube4.dims(), &[5, 4, 2, 3], "COLUMN_DIR 先交换 x/y 再逆序");
        assert_eq!(
            cube4.axes(),
            &[id("a4_axis"), id("z_axis"), id("x_axis"), id("y_axis")]
        );

        let cube5 = binding.value(&id("cube5")).expect("有 cube5");
        assert_eq!(cube5.kind(), cal_core::ValueKind::Higher);
        assert_eq!(cube5.dims(), &[6, 5, 4, 3, 2]);
        assert_eq!(
            cube5.axes(),
            &[
                id("a5_axis"),
                id("a4_axis"),
                id("z_axis"),
                id("y_axis"),
                id("x_axis")
            ]
        );

        let variable = source
            .tree()
            .get(&cal_core::Symbol::new("cube4").expect("合法"))
            .expect("多维变量要进树");
        assert_eq!(variable.dims(), &[5, 4, 2, 3]);
        assert_eq!(variable.role(), Some(cal_core::Role::Characteristic));
        assert!(!variable.semantics().is_ascii());
        assert!(
            source.notes().is_empty(),
            "合法声明不该有告警：{:?}",
            source.notes()
        );
    }

    #[test]
    fn higher_characteristic_requires_explicit_matrix_dim_and_matching_axes() {
        let layout = r#"    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR DIRECT
    /end RECORD_LAYOUT"#;

        let no_matrix = cuboid_text(layout, "RL", "", [2, 3, 4], 4, "");
        let source = load_str(&no_matrix, None).expect("跳过不是解析错误");
        assert!(
            source
                .tree()
                .get(&cal_core::Symbol::new("cube").expect("合法"))
                .is_none()
        );
        assert!(
            source
                .notes()
                .iter()
                .any(|note| note.message().contains("MATRIX_DIM")),
            "{:?}",
            source.notes()
        );

        let cases = [
            ("wrong arity", "MATRIX_DIM 2 3", [2, 3, 4], 4, "MATRIX_DIM"),
            ("zero dim", "MATRIX_DIM 2 0 4", [2, 3, 4], 4, "含 0"),
            ("axis mismatch", "MATRIX_DIM 2 3 5", [2, 3, 4], 4, "不一致"),
            (
                "shared axis mismatch",
                "MATRIX_DIM 2 3 4",
                [2, 3, 4],
                5,
                "点数",
            ),
        ];
        for (label, matrix_dim, axis_points, z_axis_points, needle) in cases {
            let text = cuboid_text(layout, "RL", matrix_dim, axis_points, z_axis_points, "");
            let source = load_str(&text, None).expect("跳过不是解析错误");
            assert!(
                source
                    .tree()
                    .get(&cal_core::Symbol::new("cube").expect("合法"))
                    .is_none(),
                "{label} 不应入树"
            );
            assert!(
                source
                    .notes()
                    .iter()
                    .any(|note| note.message().contains(needle)),
                "{label} 要说明原因：{:?}",
                source.notes()
            );
        }
    }

    #[test]
    fn higher_characteristic_rejects_unsafe_storage_layouts() {
        let valid_layout = r#"    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR DIRECT
    /end RECORD_LAYOUT"#;
        let cases = [
            (
                "missing fnc values",
                r#"    /begin RECORD_LAYOUT RL
      AXIS_PTS_X 1 FLOAT32_IEEE INDEX_INCR DIRECT
    /end RECORD_LAYOUT"#,
                "RL",
                "FNC_VALUES",
            ),
            (
                "pointer",
                r#"    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR PBYTE
    /end RECORD_LAYOUT"#,
                "RL",
                "DIRECT",
            ),
            (
                "not first",
                r#"    /begin RECORD_LAYOUT RL
      AXIS_PTS_X 1 FLOAT32_IEEE INDEX_INCR DIRECT
      FNC_VALUES 2 FLOAT32_IEEE ROW_DIR DIRECT
    /end RECORD_LAYOUT"#,
                "RL",
                "position",
            ),
            (
                "alternate",
                r#"    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 FLOAT32_IEEE ALTERNATE_WITH_X DIRECT
    /end RECORD_LAYOUT"#,
                "RL",
                "连续存储",
            ),
            (
                "extra axis field",
                r#"    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR DIRECT
      AXIS_PTS_X 2 FLOAT32_IEEE INDEX_INCR DIRECT
    /end RECORD_LAYOUT"#,
                "RL",
                "连续存储",
            ),
            (
                "alignment",
                r#"    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR DIRECT
      ALIGNMENT_BYTE 4
    /end RECORD_LAYOUT"#,
                "RL",
                "连续存储",
            ),
            (
                "missing layout",
                valid_layout,
                "NO_SUCH_RL",
                "RECORD_LAYOUT",
            ),
        ];
        for (label, layout, deposit, needle) in cases {
            let text = cuboid_text(layout, deposit, "MATRIX_DIM 2 3 4", [2, 3, 4], 4, "");
            let source = load_str(&text, None).expect("跳过不是解析错误");
            assert!(
                source
                    .tree()
                    .get(&cal_core::Symbol::new("cube").expect("合法"))
                    .is_none(),
                "{label} 不应入树"
            );
            assert!(
                source.notes().iter().any(|note| {
                    let message = note.message();
                    message.contains("Cuboid") && message.contains(needle)
                }),
                "{label} 要说明原因：{:?}",
                source.notes()
            );
        }

        let map_list = cuboid_text(
            valid_layout,
            "RL",
            "MATRIX_DIM 2 3 4",
            [2, 3, 4],
            4,
            "      /begin MAP_LIST\n        cube\n      /end MAP_LIST",
        );
        let source = load_str(&map_list, None).expect("跳过不是解析错误");
        assert!(
            source
                .notes()
                .iter()
                .any(|note| note.message().contains("MAP_LIST")),
            "{:?}",
            source.notes()
        );

        let virtual_char = cuboid_text(
            valid_layout,
            "RL",
            "MATRIX_DIM 2 3 4",
            [2, 3, 4],
            4,
            "      /begin VIRTUAL_CHARACTERISTIC\n        \"x\"\n        cube\n      /end VIRTUAL_CHARACTERISTIC",
        );
        let source = load_str(&virtual_char, None).expect("跳过不是解析错误");
        assert!(
            source
                .notes()
                .iter()
                .any(|note| note.message().contains("虚拟")),
            "{:?}",
            source.notes()
        );
    }

    #[test]
    fn higher_characteristic_rejects_std_axis_layout() {
        let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin CHARACTERISTIC cube "" CUBOID 0x3000 RL 0 NO_COMPU_METHOD -1.0E9 1.0E9
      MATRIX_DIM 2 3 4
      /begin AXIS_DESCR STD_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 2 -1.0E9 1.0E9
      /end AXIS_DESCR
      /begin AXIS_DESCR STD_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 3 -1.0E9 1.0E9
      /end AXIS_DESCR
      /begin AXIS_DESCR STD_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 4 -1.0E9 1.0E9
      /end AXIS_DESCR
    /end CHARACTERISTIC
  /end MODULE
/end PROJECT
"#;
        let source = load_str(text, None).expect("跳过不是解析错误");
        assert!(source.tree().is_empty());
        assert!(
            source.notes().iter().any(|note| {
                let message = note.message();
                message.contains("Cuboid")
                    && message.contains("STD_AXIS")
                    && message.contains("连续存储")
            }),
            "{:?}",
            source.notes()
        );
    }

    #[test]
    fn ascii_round_trips_through_export_and_readback() {
        use openape_cal_core::{
            Address, ElemType, Role, Semantics, Symbol, Unit, Variable, VariableTree,
        };

        let variable = Variable::new(
            Symbol::new("label").expect("合法"),
            Address::new(0x2500),
            ElemType::U8,
        )
        .with_dims(vec![12])
        .expect("一维")
        .with_role(Role::Characteristic)
        .with_semantics(
            Semantics::none()
                .with_ascii()
                .with_unit(Unit::new("chars").expect("单位")),
        );
        let tree = VariableTree::new(vec![variable]).expect("无重复");
        let text = write_a2l(&tree, &AxisBinding::default()).expect("ASCII 要能导出");
        assert!(text.contains(" ASCII "), "{text}");
        assert!(text.contains("NUMBER 12"), "{text}");
        assert!(text.contains("IDENTICAL"), "{text}");
        assert!(text.contains("\"chars\""), "{text}");
        let (_, messages) =
            a2lfile::load_from_string(&text, None, true).expect("严格模式必须接受导出件");
        assert!(messages.is_empty(), "严格模式零告警：{messages:?}");

        let back = load_str(&text, None).expect("导出件要能读回");
        assert!(back.binding().values().is_empty());
        let variable = back
            .tree()
            .get(&Symbol::new("label").expect("合法"))
            .expect("ASCII 读回");
        assert_eq!(variable.elem(), ElemType::U8);
        assert_eq!(variable.dims(), &[12]);
        assert_eq!(variable.role(), Some(Role::Characteristic));
        assert!(variable.semantics().is_ascii());
        assert_eq!(variable.semantics().unit().map(Unit::as_str), Some("chars"));
        assert!(variable.semantics().scale().is_none());
    }

    #[test]
    fn duplicate_symbol_is_rejected() {
        let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin MEASUREMENT same "" UWORD NO_COMPU_METHOD 0 0 0 0
      ECU_ADDRESS 0x1000
    /end MEASUREMENT
    /begin CHARACTERISTIC same "" VALUE 0x1004 RL 0 NO_COMPU_METHOD 0 10
    /end CHARACTERISTIC
  /end MODULE
/end PROJECT
"#;
        let err = load_str(text, None).expect_err("同名观测与标定必须报");
        assert!(matches!(err, Error::DuplicateSymbol { .. }), "{err:?}");
        assert!(err.to_string().contains("same"), "{err}");
    }

    #[test]
    fn measurements_enter_the_tree_with_their_shape() {
        let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin MEASUREMENT scalar "" UWORD NO_COMPU_METHOD 1 0.0 0.0 100.0
      ECU_ADDRESS 0x3000
    /end MEASUREMENT
    /begin MEASUREMENT array "" UBYTE NO_COMPU_METHOD 1 0.0 0.0 255.0
      ECU_ADDRESS 0x3010
      ARRAY_SIZE 4
    /end MEASUREMENT
  /end MODULE
/end PROJECT
"#;
        let source = load_str(text, None).expect("要能读");
        let tree = source.tree();
        let scalar = tree
            .get(&cal_core::Symbol::new("scalar").expect("合法"))
            .expect("标量入树");
        assert!(scalar.dims().is_empty());
        assert_eq!(scalar.role(), Some(cal_core::Role::Measurement));

        let array = tree
            .get(&cal_core::Symbol::new("array").expect("合法"))
            .expect("数组入树");
        assert_eq!(array.dims(), &[4]);
        assert!(source.binding().values().is_empty(), "观测量不进绑定表");
    }

    #[test]
    fn measurement_without_address_is_skipped_with_reason() {
        let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin MEASUREMENT no_addr "" UWORD NO_COMPU_METHOD 1 0.0 0.0 100.0
    /end MEASUREMENT
  /end MODULE
/end PROJECT
"#;
        let source = load_str(text, None).expect("跳过不是错误");
        assert!(source.tree().is_empty());
        assert!(
            source
                .notes()
                .iter()
                .any(|note| note.message().contains("ECU_ADDRESS")),
            "要说清缺什么：{:?}",
            source.notes()
        );
    }

    #[test]
    fn std_axis_becomes_an_inline_axis() {
        let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin CHARACTERISTIC inline_map "" MAP 0x2000 RL 0 NO_COMPU_METHOD -1.0E9 1.0E9
      MATRIX_DIM 3 4
      /begin AXIS_DESCR STD_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 3 -1.0E9 1.0E9
      /end AXIS_DESCR
      /begin AXIS_DESCR STD_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 4 -1.0E9 1.0E9
      /end AXIS_DESCR
    /end CHARACTERISTIC
  /end MODULE
/end PROJECT
"#;
        let source = load_str(text, None).expect("要能读");
        let value = source
            .binding()
            .value(&cal_core::Id::new("inline_map").expect("合法"))
            .expect("有值");
        assert_eq!(value.dims(), &[4, 3]);
        let axes = source.binding().axes();
        assert_eq!(axes.len(), 2, "两个内嵌轴都登记了");
        assert!(
            axes.iter()
                .all(|axis| axis.kind() == cal_core::AxisKind::Inline)
        );
        // 轴按 dims 顺序登记，所以逐维点数要与 dims 对得上
        let points: Vec<u32> = value
            .axes()
            .iter()
            .map(|id| source.binding().axis(id).expect("轴已登记").points())
            .collect();
        assert_eq!(points, value.dims(), "轴点数与维度必须对齐");
    }

    #[test]
    fn roundtrip_preserves_ir() {
        // 验收（M2-05）：导出再解析，语义零 diff
        let first = load_str(&golden(), None).expect("golden 必须能读");
        let text = write_a2l(first.tree(), first.binding()).expect("要能导出");
        let second = load_str(&text, None).expect("导出件必须能读回");

        assert_eq!(second.tree(), first.tree(), "变量树必须一致");
        assert_eq!(second.binding(), first.binding(), "轴绑定必须一致");
        assert!(
            second.notes().is_empty(),
            "导出件不该带告警：{:?}",
            second.notes()
        );
    }

    #[test]
    fn exported_a2l_passes_strict_parse() {
        let first = load_str(&golden(), None).expect("golden 必须能读");
        let text = write_a2l(first.tree(), first.binding()).expect("要能导出");
        let (_, messages) =
            a2lfile::load_from_string(&text, None, true).expect("严格模式必须接受导出件");
        assert!(messages.is_empty(), "严格模式下零警告：{messages:?}");
    }

    #[test]
    fn roundtrip_keeps_measurements_and_conversions() {
        let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin MOD_COMMON ""
      BYTE_ORDER MSB_FIRST
    /end MOD_COMMON
    /begin RECORD_LAYOUT RL
      FNC_VALUES 1 SWORD ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin COMPU_METHOD CM_LINEAR "" LINEAR "%6.2" "rpm"
      COEFFS_LINEAR 0.25 -100.0
    /end COMPU_METHOD
    /begin COMPU_METHOD CM_IDENT "" IDENTICAL "%d" "degC"
    /end COMPU_METHOD
    /begin MEASUREMENT n_engine "" UWORD CM_LINEAR 1 0.0 0.0 8000.0
      ECU_ADDRESS 0x3000
    /end MEASUREMENT
    /begin MEASUREMENT t_water "" UBYTE CM_IDENT 1 0.0 -40.0 150.0
      ECU_ADDRESS 0x3002
    /end MEASUREMENT
    /begin CHARACTERISTIC kp "" VALUE 0x3010 RL 0 NO_COMPU_METHOD -1000.0 1000.0
    /end CHARACTERISTIC
  /end MODULE
/end PROJECT
"#;
        let first = load_str(text, None).expect("要能读");
        let exported = write_a2l(first.tree(), first.binding()).expect("要能导出");
        let second = load_str(&exported, None).expect("导出件必须能读回");
        assert_eq!(second.tree(), first.tree(), "观测量、换算与字节序都要保住");
    }

    #[test]
    fn variables_without_role_cannot_be_exported() {
        use openape_cal_core::{Address, ElemType, Symbol, Variable, VariableTree};
        let tree = VariableTree::new(vec![Variable::new(
            Symbol::new("raw").expect("合法"),
            Address::new(0x1000),
            ElemType::F32,
        )])
        .expect("无重复");
        let err = write_a2l(&tree, &AxisBinding::from_parts(Vec::new(), Vec::new()))
            .expect_err("没角色不能导出");
        assert!(err.to_string().contains("raw"), "{err}");
        assert!(err.to_string().contains("角色"), "{err}");
    }

    #[test]
    fn missing_module_is_reported_with_candidates() {
        let err = load_str(&golden(), Some("NoSuchEcu")).expect_err("模块名不对要报");
        let text = err.to_string();
        assert!(text.contains("NoSuchEcu"), "{text}");
        assert!(text.contains("ECU"), "要列出可选模块：{text}");
    }

    #[test]
    fn broken_text_is_reported_as_parse_error() {
        let err = load_str("/begin PROJECT P", None).expect_err("残缺文件要报");
        assert!(matches!(err, Error::Parse(_)), "{err:?}");
    }
}
