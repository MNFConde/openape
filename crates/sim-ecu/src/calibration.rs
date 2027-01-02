//! P3.01 可复用仿真标定夹具。
//!
//! 夹具提供 24 项混合标定量，覆盖 VALUE、CURVE、MAP、VAL_BLK、ASCII、AXIS
//! 与多维标定量，并另含一张独立的 64×64 U16 Map。所有条目位于
//! `0x8000..0xB000` 的 12 KiB 窗口内，处于 [`crate::MEM_SIZE`] 的 64 KiB
//! 容量之内，并避开现有演示与测试地址。
//!
//! [`install`] 只通过 [`SimEcu::poke`] 写入当前活动页。元信息给出地址、字节宽
//! 度、对齐、字节序、单位、物理量程、线性换算、已知原始字节、维度与轴引用。

use openape_cal_core::value::{decode, encode, from_physical, to_physical};
use openape_cal_core::{
    Address, ByteOrder, ElemType, Range, Role, Scale, Semantics, Symbol, Unit, Variable,
};

use crate::{MEM_SIZE, SimEcu};

/// 夹具窗口起始地址。
pub const FIXTURE_BASE: u32 = 0x8000;

/// 夹具窗口结束地址（不含）。
pub const FIXTURE_END: u32 = 0xB000;

/// 夹具窗口字节数。
pub const FIXTURE_SPAN: usize = (FIXTURE_END - FIXTURE_BASE) as usize;

/// 夹具中的混合标定量条数。
pub const MIXED_COUNT: usize = 24;

/// 64×64 Map 的符号名。
pub const BIG_MAP_NAME: &str = "cal_big_map_u16";

/// 64×64 Map 的起始地址。
pub const BIG_MAP_ADDRESS: u32 = 0x9000;

/// 64×64 Map 的行数。
pub const BIG_MAP_ROWS: u32 = 64;

/// 64×64 Map 的列数。
pub const BIG_MAP_COLS: u32 = 64;

/// 64×64 Map 的元素个数。
pub const BIG_MAP_ELEMENTS: usize = (BIG_MAP_ROWS * BIG_MAP_COLS) as usize;

/// 64×64 Map 的字节长度。
pub const BIG_MAP_BYTE_LEN: usize = BIG_MAP_ELEMENTS * 2;

/// 标定量形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CalibrationKind {
    /// 标量，对应 A2L `VALUE`。
    Value,
    /// 一维曲线，对应 A2L `CURVE`。
    Curve,
    /// 二维表，对应 A2L `MAP`。
    Map,
    /// 无轴值块，对应 A2L `VAL_BLK`。
    ValBlk,
    /// ASCII 文本。
    Ascii,
    /// 独立轴点，对应 A2L `AXIS_PTS`。
    Axis,
    /// 三维及以上数组。
    MultiDim,
}

impl CalibrationKind {
    /// 形态的稳定文本名。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Value => "VALUE",
            Self::Curve => "CURVE",
            Self::Map => "MAP",
            Self::ValBlk => "VAL_BLK",
            Self::Ascii => "ASCII",
            Self::Axis => "AXIS",
            Self::MultiDim => "MULTI_DIM",
        }
    }
}

/// 一项仿真标定量的完整元信息与已知原始字节。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalibrationFixture {
    /// 符号名。
    pub name: &'static str,
    /// 标定量形态。
    pub kind: CalibrationKind,
    /// 元素类型。
    pub elem: ElemType,
    /// 多字节元素的字节序。
    pub byte_order: ByteOrder,
    /// 起始地址。
    pub address: u32,
    /// 地址对齐要求（字节）。
    pub alignment: u8,
    /// 各维长度；空表示标量。
    pub dims: &'static [u32],
    /// 与各维对应的轴符号；无轴时为空。
    pub axes: &'static [&'static str],
    /// 物理单位。
    pub unit: &'static str,
    /// 物理量程下限。
    pub min: f64,
    /// 物理量程上限。
    pub max: f64,
    /// 线性换算增益：`physical = raw * scale_factor + scale_offset`。
    pub scale_factor: f64,
    /// 线性换算偏移。
    pub scale_offset: f64,
    /// 安装时写入的已知原始字节。
    pub initial_raw: &'static [u8],
}

impl CalibrationFixture {
    /// 元素个数；标量为 1。
    pub fn elem_count(&self) -> usize {
        self.dims
            .iter()
            .copied()
            .map(|dim| dim as usize)
            .fold(1usize, usize::saturating_mul)
    }

    /// 原始字节长度。
    pub fn byte_len(&self) -> usize {
        self.elem_count()
            .saturating_mul(self.elem.width().get() as usize)
    }

    /// 结束地址（不含）。
    pub fn end_address(&self) -> Option<u32> {
        let len = u32::try_from(self.byte_len()).ok()?;
        self.address.checked_add(len)
    }

    /// 地址是否满足声明的对齐要求。
    pub fn is_aligned(&self) -> bool {
        self.alignment != 0 && self.address.is_multiple_of(u32::from(self.alignment))
    }

    /// 物理量程。
    pub fn physical_range(&self) -> Option<Range> {
        Range::new(self.min, self.max)
    }

    /// 转成 `cal-core` 语义对象，供工程、A2L 与写入校验复用。
    pub fn semantics(&self) -> Semantics {
        let mut semantics = Semantics::none();
        if let Some(unit) = Unit::new(self.unit) {
            semantics = semantics.with_unit(unit);
        }
        if let Some(range) = self.physical_range() {
            semantics = semantics.with_range(range);
        }
        if self.kind == CalibrationKind::Ascii {
            return semantics.with_ascii();
        }
        semantics.with_scale(Scale::Linear {
            factor: self.scale_factor,
            offset: self.scale_offset,
        })
    }

    /// 物理值是否可写：必须有限且落在声明的闭区间内。
    pub fn contains_physical(&self, value: f64) -> bool {
        value.is_finite() && (self.min..=self.max).contains(&value)
    }

    /// 把完整原始字节解成各元素原始值；长度不符返回 `None`。
    pub fn decode_raw(&self, bytes: &[u8]) -> Option<Vec<f64>> {
        self.decode_each(bytes, |chunk| decode(chunk, self.elem, self.byte_order))
    }

    /// 把完整原始字节按线性换算解成物理值；长度不符返回 `None`。
    pub fn decode_physical(&self, bytes: &[u8]) -> Option<Vec<f64>> {
        let semantics = self.semantics();
        self.decode_each(bytes, |chunk| {
            to_physical(chunk, self.elem, self.byte_order, &semantics)
        })
    }

    /// 把原始值编码成完整原始字节；元素个数或存储范围不符返回 `None`。
    pub fn encode_raw(&self, values: &[f64]) -> Option<Vec<u8>> {
        if values.len() != self.elem_count() {
            return None;
        }
        let mut bytes = Vec::with_capacity(self.byte_len());
        for &value in values {
            bytes.extend(encode(value, self.elem, self.byte_order)?);
        }
        Some(bytes)
    }

    /// 校验物理量程后把物理值编码成完整原始字节。
    pub fn encode_physical(&self, values: &[f64]) -> Option<Vec<u8>> {
        if values.len() != self.elem_count() {
            return None;
        }
        let semantics = self.semantics();
        let mut bytes = Vec::with_capacity(self.byte_len());
        for &value in values {
            if !self.contains_physical(value) {
                return None;
            }
            bytes.extend(from_physical(
                value,
                self.elem,
                self.byte_order,
                &semantics,
            )?);
        }
        Some(bytes)
    }

    /// 已知初始原始字节解出的原始值。
    pub fn initial_raw_values(&self) -> Option<Vec<f64>> {
        self.decode_raw(self.initial_raw)
    }

    /// 已知初始原始字节解出的物理值。
    pub fn initial_physical_values(&self) -> Option<Vec<f64>> {
        self.decode_physical(self.initial_raw)
    }

    /// 从当前活动页读回该项原始字节。
    pub fn read_raw<'a>(&self, ecu: &'a SimEcu) -> Option<&'a [u8]> {
        let end = self.end_address()?;
        let end = usize::try_from(end).ok()?;
        if end > MEM_SIZE {
            return None;
        }
        Some(ecu.peek(self.address, self.byte_len()))
    }

    /// 从当前活动页读回并解出物理值。
    pub fn read_physical(&self, ecu: &SimEcu) -> Option<Vec<f64>> {
        self.decode_physical(self.read_raw(ecu)?)
    }

    /// 按精确宽度写入当前活动页原始字节；宽度不符时不写入并返回 `false`。
    pub fn write_raw(&self, ecu: &mut SimEcu, bytes: &[u8]) -> bool {
        if bytes.len() != self.byte_len() {
            return false;
        }
        let Some(end) = self.end_address() else {
            return false;
        };
        let Ok(end) = usize::try_from(end) else {
            return false;
        };
        if end > MEM_SIZE {
            return false;
        }
        ecu.poke(self.address, bytes);
        true
    }

    /// 按物理值写入当前活动页；个数、量程或换算失败时不写入并返回 `false`。
    pub fn write_physical(&self, ecu: &mut SimEcu, values: &[f64]) -> bool {
        let Some(bytes) = self.encode_physical(values) else {
            return false;
        };
        self.write_raw(ecu, &bytes)
    }

    /// 转成 `cal-core` 变量，角色固定为标定量。
    pub fn variable(&self) -> Option<Variable> {
        let symbol = Symbol::new(self.name)?;
        let variable = Variable::new(symbol, Address::new(self.address), self.elem)
            .with_dims(self.dims.to_vec())?
            .with_byte_order(self.byte_order)
            .with_role(Role::Characteristic)
            .with_semantics(self.semantics());
        Some(variable)
    }

    fn decode_each(
        &self,
        bytes: &[u8],
        mut decode_one: impl FnMut(&[u8]) -> Option<f64>,
    ) -> Option<Vec<f64>> {
        if bytes.len() != self.byte_len() {
            return None;
        }
        let width = self.elem.width().get() as usize;
        let mut values = Vec::with_capacity(self.elem_count());
        for chunk in bytes.chunks_exact(width) {
            values.push(decode_one(chunk)?);
        }
        Some(values)
    }
}

/// 24 项混合标定量。
pub static FIXTURES: [CalibrationFixture; MIXED_COUNT] = [
    CalibrationFixture {
        name: "cal_value_u8_mode",
        kind: CalibrationKind::Value,
        elem: ElemType::U8,
        byte_order: ByteOrder::Little,
        address: ADDR_VALUE_U8,
        alignment: 1,
        dims: &[],
        axes: &[],
        unit: "%",
        min: 0.0,
        max: 100.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_VALUE_U8,
    },
    CalibrationFixture {
        name: "cal_value_i8_trim",
        kind: CalibrationKind::Value,
        elem: ElemType::I8,
        byte_order: ByteOrder::Little,
        address: ADDR_VALUE_I8,
        alignment: 1,
        dims: &[],
        axes: &[],
        unit: "%",
        min: -50.0,
        max: 50.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_VALUE_I8,
    },
    CalibrationFixture {
        name: "cal_value_u16_battery",
        kind: CalibrationKind::Value,
        elem: ElemType::U16,
        byte_order: ByteOrder::Little,
        address: ADDR_VALUE_U16,
        alignment: 2,
        dims: &[],
        axes: &[],
        unit: "V",
        min: 0.0,
        max: 16.0,
        scale_factor: 0.001,
        scale_offset: 0.0,
        initial_raw: &RAW_VALUE_U16,
    },
    CalibrationFixture {
        name: "cal_value_i16_temp",
        kind: CalibrationKind::Value,
        elem: ElemType::I16,
        byte_order: ByteOrder::Little,
        address: ADDR_VALUE_I16,
        alignment: 2,
        dims: &[],
        axes: &[],
        unit: "degC",
        min: -40.0,
        max: 125.0,
        scale_factor: 0.1,
        scale_offset: 0.0,
        initial_raw: &RAW_VALUE_I16,
    },
    CalibrationFixture {
        name: "cal_value_u32_timeout",
        kind: CalibrationKind::Value,
        elem: ElemType::U32,
        byte_order: ByteOrder::Little,
        address: ADDR_VALUE_U32,
        alignment: 4,
        dims: &[],
        axes: &[],
        unit: "ms",
        min: 0.0,
        max: 1000.0,
        scale_factor: 0.001,
        scale_offset: 0.0,
        initial_raw: &RAW_VALUE_U32,
    },
    CalibrationFixture {
        name: "cal_value_i32_offset",
        kind: CalibrationKind::Value,
        elem: ElemType::I32,
        byte_order: ByteOrder::Big,
        address: ADDR_VALUE_I32,
        alignment: 4,
        dims: &[],
        axes: &[],
        unit: "mg",
        min: -100_000.0,
        max: 100_000.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_VALUE_I32,
    },
    CalibrationFixture {
        name: "cal_value_u64_odometer",
        kind: CalibrationKind::Value,
        elem: ElemType::U64,
        byte_order: ByteOrder::Big,
        address: ADDR_VALUE_U64,
        alignment: 8,
        dims: &[],
        axes: &[],
        unit: "km",
        min: 0.0,
        max: 1_000_000.0,
        scale_factor: 0.001,
        scale_offset: 0.0,
        initial_raw: &RAW_VALUE_U64,
    },
    CalibrationFixture {
        name: "cal_value_i64_balance",
        kind: CalibrationKind::Value,
        elem: ElemType::I64,
        byte_order: ByteOrder::Big,
        address: ADDR_VALUE_I64,
        alignment: 8,
        dims: &[],
        axes: &[],
        unit: "mAh",
        min: -1_000_000.0,
        max: 1_000_000.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_VALUE_I64,
    },
    CalibrationFixture {
        name: "cal_value_f32_gain",
        kind: CalibrationKind::Value,
        elem: ElemType::F32,
        byte_order: ByteOrder::Little,
        address: ADDR_VALUE_F32,
        alignment: 4,
        dims: &[],
        axes: &[],
        unit: "ratio",
        min: 0.0,
        max: 10.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_VALUE_F32,
    },
    CalibrationFixture {
        name: "cal_value_f64_pressure",
        kind: CalibrationKind::Value,
        elem: ElemType::F64,
        byte_order: ByteOrder::Big,
        address: ADDR_VALUE_F64,
        alignment: 8,
        dims: &[],
        axes: &[],
        unit: "kPa",
        min: 0.0,
        max: 500.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_VALUE_F64,
    },
    CalibrationFixture {
        name: "cal_curve_f32",
        kind: CalibrationKind::Curve,
        elem: ElemType::F32,
        byte_order: ByteOrder::Little,
        address: ADDR_CURVE_F32,
        alignment: 4,
        dims: &[4],
        axes: &["cal_axis_x4"],
        unit: "%",
        min: 0.0,
        max: 10.0,
        scale_factor: 2.0,
        scale_offset: 0.0,
        initial_raw: &RAW_CURVE_F32,
    },
    CalibrationFixture {
        name: "cal_curve_i16",
        kind: CalibrationKind::Curve,
        elem: ElemType::I16,
        byte_order: ByteOrder::Big,
        address: ADDR_CURVE_I16,
        alignment: 2,
        dims: &[4],
        axes: &["cal_axis_x4"],
        unit: "%",
        min: 0.0,
        max: 100.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_CURVE_I16,
    },
    CalibrationFixture {
        name: "cal_map_f32",
        kind: CalibrationKind::Map,
        elem: ElemType::F32,
        byte_order: ByteOrder::Little,
        address: ADDR_MAP_F32,
        alignment: 4,
        dims: &[3, 4],
        axes: &["cal_axis_y3", "cal_axis_x4"],
        unit: "%",
        min: 0.0,
        max: 20.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_MAP_F32,
    },
    CalibrationFixture {
        name: "cal_val_blk_u16",
        kind: CalibrationKind::ValBlk,
        elem: ElemType::U16,
        byte_order: ByteOrder::Little,
        address: ADDR_VAL_BLK_U16,
        alignment: 2,
        dims: &[8],
        axes: &[],
        unit: "count",
        min: 0.0,
        max: 100.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_VAL_BLK_U16,
    },
    CalibrationFixture {
        name: "cal_val_blk_i32",
        kind: CalibrationKind::ValBlk,
        elem: ElemType::I32,
        byte_order: ByteOrder::Big,
        address: ADDR_VAL_BLK_I32,
        alignment: 4,
        dims: &[2, 3],
        axes: &[],
        unit: "mg",
        min: -100.0,
        max: 100.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_VAL_BLK_I32,
    },
    CalibrationFixture {
        name: "cal_ascii_label",
        kind: CalibrationKind::Ascii,
        elem: ElemType::U8,
        byte_order: ByteOrder::Little,
        address: ADDR_ASCII_LABEL,
        alignment: 1,
        dims: &[16],
        axes: &[],
        unit: "ascii",
        min: 0.0,
        max: 255.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_ASCII_LABEL,
    },
    CalibrationFixture {
        name: "cal_axis_x4",
        kind: CalibrationKind::Axis,
        elem: ElemType::U16,
        byte_order: ByteOrder::Little,
        address: ADDR_AXIS_X4,
        alignment: 2,
        dims: &[4],
        axes: &[],
        unit: "rpm",
        min: 0.0,
        max: 8000.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_AXIS_X4,
    },
    CalibrationFixture {
        name: "cal_axis_y3",
        kind: CalibrationKind::Axis,
        elem: ElemType::I16,
        byte_order: ByteOrder::Little,
        address: ADDR_AXIS_Y3,
        alignment: 2,
        dims: &[3],
        axes: &[],
        unit: "degC",
        min: -40.0,
        max: 125.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_AXIS_Y3,
    },
    CalibrationFixture {
        name: "cal_axis_z2",
        kind: CalibrationKind::Axis,
        elem: ElemType::U8,
        byte_order: ByteOrder::Little,
        address: ADDR_AXIS_Z2,
        alignment: 1,
        dims: &[2],
        axes: &[],
        unit: "index",
        min: 0.0,
        max: 1.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_AXIS_Z2,
    },
    CalibrationFixture {
        name: "cal_axis_w2",
        kind: CalibrationKind::Axis,
        elem: ElemType::I16,
        byte_order: ByteOrder::Big,
        address: ADDR_AXIS_W2,
        alignment: 2,
        dims: &[2],
        axes: &[],
        unit: "ratio",
        min: -1.0,
        max: 1.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_AXIS_W2,
    },
    CalibrationFixture {
        name: "cal_axis_big_y64",
        kind: CalibrationKind::Axis,
        elem: ElemType::U16,
        byte_order: ByteOrder::Little,
        address: ADDR_AXIS_BIG_Y64,
        alignment: 2,
        dims: &[BIG_MAP_ROWS],
        axes: &[],
        unit: "kPa",
        min: 0.0,
        max: 1024.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_AXIS_BIG_Y64,
    },
    CalibrationFixture {
        name: "cal_axis_big_x64",
        kind: CalibrationKind::Axis,
        elem: ElemType::U16,
        byte_order: ByteOrder::Little,
        address: ADDR_AXIS_BIG_X64,
        alignment: 2,
        dims: &[BIG_MAP_COLS],
        axes: &[],
        unit: "rpm",
        min: 0.0,
        max: 8000.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_AXIS_BIG_X64,
    },
    CalibrationFixture {
        name: "cal_multi_3d_f32",
        kind: CalibrationKind::MultiDim,
        elem: ElemType::F32,
        byte_order: ByteOrder::Little,
        address: ADDR_MULTI_3D_F32,
        alignment: 4,
        dims: &[2, 3, 4],
        axes: &["cal_axis_z2", "cal_axis_y3", "cal_axis_x4"],
        unit: "%",
        min: 0.0,
        max: 10.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_MULTI_3D_F32,
    },
    CalibrationFixture {
        name: "cal_multi_4d_i16",
        kind: CalibrationKind::MultiDim,
        elem: ElemType::I16,
        byte_order: ByteOrder::Little,
        address: ADDR_MULTI_4D_I16,
        alignment: 2,
        dims: &[2, 3, 2, 4],
        axes: &["cal_axis_w2", "cal_axis_y3", "cal_axis_z2", "cal_axis_x4"],
        unit: "mg",
        min: -100.0,
        max: 100.0,
        scale_factor: 1.0,
        scale_offset: 0.0,
        initial_raw: &RAW_MULTI_4D_I16,
    },
];

/// 独立的 64×64 U16 Map 夹具。
pub static BIG_MAP: CalibrationFixture = CalibrationFixture {
    name: BIG_MAP_NAME,
    kind: CalibrationKind::Map,
    elem: ElemType::U16,
    byte_order: ByteOrder::Little,
    address: BIG_MAP_ADDRESS,
    alignment: 2,
    dims: &[BIG_MAP_ROWS, BIG_MAP_COLS],
    axes: &["cal_axis_big_y64", "cal_axis_big_x64"],
    unit: "%",
    min: 0.0,
    max: 100.0,
    scale_factor: 0.01,
    scale_offset: 0.0,
    initial_raw: &RAW_BIG_MAP,
};

/// 24 项混合标定量的只读切片。
pub fn fixtures() -> &'static [CalibrationFixture] {
    &FIXTURES
}

/// 24 项混合标定量后接独立的 64×64 U16 Map。
pub fn all_fixtures() -> impl Iterator<Item = &'static CalibrationFixture> {
    FIXTURES.iter().chain(std::iter::once(&BIG_MAP))
}

/// 按符号名查找夹具。
pub fn fixture(name: &str) -> Option<&'static CalibrationFixture> {
    all_fixtures().find(|fixture| fixture.name == name)
}

/// 64×64 U16 Map 夹具。
pub fn big_map() -> &'static CalibrationFixture {
    &BIG_MAP
}

/// 清理夹具窗口并把全部已知原始字节写入当前活动页。
pub fn install(ecu: &mut SimEcu) {
    let clear = vec![0u8; FIXTURE_SPAN];
    ecu.poke(FIXTURE_BASE, &clear);
    for fixture in all_fixtures() {
        ecu.poke(fixture.address, fixture.initial_raw);
    }
}

const ADDR_VALUE_U8: u32 = 0x8000;
const ADDR_VALUE_I8: u32 = 0x8001;
const ADDR_VALUE_U16: u32 = 0x8002;
const ADDR_VALUE_I16: u32 = 0x8004;
const ADDR_VALUE_U32: u32 = 0x8008;
const ADDR_VALUE_I32: u32 = 0x800C;
const ADDR_VALUE_U64: u32 = 0x8010;
const ADDR_VALUE_I64: u32 = 0x8018;
const ADDR_VALUE_F32: u32 = 0x8020;
const ADDR_VALUE_F64: u32 = 0x8028;
const ADDR_CURVE_F32: u32 = 0x8030;
const ADDR_CURVE_I16: u32 = 0x80D0;
const ADDR_MAP_F32: u32 = 0x8040;
const ADDR_VAL_BLK_U16: u32 = 0x8070;
const ADDR_VAL_BLK_I32: u32 = 0x8080;
const ADDR_ASCII_LABEL: u32 = 0x80A0;
const ADDR_AXIS_X4: u32 = 0x80B0;
const ADDR_AXIS_Y3: u32 = 0x80B8;
const ADDR_AXIS_Z2: u32 = 0x80C0;
const ADDR_AXIS_W2: u32 = 0x80C2;
const ADDR_AXIS_BIG_Y64: u32 = 0x8100;
const ADDR_AXIS_BIG_X64: u32 = 0x8180;
const ADDR_MULTI_3D_F32: u32 = 0x8200;
const ADDR_MULTI_4D_I16: u32 = 0x8280;

const VALUE_U8: u8 = 0x5A;
const VALUE_I8: i8 = -24;
const VALUE_U16: u16 = 12_345;
const VALUE_I16: i16 = -250;
const VALUE_U32: u32 = 250_000;
const VALUE_I32: i32 = -12_345;
const VALUE_U64: u64 = 123_456;
const VALUE_I64: i64 = -987_654;
const VALUE_F32: f32 = 1.25;
const VALUE_F64: f64 = 101.25;

const RAW_VALUE_U8: [u8; 1] = VALUE_U8.to_le_bytes();
const RAW_VALUE_I8: [u8; 1] = VALUE_I8.to_le_bytes();
const RAW_VALUE_U16: [u8; 2] = VALUE_U16.to_le_bytes();
const RAW_VALUE_I16: [u8; 2] = VALUE_I16.to_le_bytes();
const RAW_VALUE_U32: [u8; 4] = VALUE_U32.to_le_bytes();
const RAW_VALUE_I32: [u8; 4] = VALUE_I32.to_be_bytes();
const RAW_VALUE_U64: [u8; 8] = VALUE_U64.to_be_bytes();
const RAW_VALUE_I64: [u8; 8] = VALUE_I64.to_be_bytes();
const RAW_VALUE_F32: [u8; 4] = f32_le(VALUE_F32);
const RAW_VALUE_F64: [u8; 8] = f64_be(VALUE_F64);
const RAW_CURVE_F32: [u8; 16] = f32_le_sequence::<4, 16>(0.5, 0.5);
const RAW_CURVE_I16: [u8; 8] = i16_be_sequence::<4, 8>(10, 10);
const RAW_MAP_F32: [u8; 48] = f32_le_sequence::<12, 48>(1.0, 1.0);
const RAW_VAL_BLK_U16: [u8; 16] = u16_le_sequence::<8, 16>(10, 10);
const RAW_VAL_BLK_I32: [u8; 24] = i32_be_sequence::<6, 24>(-30, 10);
const RAW_ASCII_LABEL: [u8; 16] = *b"OPENAPE-CAL-001\0";
const RAW_AXIS_X4: [u8; 8] = u16_le_values::<4, 8>([0, 1000, 2500, 5000]);
const RAW_AXIS_Y3: [u8; 6] = i16_le_values::<3, 6>([-20, 25, 100]);
const RAW_AXIS_Z2: [u8; 2] = [0, 1];
const RAW_AXIS_W2: [u8; 4] = i16_be_sequence::<2, 4>(-1, 2);
const RAW_AXIS_BIG_Y64: [u8; 128] = u16_le_sequence::<64, 128>(0, 16);
const RAW_AXIS_BIG_X64: [u8; 128] = u16_le_sequence::<64, 128>(0, 125);
const RAW_MULTI_3D_F32: [u8; 96] = f32_le_sequence::<24, 96>(0.0, 0.25);
const RAW_MULTI_4D_I16: [u8; 96] = i16_le_sequence::<48, 96>(-24, 1);
const RAW_BIG_MAP: [u8; BIG_MAP_BYTE_LEN] = big_map_raw();

const fn f32_le(value: f32) -> [u8; 4] {
    value.to_bits().to_le_bytes()
}

const fn f64_be(value: f64) -> [u8; 8] {
    value.to_bits().to_be_bytes()
}

const fn u16_le_values<const N: usize, const B: usize>(values: [u16; N]) -> [u8; B] {
    let mut raw = [0u8; B];
    let mut index = 0usize;
    while index < N {
        let encoded = values[index].to_le_bytes();
        raw[index * 2] = encoded[0];
        raw[index * 2 + 1] = encoded[1];
        index += 1;
    }
    raw
}

const fn i16_le_values<const N: usize, const B: usize>(values: [i16; N]) -> [u8; B] {
    let mut raw = [0u8; B];
    let mut index = 0usize;
    while index < N {
        let encoded = values[index].to_le_bytes();
        raw[index * 2] = encoded[0];
        raw[index * 2 + 1] = encoded[1];
        index += 1;
    }
    raw
}

const fn u16_le_sequence<const N: usize, const B: usize>(start: u16, step: u16) -> [u8; B] {
    let mut raw = [0u8; B];
    let mut index = 0usize;
    while index < N {
        let value = start as u32 + index as u32 * step as u32;
        let encoded = (value as u16).to_le_bytes();
        raw[index * 2] = encoded[0];
        raw[index * 2 + 1] = encoded[1];
        index += 1;
    }
    raw
}

const fn i16_le_sequence<const N: usize, const B: usize>(start: i16, step: i16) -> [u8; B] {
    let mut raw = [0u8; B];
    let mut index = 0usize;
    while index < N {
        let value = start as i32 + index as i32 * step as i32;
        let encoded = (value as i16).to_le_bytes();
        raw[index * 2] = encoded[0];
        raw[index * 2 + 1] = encoded[1];
        index += 1;
    }
    raw
}

const fn i16_be_sequence<const N: usize, const B: usize>(start: i16, step: i16) -> [u8; B] {
    let mut raw = [0u8; B];
    let mut index = 0usize;
    while index < N {
        let value = start as i32 + index as i32 * step as i32;
        let encoded = (value as i16).to_be_bytes();
        raw[index * 2] = encoded[0];
        raw[index * 2 + 1] = encoded[1];
        index += 1;
    }
    raw
}

const fn i32_be_sequence<const N: usize, const B: usize>(start: i32, step: i32) -> [u8; B] {
    let mut raw = [0u8; B];
    let mut index = 0usize;
    while index < N {
        let value = start + index as i32 * step;
        let encoded = value.to_be_bytes();
        raw[index * 4] = encoded[0];
        raw[index * 4 + 1] = encoded[1];
        raw[index * 4 + 2] = encoded[2];
        raw[index * 4 + 3] = encoded[3];
        index += 1;
    }
    raw
}

const fn f32_le_sequence<const N: usize, const B: usize>(start: f32, step: f32) -> [u8; B] {
    let mut raw = [0u8; B];
    let mut index = 0usize;
    while index < N {
        let encoded = f32_le(start + step * index as f32);
        raw[index * 4] = encoded[0];
        raw[index * 4 + 1] = encoded[1];
        raw[index * 4 + 2] = encoded[2];
        raw[index * 4 + 3] = encoded[3];
        index += 1;
    }
    raw
}

const fn big_map_raw() -> [u8; BIG_MAP_BYTE_LEN] {
    let mut raw = [0u8; BIG_MAP_BYTE_LEN];
    let mut row = 0usize;
    while row < BIG_MAP_ROWS as usize {
        let mut col = 0usize;
        while col < BIG_MAP_COLS as usize {
            let index = row * BIG_MAP_COLS as usize + col;
            let value = big_map_cell(row as u32, col as u32);
            let encoded = value.to_le_bytes();
            raw[index * 2] = encoded[0];
            raw[index * 2 + 1] = encoded[1];
            col += 1;
        }
        row += 1;
    }
    raw
}

const fn big_map_cell(row: u32, col: u32) -> u16 {
    (row * 100 + col * 3 + 500) as u16
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::{SimEcu, SimEcuConfig};

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() <= 1e-9,
            "期望 {expected}，实际 {actual}"
        );
    }

    #[test]
    fn fixture_set_has_24_mixed_entries_and_all_required_kinds() {
        assert_eq!(FIXTURES.len(), MIXED_COUNT);
        assert_eq!(fixtures().len(), MIXED_COUNT);
        assert_eq!(all_fixtures().count(), MIXED_COUNT + 1);

        let names: BTreeSet<_> = all_fixtures().map(|fixture| fixture.name).collect();
        assert_eq!(names.len(), MIXED_COUNT + 1, "符号名必须唯一");

        for kind in [
            CalibrationKind::Value,
            CalibrationKind::Curve,
            CalibrationKind::Map,
            CalibrationKind::ValBlk,
            CalibrationKind::Ascii,
            CalibrationKind::Axis,
            CalibrationKind::MultiDim,
        ] {
            assert!(
                FIXTURES.iter().any(|fixture| fixture.kind == kind),
                "缺少 {} 形态",
                kind.as_str()
            );
        }

        for elem in [
            ElemType::U8,
            ElemType::I8,
            ElemType::U16,
            ElemType::I16,
            ElemType::U32,
            ElemType::I32,
            ElemType::U64,
            ElemType::I64,
            ElemType::F32,
            ElemType::F64,
        ] {
            assert!(
                FIXTURES
                    .iter()
                    .any(|fixture| fixture.kind == CalibrationKind::Value && fixture.elem == elem),
                "缺少 VALUE {elem:?}"
            );
        }
    }

    #[test]
    fn layout_stays_in_sim_ecu_capacity_and_is_aligned_without_overlap() {
        const {
            assert!(FIXTURE_END as usize <= MEM_SIZE);
            assert!(BIG_MAP_ADDRESS >= FIXTURE_BASE);
        }
        assert_eq!(
            BIG_MAP_ADDRESS as usize + BIG_MAP_BYTE_LEN,
            FIXTURE_END as usize
        );
        assert_eq!(fixtures().len(), 24);
        assert_eq!(all_fixtures().count(), 25);

        let mut spans: Vec<(u32, u32, &str)> = all_fixtures()
            .map(|fixture| {
                let end = fixture.end_address().expect("夹具地址不溢出");
                (fixture.address, end, fixture.name)
            })
            .collect();
        spans.sort_unstable_by_key(|(start, _, _)| *start);

        for fixture in all_fixtures() {
            let end = fixture.end_address().expect("夹具地址不溢出");
            assert!(
                fixture.address >= FIXTURE_BASE && end <= FIXTURE_END,
                "{} 越出夹具窗口",
                fixture.name
            );
            assert!(
                end as usize <= MEM_SIZE,
                "{} 越出 sim-ecu 容量",
                fixture.name
            );
            assert!(fixture.is_aligned(), "{} 地址未对齐", fixture.name);
            assert!(fixture.alignment.is_power_of_two());
            assert!(u32::from(fixture.alignment) >= fixture.elem.width().get().into());
            assert_eq!(
                fixture.byte_len(),
                fixture.initial_raw.len(),
                "{} 宽度与已知原始字节不一致",
                fixture.name
            );
            assert!(
                fixture.physical_range().is_some(),
                "{} 量程非法",
                fixture.name
            );
            assert!(fixture.scale_factor != 0.0 && fixture.scale_factor.is_finite());
            assert!(fixture.scale_offset.is_finite());
        }

        for pair in spans.windows(2) {
            assert!(
                pair[0].1 <= pair[1].0,
                "{} 与 {} 地址重叠",
                pair[0].2,
                pair[1].2
            );
        }
    }

    #[test]
    fn axes_match_dimension_metadata() {
        for fixture in all_fixtures() {
            match fixture.kind {
                CalibrationKind::Curve | CalibrationKind::Map | CalibrationKind::MultiDim => {
                    assert_eq!(
                        fixture.axes.len(),
                        fixture.dims.len(),
                        "{} 的轴数与维度数不一致",
                        fixture.name
                    );
                    for (dim, axis_name) in fixture.dims.iter().zip(fixture.axes) {
                        let axis = super::fixture(axis_name).expect("引用的轴必须存在");
                        assert_eq!(axis.kind, CalibrationKind::Axis);
                        assert_eq!(axis.dims, &[*dim], "{} 的轴长度不匹配", fixture.name);
                    }
                }
                CalibrationKind::Value => {
                    assert!(fixture.dims.is_empty());
                    assert!(fixture.axes.is_empty());
                }
                CalibrationKind::Axis => {
                    assert_eq!(fixture.dims.len(), 1);
                    assert!(fixture.axes.is_empty());
                }
                CalibrationKind::ValBlk | CalibrationKind::Ascii => {
                    assert!(!fixture.dims.is_empty());
                    assert!(fixture.axes.is_empty());
                }
            }
        }
    }

    #[test]
    fn known_raw_bytes_and_physical_values_are_stable() {
        let u8_mode = fixture("cal_value_u8_mode").expect("存在");
        assert_eq!(u8_mode.initial_raw, &[0x5A]);
        assert_eq!(u8_mode.initial_raw_values(), Some(vec![90.0]));
        assert_eq!(u8_mode.initial_physical_values(), Some(vec![90.0]));

        let u16_battery = fixture("cal_value_u16_battery").expect("存在");
        assert_eq!(u16_battery.initial_raw, &[0x39, 0x30]);
        assert_eq!(u16_battery.initial_raw_values(), Some(vec![12_345.0]));
        assert_close(
            u16_battery.initial_physical_values().expect("可解")[0],
            12.345,
        );

        let i32_offset = fixture("cal_value_i32_offset").expect("存在");
        assert_eq!(i32_offset.initial_raw, &[0xFF, 0xFF, 0xCF, 0xC7]);
        assert_eq!(i32_offset.initial_raw_values(), Some(vec![-12_345.0]));

        let f32_gain = fixture("cal_value_f32_gain").expect("存在");
        assert_eq!(f32_gain.initial_raw, &[0x00, 0x00, 0xA0, 0x3F]);
        assert_eq!(f32_gain.initial_raw_values(), Some(vec![1.25]));

        let f64_pressure = fixture("cal_value_f64_pressure").expect("存在");
        assert_eq!(f64_pressure.initial_raw_values(), Some(vec![101.25]));

        let curve = fixture("cal_curve_f32").expect("存在");
        assert_eq!(curve.initial_raw_values(), Some(vec![0.5, 1.0, 1.5, 2.0]));
        assert_eq!(
            curve.initial_physical_values(),
            Some(vec![1.0, 2.0, 3.0, 4.0])
        );

        let i16_curve = fixture("cal_curve_i16").expect("存在");
        assert_eq!(
            i16_curve.initial_raw,
            &[0x00, 0x0A, 0x00, 0x14, 0x00, 0x1E, 0x00, 0x28]
        );
        assert_eq!(
            i16_curve.initial_raw_values(),
            Some(vec![10.0, 20.0, 30.0, 40.0])
        );

        let ascii = fixture("cal_ascii_label").expect("存在");
        assert_eq!(ascii.initial_raw, b"OPENAPE-CAL-001\0");

        for item in all_fixtures() {
            let raw = item.initial_raw_values().expect("原始字节必须可解");
            assert_eq!(raw.len(), item.elem_count());
            assert_eq!(item.encode_raw(&raw), Some(item.initial_raw.to_vec()));
            let physical = item.initial_physical_values().expect("物理值必须可解");
            assert_eq!(
                item.encode_physical(&physical),
                Some(item.initial_raw.to_vec()),
                "{} 物理值往返不一致",
                item.name
            );
        }
    }

    #[test]
    fn big_map_is_64_by_64_u16_with_known_layout() {
        let map = big_map();
        assert_eq!(fixture(BIG_MAP_NAME), Some(map));
        assert_eq!(all_fixtures().last(), Some(map));
        assert!(
            fixtures()
                .iter()
                .all(|fixture| fixture.name != BIG_MAP_NAME)
        );
        assert_eq!(map.kind, CalibrationKind::Map);
        assert_eq!(map.elem, ElemType::U16);
        assert_eq!(map.byte_order, ByteOrder::Little);
        assert_eq!(map.dims, &[64, 64]);
        assert_eq!(map.axes, &["cal_axis_big_y64", "cal_axis_big_x64"]);
        assert_eq!(map.address, BIG_MAP_ADDRESS);
        assert_eq!(map.byte_len(), 8192);
        assert_eq!(map.byte_len(), BIG_MAP_BYTE_LEN);
        assert_eq!(map.initial_raw.len(), BIG_MAP_BYTE_LEN);
        assert_eq!(&map.initial_raw[..2], &[0xF4, 0x01]);
        assert_eq!(&map.initial_raw[BIG_MAP_BYTE_LEN - 2..], &[0x4D, 0x1B]);

        let raw = map.initial_raw_values().expect("大 Map 可解");
        assert_eq!(raw.len(), BIG_MAP_ELEMENTS);
        assert_eq!(raw[0], 500.0);
        assert_eq!(raw[1], 503.0);
        assert_eq!(raw[64], 600.0);
        assert_eq!(raw[63], 689.0);
        assert_eq!(raw[BIG_MAP_ELEMENTS - 1], 6989.0);

        let physical = map.initial_physical_values().expect("大 Map 物理可解");
        assert_close(physical[0], 5.0);
        assert_close(physical[BIG_MAP_ELEMENTS - 1], 69.89);
    }

    #[test]
    fn install_writes_all_known_bytes_and_clears_the_window() {
        let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
        ecu.poke(FIXTURE_BASE, &vec![0xA5; FIXTURE_SPAN]);
        install(&mut ecu);

        assert_eq!(ecu.peek(0x8006, 2), &[0, 0], "对齐间隙应被清理");
        assert_eq!(ecu.peek(0x80C6, 0x0A), vec![0; 0x0A], "中部间隙应被清理");
        assert_eq!(ecu.peek(0x80D8, 0x28), vec![0; 0x28], "尾部间隙应被清理");

        for item in all_fixtures() {
            assert_eq!(
                ecu.peek(item.address, item.byte_len()),
                item.initial_raw,
                "{} 未按已知原始字节安装",
                item.name
            );
            assert_eq!(item.read_raw(&ecu), Some(item.initial_raw));
            assert_eq!(item.read_physical(&ecu), item.initial_physical_values());
        }

        let first = fixture("cal_value_u16_battery").expect("存在");
        let last = big_map();
        assert_eq!(first.read_raw(&ecu), Some(&[0x39, 0x30][..]));
        assert_eq!(last.read_raw(&ecu), Some(&RAW_BIG_MAP[..]));

        assert!(first.write_physical(&mut ecu, &[5.0]));
        assert_ne!(first.read_raw(&ecu), Some(first.initial_raw));
        install(&mut ecu);
        assert_eq!(first.read_raw(&ecu), Some(first.initial_raw));
        assert_eq!(last.read_raw(&ecu), Some(&RAW_BIG_MAP[..]));
    }

    #[test]
    fn raw_and_physical_writes_read_back_independently_for_every_item() {
        let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
        install(&mut ecu);
        let all: Vec<_> = all_fixtures().collect();
        let initial: Vec<Vec<u8>> = all
            .iter()
            .map(|fixture| fixture.read_raw(&ecu).expect("已安装").to_vec())
            .collect();

        for (index, item) in all.iter().enumerate() {
            let mut raw_values = item.initial_raw_values().expect("可解");
            raw_values[0] = if raw_values[0] == 0.0 { 1.0 } else { 0.0 };
            let raw = item.encode_raw(&raw_values).expect("范围内");
            assert!(item.write_raw(&mut ecu, &raw), "{}", item.name);
            assert_eq!(item.read_raw(&ecu), Some(raw.as_slice()), "{}", item.name);

            let physical = item.decode_physical(&raw).expect("可解");
            assert!(item.write_physical(&mut ecu, &physical), "{}", item.name);
            assert_eq!(
                item.read_raw(&ecu),
                Some(raw.as_slice()),
                "{} 物理值写入未读回",
                item.name
            );
            assert_eq!(
                item.read_physical(&ecu),
                Some(physical),
                "{} 物理值读回不一致",
                item.name
            );

            for (other_index, other) in all.iter().enumerate() {
                if other_index != index {
                    assert_eq!(
                        other.read_raw(&ecu),
                        Some(initial[other_index].as_slice()),
                        "{} 写入影响了 {}",
                        item.name,
                        other.name
                    );
                }
            }

            install(&mut ecu);
        }
    }

    #[test]
    fn wrong_width_out_of_range_and_wrong_value_count_are_rejected_without_writes() {
        let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
        install(&mut ecu);

        for item in all_fixtures() {
            let before = item.read_raw(&ecu).expect("已安装").to_vec();
            let short = &item.initial_raw[..item.byte_len() - 1];
            assert!(!item.write_raw(&mut ecu, short), "{}", item.name);
            assert_eq!(
                item.read_raw(&ecu),
                Some(before.as_slice()),
                "{} 宽度错误不应写入",
                item.name
            );

            let out_of_range = vec![item.max + 1.0; item.elem_count()];
            assert!(
                item.encode_physical(&out_of_range).is_none(),
                "{}",
                item.name
            );
            assert!(
                !item.write_physical(&mut ecu, &out_of_range),
                "{}",
                item.name
            );
            assert_eq!(
                item.read_raw(&ecu),
                Some(before.as_slice()),
                "{} 越界写入不应落字节",
                item.name
            );

            let mut short_values = item.initial_physical_values().expect("可解");
            short_values.pop();
            assert!(
                !item.write_physical(&mut ecu, &short_values),
                "{}",
                item.name
            );
            assert_eq!(
                item.read_raw(&ecu),
                Some(before.as_slice()),
                "{} 数量错误不应写入",
                item.name
            );

            assert!(
                item.decode_raw(short).is_none(),
                "{} 长度错误必须拒绝解码",
                item.name
            );
        }

        let u8_mode = fixture("cal_value_u8_mode").expect("存在");
        assert!(u8_mode.encode_raw(&[256.0]).is_none());
        assert!(u8_mode.encode_raw(&[1.0, 2.0]).is_none());
    }

    #[test]
    fn fixtures_convert_to_cal_core_variables() {
        for item in all_fixtures() {
            let variable = item.variable().expect("可转为变量");
            assert_eq!(variable.symbol().as_str(), item.name);
            assert_eq!(variable.address().get(), item.address);
            assert_eq!(variable.elem(), item.elem);
            assert_eq!(variable.byte_order(), item.byte_order);
            assert_eq!(variable.dims(), item.dims);
            assert_eq!(variable.role(), Some(Role::Characteristic));
            assert_eq!(
                variable.byte_len().map(|len| len.get() as usize),
                Some(item.byte_len())
            );
            assert_eq!(
                variable.semantics().unit().map(|unit| unit.as_str()),
                Some(item.unit)
            );
            assert_eq!(variable.semantics().range(), item.physical_range());
            let ascii = item.kind == CalibrationKind::Ascii;
            assert_eq!(variable.semantics().is_ascii(), ascii);
            assert_eq!(variable.semantics().scale().is_none(), ascii);
        }
    }
}
