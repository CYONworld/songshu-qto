//! 自动算量单一生成逻辑（beta.15 步骤 1+3 核心算法）。
//!
//! 把原 app 层两条入口（`generate_geo_rows` 几何识别 /
//! `generate_component_rows` 按构件汇总）的核心规则收敛到 core 一处：
//! app 只负责把 cad 候选/图层量测映射成本模块的输入结构体（core 不依赖
//! gcsp-cad，避免循环依赖），再调用 [`apply_auto_takeoff`] 一次落入
//! [`ProjectDoc`]（清旧行 + 量测 upsert + 追加计算行树）。
//!
//! 结算口径（用户纠正口径，全模块统一）：
//! - 墙按墙厚分组、每组一行体积 m³：
//!   `(中心线长合计×层高-该组门窗洞口面积)×墙厚`，洞口按门窗规格
//!   宽×高×樘数扣；墙中心线长只计一次（双线墙不得按图层线长翻倍，
//!   输入即中心线长，见 [`AutoWallInput::centerline_length_m`]）；
//! - 柱 m³ = 截面合计×柱高（按柱高分组）；梁 m³ = 长×宽×高（按宽×高
//!   规格分组，组内长合计）；
//! - 门窗每规格（类别+宽×高）一行，单位樘，公式 = 个数（引用个数
//!   量测保持追溯），洞口面积只作墙体/抹灰扣减量测、不作结算行；
//! - 墙体抹灰 m² 与墙体积 m³ 分行、分名称/特征标注（双面可调）；
//! - 房间地面/踢脚/墙面 m² 复用 [`crate::build_room_rows`] 联动行；
//! - 上游（墙网/洞口连通分析）已算好的洞口扣减体积、墙柱重叠
//!   扣减体积经 [`AutoWallInput::opening_deduction_m3`] /
//!   [`AutoWallInput::column_overlap_deduction_m3`] 直接在墙体积
//!   公式中明示扣减；给了洞口扣减体积时体积公式不再重复扣洞口
//!   面积（防双扣），抹灰仍按洞口面积 m² 扣；
//! - 门窗编号（[`AutoDoorWindowInput::spec_code`]，如 `M0921`）
//!   显示在行名中并参与分组；
//! - 缺层高/墙厚工程参数时默认值可用，但生成行备注与 warnings
//!   必须标「待补参数」，不得悄悄用默认值（见
//!   [`AutoTakeoffParams::storey_height_needs_parameter`]）；
//! - 洞口扣减不得把任一墙组扣成负数：每组按毛墙面（中心线长×
//!   层高）封顶，超额按其他组剩余毛墙面比例分摊，仍超额部分
//!   警告且不扣；墙体积/抹灰公式统一 `MAX(0,...)` 下限 0；
//! - 墙厚归并：距最近常用厚（100/120/180/200/240/250/300/370）
//!   ≤30mm 时归并该常用厚（如 270→250、320→300，等距取较小者），
//!   远离常用厚保留原厚分组，两者均警告「待核对」；
//! - 门窗规格宽按 50mm 模数归并（如 731→750、975/981→1000），
//!   洞口面积按归并后规格宽计，行备注保留原宽；
//! - 洞口按挂载墙厚归组（beta.27）：`wall_thickness_m` 为挂载
//!   墙厚，洞口只扣该墙厚组（无该组墙时不串扣其他组、警告
//!   未扣）；`unmounted=true` 为明确未挂载到任何墙段（如外窗
//!   未落墙），仍按樘计数但不扣墙体积/抹灰并警告；
//! - 房间覆盖率自检（beta.27）：输入带图幅建筑面积估算时，
//!   房间净面积合计占比 <60% 警告漏房间；房名噪声
//!   （F/S/DT9/FM1 等编号）改「房间N」并警告。
//!
//! 防双入口重复计量：所有生成行备注统一带 [`AUTO_TAKEOFF_MARK`]；
//! [`clear_auto_takeoff_rows`] 同时清理新标记与旧两入口标记
//! （[`LEGACY_GEO_MARK`] / [`LEGACY_COMPONENT_MARK`]），人工覆盖/锁定行
//! 保留待人工处理。重复生成 = 先清后加 + 量测按标签 upsert，行数不变。

use crate::door_window::{
    DoorWindowKind, normalize_spec_code, parse_door_window_code, spec_code_key,
};
use crate::rooms::{
    RoomCoverageCheck, RoomLinkInput, build_room_rows, check_room_coverage, is_room_name_noise,
};
use crate::{CalcRow, MeasureKind, MeasurementRecord, ProjectDoc, RowKind, Specialty};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// 自动算量统一标记：本模块生成的每一行（分组行+明细行）备注都带此标记，
/// 是防重复计量的唯一识别依据，app 不得再自创标记。
pub const AUTO_TAKEOFF_MARK: &str = "[自动算量]";
/// 旧入口标记：几何识别生成行（beta.9 `generate_geo_rows`）。
pub const LEGACY_GEO_MARK: &str = "[几何识别]";
/// 旧入口标记：按构件汇总生成行（`generate_component_rows`）。
pub const LEGACY_COMPONENT_MARK: &str = "[自动生成:构件汇总]";

/// 一段墙的输入。`centerline_length_m` 必须是墙**中心线**长（双线墙取
/// 两线中线、单线墙取线长），不是图层线长合计——后者会把双线墙算双倍。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoWallInput {
    /// 中心线长（m）
    pub centerline_length_m: f64,
    /// 墙厚（m）；None = 用参数默认墙厚。分组按 mm 归整（240/120 分行）
    #[serde(default)]
    pub thickness_m: Option<f64>,
    /// 来源图层（追溯标注用，可空）
    #[serde(default)]
    pub layer: String,
    /// 来源说明（如候选编号/位置，可空）
    #[serde(default)]
    pub source_label: String,
    /// 已算好的门窗洞口扣减体积（m³，如洞口面积×墙厚、或墙网
    /// 分析跨洞口连通后算得的净扣减）。>0 时墙体积公式明示
    /// `-X[扣门窗洞口体积]` 直接扣减，且**不再**按门窗洞口面积
    /// 重复扣体积（防双扣；抹灰仍扣洞口面积 m²）。0 = 未提供，
    /// 按既有口径由门窗规格洞口面积扣。旧数据默认 0。
    #[serde(default)]
    pub opening_deduction_m3: f64,
    /// 已算好的墙柱重叠扣减体积（m³，墙与柱重叠部分不重复计量）。
    /// >0 时墙体积公式明示 `-X[扣柱重叠体积]`；不影响抹灰 m²。
    /// 0 = 未提供/无重叠。旧数据默认 0。
    #[serde(default)]
    pub column_overlap_deduction_m3: f64,
}

impl AutoWallInput {
    pub fn new(centerline_length_m: f64, thickness_m: f64) -> Self {
        Self {
            centerline_length_m,
            thickness_m: Some(thickness_m),
            layer: String::new(),
            source_label: String::new(),
            opening_deduction_m3: 0.0,
            column_overlap_deduction_m3: 0.0,
        }
    }

    /// 挂已算好的洞口扣减体积（m³），见字段说明（防与洞口面积双扣）。
    pub fn with_opening_deduction_m3(mut self, deduction_m3: f64) -> Self {
        self.opening_deduction_m3 = deduction_m3;
        self
    }

    /// 挂已算好的墙柱重叠扣减体积（m³）。
    pub fn with_column_overlap_deduction_m3(mut self, deduction_m3: f64) -> Self {
        self.column_overlap_deduction_m3 = deduction_m3;
        self
    }
}

/// 一组同截面柱的输入。`section_area_m2_each` 为**单根**截面面积；
/// app 若只有截面合计，用 [`AutoColumnInput::from_total`] 换算，避免
/// 把合计再乘个数。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoColumnInput {
    /// 单根截面面积（m²）
    pub section_area_m2_each: f64,
    /// 根数
    #[serde(default = "default_one_u32")]
    pub count: u32,
    /// 柱高（m）；None = 用参数柱高（默认层高）
    #[serde(default)]
    pub height_m: Option<f64>,
    #[serde(default)]
    pub layer: String,
    #[serde(default)]
    pub source_label: String,
}

impl AutoColumnInput {
    pub fn new(section_area_m2_each: f64, count: u32) -> Self {
        Self {
            section_area_m2_each,
            count,
            height_m: None,
            layer: String::new(),
            source_label: String::new(),
        }
    }

    /// 由截面合计 + 根数构造（图层汇总口径）：单根 = 合计/根数，
    /// 生成时截面合计量测仍还原为原合计，不重复乘个数。
    pub fn from_total(total_section_area_m2: f64, count: u32) -> Self {
        let each = if count > 0 {
            total_section_area_m2 / count as f64
        } else {
            0.0
        };
        Self::new(each, count)
    }
}

/// 一组同规格梁的输入：组内长合计 × 宽 × 高。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoBeamInput {
    /// 单根（或本组已合计）梁长（m）；与 `count` 相乘得组内总长
    pub length_m: f64,
    /// 梁宽（m）
    pub width_m: f64,
    /// 梁高（m）
    pub height_m: f64,
    #[serde(default = "default_one_u32")]
    pub count: u32,
    #[serde(default)]
    pub layer: String,
    #[serde(default)]
    pub source_label: String,
}

impl AutoBeamInput {
    pub fn new(length_m: f64, width_m: f64, height_m: f64) -> Self {
        Self {
            length_m,
            width_m,
            height_m,
            count: 1,
            layer: String::new(),
            source_label: String::new(),
        }
    }
}

/// 一组同规格门/窗的输入（规格宽×高 + 樘数）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoDoorWindowInput {
    pub kind: DoorWindowKind,
    /// 规格宽（m，如 0.9）
    pub width_m: f64,
    /// 规格高（m，如 2.1；平面无高度时 app 传参数/占位高）
    pub height_m: f64,
    /// 樘数
    #[serde(default = "default_one_u32")]
    pub count: u32,
    /// 挂载墙厚（m）：洞口面积只扣该墙厚组；无该组墙时不串扣
    /// 其他组、警告未扣。None = 未指明挂载墙厚（旧口径：扣默认
    /// 墙厚组，无此组扣中心线最长组并在 warnings 明示）
    #[serde(default)]
    pub wall_thickness_m: Option<f64>,
    /// 明确未挂载到任何墙段（beta.27，如外窗距墙过远/墙未识别）：
    /// 仍按规格以樘计数，但洞口面积不扣墙体积/抹灰并警告复核。
    /// 与 `wall_thickness_m=None`（未指明、旧口径推定归组）不同。
    #[serde(default)]
    pub unmounted: bool,
    #[serde(default)]
    pub layer: String,
    #[serde(default)]
    pub source_label: String,
    /// 门窗编号（如 `M0921`/`FM0921`/`C1515`，来自图纸标注/门窗表）；
    /// 显示在行名中（「门 M0921 900×2100」）并参与分组（同规格
    /// 不同编号分行）。宽/高为 0（平面未量到）时按编号推算补齐；
    /// 编号推算与给定宽高/类别不一致时 warnings 明示待核对，
    /// 不擅自改规格（门窗表尺寸优先，由调用方传入宽高）。
    /// 旧数据无此字段默认 None。
    #[serde(default)]
    pub spec_code: Option<String>,
}

impl AutoDoorWindowInput {
    pub fn new(kind: DoorWindowKind, width_m: f64, height_m: f64, count: u32) -> Self {
        Self {
            kind,
            width_m,
            height_m,
            count,
            wall_thickness_m: None,
            unmounted: false,
            layer: String::new(),
            source_label: String::new(),
            spec_code: None,
        }
    }

    pub fn with_spec_code(mut self, spec_code: impl Into<String>) -> Self {
        let code = normalize_spec_code(&spec_code.into());
        self.spec_code = if code.is_empty() { None } else { Some(code) };
        self
    }

    /// 标挂载墙厚（m）：洞口只扣该墙厚组（墙网络挂载结果）。
    pub fn with_mounted_wall_thickness(mut self, thickness_m: f64) -> Self {
        self.wall_thickness_m = Some(thickness_m);
        self.unmounted = false;
        self
    }

    /// 标未挂载：不扣墙体积/抹灰（见 `unmounted` 字段）。
    pub fn mark_unmounted(mut self) -> Self {
        self.unmounted = true;
        self.wall_thickness_m = None;
        self
    }

    /// 归一后的编号（去空白/大写），无编号或空串为 None。
    pub fn normalized_spec_code(&self) -> Option<String> {
        self.spec_code
            .as_deref()
            .map(normalize_spec_code)
            .filter(|c| !c.is_empty())
    }

    /// 有效规格宽（m）：给定宽 >0 用给定宽（量测/门窗表优先），
    /// 否则按编号推算；都无返回给定值（由生成校验报错）。
    pub fn effective_width_m(&self) -> f64 {
        if self.width_m > 0.0 {
            self.width_m
        } else {
            self.spec_code
                .as_deref()
                .and_then(parse_door_window_code)
                .map(|(_, w, _)| w / 1000.0)
                .unwrap_or(self.width_m)
        }
    }

    /// 有效规格高（m）：规则同 [`Self::effective_width_m`]。
    pub fn effective_height_m(&self) -> f64 {
        if self.height_m > 0.0 {
            self.height_m
        } else {
            self.spec_code
                .as_deref()
                .and_then(parse_door_window_code)
                .map(|(_, _, h)| h / 1000.0)
                .unwrap_or(self.height_m)
        }
    }

    /// 单樘洞口面积（m²），仅作扣减：规格宽先按 50mm 模数归并
    /// （731→750）再×有效高，与生成行洞口扣减口径一致。
    pub fn opening_area_each_m2(&self) -> f64 {
        let width_m = self.effective_width_m();
        if width_m <= 0.0 {
            return width_m * self.effective_height_m();
        }
        normalize_door_window_width_mm(mm(width_m)) as f64 / 1000.0 * self.effective_height_m()
    }
}

/// 一个房间闭合环的输入（地面/踢脚/墙面联动）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoRoomInput {
    pub name: String,
    /// 房间面积（m²）
    pub area_m2: f64,
    /// 房间周长（m，内墙面周长）
    pub perimeter_m: f64,
    /// 门洞宽合计（m）：踢脚线按周长扣此宽；0 = 不扣
    #[serde(default)]
    pub door_width_total_m: f64,
    /// 墙面扣洞口面积（m²，门窗洞口）；0 = 不扣
    #[serde(default)]
    pub opening_area_m2: f64,
    #[serde(default)]
    pub layer: String,
    #[serde(default)]
    pub source_label: String,
}

impl AutoRoomInput {
    pub fn new(name: impl Into<String>, area_m2: f64, perimeter_m: f64) -> Self {
        Self {
            name: name.into(),
            area_m2,
            perimeter_m,
            door_width_total_m: 0.0,
            opening_area_m2: 0.0,
            layer: String::new(),
            source_label: String::new(),
        }
    }
}

fn default_one_u32() -> u32 {
    1
}

/// 自动算量参数。数值字段用于生成与预览/校验；`*_expr` 为 Some 时公式
/// 引用该表达式（如工程参数名「层高」）保持参数联动，数值仍须与参数
/// 当前值一致（供洞口超墙等校验）。expr 为 None 时公式写字面量。
///
/// 缺参数明示（评审要求）：层高/墙厚工程参数缺失时默认值可用，
/// 但生成行备注与 warnings 必须标「待补参数」。判定见
/// [`AutoTakeoffParams::storey_height_needs_parameter`] /
/// [`AutoTakeoffParams::default_wall_thickness_needs_parameter`]：
/// 未给参数表达式（expr 为 None，公式只能写字面量/默认值）即
/// 视为参数缺失待补——app 侧 expr 本就只在参数存在时才给；
/// 给了参数表达式才不标。不新增参数字段，避免破坏调用方
/// 结构体字面量构造。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoTakeoffParams {
    /// 来源图纸 id（如 "D01"），量测 id 前缀与行备注溯源用
    pub drawing_id: String,
    /// 楼层（写入生成行 floor，可空）
    #[serde(default)]
    pub floor: String,
    /// 层高（m），墙高/房间墙面用
    pub storey_height_m: f64,
    #[serde(default)]
    pub storey_height_expr: Option<String>,
    /// 默认墙厚（m）：墙段未给墙厚、门窗未指明所在墙厚时用
    pub default_wall_thickness_m: f64,
    /// 默认墙厚组的公式表达式（如工程参数「墙厚」）；仅当组墙厚与默认
    /// 墙厚一致（mm 归整）时引用，其余组写字面墙厚
    #[serde(default)]
    pub default_wall_thickness_expr: Option<String>,
    /// 柱高（m）；None = 按层高
    #[serde(default)]
    pub column_height_m: Option<f64>,
    #[serde(default)]
    pub column_height_expr: Option<String>,
    /// 踢脚高（m），房间踢脚用
    pub skirting_height_m: f64,
    #[serde(default)]
    pub skirting_height_expr: Option<String>,
    /// 是否生成墙体抹灰 m² 行（与墙体积 m³ 分行标注）
    #[serde(default = "default_true")]
    pub include_wall_plaster: bool,
    /// 抹灰面数（双面 = 2）
    #[serde(default = "default_plaster_sides")]
    pub plaster_sides: f64,
}

fn default_true() -> bool {
    true
}
fn default_plaster_sides() -> f64 {
    2.0
}

impl Default for AutoTakeoffParams {
    fn default() -> Self {
        Self {
            drawing_id: "D01".into(),
            floor: String::new(),
            storey_height_m: 3.0,
            storey_height_expr: None,
            default_wall_thickness_m: 0.24,
            default_wall_thickness_expr: None,
            column_height_m: None,
            column_height_expr: None,
            skirting_height_m: 0.1,
            skirting_height_expr: None,
            include_wall_plaster: true,
            plaster_sides: 2.0,
        }
    }
}

impl AutoTakeoffParams {
    pub fn column_height(&self) -> f64 {
        self.column_height_m.unwrap_or(self.storey_height_m)
    }

    /// 层高是否待补参数：无参数表达式（公式只能写字面量/默认值，
    /// 即工程参数「层高」缺失）。为 true 时用到层高的行标「待补参数」。
    pub fn storey_height_needs_parameter(&self) -> bool {
        self.storey_height_expr
            .as_deref()
            .is_none_or(|e| e.trim().is_empty())
    }

    /// 默认墙厚是否待补参数：判定同层高。仅用到默认墙厚
    /// （墙段未给实测墙厚）的墙组行才标，实测墙厚组不标。
    pub fn default_wall_thickness_needs_parameter(&self) -> bool {
        self.default_wall_thickness_expr
            .as_deref()
            .is_none_or(|e| e.trim().is_empty())
    }
}

/// 自动算量全部输入：app 把 cad 候选/量测映射到这里，core 不感知 cad。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AutoTakeoffInput {
    pub params: AutoTakeoffParams,
    #[serde(default)]
    pub walls: Vec<AutoWallInput>,
    #[serde(default)]
    pub columns: Vec<AutoColumnInput>,
    #[serde(default)]
    pub beams: Vec<AutoBeamInput>,
    #[serde(default)]
    pub door_windows: Vec<AutoDoorWindowInput>,
    #[serde(default)]
    pub rooms: Vec<AutoRoomInput>,
    /// 图幅建筑面积估算（m²，如 cad 外墙包围盒面积）：房间覆盖率
    /// 自检用，房间净面积合计占比 <60% 警告漏房间。None = 不自检
    /// （不得拿图框面积冒充）。旧数据默认 None。
    #[serde(default)]
    pub estimated_building_area_m2: Option<f64>,
}

/// 生成结果：计算行树 + 量测量测（app 可直接落 doc；或用
/// [`apply_auto_takeoff`] 一步完成清旧/upsert/追加）。
#[derive(Debug, Clone, Default)]
pub struct AutoTakeoffOutput {
    /// 分组行 + 明细行（level 0 根组 / 1 类别组 / 2 明细），备注均带
    /// [`AUTO_TAKEOFF_MARK`] 与来源图纸
    pub rows: Vec<CalcRow>,
    /// 本次生成/更新的量测（按标签 upsert 后的最终形态，id 稳定）；
    /// 公式引用这些 id。洞口面积量测也在内（仅供扣减，不作结算）
    pub measurements: Vec<MeasurementRecord>,
    /// 明细行数（不含分组行）
    pub item_count: usize,
    /// 墙体积预览合计（m³，按参数数值算，供状态栏/校验；公式为准）
    pub wall_volume_m3: f64,
    /// 门樘数合计 / 窗樘数合计 / 未区分门窗樘数合计
    pub door_count: u32,
    pub window_count: u32,
    pub door_window_count: u32,
    /// 需人工核对的提示（洞口超墙、洞口归组推定、无墙可扣等）
    pub warnings: Vec<String>,
    /// 房间覆盖率自检结果（输入带建筑面积估算且有房间时有值）
    pub room_coverage: Option<RoomCoverageCheck>,
    /// [`apply_auto_takeoff`] 清掉的旧自动行数（纯 build 时为 0）
    pub removed_old_rows: usize,
    /// 因人工覆盖/锁定保留的旧自动行数（纯 build 时为 0）
    pub retained_manual_rows: usize,
}

/// 清旧结果计数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClearAutoRowsResult {
    pub removed: usize,
    /// 带自动标记但人工覆盖/锁定而保留的行数
    pub retained_manual: usize,
}

/// 一行是否自动算量生成（含旧两入口标记）。
pub fn is_auto_takeoff_row(row: &CalcRow) -> bool {
    row.note.contains(AUTO_TAKEOFF_MARK)
        || row.note.contains(LEGACY_GEO_MARK)
        || row.note.contains(LEGACY_COMPONENT_MARK)
}

/// 清理旧自动行（防双入口重复计量）：新标记、旧 `[几何识别]`、
/// 旧 `[自动生成:构件汇总]` 三种标记一并清，人工覆盖/锁定行保留。
///
/// 图纸范围：新标记与旧几何行备注带「来源图纸 {id}」，只清本图纸的；
/// 旧构件汇总的明细行备注只有标记、无图纸 id（旧 app 写法），无法按
/// 图纸区分，故该标记行全清（它本就是单入口生成，清掉由新入口替代）。
/// `drawing_id` 为空时三标记全清（等价 [`clear_all_auto_takeoff_rows`]）。
pub fn clear_auto_takeoff_rows(rows: &mut Vec<CalcRow>, drawing_id: &str) -> ClearAutoRowsResult {
    let scope = format!("来源图纸 {}", drawing_id.trim());
    let scoped = !drawing_id.trim().is_empty();
    let mut result = ClearAutoRowsResult::default();
    rows.retain(|r| {
        let is_legacy_component = r.note.contains(LEGACY_COMPONENT_MARK);
        let is_scoped_auto = (r.note.contains(AUTO_TAKEOFF_MARK)
            || r.note.contains(LEGACY_GEO_MARK))
            && (!scoped || r.note.contains(&scope));
        if !is_legacy_component && !is_scoped_auto {
            return true;
        }
        if r.requires_manual_confirm() {
            result.retained_manual += 1;
            true
        } else {
            result.removed += 1;
            false
        }
    });
    result
}

/// 不分图纸清理全部自动行（新+旧两标记，人工覆盖/锁定保留）。
pub fn clear_all_auto_takeoff_rows(rows: &mut Vec<CalcRow>) -> ClearAutoRowsResult {
    clear_auto_takeoff_rows(rows, "")
}

/// 纯生成：输入 + 已有量测（按标签 upsert、id 不冲突分配）→ 行树+量测。
/// 不改任何外部状态；落 doc 用 [`apply_auto_takeoff`]。
pub fn build_auto_takeoff(
    input: &AutoTakeoffInput,
    existing_measurements: &[MeasurementRecord],
) -> Result<AutoTakeoffOutput, String> {
    let p = &input.params;
    validate_params(p)?;
    let drawing_id = p.drawing_id.trim().to_string();
    let mark_prefix = format!("{AUTO_TAKEOFF_MARK} 来源图纸 {drawing_id}");
    let floor = p.floor.trim().to_string();
    let storey_expr = expr_or_literal(&p.storey_height_expr, p.storey_height_m);
    let skirting_expr = expr_or_literal(&p.skirting_height_expr, p.skirting_height_m);
    let column_expr = expr_or_literal(&p.column_height_expr, p.column_height());

    let mut meas_alloc = MeasAllocator::new(&drawing_id, existing_measurements);
    let mut warnings: Vec<String> = Vec::new();
    let mut out = AutoTakeoffOutput::default();
    let mut body: Vec<CalcRow> = Vec::new();

    // ---------- 门窗先分组：樘数行数据 + 洞口面积按墙厚组归集 ----------
    // 键 (类别, 宽mm, 高mm, 编号键)：同规格不同编号分行
    struct DwGroup {
        count: u32,
        spec_code: Option<String>,
        code_mismatch: bool,
        /// 归并前原宽（mm，去重）：与规格宽不同时行备注保留原宽
        original_widths_mm: Vec<i64>,
        /// 本组未挂载樘数/洞口面积（不扣墙体积/抹灰，行备注明示）
        unmounted_count: u32,
        unmounted_area_m2: f64,
        layers: Vec<String>,
        sources: Vec<String>,
    }
    // 墙厚归并/保留原厚的待核对说明去重（同映射多段墙只警告一次）
    let mut thickness_notes_seen: HashSet<String> = HashSet::new();
    let mut dw_groups: BTreeMap<(DoorWindowKind, i64, i64, String), DwGroup> = BTreeMap::new();
    // 洞口面积按目标墙厚 mm 归集；None 键 = 未指明所在墙厚，待墙分组后定组
    let mut opening_by_thickness: BTreeMap<Option<i64>, f64> = BTreeMap::new();
    // 未挂载洞口合计（警告一次，不扣墙体积/抹灰）
    let (mut unmounted_opening_count, mut unmounted_opening_area) = (0u32, 0.0f64);
    for (i, dw) in input.door_windows.iter().enumerate() {
        // 宽/高为 0 时按编号推算补齐（编号读表），仍无才报错
        let width_m = dw.effective_width_m();
        let height_m = dw.effective_height_m();
        check_positive(&format!("第{}组门窗规格宽", i + 1), width_m)?;
        check_positive(&format!("第{}组门窗规格高", i + 1), height_m)?;
        if dw.count == 0 {
            return Err(format!("第{}组门窗樘数为 0", i + 1));
        }
        if let Some(t) = dw.wall_thickness_m {
            check_positive(&format!("第{}组门窗所在墙厚", i + 1), t)?;
        }
        // 规格宽按 50mm 模数归并分组（731→750、975/981→1000），
        // 洞口面积按归并后规格宽计，原宽留行备注
        let raw_width_mm = mm(width_m);
        let spec_width_mm = normalize_door_window_width_mm(raw_width_mm);
        let spec_code = dw.normalized_spec_code();
        // 编号推算与给定规格/类别不一致：保留给定规格（门窗表优先），明示待核对
        let mut code_mismatch = false;
        if let Some((category, w_mm, h_mm)) = spec_code.as_deref().and_then(parse_door_window_code)
        {
            let kind_mismatch = matches!(
                (dw.kind, category.as_str()),
                (DoorWindowKind::Door, "窗") | (DoorWindowKind::Window, "门")
            );
            if kind_mismatch
                || (spec_width_mm as f64 - w_mm).abs() > 50.0
                || (mm(height_m) as f64 - h_mm).abs() > 50.0
            {
                code_mismatch = true;
                warnings.push(format!(
                    "门窗编号 {} 推算为{}{}×{}，与输入规格 {}×{}（{}）不一致，已按输入规格计量，请按门窗表核对",
                    spec_code.as_deref().unwrap_or_default(),
                    category,
                    w_mm as i64,
                    h_mm as i64,
                    mm(width_m),
                    mm(height_m),
                    dw.kind.label()
                ));
            }
        }
        let code_key = spec_code.as_deref().map(spec_code_key).unwrap_or_default();
        let key = (dw.kind, spec_width_mm, mm(height_m), code_key);
        let g = dw_groups.entry(key).or_insert_with(|| DwGroup {
            count: 0,
            spec_code: None,
            code_mismatch: false,
            original_widths_mm: Vec::new(),
            unmounted_count: 0,
            unmounted_area_m2: 0.0,
            layers: Vec::new(),
            sources: Vec::new(),
        });
        g.count += dw.count;
        if dw.unmounted {
            g.unmounted_count += dw.count;
            g.unmounted_area_m2 += (spec_width_mm as f64 / 1000.0) * height_m * dw.count as f64;
        }
        if g.spec_code.is_none() {
            g.spec_code = spec_code;
        }
        g.code_mismatch |= code_mismatch;
        if !g.original_widths_mm.contains(&raw_width_mm) {
            g.original_widths_mm.push(raw_width_mm);
            g.original_widths_mm.sort_unstable();
        }
        push_unique(&mut g.layers, dw.layer.trim());
        push_unique(&mut g.sources, dw.source_label.trim());
        // 洞口按挂载墙厚归组：挂载墙厚与墙段同口径归并，洞口
        // 只扣该墙厚组；未挂载不进任何组（不扣墙体积/抹灰）
        let opening_area = (spec_width_mm as f64 / 1000.0) * height_m * dw.count as f64;
        if dw.unmounted {
            unmounted_opening_count += dw.count;
            unmounted_opening_area += opening_area;
        } else {
            let opening_key = dw.wall_thickness_m.map(|t| {
                let norm = normalize_wall_thickness_mm(mm(t));
                push_thickness_note(&mut warnings, &mut thickness_notes_seen, &norm);
                norm.group_mm
            });
            *opening_by_thickness.entry(opening_key).or_insert(0.0) += opening_area;
        }
        match dw.kind {
            DoorWindowKind::Door => out.door_count += dw.count,
            DoorWindowKind::Window => out.window_count += dw.count,
            DoorWindowKind::DoorWindow => out.door_window_count += dw.count,
        }
    }

    if unmounted_opening_count > 0 {
        warnings.push(format!(
            "未挂载门窗 {unmounted_opening_count} 樘（洞口面积 {unmounted_opening_area:.3}m²）未落到任何墙段，已按樘计数但不扣墙体积/抹灰，请核对墙识别或门窗位置"
        ));
    }

    // ---------- 墙：按墙厚 mm 分组，中心线长合计 ----------
    struct WallGroup {
        centerline_m: f64,
        segments: usize,
        /// 已算好的洞口扣减体积合计（m³，>0 时体积公式直接扣、不再扣洞口面积）
        opening_deduction_m3: f64,
        /// 已算好的墙柱重叠扣减体积合计（m³）
        column_overlap_deduction_m3: f64,
        /// 本组是否有墙段未给墙厚、用了默认墙厚（待补参数判定用）
        used_default_thickness: bool,
        /// 墙厚归并/保留原厚的待核对说明（去重，进组行备注）
        thickness_notes: Vec<String>,
        layers: Vec<String>,
        sources: Vec<String>,
    }
    let mut wall_groups: BTreeMap<i64, WallGroup> = BTreeMap::new();
    for (i, w) in input.walls.iter().enumerate() {
        check_positive(&format!("第{}段墙中心线长", i + 1), w.centerline_length_m)?;
        check_non_negative(
            &format!("第{}段墙洞口扣减体积", i + 1),
            w.opening_deduction_m3,
        )?;
        check_non_negative(
            &format!("第{}段墙柱重叠扣减体积", i + 1),
            w.column_overlap_deduction_m3,
        )?;
        let used_default_thickness = w.thickness_m.is_none();
        let t = w.thickness_m.unwrap_or(p.default_wall_thickness_m);
        check_positive(&format!("第{}段墙厚", i + 1), t)?;
        // 墙厚归并最近常用厚（≤30mm）分组，远离保留原厚；均待核对
        let norm = normalize_wall_thickness_mm(mm(t));
        push_thickness_note(&mut warnings, &mut thickness_notes_seen, &norm);
        let g = wall_groups
            .entry(norm.group_mm)
            .or_insert_with(|| WallGroup {
                centerline_m: 0.0,
                segments: 0,
                opening_deduction_m3: 0.0,
                column_overlap_deduction_m3: 0.0,
                used_default_thickness: false,
                thickness_notes: Vec::new(),
                layers: Vec::new(),
                sources: Vec::new(),
            });
        g.centerline_m += w.centerline_length_m;
        g.segments += 1;
        g.opening_deduction_m3 += w.opening_deduction_m3;
        g.column_overlap_deduction_m3 += w.column_overlap_deduction_m3;
        g.used_default_thickness |= used_default_thickness;
        if let Some(note) = &norm.note {
            push_unique(&mut g.thickness_notes, note);
        }
        push_unique(&mut g.layers, w.layer.trim());
        push_unique(&mut g.sources, w.source_label.trim());
    }

    // 待补参数 warnings（行备注同步标「待补参数」，默认值可用但不明示不行）
    let storey_needs_param = p.storey_height_needs_parameter();
    if storey_needs_param
        && (!input.walls.is_empty()
            || !input.rooms.is_empty()
            || input.columns.iter().any(|c| c.height_m.is_none()))
    {
        warnings.push(format!(
            "待补参数：层高工程参数缺失，当前按 {}m 计（默认值/字面值），请补层高参数后重算",
            fmt_num(p.storey_height_m)
        ));
    }
    if p.default_wall_thickness_needs_parameter()
        && wall_groups.values().any(|g| g.used_default_thickness)
    {
        warnings.push(format!(
            "待补参数：墙厚工程参数缺失，未给墙厚的墙段当前按默认墙厚 {}m 计，请补墙厚参数后重算",
            fmt_num(p.default_wall_thickness_m)
        ));
    }
    let storey_pending_txt = if storey_needs_param {
        format!(
            "；待补参数：层高参数缺失，当前按{}m计（默认值/字面值），请补层高参数后重算",
            fmt_num(p.storey_height_m)
        )
    } else {
        String::new()
    };

    // 洞口归组：指明挂载墙厚但无该组墙时不串扣其他组（挂载
    // 墙段未被识别/未勾选，串扣会扣错墙厚组体积与抹灰），警告
    // 未扣；未指明组扣默认墙厚组，无此组扣中心线最长组（旧口径，
    // 多组时提示人工核对）。
    let mut opening_for_wall: BTreeMap<i64, f64> = BTreeMap::new();
    let mut unassigned_opening = 0.0;
    for (key, area) in &opening_by_thickness {
        match key {
            Some(t) if wall_groups.contains_key(t) => {
                *opening_for_wall.entry(*t).or_insert(0.0) += area;
            }
            Some(t) => {
                warnings.push(format!(
                    "门窗洞口 {area:.3}m² 挂载墙厚 {t}mm，但无该墙厚墙段，未扣墙体积/抹灰（不串扣其他墙组），请核对墙识别/勾选"
                ));
            }
            None => unassigned_opening += area,
        }
    }
    if unassigned_opening > 1e-9 {
        if wall_groups.is_empty() {
            warnings.push(format!(
                "门窗洞口面积 {unassigned_opening:.3}m² 无墙段可扣（未输入墙），仅生成门窗樘数行，请核对墙输入"
            ));
        } else {
            // 默认墙厚同口径归并后找组（默认 270 时扣归并的 250 组）
            let default_mm = normalize_wall_thickness_mm(mm(p.default_wall_thickness_m)).group_mm;
            let target = if wall_groups.contains_key(&default_mm) {
                default_mm
            } else {
                // 中心线最长组（BTreeMap 顺序下取 max，确定性）
                *wall_groups
                    .iter()
                    .max_by(|a, b| a.1.centerline_m.total_cmp(&b.1.centerline_m))
                    .map(|(k, _)| k)
                    .unwrap()
            };
            if wall_groups.len() > 1 {
                warnings.push(format!(
                    "未指明所在墙厚的门窗洞口 {unassigned_opening:.3}m² 已扣 {target}mm 墙组；多墙厚时请在输入中指明所在墙厚核对"
                ));
            }
            *opening_for_wall.entry(target).or_insert(0.0) += unassigned_opening;
        }
    }

    // 洞口扣减封顶分摊：每组洞口不得超过本组毛墙面（中心线长×层高），
    // 超额按其他组剩余毛墙面比例分摊；全组毛墙面仍不够时，剩余超额
    // 警告且不扣（量测只记实际扣减量，公式再以 MAX(0,...) 兜底）。
    let mut opening_cap_notes: BTreeMap<i64, String> = BTreeMap::new();
    if !wall_groups.is_empty() && opening_for_wall.values().any(|a| *a > 1e-9) {
        let gross_of = |t_mm: &i64| {
            wall_groups
                .get(t_mm)
                .map(|g| g.centerline_m * p.storey_height_m)
                .unwrap_or(0.0)
        };
        let mut excess = 0.0;
        for (t_mm, area) in opening_for_wall.iter_mut() {
            let gross = gross_of(t_mm);
            if *area > gross + 1e-9 {
                let over = *area - gross;
                warnings.push(format!(
                    "{t_mm}厚墙洞口面积 {area:.3}m² 超过本组毛墙面 {gross:.3}m²，已封顶扣减，超额 {over:.3}m² 分摊其他墙组，请核对中心线长、层高与洞口是否重复"
                ));
                opening_cap_notes.insert(
                    *t_mm,
                    format!(
                        "本组洞口超过毛墙面{gross:.3}m²已封顶，超额{over:.3}m²分摊其他墙组（待核对）"
                    ),
                );
                excess += over;
                *area = gross;
            }
        }
        if excess > 1e-9 {
            // 其他组剩余毛墙面（封顶后未被洞口占用的部分）
            let remaining: Vec<(i64, f64)> = wall_groups
                .keys()
                .map(|t_mm| {
                    let used = opening_for_wall.get(t_mm).copied().unwrap_or(0.0);
                    (*t_mm, (gross_of(t_mm) - used).max(0.0))
                })
                .filter(|(_, cap)| *cap > 1e-9)
                .collect();
            let total_cap: f64 = remaining.iter().map(|(_, cap)| cap).sum();
            if total_cap <= 1e-9 {
                warnings.push(format!(
                    "门窗洞口超额 {excess:.3}m² 超过全部墙组毛墙面，未扣减，请核对洞口是否重复或墙输入是否缺失"
                ));
            } else {
                let spill = excess.min(total_cap);
                for (t_mm, cap) in &remaining {
                    let share = spill * cap / total_cap;
                    if share > 1e-9 {
                        *opening_for_wall.entry(*t_mm).or_insert(0.0) += share;
                        opening_cap_notes.entry(*t_mm).or_insert_with(|| {
                            format!("含其他墙组超额分摊洞口{share:.3}m²（待核对）")
                        });
                    }
                }
                if excess > total_cap + 1e-9 {
                    warnings.push(format!(
                        "门窗洞口超额 {:.3}m² 分摊后仍超过全部墙组毛墙面，未扣减，请核对洞口是否重复或墙输入是否缺失",
                        excess - total_cap
                    ));
                }
            }
        }
    }

    if !wall_groups.is_empty() {
        body.push(group_row(
            1,
            Specialty::Civil,
            "砌体工程",
            &mark_prefix,
            &floor,
        ));
        for (t_mm, g) in &wall_groups {
            let thickness_m = *t_mm as f64 / 1000.0;
            let len_meas = meas_alloc.upsert(
                first_layer(&g.layers),
                MeasureKind::Length,
                g.centerline_m,
                "m",
                format!("{drawing_id} / 自动算量 / 墙中心线长（{t_mm}厚）"),
            );
            let opening_area = opening_for_wall.get(t_mm).copied().unwrap_or(0.0);
            let opening_meas = if opening_area > 1e-9 {
                Some(meas_alloc.upsert(
                    "",
                    MeasureKind::Area,
                    opening_area,
                    "m²",
                    format!(
                        "{drawing_id} / 自动算量 / 门窗洞口面积（{t_mm}厚墙，仅供墙体扣减，不作结算）"
                    ),
                ))
            } else {
                None
            };
            let gross_area = g.centerline_m * p.storey_height_m;
            // 封顶分摊后洞口至多等于毛墙面；恰达毛墙面且非封顶所致时提示
            if opening_area >= gross_area - 1e-9
                && opening_area > 0.0
                && !opening_cap_notes.contains_key(t_mm)
            {
                warnings.push(format!(
                    "{t_mm}厚墙洞口面积 {opening_area:.3}m² 已达到毛墙面 {gross_area:.3}m²，净墙面为零，请核对中心线长、层高与洞口是否重复"
                ));
            }
            // 抹灰净墙面表达式：始终扣洞口面积 m²
            let net_expr = match &opening_meas {
                Some(om) => format!(
                    "({}[墙中心线长:{t_mm}厚]*{storey_expr}[层高]-{}[扣门窗洞口])",
                    len_meas.id, om.id
                ),
                None => format!("{}[墙中心线长:{t_mm}厚]*{storey_expr}[层高]", len_meas.id),
            };
            let thickness_expr = if *t_mm == mm(p.default_wall_thickness_m) {
                expr_or_literal(&p.default_wall_thickness_expr, thickness_m)
            } else {
                fmt_num(thickness_m)
            };
            let opening_deduction = g.opening_deduction_m3;
            let column_deduction = g.column_overlap_deduction_m3;
            // 体积：给了已算好的洞口扣减体积就直接扣它，不再扣洞口
            // 面积×墙厚（防双扣）；柱重叠扣减在此之后明示扣减
            let raw_volume = if opening_deduction > 1e-9 {
                gross_area * thickness_m - opening_deduction - column_deduction
            } else {
                (gross_area - opening_area) * thickness_m - column_deduction
            };
            // 预览与公式同口径下限 0（MAX(0,...)），超额扣减不产生负量
            let volume = raw_volume.max(0.0);
            out.wall_volume_m3 += volume;
            if raw_volume <= 0.0 && (opening_deduction > 0.0 || column_deduction > 0.0) {
                warnings.push(format!(
                    "{t_mm}厚墙扣减后体积 {raw_volume:.3}m³ 为负或零，已按 MAX(0,...) 下限 0 计、超额部分未扣（洞口扣减 {opening_deduction:.3}m³、柱重叠扣减 {column_deduction:.3}m³），请核对扣减是否重复或超量"
                ));
            }
            if opening_deduction > 1e-9 && opening_area > 1e-9 {
                let expected = opening_area * thickness_m;
                if (opening_deduction - expected).abs() > 0.05_f64.max(expected * 0.10) {
                    warnings.push(format!(
                        "{t_mm}厚墙已算洞口扣减体积 {opening_deduction:.3}m³ 与洞口面积×墙厚 {expected:.3}m³ 差异较大，体积已按已算扣减计（不双扣），请核对扣减来源"
                    ));
                }
            }
            let mut volume_formula = if opening_deduction > 1e-9 {
                format!(
                    "{}[墙中心线长:{t_mm}厚]*{storey_expr}[层高]*{thickness_expr}[墙厚{t_mm}]-{}[扣门窗洞口体积]",
                    len_meas.id,
                    fmt_deduction(opening_deduction)
                )
            } else {
                format!("{net_expr}*{thickness_expr}[墙厚{t_mm}]")
            };
            if column_deduction > 1e-9 {
                volume_formula.push_str(&format!(
                    "-{}[扣柱重叠体积]",
                    fmt_deduction(column_deduction)
                ));
            }
            // 体积下限 0：参数改小/扣减超量时公式不产生负工程量
            let volume_formula = format!("MAX(0,{volume_formula})");
            let src = source_text(&g.layers, &g.sources);
            let deduct_txt = if opening_deduction > 1e-9 {
                format!(
                    "已扣门窗洞口体积 {opening_deduction:.4}m³（上游已算好，公式明示扣减；洞口面积 {opening_area:.3}m² 不在体积公式重复扣、仅供抹灰扣减，门窗按樘结算）"
                )
            } else if opening_meas.is_some() {
                format!(
                    "已扣门窗洞口 {opening_area:.3}m²（按规格宽×高×樘数，洞口量测仅供扣减，门窗按樘结算）"
                )
            } else {
                "无门窗洞口可扣（未输入门窗或洞口为零，请核对）".to_string()
            };
            let column_txt = if column_deduction > 1e-9 {
                format!(
                    "；已扣墙柱重叠体积 {column_deduction:.4}m³（公式明示扣减，墙柱重叠不重复计量）"
                )
            } else {
                String::new()
            };
            let thickness_pending_txt =
                if g.used_default_thickness && p.default_wall_thickness_needs_parameter() {
                    format!(
                        "；待补参数：墙厚参数缺失，当前按默认墙厚{}m计，请补墙厚参数后重算",
                        fmt_num(p.default_wall_thickness_m)
                    )
                } else {
                    String::new()
                };
            let pending_txt = format!("{storey_pending_txt}{thickness_pending_txt}");
            // 待核对说明：墙厚归并/保留原厚 + 洞口封顶分摊，进备注与特征
            let mut review_parts: Vec<String> = g.thickness_notes.clone();
            if let Some(cap_note) = opening_cap_notes.get(t_mm) {
                review_parts.push(cap_note.clone());
            }
            let review_txt = if review_parts.is_empty() {
                String::new()
            } else {
                format!("；{}", review_parts.join("；"))
            };
            let mut row = CalcRow::item_from_measurement(
                2,
                Specialty::Civil,
                format!("砌体墙体积（墙体砌筑，{t_mm}厚）"),
                volume_formula,
                "m³",
                format!(
                    "{mark_prefix}；{t_mm}厚墙 {} 段，中心线长合计 {:.3}m{src}；公式 MAX(0,（中心线长×层高-洞口）×墙厚) 按 m³ 结算；{deduct_txt}{column_txt}{pending_txt}{review_txt}",
                    g.segments, g.centerline_m
                ),
                &len_meas,
            );
            row.floor = floor.clone();
            row.item_feature = format!("{t_mm}厚墙按体积 m³ 结算，扣门窗洞口");
            if column_deduction > 1e-9 {
                row.item_feature.push_str("、扣墙柱重叠");
            }
            if !pending_txt.is_empty() {
                row.item_feature.push_str("；待补参数（见备注）");
            }
            if !review_txt.is_empty() {
                row.item_feature.push_str("；墙厚/洞口待核对（见备注）");
            }
            body.push(row);
            out.item_count += 1;

            if p.include_wall_plaster {
                let sides = p.plaster_sides;
                let sides_txt = if (sides - 2.0).abs() < 1e-9 {
                    "双面".to_string()
                } else if (sides - 1.0).abs() < 1e-9 {
                    "单面".to_string()
                } else {
                    format!("{}面", fmt_num(sides))
                };
                let mut plaster = CalcRow::item_from_measurement(
                    2,
                    Specialty::Civil,
                    format!("墙体抹灰面积（{t_mm}厚，{sides_txt}）"),
                    // 抹灰下限 0：洞口封顶后净墙面至多为零，参数改动也不负
                    format!("MAX(0,{net_expr}*{}[抹灰{sides_txt}])", fmt_num(sides)),
                    "m²",
                    format!(
                        "{mark_prefix}；{t_mm}厚墙{sides_txt}抹灰按 m² 结算（与上方墙砌筑 m³ 分开计量、不得相加）；公式 MAX(0,（中心线长×层高-洞口面积）×面数)；{}",
                        if opening_meas.is_some() {
                            format!(
                                "已扣门窗洞口面积 {opening_area:.3}m²（抹灰按面积扣，不扣洞口/柱重叠体积）{pending_txt}{review_txt}"
                            )
                        } else {
                            format!("无门窗洞口面积可扣（请核对）{pending_txt}{review_txt}")
                        }
                    ),
                    &len_meas,
                );
                plaster.floor = floor.clone();
                plaster.item_feature = "墙体抹灰按面积 m² 结算，扣门窗洞口；非墙体体积".into();
                if !pending_txt.is_empty() {
                    plaster.item_feature.push_str("；待补参数（见备注）");
                }
                if !review_txt.is_empty() {
                    plaster.item_feature.push_str("；墙厚/洞口待核对（见备注）");
                }
                body.push(plaster);
                out.item_count += 1;
            }
        }
    }

    // ---------- 柱：按柱高 mm 分组，截面合计×柱高 ----------
    struct ColGroup {
        section_total_m2: f64,
        count: u32,
        /// 柱高取自层高（待补参数判定用）
        height_from_storey: bool,
        layers: Vec<String>,
        sources: Vec<String>,
    }
    let mut col_groups: BTreeMap<i64, ColGroup> = BTreeMap::new();
    for (i, c) in input.columns.iter().enumerate() {
        check_positive(&format!("第{}组柱截面面积", i + 1), c.section_area_m2_each)?;
        if c.count == 0 {
            return Err(format!("第{}组柱根数为 0", i + 1));
        }
        let h = c.height_m.unwrap_or_else(|| p.column_height());
        check_positive(&format!("第{}组柱高", i + 1), h)?;
        let g = col_groups.entry(mm(h)).or_insert_with(|| ColGroup {
            section_total_m2: 0.0,
            count: 0,
            height_from_storey: false,
            layers: Vec::new(),
            sources: Vec::new(),
        });
        g.section_total_m2 += c.section_area_m2_each * c.count as f64;
        g.count += c.count;
        g.height_from_storey |= c.height_m.is_none() && p.column_height_m.is_none();
        push_unique(&mut g.layers, c.layer.trim());
        push_unique(&mut g.sources, c.source_label.trim());
    }
    if !col_groups.is_empty() {
        body.push(group_row(
            1,
            Specialty::Civil,
            "柱工程",
            &mark_prefix,
            &floor,
        ));
        for (h_mm, g) in &col_groups {
            let meas = meas_alloc.upsert(
                first_layer(&g.layers),
                MeasureKind::Area,
                g.section_total_m2,
                "m²",
                format!(
                    "{drawing_id} / 自动算量 / 柱截面合计（柱高{h_mm}，{}根）",
                    g.count
                ),
            );
            // 柱高与参数柱高一致时引用表达式（参数联动），否则字面量
            let h_expr = if *h_mm == mm(p.column_height()) {
                column_expr.clone()
            } else {
                fmt_num(*h_mm as f64 / 1000.0)
            };
            let src = source_text(&g.layers, &g.sources);
            let mut row = CalcRow::item_from_measurement(
                2,
                Specialty::Civil,
                format!("柱混凝土体积（{}根）", g.count),
                format!("{}[柱截面合计]*{h_expr}[柱高]", meas.id),
                "m³",
                format!(
                    "{mark_prefix}；柱 {} 根，截面合计 {:.3}m²{src}；公式截面合计×柱高按 m³ 结算{}",
                    g.count,
                    g.section_total_m2,
                    if g.height_from_storey {
                        storey_pending_txt.as_str()
                    } else {
                        ""
                    }
                ),
                &meas,
            );
            row.floor = floor.clone();
            row.item_feature = "柱混凝土按体积 m³ 结算".into();
            body.push(row);
            out.item_count += 1;
        }
    }

    // ---------- 梁：按宽×高规格分组，总长×宽×高 ----------
    struct BeamGroup {
        total_length_m: f64,
        count: u32,
        layers: Vec<String>,
        sources: Vec<String>,
    }
    let mut beam_groups: BTreeMap<(i64, i64), BeamGroup> = BTreeMap::new();
    for (i, b) in input.beams.iter().enumerate() {
        check_positive(&format!("第{}组梁长", i + 1), b.length_m)?;
        check_positive(&format!("第{}组梁宽", i + 1), b.width_m)?;
        check_positive(&format!("第{}组梁高", i + 1), b.height_m)?;
        if b.count == 0 {
            return Err(format!("第{}组梁根数为 0", i + 1));
        }
        let g = beam_groups
            .entry((mm(b.width_m), mm(b.height_m)))
            .or_insert_with(|| BeamGroup {
                total_length_m: 0.0,
                count: 0,
                layers: Vec::new(),
                sources: Vec::new(),
            });
        g.total_length_m += b.length_m * b.count as f64;
        g.count += b.count;
        push_unique(&mut g.layers, b.layer.trim());
        push_unique(&mut g.sources, b.source_label.trim());
    }
    if !beam_groups.is_empty() {
        body.push(group_row(
            1,
            Specialty::Civil,
            "梁工程",
            &mark_prefix,
            &floor,
        ));
        for ((w_mm, h_mm), g) in &beam_groups {
            let meas = meas_alloc.upsert(
                first_layer(&g.layers),
                MeasureKind::Length,
                g.total_length_m,
                "m",
                format!("{drawing_id} / 自动算量 / 梁总长（{w_mm}×{h_mm}）"),
            );
            let src = source_text(&g.layers, &g.sources);
            let mut row = CalcRow::item_from_measurement(
                2,
                Specialty::Civil,
                format!("梁混凝土体积（{w_mm}×{h_mm}，{}根）", g.count),
                format!(
                    "{}[梁总长]*{}[梁宽]*{}[梁高]",
                    meas.id,
                    fmt_num(*w_mm as f64 / 1000.0),
                    fmt_num(*h_mm as f64 / 1000.0)
                ),
                "m³",
                format!(
                    "{mark_prefix}；梁 {w_mm}×{h_mm} 共 {} 根，总长 {:.3}m{src}；公式长×宽×高按 m³ 结算",
                    g.count, g.total_length_m
                ),
                &meas,
            );
            row.floor = floor.clone();
            row.item_feature = format!("梁 {w_mm}×{h_mm} 混凝土按体积 m³ 结算");
            body.push(row);
            out.item_count += 1;
        }
    }

    // ---------- 门窗：每规格一行樘，公式=个数（引用个数 量测） ----------
    if !dw_groups.is_empty() {
        body.push(group_row(
            1,
            Specialty::Civil,
            "门窗工程",
            &mark_prefix,
            &floor,
        ));
        for ((kind, w_mm, h_mm, _code_key), g) in &dw_groups {
            let spec = format!("{w_mm}×{h_mm}");
            // 行名带编号：「门 M0921 900×2100」；无编号保持「门 900×2100」
            let code_txt = match &g.spec_code {
                Some(code) => format!("{code} "),
                None => String::new(),
            };
            let meas = meas_alloc.upsert(
                first_layer(&g.layers),
                MeasureKind::Count,
                g.count as f64,
                "樘",
                format!(
                    "{drawing_id} / 自动算量 / {}{code_txt}{spec}个数",
                    kind.label()
                ),
            );
            let opening_area = (*w_mm as f64 / 1000.0) * (*h_mm as f64 / 1000.0) * g.count as f64;
            let src = source_text(&g.layers, &g.sources);
            let mismatch_txt = if g.code_mismatch {
                "；编号推算与本行规格/类别不一致，请按门窗表核对（表内尺寸优先）"
            } else {
                ""
            };
            // 规格宽 50mm 归并备注原宽（原宽恰为规格宽时不备注）
            let merged_originals: Vec<String> = g
                .original_widths_mm
                .iter()
                .filter(|w| *w != w_mm)
                .map(|w| format!("{w}mm"))
                .collect();
            let unmounted_txt = if g.unmounted_count > 0 {
                format!(
                    "；其中未挂载 {} 樘（洞口面积 {:.3}m²）未落到任何墙段，不扣墙体积/抹灰，请核对",
                    g.unmounted_count, g.unmounted_area_m2
                )
            } else {
                String::new()
            };
            let width_merge_txt = if merged_originals.is_empty() {
                String::new()
            } else {
                format!(
                    "；规格宽按50mm模数归并：原宽{}归并{w_mm}mm，洞口面积按归并宽计，请按门窗表核对",
                    merged_originals.join("、")
                )
            };
            let mut row = CalcRow::item_from_measurement(
                2,
                Specialty::Civil,
                format!("{} {code_txt}{spec}", kind.label()),
                format!("{}[{}{code_txt}{spec}个数]", meas.id, kind.label()),
                "樘",
                format!(
                    "{mark_prefix}；{} {code_txt}{spec} 共 {} 樘{src}；按规格以樘计量（不按面积结算）；洞口面积合计 {opening_area:.3}m² 仅供墙体/抹灰扣减{unmounted_txt}{mismatch_txt}{width_merge_txt}",
                    kind.label(),
                    g.count
                ),
                &meas,
            );
            row.floor = floor.clone();
            row.item_feature = match &g.spec_code {
                Some(code) => format!("{}编号{code}，规格 {spec}，按樘计量", kind.label()),
                None => format!("{}规格 {spec}，按樘计量", kind.label()),
            };
            if g.unmounted_count > 0 {
                row.item_feature
                    .push_str(&format!("；未挂载{}樘不扣墙", g.unmounted_count));
            }
            if g.code_mismatch {
                row.item_feature.push_str("；编号与规格不一致待核对");
            }
            if !width_merge_txt.is_empty() {
                row.item_feature.push_str(&format!(
                    "；原宽{}归并{w_mm}mm待核对",
                    merged_originals.join("、")
                ));
            }
            body.push(row);
            out.item_count += 1;
        }
    }

    // ---------- 房间：地面/踢脚/墙面 m²（复用 rooms 联动） ----------
    if !input.rooms.is_empty() {
        body.push(group_row(
            1,
            Specialty::Decoration,
            "房间装修",
            &mark_prefix,
            &floor,
        ));
        let mut name_seen: BTreeMap<String, usize> = BTreeMap::new();
        for (i, room) in input.rooms.iter().enumerate() {
            let raw_name = room.name.trim();
            if raw_name.is_empty() {
                return Err(format!("第{}个房间名不能为空", i + 1));
            }
            // 房名噪声（F/S/DT9/FM1 等编号）不是房名：改「房间N」
            // 生成并警告，面积/周长照常计量（空间本身可能真实存在）
            let renamed;
            let name = if is_room_name_noise(raw_name) {
                renamed = format!("房间{}", i + 1);
                warnings.push(format!(
                    "房间名「{raw_name}」疑似轴线/设备/门窗编号噪声，已改名为「{renamed}」生成，请核对房名"
                ));
                renamed.as_str()
            } else {
                raw_name
            };
            check_positive(&format!("房间「{name}」面积"), room.area_m2)?;
            check_positive(&format!("房间「{name}」周长"), room.perimeter_m)?;
            check_non_negative(
                &format!("房间「{name}」门洞宽合计"),
                room.door_width_total_m,
            )?;
            check_non_negative(&format!("房间「{name}」墙面洞口面积"), room.opening_area_m2)?;
            if room.door_width_total_m >= room.perimeter_m && room.door_width_total_m > 0.0 {
                warnings.push(format!(
                    "房间「{name}」门洞宽合计 {:.3}m 已达到/超过周长 {:.3}m，踢脚线净长为负或零，请核对",
                    room.door_width_total_m, room.perimeter_m
                ));
            }
            // 同名房间量测标签加序号防 upsert 串行
            let nth = {
                let e = name_seen.entry(name.to_string()).or_insert(0);
                *e += 1;
                *e
            };
            let tag = if nth > 1 {
                format!("{name}#{nth}")
            } else {
                name.to_string()
            };
            let area_meas = meas_alloc.upsert(
                room.layer.trim(),
                MeasureKind::Area,
                room.area_m2,
                "m²",
                format!("{drawing_id} / 自动算量 / 房间「{tag}」面积"),
            );
            let peri_meas = meas_alloc.upsert(
                room.layer.trim(),
                MeasureKind::Length,
                room.perimeter_m,
                "m",
                format!("{drawing_id} / 自动算量 / 房间「{tag}」周长"),
            );
            let opening_meas = if room.opening_area_m2 > 1e-9 {
                Some(meas_alloc.upsert(
                    room.layer.trim(),
                    MeasureKind::Area,
                    room.opening_area_m2,
                    "m²",
                    format!(
                        "{drawing_id} / 自动算量 / 房间「{tag}」墙面洞口面积（仅供墙面扣减，不作结算）"
                    ),
                ))
            } else {
                None
            };
            let mut link = RoomLinkInput::new(name, area_meas, peri_meas);
            link.floor = floor.clone();
            link.storey_height_expr = storey_expr.clone();
            link.skirting_height_expr = skirting_expr.clone();
            link.door_width_m = room.door_width_total_m;
            link.wall_opening_measurement = opening_meas;
            link.storey_height_m = Some(p.storey_height_m);
            link.skirting_height_m = Some(p.skirting_height_m);
            let result = build_room_rows(2, &link)?;
            for mut row in result.rows {
                row.note = format!("{mark_prefix}；{}", row.note);
                // 房间墙面行用到层高：缺参数时标待补（地面/踢脚不用层高，不标）
                if row.name.ends_with("墙面") {
                    row.note.push_str(&storey_pending_txt);
                }
                if !room.source_label.trim().is_empty() {
                    row.note
                        .push_str(&format!("；来源[{}]", room.source_label.trim()));
                }
                body.push(row);
                out.item_count += 1;
            }
        }
    }

    // 房间覆盖率自检：带建筑面积估算时房间净面积占比 <60% 警告
    if let Some(estimate) = input.estimated_building_area_m2 {
        check_positive("图幅建筑面积估算", estimate)?;
        if !input.rooms.is_empty() {
            let areas: Vec<f64> = input.rooms.iter().map(|r| r.area_m2).collect();
            let coverage = check_room_coverage(&areas, Some(estimate));
            if let Some(w) = &coverage.warning {
                warnings.push(w.clone());
            }
            out.room_coverage = Some(coverage);
        }
    }

    if out.item_count == 0 {
        return Err("自动算量无可生成项：墙/柱/梁/门窗/房间输入均为空，请先识别或量测构件".into());
    }

    let mut root = CalcRow::group(0, Specialty::Civil, "自动算量（自动生成）");
    root.note = format!(
        "{mark_prefix}；单一自动算量入口生成（墙/柱/梁按 m³、抹灰/房间按 m²、门窗按规格以樘计量，洞口面积仅供扣减）；重复生成自动替换本图纸旧 {AUTO_TAKEOFF_MARK} 及旧入口标记行，人工覆盖/锁定行保留；候选为推定必须人工核对"
    );
    root.floor = floor;
    out.rows.push(root);
    out.rows.extend(body);
    out.measurements = meas_alloc.into_measurements();
    out.warnings = warnings;
    Ok(out)
}

/// 一步落 doc：先纯生成（失败不改 doc），再清旧自动行（含旧两标记，
/// 人工覆盖/锁定保留）、量测按 id upsert 进 `doc.measurements`、追加
/// 新行树。重复调用行数不变（防双入口重复计量）。
/// 返回结果含 `removed_old_rows` / `retained_manual_rows` 供状态栏提示；
/// 保留的人工行若与新行同项，须人工处理（warnings 不代替该提示）。
pub fn apply_auto_takeoff(
    doc: &mut ProjectDoc,
    input: &AutoTakeoffInput,
) -> Result<AutoTakeoffOutput, String> {
    let mut out = build_auto_takeoff(input, &doc.measurements)?;
    let cleared = clear_auto_takeoff_rows(&mut doc.rows, &input.params.drawing_id);
    out.removed_old_rows = cleared.removed;
    out.retained_manual_rows = cleared.retained_manual;
    for meas in &out.measurements {
        if let Some(existing) = doc.measurements.iter_mut().find(|m| m.id == meas.id) {
            *existing = meas.clone();
        } else {
            doc.measurements.push(meas.clone());
        }
    }
    doc.rows.extend(out.rows.iter().cloned());
    Ok(out)
}

// ---------- 内部工具 ----------

fn validate_params(p: &AutoTakeoffParams) -> Result<(), String> {
    if p.drawing_id.trim().is_empty() {
        return Err("自动算量参数 drawing_id 不能为空（如 \"D01\"）".into());
    }
    check_positive("层高", p.storey_height_m)?;
    check_positive("默认墙厚", p.default_wall_thickness_m)?;
    if let Some(h) = p.column_height_m {
        check_positive("柱高", h)?;
    }
    check_non_negative("踢脚高", p.skirting_height_m)?;
    if p.include_wall_plaster {
        check_positive("抹灰面数", p.plaster_sides)?;
    }
    for (name, expr) in [
        ("层高表达式", &p.storey_height_expr),
        ("默认墙厚表达式", &p.default_wall_thickness_expr),
        ("柱高表达式", &p.column_height_expr),
        ("踢脚高表达式", &p.skirting_height_expr),
    ] {
        if let Some(e) = expr {
            if e.trim().is_empty() {
                return Err(format!("{name}不能为空串（不用参数联动时传 None）"));
            }
        }
    }
    Ok(())
}

fn check_positive(name: &str, v: f64) -> Result<(), String> {
    if !v.is_finite() || v <= 0.0 {
        return Err(format!("{name}必须为正有限数（当前 {v}）"));
    }
    Ok(())
}

fn check_non_negative(name: &str, v: f64) -> Result<(), String> {
    if !v.is_finite() || v < 0.0 {
        return Err(format!("{name}必须为非负有限数（当前 {v}）"));
    }
    Ok(())
}

/// 米 → mm 归整（分组键）：0.24→240，0.897→897（规格已由 app 归整时不变）。
fn mm(v_m: f64) -> i64 {
    (v_m * 1000.0).round() as i64
}

/// 常用墙厚（mm）：墙厚归并的目标值集合。
pub const COMMON_WALL_THICKNESS_MM: [i64; 8] = [100, 120, 180, 200, 240, 250, 300, 370];
/// 墙厚归并容差（mm）：距最近常用厚不超过此值才归并。
pub const WALL_THICKNESS_SNAP_TOL_MM: i64 = 30;
/// 门窗规格宽归并模数（mm）。
pub const DOOR_WINDOW_WIDTH_STEP_MM: i64 = 50;

/// 墙厚归并结果：分组墙厚 + 待核对说明（恰为常用厚时无说明）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WallThicknessNormalization {
    /// 原始墙厚（mm，米制输入归整后）
    pub raw_mm: i64,
    /// 分组墙厚（mm）：归并后的常用厚，或远离常用厚时保留的原厚
    pub group_mm: i64,
    /// 是否归并到了常用厚（原厚恰为常用厚时为 false，无需归并）
    pub snapped: bool,
    /// 待核对说明（归并/保留原厚均有；恰为常用厚为 None）
    pub note: Option<String>,
}

/// 墙厚归并：距最近常用厚 ≤30mm 归并该常用厚（270→250、320→300；
/// 等距如 220 距 200/240 均为 20mm，取较小者——量测厚常含粉刷层），
/// 远离常用厚保留原厚。两种非恰为常用厚的情况都带「待核对」说明，
/// 调用方须进 warnings/行备注，不得悄悄改厚。
pub fn normalize_wall_thickness_mm(raw_mm: i64) -> WallThicknessNormalization {
    // 最近常用厚（等距取较小者：严格小于才更新，天然保留先到的小值）
    let mut nearest = COMMON_WALL_THICKNESS_MM[0];
    let mut nearest_diff = (raw_mm - nearest).abs();
    for &t in &COMMON_WALL_THICKNESS_MM[1..] {
        let diff = (raw_mm - t).abs();
        if diff < nearest_diff {
            nearest = t;
            nearest_diff = diff;
        }
    }
    if nearest_diff == 0 {
        WallThicknessNormalization {
            raw_mm,
            group_mm: raw_mm,
            snapped: false,
            note: None,
        }
    } else if nearest_diff <= WALL_THICKNESS_SNAP_TOL_MM {
        WallThicknessNormalization {
            raw_mm,
            group_mm: nearest,
            snapped: true,
            note: Some(format!(
                "墙厚{raw_mm}mm归并最近常用厚{nearest}mm，待核对（量测厚可能含粉刷层，请按图纸墙厚核对）"
            )),
        }
    } else {
        WallThicknessNormalization {
            raw_mm,
            group_mm: raw_mm,
            snapped: false,
            note: Some(format!(
                "墙厚{raw_mm}mm远离常用厚（最近{nearest}mm，差{nearest_diff}mm），保留原厚分组，待核对"
            )),
        }
    }
}

/// 门窗规格宽按 50mm 模数归并：731→750、975→1000、981→1000
/// （恰在半模数如 975 按四舍五入进位）。原宽由调用方备注保留。
pub fn normalize_door_window_width_mm(raw_mm: i64) -> i64 {
    let step = DOOR_WINDOW_WIDTH_STEP_MM as f64;
    (((raw_mm as f64 / step).round() * step) as i64).max(DOOR_WINDOW_WIDTH_STEP_MM)
}

/// 墙厚归并待核对说明进 warnings（同一说明只进一次）。
fn push_thickness_note(
    warnings: &mut Vec<String>,
    seen: &mut HashSet<String>,
    norm: &WallThicknessNormalization,
) {
    if let Some(note) = &norm.note
        && seen.insert(note.clone())
    {
        warnings.push(note.clone());
    }
}

/// 扣减体积公式字面量：保留 6 位小数去尾零，与预览体积口径一致。
fn fmt_deduction(v: f64) -> String {
    let s = format!("{v:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn fmt_num(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn expr_or_literal(expr: &Option<String>, value: f64) -> String {
    match expr {
        Some(e) => e.trim().to_string(),
        None => fmt_num(value),
    }
}

fn push_unique(list: &mut Vec<String>, v: &str) {
    if !v.is_empty() && !list.iter().any(|x| x == v) {
        list.push(v.to_string());
    }
}

fn first_layer(layers: &[String]) -> &str {
    layers.first().map(|s| s.as_str()).unwrap_or_default()
}

fn source_text(layers: &[String], sources: &[String]) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !layers.is_empty() {
        parts.push(format!("图层[{}]", layers.join("/")));
    }
    if !sources.is_empty() {
        parts.push(format!("来源[{}]", sources.join("；")));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("，{}", parts.join("，"))
    }
}

fn group_row(
    level: u8,
    specialty: Specialty,
    name: &str,
    mark_prefix: &str,
    floor: &str,
) -> CalcRow {
    let mut g = CalcRow::group(level, specialty, name);
    g.note = mark_prefix.to_string();
    g.floor = floor.to_string();
    debug_assert_eq!(g.kind, RowKind::Group);
    g
}

/// 量测分配器：按标签 upsert（同标签复用旧 id 更新数值，不堆叠），
/// 新量测分配 `{drawing_id}_M###` 且不与已有 id 冲突。
struct MeasAllocator {
    drawing_id: String,
    by_label: BTreeMap<String, MeasurementRecord>,
    used_ids: HashSet<String>,
    order: Vec<String>,
}

impl MeasAllocator {
    fn new(drawing_id: &str, existing: &[MeasurementRecord]) -> Self {
        Self {
            drawing_id: drawing_id.to_string(),
            by_label: existing
                .iter()
                .map(|m| (m.label.clone(), m.clone()))
                .collect(),
            used_ids: existing.iter().map(|m| m.id.clone()).collect(),
            order: Vec::new(),
        }
    }

    fn upsert(
        &mut self,
        layer: &str,
        kind: MeasureKind,
        raw_value: f64,
        unit: &str,
        label: String,
    ) -> MeasurementRecord {
        if let Some(m) = self.by_label.get_mut(&label) {
            m.raw_value = raw_value;
            m.kind = kind;
            m.unit = unit.to_string();
            if !layer.trim().is_empty() {
                m.layer = layer.trim().to_string();
            }
            let rec = m.clone();
            if !self.order.contains(&label) {
                self.order.push(label);
            }
            return rec;
        }
        let prefix = format!("{}_M", self.drawing_id);
        let mut n = 1usize;
        loop {
            let id = format!("{prefix}{n:03}");
            if !self.used_ids.contains(&id) {
                self.used_ids.insert(id.clone());
                let rec = MeasurementRecord {
                    id,
                    drawing_id: self.drawing_id.clone(),
                    layer: layer.trim().to_string(),
                    kind,
                    raw_value,
                    unit: unit.to_string(),
                    label: label.clone(),
                };
                self.by_label.insert(label.clone(), rec.clone());
                self.order.push(label);
                return rec;
            }
            n += 1;
        }
    }

    fn into_measurements(self) -> Vec<MeasurementRecord> {
        self.order
            .iter()
            .filter_map(|label| self.by_label.get(label).cloned())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluate_tree;

    /// 金样：两间房外墙 8×6m + 一道内墙，中心线合计
    /// 外墙周长 28 + 内墙 5.76 = 33.76m，墙厚 240，层高 3.0，
    /// 一门 900×2100、一窗 1500×1500。
    fn gold_input() -> AutoTakeoffInput {
        AutoTakeoffInput {
            params: AutoTakeoffParams {
                drawing_id: "D01".into(),
                storey_height_m: 3.0,
                default_wall_thickness_m: 0.24,
                ..AutoTakeoffParams::default()
            },
            // 外墙四段 8+8+6+6=28，内墙 5.76；中心线长只计一次
            walls: vec![
                AutoWallInput::new(8.0, 0.24),
                AutoWallInput::new(8.0, 0.24),
                AutoWallInput::new(6.0, 0.24),
                AutoWallInput::new(6.0, 0.24),
                AutoWallInput::new(5.76, 0.24),
            ],
            door_windows: vec![
                AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1),
                AutoDoorWindowInput::new(DoorWindowKind::Window, 1.5, 1.5, 1),
            ],
            ..AutoTakeoffInput::default()
        }
    }

    fn item_rows<'a>(rows: &'a [CalcRow], unit: &str) -> Vec<&'a CalcRow> {
        rows.iter()
            .filter(|r| r.kind == RowKind::Item && r.unit == unit)
            .collect()
    }

    fn eval_of(doc: &ProjectDoc, row: &CalcRow) -> f64 {
        let idx = doc
            .rows
            .iter()
            .position(|r| r == row)
            .expect("行应在 doc 中");
        evaluate_tree(doc)[idx]
            .subtotal
            .clone()
            .expect("公式应可求值")
    }

    #[test]
    fn gold_wall_volume_door_window_counts() {
        let mut doc = ProjectDoc::default();
        doc.rows.clear(); // 去掉默认示例行，只验生成行
        let out = apply_auto_takeoff(&mut doc, &gold_input()).unwrap();

        // 墙体积 = (33.76×3.0-0.9×2.1-1.5×1.5)×0.24 = 23.3136 ≈ 23.31
        assert!(
            (out.wall_volume_m3 - 23.3136).abs() < 0.01,
            "{}",
            out.wall_volume_m3
        );
        let wall_rows: Vec<&CalcRow> = item_rows(&doc.rows, "m³")
            .into_iter()
            .filter(|r| r.name.contains("砌体墙体积"))
            .collect();
        assert_eq!(wall_rows.len(), 1, "240厚墙只应一行，不得双入口重复");
        let v = eval_of(&doc, wall_rows[0]);
        assert!((v - 23.31).abs() <= 0.01, "墙体积 {v} 应为 23.31±0.01");
        // 体积/抹灰公式下限 0 不改变金样值
        assert!(
            wall_rows[0].formula.starts_with("MAX(0,"),
            "{}",
            wall_rows[0].formula
        );

        // 无图层总长双倍：中心线量测 = 33.76，不是双线翻倍的 67.52
        let len_meas = doc
            .measurements
            .iter()
            .find(|m| m.label.contains("墙中心线长"))
            .expect("应有墙中心线量测");
        assert!(
            (len_meas.raw_value - 33.76).abs() < 1e-9,
            "{}",
            len_meas.raw_value
        );
        // 洞口量测 = 1.89+2.25 = 4.14，只扣一次
        let opening = doc
            .measurements
            .iter()
            .find(|m| m.label.contains("洞口面积"))
            .expect("应有洞口扣减量测");
        assert!(
            (opening.raw_value - 4.14).abs() < 1e-9,
            "{}",
            opening.raw_value
        );
        assert_eq!(wall_rows[0].formula.matches(&opening.id).count(), 1);

        // 门 1 樘、窗 1 樘，每规格一行、单位樘、公式=个数
        let dw_rows = item_rows(&doc.rows, "樘");
        assert_eq!(dw_rows.len(), 2);
        let door = dw_rows.iter().find(|r| r.name == "门 900×2100").unwrap();
        let window = dw_rows.iter().find(|r| r.name == "窗 1500×1500").unwrap();
        assert_eq!(eval_of(&doc, door), 1.0);
        assert_eq!(eval_of(&doc, window), 1.0);
        assert_eq!(out.door_count, 1);
        assert_eq!(out.window_count, 1);

        // 抹灰 m² 与体积行分开：(33.76×3-4.14)×2 = 194.28
        let plaster: Vec<&CalcRow> = item_rows(&doc.rows, "m²")
            .into_iter()
            .filter(|r| r.name.contains("抹灰"))
            .collect();
        assert_eq!(plaster.len(), 1);
        assert!(
            plaster[0].formula.starts_with("MAX(0,"),
            "{}",
            plaster[0].formula
        );
        assert!((eval_of(&doc, plaster[0]) - 194.28).abs() < 0.01);

        // 全部生成行带统一标记
        assert!(doc.rows.iter().all(|r| r.note.contains(AUTO_TAKEOFF_MARK)));
    }

    #[test]
    fn gold_regeneration_no_duplicate_rows() {
        let mut doc = ProjectDoc::default();
        // 预置一条人工行，重复生成不得误删
        doc.rows.push(CalcRow::item(
            0,
            Specialty::Civil,
            "",
            "人工行",
            "1",
            "1",
            "项",
            "手工添加",
        ));
        let first = apply_auto_takeoff(&mut doc, &gold_input()).unwrap();
        let rows_after_first = doc.rows.len();
        let meas_after_first = doc.measurements.len();
        assert_eq!(first.removed_old_rows, 0);

        let second = apply_auto_takeoff(&mut doc, &gold_input()).unwrap();
        assert_eq!(doc.rows.len(), rows_after_first, "二次生成行数不变");
        assert_eq!(
            doc.measurements.len(),
            meas_after_first,
            "量测 upsert 不堆叠"
        );
        assert!(second.removed_old_rows > 0, "旧自动行应被清掉再生成");
        assert_eq!(
            item_rows(&doc.rows, "m³")
                .iter()
                .filter(|r| r.name.contains("砌体墙体积"))
                .count(),
            1,
            "无重复墙体积行"
        );
        assert!(doc.rows.iter().any(|r| r.name == "人工行"));
    }

    #[test]
    fn wall_thickness_grouping_two_rows() {
        let mut input = gold_input();
        input.walls = vec![
            AutoWallInput::new(10.0, 0.24),
            AutoWallInput::new(5.0, 0.12),
            AutoWallInput::new(3.0, 0.12),
        ];
        input.door_windows = vec![
            // 门在 120 内墙上：洞口只扣 120 组
            AutoDoorWindowInput {
                wall_thickness_m: Some(0.12),
                ..AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1)
            },
        ];
        let mut doc = ProjectDoc::default();
        apply_auto_takeoff(&mut doc, &input).unwrap();
        let wall_rows: Vec<&CalcRow> = item_rows(&doc.rows, "m³")
            .into_iter()
            .filter(|r| r.name.contains("砌体墙体积"))
            .collect();
        assert_eq!(wall_rows.len(), 2, "240 与 120 应分两行");
        let r240 = wall_rows.iter().find(|r| r.name.contains("240")).unwrap();
        let r120 = wall_rows.iter().find(|r| r.name.contains("120")).unwrap();
        // 240: 10×3×0.24=7.2（无洞口）；120: (8×3-1.89)×0.12=2.6532
        assert!((eval_of(&doc, r240) - 7.2).abs() < 0.01);
        assert!((eval_of(&doc, r120) - 2.6532).abs() < 0.01);
    }

    #[test]
    fn clear_legacy_marks_keeps_manual_and_locked() {
        let mk = |name: &str, note: &str| {
            CalcRow::item(1, Specialty::Civil, "", name, "1", "1", "m³", note)
        };
        let mut manual = mk("旧几何人工覆盖行", "[几何识别] 来源图纸 D01 墙");
        manual.mark_manual_override("按现场签证");
        let mut locked = mk("旧构件锁定行", "[自动生成:构件汇总] 墙");
        locked.locked = true;
        let mut rows = vec![
            mk("旧几何行", "[几何识别] 来源图纸 D01 墙"),
            mk("旧几何他图行", "[几何识别] 来源图纸 D02 墙"),
            mk("旧构件行", "[自动生成:构件汇总] 墙砌筑"),
            mk("新自动行", "[自动算量] 来源图纸 D01；墙"),
            mk("人工行", "手工添加"),
            manual,
            locked,
        ];
        let res = clear_auto_takeoff_rows(&mut rows, "D01");
        // 清：旧几何 D01、旧构件、新自动 D01；留：他图几何、人工行、
        // 人工覆盖、锁定
        assert_eq!(res.removed, 3);
        assert_eq!(res.retained_manual, 2);
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            ["旧几何他图行", "人工行", "旧几何人工覆盖行", "旧构件锁定行"]
        );
        // 全清模式连他图旧行一起清，人工覆盖/锁定仍保留
        let res2 = clear_all_auto_takeoff_rows(&mut rows);
        assert_eq!(res2.removed, 1);
        assert_eq!(rows.len(), 3);
        assert!(
            rows.iter()
                .all(|r| !is_auto_takeoff_row(r) || r.requires_manual_confirm())
        );
    }

    #[test]
    fn apply_clears_legacy_rows_no_double_count() {
        // 双入口遗留：旧几何+旧构件各一份墙行，apply 后只剩新入口一份
        let mut doc = ProjectDoc::default();
        for (name, note) in [
            ("墙体砌筑体积（几何识别5段）", "[几何识别] 来源图纸 D01 墙"),
            ("墙体砌筑体积", "[自动生成:构件汇总] 墙砌筑按 m³"),
        ] {
            doc.rows.push(CalcRow::item(
                1,
                Specialty::Civil,
                "",
                name,
                "23.31",
                "1",
                "m³",
                note,
            ));
        }
        let out = apply_auto_takeoff(&mut doc, &gold_input()).unwrap();
        assert_eq!(out.removed_old_rows, 2);
        assert_eq!(
            item_rows(&doc.rows, "m³")
                .iter()
                .filter(|r| r.name.contains("砌体墙体积"))
                .count(),
            1
        );
        assert!(
            doc.rows
                .iter()
                .all(|r| !r.note.contains(LEGACY_GEO_MARK)
                    && !r.note.contains(LEGACY_COMPONENT_MARK))
        );
    }

    #[test]
    fn column_beam_room_rows() {
        let mut input = gold_input();
        input.columns = vec![AutoColumnInput::new(0.16, 4)]; // 400×400×4
        input.beams = vec![AutoBeamInput {
            count: 2,
            ..AutoBeamInput::new(6.0, 0.25, 0.5)
        }];
        input.rooms = vec![AutoRoomInput {
            door_width_total_m: 0.9,
            opening_area_m2: 1.89,
            ..AutoRoomInput::new("客厅", 24.0, 20.0)
        }];
        let mut doc = ProjectDoc::default();
        apply_auto_takeoff(&mut doc, &input).unwrap();

        let col = doc
            .rows
            .iter()
            .find(|r| r.name.contains("柱混凝土体积"))
            .unwrap();
        assert_eq!(col.unit, "m³");
        assert!((eval_of(&doc, col) - 0.16 * 4.0 * 3.0).abs() < 0.01); // 1.92

        let beam = doc
            .rows
            .iter()
            .find(|r| r.name.contains("梁混凝土体积"))
            .unwrap();
        assert_eq!(beam.unit, "m³");
        assert!((eval_of(&doc, beam) - 12.0 * 0.25 * 0.5).abs() < 0.01); // 1.5

        // 房间地面 24 / 踢脚 (20-0.9)×0.1=1.91 / 墙面 20×3-1.89=58.11
        for (name, expect) in [
            ("客厅地面", 24.0),
            ("客厅踢脚线", 1.91),
            ("客厅墙面", 58.11),
        ] {
            let row = doc.rows.iter().find(|r| r.name == name).unwrap();
            assert_eq!(row.unit, "m²", "{name}");
            assert!(
                (eval_of(&doc, row) - expect).abs() < 0.01,
                "{name} {} != {expect}",
                eval_of(&doc, row)
            );
            assert!(row.note.contains(AUTO_TAKEOFF_MARK), "{name} 应带统一标记");
        }
    }

    #[test]
    fn param_expr_linkage_and_invalid_input_keeps_doc() {
        let mut input = gold_input();
        input.params.storey_height_expr = Some("层高".into());
        input.params.default_wall_thickness_expr = Some("墙厚".into());
        let out = build_auto_takeoff(&input, &[]).unwrap();
        let wall = out
            .rows
            .iter()
            .find(|r| r.name.contains("砌体墙体积"))
            .unwrap();
        assert!(wall.formula.contains("层高[层高]"), "{}", wall.formula);
        assert!(wall.formula.contains("墙厚[墙厚240]"), "{}", wall.formula);

        // 无效输入报错且不改 doc（不清旧行）
        let mut doc = ProjectDoc::default();
        apply_auto_takeoff(&mut doc, &gold_input()).unwrap();
        let before = doc.rows.len();
        let mut bad = gold_input();
        bad.walls[0].centerline_length_m = -1.0;
        assert!(apply_auto_takeoff(&mut doc, &bad).is_err());
        assert_eq!(doc.rows.len(), before);
        // 全空输入报错
        assert!(build_auto_takeoff(&AutoTakeoffInput::default(), &[]).is_err());
    }

    #[test]
    fn precomputed_deductions_in_formula_no_double_count() {
        let mut input = gold_input();
        // 上游已算：洞口扣减体积 = 洞口面积 4.14×0.24 = 0.9936，柱重叠 0.1
        input.walls[0].opening_deduction_m3 = 0.9936;
        input.walls[0].column_overlap_deduction_m3 = 0.1;
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        // 33.76×3×0.24 − 0.9936 − 0.1 = 23.2136（= 金样 23.3136 − 柱重叠，
        // 洞口只扣一次、未再扣洞口面积×墙厚）
        assert!(
            (out.wall_volume_m3 - 23.2136).abs() < 0.01,
            "{}",
            out.wall_volume_m3
        );
        let wall = doc
            .rows
            .iter()
            .find(|r| r.name.contains("砌体墙体积"))
            .unwrap();
        assert!(
            wall.formula.contains("-0.9936[扣门窗洞口体积]"),
            "{}",
            wall.formula
        );
        assert!(
            wall.formula.contains("-0.1[扣柱重叠体积]"),
            "{}",
            wall.formula
        );
        assert!(wall.note.contains("已扣门窗洞口体积"));
        assert!(wall.note.contains("已扣墙柱重叠体积"));
        assert!((eval_of(&doc, wall) - 23.2136).abs() < 0.01);
        // 体积公式不再引用洞口面积量测；抹灰仍按面积扣（194.28 不变）
        let opening = doc
            .measurements
            .iter()
            .find(|m| m.label.contains("洞口面积"))
            .unwrap();
        assert_eq!(wall.formula.matches(&opening.id).count(), 0, "体积防双扣");
        let plaster = doc.rows.iter().find(|r| r.name.contains("抹灰")).unwrap();
        assert_eq!(plaster.formula.matches(&opening.id).count(), 1);
        assert!((eval_of(&doc, plaster) - 194.28).abs() < 0.01);

        // 只给柱重叠扣减：洞口仍按面积扣，柱重叠明示扣
        let mut input = gold_input();
        input.walls[0].column_overlap_deduction_m3 = 0.1;
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!((out.wall_volume_m3 - 23.2136).abs() < 0.01);
        let wall = out
            .rows
            .iter()
            .find(|r| r.name.contains("砌体墙体积"))
            .unwrap();
        assert!(wall.formula.contains("[扣门窗洞口]"), "{}", wall.formula);
        assert!(wall.formula.contains("-0.1[扣柱重叠体积]"));

        // 负扣减报错
        let mut bad = gold_input();
        bad.walls[0].opening_deduction_m3 = -0.1;
        assert!(build_auto_takeoff(&bad, &[]).is_err());
        let mut bad = gold_input();
        bad.walls[0].column_overlap_deduction_m3 = f64::NAN;
        assert!(build_auto_takeoff(&bad, &[]).is_err());
    }

    #[test]
    fn spec_code_in_row_name_grouping_and_size_from_code() {
        let mut input = gold_input();
        input.door_windows = vec![
            AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1).with_spec_code("M0921"),
            // 同规格不同编号（防火门）分行
            AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 2).with_spec_code("FM0921"),
            // 宽高未量到（0）：按编号 C1515 推算 1500×1500
            AutoDoorWindowInput::new(DoorWindowKind::Window, 0.0, 0.0, 1).with_spec_code("C1515"),
            // 编号与规格不一致：按输入规格计 + warnings 明示
            AutoDoorWindowInput::new(DoorWindowKind::Window, 1.8, 1.5, 1).with_spec_code("C1515"),
        ];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        assert_eq!(out.door_count, 3);
        assert_eq!(out.window_count, 2);
        let dw_rows = item_rows(&doc.rows, "樘");
        let names: Vec<&str> = dw_rows.iter().map(|r| r.name.as_str()).collect();
        assert!(names.contains(&"门 M0921 900×2100"), "{names:?}");
        assert!(names.contains(&"门 FM0921 900×2100"), "{names:?}");
        assert!(names.contains(&"窗 C1515 1500×1500"), "{names:?}");
        assert!(names.contains(&"窗 C1515 1800×1500"), "{names:?}");
        let fm = dw_rows
            .iter()
            .find(|r| r.name == "门 FM0921 900×2100")
            .unwrap();
        assert_eq!(eval_of(&doc, fm), 2.0);
        assert!(fm.item_feature.contains("编号FM0921"));
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("C1515") && w.contains("不一致")),
            "{:?}",
            out.warnings
        );
    }

    #[test]
    fn missing_params_marked_pending_not_silent_default() {
        // 墙段未给墙厚 + 无层高/墙厚参数表达式：默认值可用但必须明示待补
        let mut input = gold_input();
        for w in &mut input.walls {
            w.thickness_m = None;
        }
        let out = build_auto_takeoff(&input, &[]).unwrap();
        let wall = out
            .rows
            .iter()
            .find(|r| r.name.contains("砌体墙体积"))
            .unwrap();
        assert!(wall.note.contains("待补参数：层高"), "{}", wall.note);
        assert!(wall.note.contains("待补参数：墙厚"), "{}", wall.note);
        assert!(wall.item_feature.contains("待补参数"));
        let plaster = out.rows.iter().find(|r| r.name.contains("抹灰")).unwrap();
        assert!(plaster.note.contains("待补参数"));
        assert_eq!(
            out.warnings
                .iter()
                .filter(|w| w.contains("待补参数"))
                .count(),
            2,
            "{:?}",
            out.warnings
        );
        // 金样口径不变：默认层高 3.0/墙厚 0.24 仍算出 23.3136
        assert!((out.wall_volume_m3 - 23.3136).abs() < 0.01);

        // 参数齐全（给了表达式）：不标待补
        let mut input = gold_input();
        for w in &mut input.walls {
            w.thickness_m = None;
        }
        input.params.storey_height_expr = Some("层高".into());
        input.params.default_wall_thickness_expr = Some("墙厚".into());
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!(
            out.rows.iter().all(|r| !r.note.contains("待补参数")),
            "{:?}",
            out.rows.iter().map(|r| &r.note).collect::<Vec<_>>()
        );
        assert!(out.warnings.iter().all(|w| !w.contains("待补参数")));

        // 实测墙厚组不因墙厚参数缺失被标（只标层高）
        let out = build_auto_takeoff(&gold_input(), &[]).unwrap();
        let wall = out
            .rows
            .iter()
            .find(|r| r.name.contains("砌体墙体积"))
            .unwrap();
        assert!(wall.note.contains("待补参数：层高"));
        assert!(!wall.note.contains("待补参数：墙厚"), "{}", wall.note);
    }

    #[test]
    fn opening_capped_by_gross_spills_to_other_group() {
        // 240 组毛墙面 2×3=6m²，洞口 3×3=9m² 超额 3m² 分摊 120 组
        // （毛墙面 10×3=30m²）：240 组封顶净量 0，120 组扣 3m²
        let mut input = gold_input();
        input.walls = vec![
            AutoWallInput::new(2.0, 0.24),
            AutoWallInput::new(10.0, 0.12),
        ];
        input.door_windows = vec![AutoDoorWindowInput {
            wall_thickness_m: Some(0.24),
            ..AutoDoorWindowInput::new(DoorWindowKind::Window, 3.0, 3.0, 1)
        }];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        // 体积：240 组 MAX(0,(6-6)×0.24)=0；120 组 (30-3)×0.12=3.24
        assert!(
            (out.wall_volume_m3 - 3.24).abs() < 1e-9,
            "{}",
            out.wall_volume_m3
        );
        let wall240 = doc
            .rows
            .iter()
            .find(|r| r.name.contains("砌体墙体积") && r.name.contains("240"))
            .unwrap();
        let wall120 = doc
            .rows
            .iter()
            .find(|r| r.name.contains("砌体墙体积") && r.name.contains("120"))
            .unwrap();
        assert!(wall240.formula.starts_with("MAX(0,"), "{}", wall240.formula);
        assert_eq!(eval_of(&doc, wall240), 0.0);
        assert!((eval_of(&doc, wall120) - 3.24).abs() < 1e-9);
        assert!(wall240.note.contains("封顶"), "{}", wall240.note);
        assert!(wall120.note.contains("分摊"), "{}", wall120.note);
        // 抹灰：240 组 0，120 组 (30-3)×2=54，公式同为 MAX(0,...)
        let plaster240 = doc
            .rows
            .iter()
            .find(|r| r.name.contains("抹灰") && r.name.contains("240"))
            .unwrap();
        let plaster120 = doc
            .rows
            .iter()
            .find(|r| r.name.contains("抹灰") && r.name.contains("120"))
            .unwrap();
        assert!(
            plaster240.formula.starts_with("MAX(0,"),
            "{}",
            plaster240.formula
        );
        assert_eq!(eval_of(&doc, plaster240), 0.0);
        assert!((eval_of(&doc, plaster120) - 54.0).abs() < 1e-9);
        // 洞口量测记实际扣减：240 组 6、120 组 3，合计仍为 9 不丢不重
        let openings: Vec<f64> = doc
            .measurements
            .iter()
            .filter(|m| m.label.contains("洞口面积"))
            .map(|m| m.raw_value)
            .collect();
        assert_eq!(openings.len(), 2, "{openings:?}");
        assert!((openings.iter().sum::<f64>() - 9.0).abs() < 1e-9);
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("封顶") && w.contains("分摊")),
            "{:?}",
            out.warnings
        );
    }

    #[test]
    fn opening_excess_spills_proportionally_to_remaining_gross() {
        // 240 组毛 6、洞口 9 超额 3；120 组剩余毛 30、100 组剩余毛 10，
        // 按剩余毛墙面比例分摊 2.25 / 0.75
        let mut input = gold_input();
        input.walls = vec![
            AutoWallInput::new(2.0, 0.24),
            AutoWallInput::new(10.0, 0.12),
            AutoWallInput::new(10.0 / 3.0, 0.10),
        ];
        input.door_windows = vec![AutoDoorWindowInput {
            wall_thickness_m: Some(0.24),
            ..AutoDoorWindowInput::new(DoorWindowKind::Window, 3.0, 3.0, 1)
        }];
        let out = build_auto_takeoff(&input, &[]).unwrap();
        let opening_of = |t: i64| {
            out.measurements
                .iter()
                .find(|m| m.label.contains(&format!("{t}厚墙")))
                .map(|m| m.raw_value)
                .unwrap_or(0.0)
        };
        assert!((opening_of(240) - 6.0).abs() < 1e-9);
        assert!((opening_of(120) - 2.25).abs() < 1e-9, "{}", opening_of(120));
        assert!((opening_of(100) - 0.75).abs() < 1e-9, "{}", opening_of(100));
    }

    #[test]
    fn opening_still_excess_after_spill_warns_and_not_deducted() {
        // 单组毛墙面 6m²、洞口 9m²：封顶扣 6，剩余 3 警告未扣
        let mut input = gold_input();
        input.walls = vec![AutoWallInput::new(2.0, 0.24)];
        input.door_windows = vec![AutoDoorWindowInput::new(
            DoorWindowKind::Window,
            3.0,
            3.0,
            1,
        )];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        assert_eq!(out.wall_volume_m3, 0.0);
        let wall = doc
            .rows
            .iter()
            .find(|r| r.name.contains("砌体墙体积"))
            .unwrap();
        assert_eq!(eval_of(&doc, wall), 0.0);
        let plaster = doc.rows.iter().find(|r| r.name.contains("抹灰")).unwrap();
        assert_eq!(eval_of(&doc, plaster), 0.0);
        let opening = doc
            .measurements
            .iter()
            .find(|m| m.label.contains("洞口面积"))
            .unwrap();
        assert!(
            (opening.raw_value - 6.0).abs() < 1e-9,
            "{}",
            opening.raw_value
        );
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("未扣减") && w.contains("3.000")),
            "{:?}",
            out.warnings
        );

        // 已算洞口扣减体积超毛体积：公式 MAX(0,...) 下限 0、预览 0
        let mut input = gold_input();
        input.walls = vec![AutoWallInput::new(2.0, 0.24).with_opening_deduction_m3(10.0)];
        input.door_windows = vec![];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        assert_eq!(out.wall_volume_m3, 0.0);
        let wall = doc
            .rows
            .iter()
            .find(|r| r.name.contains("砌体墙体积"))
            .unwrap();
        assert!(wall.formula.starts_with("MAX(0,"), "{}", wall.formula);
        assert_eq!(eval_of(&doc, wall), 0.0);
        assert!(
            out.warnings.iter().any(|w| w.contains("超额部分未扣")),
            "{:?}",
            out.warnings
        );
    }

    #[test]
    fn wall_thickness_snap_common_and_far_retained() {
        // 归并口径：270→250、320→300、220/150 等距取小→200/120；
        // 335 远离常用厚保留；240 恰常用无说明
        for (raw, group) in [(270, 250), (320, 300), (220, 200), (150, 120), (335, 335)] {
            let norm = normalize_wall_thickness_mm(raw);
            assert_eq!(norm.group_mm, group, "{raw}");
            assert!(
                norm.note.as_deref().is_some_and(|n| n.contains("待核对")),
                "{raw}: {:?}",
                norm.note
            );
        }
        assert!(normalize_wall_thickness_mm(240).note.is_none());
        assert!(normalize_wall_thickness_mm(270).snapped);
        assert!(!normalize_wall_thickness_mm(335).snapped);

        // 分组：270 与 250 同组（中心线合计），320→300 组，335 保留组；
        // 门所在墙厚 270 的洞口扣到归并的 250 组
        let mut input = gold_input();
        input.walls = vec![
            AutoWallInput::new(10.0, 0.27),
            AutoWallInput::new(5.0, 0.25),
            AutoWallInput::new(10.0, 0.32),
            AutoWallInput::new(4.0, 0.335),
        ];
        input.door_windows = vec![AutoDoorWindowInput {
            wall_thickness_m: Some(0.27),
            ..AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1)
        }];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        let wall_rows: Vec<&CalcRow> = item_rows(&doc.rows, "m³")
            .into_iter()
            .filter(|r| r.name.contains("砌体墙体积"))
            .collect();
        assert_eq!(
            wall_rows.len(),
            3,
            "{:?}",
            wall_rows.iter().map(|r| &r.name).collect::<Vec<_>>()
        );
        let r250 = wall_rows.iter().find(|r| r.name.contains("250")).unwrap();
        // (15×3-1.89)×0.25 = 10.7775
        assert!(
            (eval_of(&doc, r250) - 10.7775).abs() < 1e-3,
            "{} = {}",
            r250.formula,
            eval_of(&doc, r250)
        );
        assert!(
            r250.note.contains("墙厚270mm归并最近常用厚250mm"),
            "{}",
            r250.note
        );
        assert!(r250.item_feature.contains("待核对"));
        let r300 = wall_rows.iter().find(|r| r.name.contains("300")).unwrap();
        assert!((eval_of(&doc, r300) - 9.0).abs() < 1e-9); // 10×3×0.30
        assert!(
            r300.note.contains("320mm归并最近常用厚300mm"),
            "{}",
            r300.note
        );
        let r335 = wall_rows.iter().find(|r| r.name.contains("335")).unwrap();
        assert!(r335.note.contains("保留原厚分组，待核对"), "{}", r335.note);
        // warnings 同步待核对（同映射只警告一次）
        assert_eq!(
            out.warnings
                .iter()
                .filter(|w| w.contains("270mm归并"))
                .count(),
            1,
            "{:?}",
            out.warnings
        );
        assert!(out.warnings.iter().any(|w| w.contains("335mm远离常用厚")));
    }

    #[test]
    fn door_window_width_snap_50mm_with_original_note() {
        for (raw, spec) in [(731, 750), (975, 1000), (981, 1000), (724, 700), (900, 900)] {
            assert_eq!(normalize_door_window_width_mm(raw), spec, "{raw}");
        }
        // 单樘洞口面积同口径按归并宽：0.75×2.1=1.575
        let dw = AutoDoorWindowInput::new(DoorWindowKind::Door, 0.731, 2.1, 1);
        assert!((dw.opening_area_each_m2() - 1.575).abs() < 1e-9);
        let mut input = gold_input();
        input.walls = vec![AutoWallInput::new(20.0, 0.24)];
        input.door_windows = vec![
            AutoDoorWindowInput::new(DoorWindowKind::Door, 0.731, 2.1, 1),
            AutoDoorWindowInput::new(DoorWindowKind::Window, 0.975, 1.5, 1),
            AutoDoorWindowInput::new(DoorWindowKind::Window, 0.981, 1.5, 1),
        ];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        apply_auto_takeoff(&mut doc, &input).unwrap();
        let dw_rows = item_rows(&doc.rows, "樘");
        assert_eq!(
            dw_rows.len(),
            2,
            "{:?}",
            dw_rows.iter().map(|r| &r.name).collect::<Vec<_>>()
        );
        let door = dw_rows.iter().find(|r| r.name == "门 750×2100").unwrap();
        assert!(door.note.contains("原宽731mm归并750mm"), "{}", door.note);
        assert!(door.item_feature.contains("原宽731mm"));
        // 975/981 同归 1000 规格合并一行 2 樘，备注两个原宽
        let window = dw_rows.iter().find(|r| r.name == "窗 1000×1500").unwrap();
        assert_eq!(eval_of(&doc, window), 2.0);
        assert!(
            window.note.contains("原宽975mm、981mm归并1000mm"),
            "{}",
            window.note
        );
        // 洞口面积按归并宽：0.75×2.1 + 1.0×1.5×2 = 4.575
        let opening = doc
            .measurements
            .iter()
            .find(|m| m.label.contains("洞口面积"))
            .unwrap();
        assert!(
            (opening.raw_value - 4.575).abs() < 1e-9,
            "{}",
            opening.raw_value
        );
    }

    #[test]
    fn new_fields_serde_default_compat() {
        // 旧 JSON 无新字段：扣减默认 0、编号默认 None
        let wall: AutoWallInput =
            serde_json::from_str(r#"{"centerline_length_m":8.0,"thickness_m":0.24}"#).unwrap();
        assert_eq!(wall.opening_deduction_m3, 0.0);
        assert_eq!(wall.column_overlap_deduction_m3, 0.0);
        let dw: AutoDoorWindowInput =
            serde_json::from_str(r#"{"kind":"Door","width_m":0.9,"height_m":2.1,"count":1}"#)
                .unwrap();
        assert_eq!(dw.spec_code, None);
        let params: AutoTakeoffParams = serde_json::from_str(
            r#"{"drawing_id":"D01","storey_height_m":3.0,"default_wall_thickness_m":0.24,"skirting_height_m":0.1}"#,
        )
        .unwrap();
        assert!(params.storey_height_needs_parameter());
        assert!(params.default_wall_thickness_needs_parameter());
    }

    #[test]
    fn openings_deduct_by_mounted_thickness_unmounted_not_deducted() {
        // 240 外墙 20m、120 内墙 10m，层高 3m：
        // 门挂 120 墙（1.89m² 只扣 120 组）、窗挂 240 墙（2.25m²
        // 只扣 240 组）、未挂载外窗 3×1.5=4.5m² 不扣任何组
        let mut input = gold_input();
        input.walls = vec![
            AutoWallInput::new(20.0, 0.24),
            AutoWallInput::new(10.0, 0.12),
        ];
        input.door_windows = vec![
            AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1)
                .with_mounted_wall_thickness(0.12),
            AutoDoorWindowInput::new(DoorWindowKind::Window, 1.5, 1.5, 1)
                .with_mounted_wall_thickness(0.24),
            AutoDoorWindowInput::new(DoorWindowKind::Window, 3.0, 1.5, 1).mark_unmounted(),
        ];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        // 体积：240 组 (60-2.25)×0.24=13.86；120 组 (30-1.89)×0.12=3.3732
        // 未挂载外窗 4.5m² 若误扣任一组都会改变此值
        assert!(
            (out.wall_volume_m3 - (13.86 + 3.3732)).abs() < 1e-9,
            "{}",
            out.wall_volume_m3
        );
        // 抹灰：240 组 (60-2.25)×2=115.5；120 组 (30-1.89)×2=56.22
        let plaster = |t: &str| {
            let row = doc
                .rows
                .iter()
                .find(|r| r.name.contains("抹灰") && r.name.contains(t))
                .unwrap();
            eval_of(&doc, row)
        };
        assert!((plaster("240") - 115.5).abs() < 1e-9);
        assert!((plaster("120") - 56.22).abs() < 1e-9);
        // 未挂载窗仍按樘计数（窗共 2 樘）并警告/行备注明示
        assert_eq!(out.window_count, 2);
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("未挂载门窗 1 樘") && w.contains("不扣墙体积/抹灰")),
            "{:?}",
            out.warnings
        );
        let win_row = doc.rows.iter().find(|r| r.name == "窗 3000×1500").unwrap();
        assert!(win_row.note.contains("未挂载 1 樘"), "{}", win_row.note);
        assert_eq!(eval_of(&doc, win_row), 1.0);
        // 洞口量测只有挂载两组，未挂载面积不进扣减量测
        let opening_total: f64 = doc
            .measurements
            .iter()
            .filter(|m| m.label.contains("洞口面积"))
            .map(|m| m.raw_value)
            .sum();
        assert!(
            (opening_total - (1.89 + 2.25)).abs() < 1e-9,
            "{opening_total}"
        );

        // 挂载墙厚无对应墙组：不串扣其他组
        let mut input = gold_input();
        input.walls = vec![AutoWallInput::new(20.0, 0.24)];
        input.door_windows = vec![
            AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1)
                .with_mounted_wall_thickness(0.12),
        ];
        let out = build_auto_takeoff(&input, &[]).unwrap();
        // 240 组毛体积 20×3×0.24=14.4，120 挂载门洞不串扣
        assert!(
            (out.wall_volume_m3 - 14.4).abs() < 1e-9,
            "{}",
            out.wall_volume_m3
        );
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("挂载墙厚 120mm") && w.contains("未扣")),
            "{:?}",
            out.warnings
        );
        // 旧 JSON 无 unmounted 字段默认 false（未指明口径不变）
        let dw: AutoDoorWindowInput =
            serde_json::from_str(r#"{"kind":"Window","width_m":1.5,"height_m":1.5,"count":1}"#)
                .unwrap();
        assert!(!dw.unmounted);
    }

    #[test]
    fn room_coverage_warning_and_name_noise_in_takeoff() {
        let mut input = gold_input();
        input.rooms = vec![
            AutoRoomInput::new("客厅", 25.0, 20.0),
            AutoRoomInput::new("FM1", 10.0, 13.0),
            AutoRoomInput::new("S", 1.33, 5.5),
        ];
        input.estimated_building_area_m2 = Some(100.0);
        let out = build_auto_takeoff(&input, &[]).unwrap();
        // 覆盖率 (25+10+1.33)/100=36.3% <60% 警告，数据层可读
        let coverage = out.room_coverage.expect("应有覆盖率自检");
        assert!((coverage.coverage_ratio.unwrap() - 0.3633).abs() < 1e-9);
        assert!(coverage.warning.is_some());
        assert!(
            out.warnings.iter().any(|w| w.contains("房间覆盖率自检")),
            "{:?}",
            out.warnings
        );
        // 噪声房名改「房间N」生成，不出现 FM1/S 房间行
        assert!(out.rows.iter().any(|r| r.name == "房间2地面"));
        assert!(out.rows.iter().any(|r| r.name == "房间3地面"));
        assert!(!out.rows.iter().any(|r| r.name.starts_with("FM1")));
        assert!(
            out.warnings
                .iter()
                .filter(|w| w.contains("编号噪声"))
                .count()
                == 2,
            "{:?}",
            out.warnings
        );
        // 覆盖率达标不警告；无估算不自检
        input.estimated_building_area_m2 = Some(50.0);
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!(out.room_coverage.unwrap().warning.is_none());
        input.estimated_building_area_m2 = None;
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!(out.room_coverage.is_none());
    }
}
